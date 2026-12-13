use std::collections::VecDeque;
use std::io::{self, Read};
use std::net::SocketAddr;
#[cfg(unix)]
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{
    Arc, Condvar, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use actix_codec::{Decoder, Encoder};
use actix_http::{
    ConnectionType, HttpMessage, KeepAlive, Request, Response, ServiceConfig, ServiceConfigBuilder,
    StatusCode, Version,
    body::BodySize,
    error::ParseError,
    h1::{Codec, Message, MessageType},
    header::{self, HeaderName, HeaderValue},
};
use bytes::{Bytes, BytesMut};
use tiny_http::{Header, Method};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::{mpsc as bridge, oneshot, watch},
    task::{JoinSet, LocalSet},
    time::{Instant, timeout_at},
};

use crate::server::{self, Admitted, BodyReader, IdleExit, ProxyConfig, RequestHead};

type ProxyResponse = tiny_http::Response<BodyReader>;
const INDEPENDENT_CONNECTIONS: usize = 16;
const HEADER_TIMEOUT: Duration = Duration::from_secs(10);
const QUEUE_TIMEOUT: Duration = Duration::from_secs(30);
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(60);
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);
const CLOSE_TIMEOUT: Duration = Duration::from_millis(150);
const CLOSE_BYTES: usize = 64 * 1024;
const READ_BUFFER_BYTES: usize = 128 * 1024;

pub(crate) enum Listener {
    Tcp(std::net::TcpListener),
    #[cfg(unix)]
    Unix(std::os::unix::net::UnixListener, SocketPath),
}

#[cfg(unix)]
pub(crate) struct SocketPath(pub(crate) PathBuf);

#[cfg(unix)]
impl Drop for SocketPath {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

impl Listener {
    pub(crate) fn tcp(address: SocketAddr) -> io::Result<Self> {
        let listener = std::net::TcpListener::bind(address)?;
        listener.set_nonblocking(true)?;
        Ok(Self::Tcp(listener))
    }

    pub(crate) fn tcp_address(&self) -> Option<SocketAddr> {
        match self {
            Self::Tcp(listener) => listener.local_addr().ok(),
            #[cfg(unix)]
            Self::Unix(_, _) => None,
        }
    }
}

enum AsyncListener {
    Tcp(tokio::net::TcpListener),
    #[cfg(unix)]
    Unix {
        listener: tokio::net::UnixListener,
        _path: SocketPath,
    },
}

impl AsyncListener {
    fn new(listener: Listener) -> io::Result<Self> {
        Ok(match listener {
            Listener::Tcp(listener) => Self::Tcp(tokio::net::TcpListener::from_std(listener)?),
            #[cfg(unix)]
            Listener::Unix(listener, path) => Self::Unix {
                listener: tokio::net::UnixListener::from_std(listener)?,
                _path: path,
            },
        })
    }
    async fn accept(&self) -> io::Result<(ClientIo, Option<SocketAddr>)> {
        match self {
            Self::Tcp(listener) => {
                let (stream, peer) = listener.accept().await?;
                let _ = stream.set_nodelay(true);
                Ok((ClientIo::new(stream), Some(peer)))
            }
            #[cfg(unix)]
            Self::Unix { listener, .. } => {
                let (stream, _) = listener.accept().await?;
                Ok((ClientIo::new(stream), None))
            }
        }
    }
}

pub(crate) trait Socket: AsyncRead + AsyncWrite + Unpin {}
impl<T: AsyncRead + AsyncWrite + Unpin> Socket for T {}

struct ClientIo {
    stream: Box<dyn Socket>,
    clean_unread: bool,
}

impl ClientIo {
    fn new(stream: impl Socket + 'static) -> Self {
        Self {
            stream: Box::new(stream),
            clean_unread: false,
        }
    }

    #[cfg(windows)]
    async fn finish_explicit_close(&mut self) -> io::Result<()> {
        self.stream.shutdown().await?;
        // On WinSock, give the peer a chance to finish reading before releasing the handle.
        // A single read observes peer EOF without draining a later request.
        let mut probe = [0; 1];
        let _ = timeout_at(Instant::now() + CLOSE_TIMEOUT, self.stream.read(&mut probe)).await;
        Ok(())
    }

    async fn shutdown(&mut self) -> io::Result<()> {
        self.stream.shutdown().await?;
        if self.clean_unread {
            // Only discard after the complete response and write half-close. Neither the
            // declared length nor further client activity can extend this cleanup bound.
            let mut unread = (&mut self.stream).take(CLOSE_BYTES as u64);
            let _ = timeout_at(
                Instant::now() + CLOSE_TIMEOUT,
                tokio::io::copy(&mut unread, &mut tokio::io::sink()),
            )
            .await;
        }
        Ok(())
    }
}

struct WireHead {
    status: StatusCode,
    headers: Vec<Header>,
    size: Option<usize>,
}

impl WireHead {
    fn new(response: &ProxyResponse) -> Self {
        Self {
            status: StatusCode::from_u16(response.status_code().0)
                .unwrap_or(StatusCode::BAD_GATEWAY),
            headers: response.headers().to_vec(),
            size: response.data_length(),
        }
    }

    fn allows_body(&self) -> bool {
        !self.status.is_informational()
            && !matches!(
                self.status,
                StatusCode::NO_CONTENT | StatusCode::NOT_MODIFIED
            )
    }

    fn encode(
        self,
        codec: &mut Codec,
        output: &mut BytesMut,
        close: bool,
        http11: bool,
    ) -> io::Result<()> {
        let allows_body = self.allows_body();
        let mut response = Response::with_body(self.status, ());
        for header in self.headers {
            if let (Ok(name), Ok(value)) = (
                HeaderName::from_bytes(header.field.as_str().as_bytes()),
                HeaderValue::from_bytes(header.value.as_bytes()),
            ) {
                response.headers_mut().append(name, value);
            }
        }
        if close {
            response
                .head_mut()
                .set_connection_type(ConnectionType::Close);
        }
        if !http11 {
            response.head_mut().no_chunking(true);
        }
        let size = if allows_body {
            self.size
                .map_or(BodySize::Stream, |size| BodySize::Sized(size as u64))
        } else {
            let headers = response.headers_mut();
            headers.remove(header::CONTENT_LENGTH);
            headers.remove(header::TRANSFER_ENCODING);
            // For 304 this describes the selected representation, not the message body.
            if self.status == StatusCode::NOT_MODIFIED
                && let Some(size) = self.size
            {
                headers.insert(header::CONTENT_LENGTH, HeaderValue::from(size));
            }
            BodySize::None
        };
        codec.encode(Message::Item((response, size)), output)
    }
}

pub(crate) struct Reply {
    head: oneshot::Sender<WireHead>,
    chunks: bridge::Sender<io::Result<Bytes>>,
}

impl Reply {
    pub(crate) fn respond(self, response: ProxyResponse, has_body: bool) {
        let head = WireHead::new(&response);
        let has_body = has_body && head.allows_body();
        if self.head.send(head).is_err() || !has_body {
            return;
        }
        let mut reader = response.into_reader();
        let mut buf = [0; 8192];
        loop {
            let chunk = match reader.read(&mut buf) {
                Ok(0) => return,
                Ok(n) => Ok(Bytes::copy_from_slice(&buf[..n])),
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => {
                    let _ = self.chunks.blocking_send(Err(err));
                    return;
                }
            };
            if self.chunks.blocking_send(chunk).is_err() {
                return;
            }
        }
    }
}

pub(crate) struct Job {
    pub(crate) admitted: Admitted,
    pub(crate) start: oneshot::Sender<bool>,
    pub(crate) body: oneshot::Receiver<Result<Vec<u8>, u16>>,
    pub(crate) reply: Reply,
    pub(crate) _activity: Activity,
}

// Dropping a queued (not-yet-taken) reservation frees its slot immediately.
pub(crate) struct Queue<T> {
    state: Mutex<Queued<T>>,
    available: Condvar,
    limit: usize,
}

struct Queued<T> {
    jobs: VecDeque<(Arc<()>, T)>,
    closed: bool,
}

#[derive(Debug, Eq, PartialEq)]
enum QueueRefusal {
    Full,
    Closed,
}

struct Reservation<T> {
    queue: Arc<Queue<T>>,
    id: Arc<()>,
}

impl<T> Queue<T> {
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            state: Mutex::new(Queued {
                jobs: VecDeque::new(),
                closed: false,
            }),
            available: Condvar::new(),
            limit,
        }
    }

    fn reserve(self: &Arc<Self>, job: T) -> Result<Reservation<T>, QueueRefusal> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed {
            return Err(QueueRefusal::Closed);
        }
        if state.jobs.len() >= self.limit {
            return Err(QueueRefusal::Full);
        }
        let id = Arc::new(());
        state.jobs.push_back((Arc::clone(&id), job));
        self.available.notify_one();
        Ok(Reservation {
            queue: Arc::clone(self),
            id,
        })
    }

    pub(crate) fn depth(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .jobs
            .len()
    }

    pub(crate) fn receive(&self) -> Option<T> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some((_, job)) = state.jobs.pop_front() {
                return Some(job);
            }
            if state.closed {
                return None;
            }
            state = self
                .available
                .wait(state)
                .unwrap_or_else(|e| e.into_inner());
        }
    }

    fn close(&self) -> VecDeque<(Arc<()>, T)> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.closed = true;
        self.available.notify_all();
        std::mem::take(&mut state.jobs)
    }
}

impl Queue<Job> {
    pub(crate) fn stop(&self) {
        for (_, job) in self.close() {
            let _ = job.start.send(false);
        }
    }
}

impl<T> Drop for Reservation<T> {
    fn drop(&mut self) {
        let mut state = self.queue.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(index) = state
            .jobs
            .iter()
            .position(|(id, _)| Arc::ptr_eq(id, &self.id))
        {
            state.jobs.remove(index);
        }
    }
}

pub(crate) struct Activity(Option<Arc<IdleExit>>);

impl Activity {
    fn new(idle: Option<Arc<IdleExit>>) -> Self {
        if let Some(idle) = &idle {
            idle.queued();
        }
        Self(idle)
    }
}

impl Drop for Activity {
    fn drop(&mut self) {
        if let Some(idle) = &self.0 {
            idle.finished();
        }
    }
}

struct Ticket {
    relay: Option<crate::ws_relay::Offer>,
    reservation: Reservation<Job>,
    start: oneshot::Receiver<bool>,
    body: oneshot::Sender<Result<Vec<u8>, u16>>,
    head: oneshot::Receiver<WireHead>,
    chunks: bridge::Receiver<io::Result<Bytes>>,
    retain_body: bool,
    deadline: Instant,
}

struct Ingress {
    config: Arc<ProxyConfig>,
    workers: Arc<Queue<Job>>,
    idle: Option<Arc<IdleExit>>,
    stopping: Arc<AtomicBool>,
    unix: bool,
}

impl Ingress {
    fn enqueue(
        &self,
        request: &Request,
        peer: Option<SocketAddr>,
        mode: &MessageType,
    ) -> Result<Ticket, ProxyResponse> {
        if self.stopping.load(Ordering::SeqCst) {
            return Err(server::busy_response("proxy is shutting down"));
        }
        let head = request_head(request, peer)?;
        let known_size = request
            .headers()
            .get(header::CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse::<u64>().ok());
        let mut admitted = server::admit(&self.config, head, self.unix)?;
        if known_size.is_some_and(|size| size > self.config.max_body_bytes as u64) {
            return Err(server::body_refusal(413));
        }
        let relay = admitted.relay.take();
        if matches!(mode, MessageType::Stream) != relay.is_some() {
            return Err(server::error_response(501, "protocol upgrades are not supported").1);
        }
        if matches!(mode, MessageType::None)
            && let Some(response) = server::health_response(&self.config, &admitted)
        {
            return Err(response);
        }

        let retain_body = admitted.retain_body;
        let (started, start) = oneshot::channel();
        let (body, upload) = oneshot::channel();
        let (response, head) = oneshot::channel();
        let (send, chunks) = bridge::channel(1);
        let reservation = self
            .workers
            .reserve(Job {
                admitted,
                start: started,
                body: upload,
                reply: Reply {
                    head: response,
                    chunks: send,
                },
                _activity: Activity::new(self.idle.clone()),
            })
            .map_err(|error| match error {
                QueueRefusal::Full => {
                    self.config.metrics.record_queue_rejection();
                    server::busy_response("proxy queue is full")
                }
                QueueRefusal::Closed => server::busy_response("proxy is shutting down"),
            })?;
        Ok(Ticket {
            relay,
            reservation,
            start,
            body,
            head,
            chunks,
            retain_body,
            deadline: Instant::now() + QUEUE_TIMEOUT,
        })
    }

    async fn connection(
        &self,
        socket: ClientIo,
        peer: Option<SocketAddr>,
        mut stopping: watch::Receiver<bool>,
        service: ServiceConfig,
    ) -> io::Result<()> {
        let mut connection = Connection::new(socket, service);
        while !self.stopping.load(Ordering::SeqCst) {
            // The codec shares head/response state. Do not decode any later head until
            // the current response has been fully written, even if bytes are already buffered.
            let head = tokio::select! {
                biased;
                _ = stopping.changed() => break,
                result = timeout_at(Instant::now() + HEADER_TIMEOUT, connection.next()) => result,
            };
            let request = match head {
                Ok(Ok(Some(Message::Item(request)))) => request,
                Ok(Ok(None)) => break,
                Ok(Err(ParseError::Io(error))) => return Err(error),
                Err(_) if connection.input.is_empty() => break,
                other => {
                    let status = match other {
                        Ok(Err(ParseError::TooLarge)) => {
                            StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE
                        }
                        Ok(_) => StatusCode::BAD_REQUEST,
                        Err(_) => StatusCode::REQUEST_TIMEOUT,
                    };
                    self.config.metrics.record_refusal();
                    return connection.parser_refusal(status).await;
                }
            };
            let mode = connection.codec.message_type();
            let unread = !matches!(mode, MessageType::None);
            let head_only = connection.head_only;
            let Ticket {
                relay,
                reservation,
                start,
                body,
                head,
                mut chunks,
                retain_body,
                deadline,
            } = match self.enqueue(&request, peer, &mode) {
                Ok(ticket) => ticket,
                Err(response) => {
                    // Bodyless health probes also use the immediate response path.
                    if response.status_code().0 >= 400 {
                        self.config.metrics.record_refusal();
                    }
                    if connection.local(response, unread, head_only).await? {
                        break;
                    }
                    continue;
                }
            };
            if relay.is_none() && unread && request.headers().contains_key(header::EXPECT) {
                let interim: &[u8] = if request.version() == Version::HTTP_11 {
                    b"HTTP/1.1 100 Continue\r\n\r\n"
                } else {
                    b"HTTP/1.0 100 Continue\r\n\r\n"
                };
                write_frame(&mut connection.socket, interim).await?;
            }
            let started = timeout_at(deadline, start).await;
            drop(reservation);
            if !matches!(started, Ok(Ok(true))) {
                // If a worker took the job at the deadline, do not hold it while sending the refusal.
                drop(body);
                self.config.metrics.record_refusal();
                let message = match started {
                    Err(_) => "proxy queue wait expired",
                    Ok(Err(_)) => "proxy workers unavailable",
                    Ok(Ok(_)) => "proxy is shutting down",
                };
                if connection
                    .local(server::busy_response(message), unread, head_only)
                    .await?
                {
                    break;
                }
                continue;
            }

            if let Some(offer) = relay {
                // Hold the existing worker reservation until the tunnel ends. Never
                // pass buffered frames back through the HTTP decoder after upgrade.
                let result = crate::ws_relay::run(
                    self.config.websocket.as_ref(),
                    offer,
                    &mut *connection.socket.stream,
                    &connection.input,
                )
                .await;
                let _ = body.send(Err(result.as_u16()));
                if result == StatusCode::SWITCHING_PROTOCOLS {
                    return Ok(());
                }
                self.config.metrics.record_refusal();
                return connection.parser_refusal(result).await;
            }

            // The worker has reserved capacity, so at most one retained upload exists per worker.
            let uploaded = if unread {
                timeout_at(
                    Instant::now() + UPLOAD_TIMEOUT,
                    connection.upload(self.config.max_body_bytes, retain_body),
                )
                .await
                .unwrap_or(Err(408))
            } else {
                Ok(Vec::new())
            };
            if let Err(status) = uploaded {
                self.config.metrics.record_refusal();
                let _ = body.send(Err(status));
                connection
                    .local(server::body_refusal(status), true, head_only)
                    .await?;
                break;
            }
            let _ = body.send(uploaded);
            let reply = match head.await {
                Ok(reply) => reply,
                Err(_) => {
                    if connection
                        .local(
                            server::error_response(500, "proxy request stopped").1,
                            false,
                            head_only,
                        )
                        .await?
                    {
                        break;
                    }
                    continue;
                }
            };
            let close = !connection.codec.keep_alive() || self.stopping.load(Ordering::SeqCst);
            connection.send_head(reply, close).await?;
            while let Some(chunk) = chunks.recv().await {
                connection.send_chunk(Some(chunk?)).await?;
            }
            connection.send_chunk(None).await?;
            if !connection.codec.keep_alive() {
                #[cfg(windows)]
                if connection.input.is_empty()
                    && request.headers().get_all(header::CONNECTION).any(|value| {
                        value
                            .as_bytes()
                            .split(|&byte| byte == b',')
                            .any(|token| token.trim_ascii().eq_ignore_ascii_case(b"close"))
                    })
                {
                    return connection.socket.finish_explicit_close().await;
                }
                break;
            }
        }
        connection.socket.shutdown().await
    }
}

struct Connection {
    socket: ClientIo,
    codec: Codec,
    http11: bool,
    head_only: bool,
    input: BytesMut,
    output: BytesMut,
}

impl Connection {
    fn new(socket: ClientIo, service: ServiceConfig) -> Self {
        Self {
            socket,
            codec: Codec::new(service),
            http11: true,
            head_only: false,
            input: BytesMut::new(),
            output: BytesMut::new(),
        }
    }

    async fn next(&mut self) -> Result<Option<Message<Request>>, ParseError> {
        let mut scratch = [0; 8192];
        loop {
            if let Some(message) = self.codec.decode(&mut self.input)? {
                if let Message::Item(request) = &message {
                    self.http11 = request.version() == Version::HTTP_11;
                    self.head_only = request.method() == actix_http::Method::HEAD;
                }
                return Ok(Some(message));
            }
            let count = READ_BUFFER_BYTES
                .saturating_sub(self.input.len())
                .min(scratch.len());
            if count == 0 {
                return Err(ParseError::TooLarge);
            }
            let count = self.socket.stream.read(&mut scratch[..count]).await?;
            if count == 0 {
                return if self.input.is_empty() {
                    Ok(None)
                } else {
                    Err(ParseError::Incomplete)
                };
            }
            self.input.extend_from_slice(&scratch[..count]);
        }
    }

    async fn upload(&mut self, limit: usize, retain: bool) -> Result<Vec<u8>, u16> {
        let mut upload = Upload {
            total: 0,
            body: Vec::new(),
            limit,
            retain,
        };
        loop {
            match self.next().await {
                Ok(Some(Message::Chunk(Some(chunk)))) => upload.push(&chunk)?,
                Ok(Some(Message::Chunk(None))) => return Ok(upload.body),
                _ => return Err(400),
            }
        }
    }

    async fn send_head(&mut self, head: WireHead, close: bool) -> io::Result<()> {
        // HTTP/1.0 delimits an actual unknown-length body by closing the connection.
        let close =
            close || (!self.http11 && !self.head_only && head.allows_body() && head.size.is_none());
        head.encode(&mut self.codec, &mut self.output, close, self.http11)?;
        self.flush().await
    }

    async fn send_chunk(&mut self, data: Option<Bytes>) -> io::Result<()> {
        self.codec.encode(Message::Chunk(data), &mut self.output)?;
        self.flush().await
    }

    async fn flush(&mut self) -> io::Result<()> {
        write_frame(&mut self.socket, &self.output).await?;
        self.output.clear();
        Ok(())
    }

    async fn parser_refusal(&mut self, status: StatusCode) -> io::Result<()> {
        let head = WireHead {
            status,
            headers: Vec::new(),
            size: Some(0),
        };
        self.send_head(head, true).await?;
        self.socket.clean_unread = true;
        self.socket.shutdown().await
    }

    async fn local(
        &mut self,
        response: ProxyResponse,
        unread: bool,
        head_only: bool,
    ) -> io::Result<bool> {
        let mut head = WireHead::new(&response);
        let mut data = Vec::new();
        // Only fixed control/admission responses are read here; upstream readers stay on workers.
        response
            .into_reader()
            .take(16 * 1024)
            .read_to_end(&mut data)?;
        head.size = Some(data.len());
        let close = unread || !self.codec.keep_alive();
        self.send_head(head, close).await?;
        if !head_only && !data.is_empty() {
            self.send_chunk(Some(Bytes::from(data))).await?;
        }
        self.send_chunk(None).await?;
        self.socket.clean_unread = unread;
        Ok(close)
    }
}

async fn write_frame(socket: &mut ClientIo, bytes: &[u8]) -> io::Result<()> {
    timeout_at(
        Instant::now() + WRITE_TIMEOUT,
        socket.stream.write_all(bytes),
    )
    .await
    .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?
}

struct Upload {
    total: usize,
    body: Vec<u8>,
    limit: usize,
    retain: bool,
}

impl Upload {
    fn push(&mut self, frame: &[u8]) -> Result<(), u16> {
        self.total = self
            .total
            .checked_add(frame.len())
            .filter(|&len| len <= self.limit)
            .ok_or(413u16)?;
        if self.retain {
            self.body.extend_from_slice(frame);
        }
        Ok(())
    }
}

fn request_head(request: &Request, peer: Option<SocketAddr>) -> Result<RequestHead, ProxyResponse> {
    if request
        .headers()
        .get(header::EXPECT)
        .is_some_and(|value| !value.as_bytes().eq_ignore_ascii_case(b"100-continue"))
    {
        return Err(server::error_response(417, "unsupported request expectation").1);
    }
    let uri = request.uri();
    let url = if uri.scheme().is_none() && uri.authority().is_none() {
        uri.path_and_query().map(|value| value.as_str())
    } else {
        None
    }
    .ok_or_else(|| server::error_response(400, "invalid HTTP request target").1)?;
    let method = request
        .method()
        .as_str()
        .parse::<Method>()
        .map_err(|_| server::error_response(400, "invalid HTTP request method").1)?;
    let headers = request
        .headers()
        .iter()
        .map(|(name, value)| {
            Header::from_bytes(name.as_str().as_bytes(), value.as_bytes())
                .map_err(|_| server::error_response(400, "invalid HTTP request header").1)
        })
        .collect::<Result<_, _>>()?;
    Ok(RequestHead {
        method,
        url: url.to_owned(),
        headers,
        peer,
        http11: request.version() == Version::HTTP_11,
    })
}

pub(crate) fn run(
    listener: Listener,
    config: Arc<ProxyConfig>,
    workers: Arc<Queue<Job>>,
    idle: Option<Arc<IdleExit>>,
    stopping: Arc<AtomicBool>,
    grace: Duration,
) -> io::Result<()> {
    let unix = !matches!(listener, Listener::Tcp(_));
    let ingress = Rc::new(Ingress {
        config,
        workers,
        idle,
        stopping,
        unix,
    });
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    LocalSet::new().block_on(&runtime, listen(listener, ingress, grace))
}

async fn listen(listener: Listener, ingress: Rc<Ingress>, grace: Duration) -> io::Result<()> {
    let listener = AsyncListener::new(listener)?;
    let (drain, signal) = watch::channel(false);
    let service = ServiceConfigBuilder::new()
        .keep_alive(KeepAlive::Os)
        .build();
    let mut tick = tokio::time::interval(Duration::from_millis(20));
    let mut clients = JoinSet::new();
    // Preserve the configured application capacity with bounded headroom for health requests.
    let connection_limit =
        ingress.config.workers + ingress.config.queue_capacity + INDEPENDENT_CONNECTIONS;
    let result = loop {
        tokio::select! {
            biased;
            _ = tick.tick() => {
                if ingress.stopping.load(Ordering::SeqCst) {
                    break Ok(());
                }
                if ingress.idle.as_ref().is_some_and(|idle| idle.elapsed()) {
                    eprintln!("idle timeout reached; stopping proxy");
                    ingress.stopping.store(true, Ordering::SeqCst);
                    break Ok(());
                }
            }
            _ = clients.join_next(), if !clients.is_empty() => {}
            accepted = listener.accept(), if clients.len() < connection_limit => {
                match accepted {
                    Ok((socket, peer)) => {
                        let ingress = Rc::clone(&ingress);
                        let signal = signal.clone();
                        let service = service.clone();
                        clients.spawn_local(async move {
                            let _ = ingress.connection(socket, peer, signal, service).await;
                        });
                    }
                    Err(error) if matches!(error.kind(), io::ErrorKind::Interrupted | io::ErrorKind::ConnectionAborted | io::ErrorKind::ConnectionReset) => {}
                    Err(error) => break Err(error),
                }
            }
        }
    };
    drop(listener);
    if result.is_err() {
        crate::request_shutdown(&ingress.stopping, grace);
    }
    ingress.stopping.store(true, Ordering::SeqCst);
    ingress.workers.stop();
    let _ = drain.send(true);
    let _ = timeout_at(Instant::now() + grace, async {
        while clients.join_next().await.is_some() {}
    })
    .await;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::pin::Pin;
    use std::task::{Context, Poll};
    use tokio::io::ReadBuf;

    struct TestSocket {
        reads: Rc<Cell<usize>>,
        closed_write: Rc<Cell<bool>>,
        ready: bool,
    }

    impl AsyncRead for TestSocket {
        fn poll_read(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            assert!(
                self.closed_write.get(),
                "cleanup must not delay flushing the refusal"
            );
            if !self.ready {
                return Poll::Pending;
            }
            let len = buf.remaining();
            buf.initialize_unfilled();
            buf.advance(len);
            self.reads.set(self.reads.get() + len);
            Poll::Ready(Ok(()))
        }
    }

    impl AsyncWrite for TestSocket {
        fn poll_write(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
            _: &[u8],
        ) -> Poll<io::Result<usize>> {
            Poll::Pending
        }

        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            self.closed_write.set(true);
            Poll::Ready(Ok(()))
        }
    }

    fn socket(ready: bool) -> (ClientIo, Rc<Cell<usize>>) {
        let reads = Rc::new(Cell::new(0));
        let socket = ClientIo::new(TestSocket {
            reads: Rc::clone(&reads),
            closed_write: Rc::new(Cell::new(false)),
            ready,
        });
        (socket, reads)
    }

    #[tokio::test(start_paused = true)]
    async fn refusal_cleanup_stops_at_the_byte_limit() {
        let (mut socket, reads) = socket(true);
        socket.clean_unread = true;
        socket.shutdown().await.unwrap();
        assert_eq!(reads.get(), 65_536);
    }

    #[tokio::test(start_paused = true)]
    async fn refusal_cleanup_stops_while_the_peer_is_inactive() {
        let (mut socket, reads) = socket(false);
        socket.clean_unread = true;
        let start = Instant::now();
        socket.shutdown().await.unwrap();
        assert_eq!(reads.get(), 0);
        assert_eq!(start.elapsed(), Duration::from_millis(150));
    }

    #[cfg(windows)]
    #[tokio::test(start_paused = true)]
    async fn explicit_close_probes_one_byte_without_draining_a_later_request() {
        let (mut socket, reads) = socket(true);
        socket.finish_explicit_close().await.unwrap();
        assert_eq!(reads.get(), 1);
    }

    #[cfg(windows)]
    #[tokio::test(start_paused = true)]
    async fn explicit_close_probe_stops_without_a_peer_fin() {
        let (mut socket, reads) = socket(false);
        let start = Instant::now();
        socket.finish_explicit_close().await.unwrap();
        assert_eq!(reads.get(), 0);
        assert_eq!(start.elapsed(), Duration::from_millis(150));
    }

    #[tokio::test(start_paused = true)]
    async fn a_pending_write_cannot_hold_a_worker_indefinitely() {
        let (mut socket, _) = socket(false);
        let start = Instant::now();
        assert_eq!(
            write_frame(&mut socket, b"ordinary response")
                .await
                .unwrap_err()
                .kind(),
            io::ErrorKind::TimedOut,
        );
        assert_eq!(start.elapsed(), Duration::from_secs(30));
    }

    #[test]
    fn bounded_upload_counts_exact_bytes_even_without_retaining_them() {
        let collect = |limit, retain| {
            let mut upload = Upload {
                total: 0,
                body: Vec::new(),
                limit,
                retain,
            };
            upload.push(b"hello ")?;
            upload.push(b"world")?;
            Ok(upload.body)
        };
        assert_eq!(collect(11, true).unwrap(), b"hello world");
        assert_eq!(collect(11, false).unwrap(), b"");
        assert_eq!(collect(10, false), Err(413));
    }

    #[tokio::test]
    async fn buffered_next_head_does_not_change_the_current_response() {
        LocalSet::new().run_until(async {
        let (socket, mut peer) = tokio::io::duplex(1024);
        let mut connection = Connection::new(ClientIo::new(socket), ServiceConfigBuilder::new().keep_alive(KeepAlive::Os).build());
        peer.write_all(b"GET /first HTTP/1.1\r\nHost: localhost\r\n\r\nHEAD /second HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .await
            .unwrap();
        let next = connection.next().await.unwrap().unwrap();
        assert!(
            matches!(next, Message::Item(ref request) if request.method() == actix_http::Method::GET)
        );
        assert!(!connection.input.is_empty());
        assert!(
            !connection
                .local(server::error_response(200, "first").1, false, false)
                .await
                .unwrap()
        );

        let mut output = [0; 512];
        let len = peer.read(&mut output).await.unwrap();
        let first = std::str::from_utf8(&output[..len]).unwrap();
        assert!(first.ends_with(r#"{"error":"first"}"#), "{first:?}");

        let next = connection.next().await.unwrap().unwrap();
        assert!(
            matches!(next, Message::Item(ref request) if request.method() == actix_http::Method::HEAD)
        );
        assert!(
            !connection
                .local(server::error_response(200, "second").1, false, true)
                .await
                .unwrap()
        );
        let len = peer.read(&mut output).await.unwrap();
        let second = std::str::from_utf8(&output[..len]).unwrap();
        assert!(second.ends_with("\r\n\r\n"), "{second:?}");
        assert!(
            second.to_ascii_lowercase().contains("content-length: 18"),
            "{second:?}"
        );
        }).await;
    }

    #[tokio::test]
    async fn final_bodyless_responses_keep_only_legal_length_metadata() {
        LocalSet::new()
            .run_until(async {
                let (socket, mut peer) = tokio::io::duplex(1024);
                let config = ServiceConfigBuilder::new()
                    .keep_alive(KeepAlive::Os)
                    .build();
                let mut connection = Connection::new(ClientIo::new(socket), config);
                let mut output = [0; 512];

                for status in [
                    StatusCode::NOT_MODIFIED,
                    StatusCode::NO_CONTENT,
                    StatusCode::from_u16(103).unwrap(),
                ] {
                    peer.write_all(b"GET /fixture HTTP/1.1\r\nHost: localhost\r\n\r\n")
                        .await
                        .unwrap();
                    assert!(matches!(
                        connection.next().await.unwrap(),
                        Some(Message::Item(_))
                    ));
                    connection
                        .send_head(
                            WireHead {
                                status,
                                headers: Vec::new(),
                                size: Some(96),
                            },
                            false,
                        )
                        .await
                        .unwrap();
                    connection.send_chunk(None).await.unwrap();

                    let len = peer.read(&mut output).await.unwrap();
                    let response = std::str::from_utf8(&output[..len]).unwrap();
                    assert!(response.ends_with("\r\n\r\n"), "{response:?}");
                    assert!(!response.contains("transfer-encoding"), "{response:?}");
                    if status == StatusCode::NOT_MODIFIED {
                        assert!(response.contains("content-length: 96\r\n"), "{response:?}");
                    } else {
                        assert!(!response.contains("content-length"), "{response:?}");
                    }
                    assert!(connection.codec.keep_alive());
                }
            })
            .await;
    }

    #[tokio::test]
    async fn http10_responses_use_identity_and_close_only_if_unframed() {
        LocalSet::new()
            .run_until(async {
                for size in [None, Some(5)] {
                    let (socket, mut peer) = tokio::io::duplex(1024);
                    let config = ServiceConfigBuilder::new()
                        .keep_alive(KeepAlive::Os)
                        .build();
                    let mut connection = Connection::new(ClientIo::new(socket), config);
                    peer.write_all(
                    b"GET /fixture HTTP/1.0\r\nHost: localhost\r\nConnection: keep-alive\r\n\r\n",
                )
                .await
                .unwrap();
                    assert!(matches!(
                        connection.next().await.unwrap(),
                        Some(Message::Item(_))
                    ));
                    connection
                        .send_head(
                            WireHead {
                                status: StatusCode::OK,
                                headers: Vec::new(),
                                size,
                            },
                            false,
                        )
                        .await
                        .unwrap();
                    connection
                        .send_chunk(Some(Bytes::from_static(b"hello")))
                        .await
                        .unwrap();
                    connection.send_chunk(None).await.unwrap();

                    let mut output = [0; 512];
                    let len = peer.read(&mut output).await.unwrap();
                    let response = std::str::from_utf8(&output[..len]).unwrap();
                    assert!(response.starts_with("HTTP/1.0 200 "), "{response:?}");
                    assert!(!response.contains("transfer-encoding"), "{response:?}");
                    assert!(response.ends_with("\r\n\r\nhello"), "{response:?}");
                    assert_eq!(connection.codec.keep_alive(), size.is_some());
                    assert_eq!(response.contains("content-length: 5\r\n"), size.is_some());
                }
            })
            .await;
    }

    #[test]
    fn canceled_pending_job_releases_fifo_capacity_without_a_worker() {
        let queue = Arc::new(Queue::new(2));
        let older = queue.reserve(1).unwrap();
        let canceled = queue.reserve(2).unwrap();
        assert!(matches!(queue.reserve(3), Err(QueueRefusal::Full)));
        assert_eq!(queue.depth(), 2);
        drop(canceled);
        assert_eq!(queue.depth(), 1);
        let newest = queue.reserve(3).unwrap();
        assert_eq!(queue.receive(), Some(1));
        assert_eq!(queue.depth(), 1);
        assert_eq!(queue.receive(), Some(3));
        drop((older, newest));
        assert_eq!(queue.depth(), 0);
        let pending = queue.reserve(4).unwrap();
        assert_eq!(queue.close().len(), 1);
        assert_eq!(queue.depth(), 0);
        drop(pending);
        assert!(matches!(queue.reserve(4), Err(QueueRefusal::Closed)));
        assert_eq!(queue.receive(), None);
    }
}
