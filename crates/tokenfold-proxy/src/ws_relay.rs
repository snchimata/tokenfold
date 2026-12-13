use std::{io, net::IpAddr, sync::Arc, time::Duration};

use actix_http::StatusCode;
use rustls::pki_types::ServerName;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt, copy_bidirectional},
    net::TcpStream,
    time::{Instant, timeout_at},
};
use tokio_rustls::TlsConnector;
use ureq::http::Uri;

use crate::{ingress::Socket, ws_handshake};

pub(crate) struct Settings {
    pub(crate) timeout: Duration,
    pub(crate) tls: Arc<rustls::ClientConfig>,
}

pub(crate) struct Offer {
    pub(crate) uri: Uri,
    pub(crate) request: Vec<u8>,
    pub(crate) expected: String,
}

async fn connect(settings: &Settings, uri: &Uri) -> io::Result<Box<dyn Socket>> {
    let invalid = io::ErrorKind::InvalidInput;
    let host = uri.host().ok_or(invalid)?.trim_matches(['[', ']']);
    match uri.scheme_str() {
        Some("https") => {
            let name = ServerName::try_from(host.to_owned()).map_err(|_| invalid)?;
            let tcp = TcpStream::connect((host, uri.port_u16().unwrap_or(443))).await?;
            let tls = TlsConnector::from(Arc::clone(&settings.tls));
            Ok(Box::new(tls.connect(name, tcp).await?))
        }
        Some("http") => {
            let ip = host.parse::<IpAddr>().map_err(|_| invalid)?;
            if !ip.is_loopback() {
                return Err(invalid.into());
            }
            Ok(Box::new(
                TcpStream::connect((ip, uri.port_u16().unwrap_or(80))).await?,
            ))
        }
        _ => Err(invalid.into()),
    }
}

async fn handshake(settings: &Settings, offer: &Offer) -> io::Result<(Box<dyn Socket>, Vec<u8>)> {
    let mut server = connect(settings, &offer.uri).await?;
    server.write_all(&offer.request).await?;
    server.flush().await?;
    let (response, end) = read_head(&mut server).await?;
    let (head, frames) = response.split_at(end);
    let mut accepted = ws_handshake::accept(head, &offer.expected, &offer.request)
        .ok_or(io::ErrorKind::InvalidData)?;
    accepted.extend_from_slice(frames);
    Ok((server, accepted))
}

const MAX_HEAD: usize = 64 * 1024;

async fn read_head(server: &mut (impl AsyncRead + Unpin)) -> io::Result<(Vec<u8>, usize)> {
    let mut response = Vec::new();
    let mut buf = [0; 4096];
    while response.len() < MAX_HEAD {
        let limit = buf.len().min(MAX_HEAD - response.len());
        let n = server.read(&mut buf[..limit]).await?;
        if n == 0 {
            break;
        }
        let start = response.len().saturating_sub(3);
        response.extend_from_slice(&buf[..n]);
        if let Some(i) = response[start..].windows(4).position(|w| w == b"\r\n\r\n") {
            return Ok((response, start + i + 4));
        }
    }
    Err(io::ErrorKind::InvalidData.into())
}

pub(crate) async fn run(
    settings: Option<&Settings>,
    offer: Offer,
    client: &mut dyn Socket,
    buffered: &[u8],
) -> StatusCode {
    let Some(settings) = settings else {
        return StatusCode::BAD_GATEWAY;
    };
    let start = Instant::now();
    let deadline = start + settings.timeout;
    let head_deadline = deadline.min(start + Duration::from_secs(10));
    let (mut server, response) = match timeout_at(head_deadline, handshake(settings, &offer)).await
    {
        Ok(Ok(pair)) => pair,
        Ok(Err(_)) => return StatusCode::BAD_GATEWAY,
        Err(_) => return StatusCode::GATEWAY_TIMEOUT,
    };
    // Once the 101 starts, errors and timeouts can only close the tunnel.
    let _ = timeout_at(deadline, async {
        tokio::try_join!(client.write_all(&response), server.write_all(buffered))?;
        server.flush().await?;
        copy_bidirectional(client, &mut server).await
    })
    .await;
    StatusCode::SWITCHING_PROTOCOLS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn websocket_head_preserves_split_delimiter_and_bounds_untrusted_input() {
        let mut wire = vec![b'a'; 4094];
        wire.extend_from_slice(b"\r\n\r\n\x82\x02\x00\xff");
        let (response, end) = read_head(&mut wire.as_slice()).await.unwrap();
        assert_eq!(&response[end..], b"\x82\x02\x00\xff");

        let oversized = vec![b'a'; MAX_HEAD + 1];
        let mut source = oversized.as_slice();
        assert!(read_head(&mut source).await.is_err());
        assert_eq!(source.len(), 1);
    }
}
