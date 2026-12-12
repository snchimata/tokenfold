//! Client-side compaction estimate. All provider billing is measured before this edit.

use std::io::{self, BufRead, BufReader, Cursor, Read};
use std::ops::Range;

use serde::Deserialize;
use serde_json::value::RawValue;
use tiny_http::Header;

const MAX_EVENT_BYTES: usize = 64 * 1024;
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

pub(crate) fn header() -> Header {
    Header::from_bytes("X-TokenFold-Client-Usage", "uncompressed-estimate").unwrap()
}

pub(crate) fn project(body: &mut Vec<u8>, saved: u64) -> bool {
    let Some((range, value)) = projection(body, saved, None) else {
        return false;
    };
    body.splice(range, value.bytes());
    true
}

struct Event<'a> {
    name: Option<&'a [u8]>,
    start_projected: &'a mut bool,
}

fn projection(body: &[u8], saved: u64, event: Option<Event<'_>>) -> Option<(Range<usize>, String)> {
    #[derive(Deserialize)]
    struct Envelope<'a> {
        #[serde(rename = "type")]
        kind: String,
        #[serde(borrow)]
        message: Option<&'a RawValue>,
        #[serde(borrow)]
        usage: Option<&'a RawValue>,
    }
    #[derive(Deserialize)]
    struct Usage<'a> {
        #[serde(borrow)]
        input_tokens: &'a RawValue,
    }

    fn object<'a, T: Deserialize<'a>>(raw: &'a [u8]) -> Option<T> {
        (raw.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'{'))
            .then(|| serde_json::from_slice(raw).ok())
            .flatten()
    }

    let root: Envelope<'_> = object(body)?;
    let (usage, mark_start) = match (event, root.kind.as_str()) {
        (None, "message") => (root.usage?, None),
        (Some(event), kind) if event.name.is_none_or(|name| name == kind.as_bytes()) => {
            match kind {
                "message_start" if !*event.start_projected => {
                    let message: Envelope<'_> = object(root.message?.get().as_bytes())?;
                    if message.kind != "message" {
                        return None;
                    }
                    (message.usage?, Some(event.start_projected))
                }
                // Cumulative usage here can replace the earlier estimate in the client.
                "message_delta" => (root.usage?, None),
                _ => return None,
            }
        }
        _ => return None,
    };
    let usage: Usage<'_> = object(usage.get().as_bytes())?;
    let input = usage.input_tokens.get();
    let projected = serde_json::from_str::<u64>(input)
        .ok()?
        .checked_add(saved)?;
    if saved == 0 || projected > MAX_SAFE_INTEGER {
        return None;
    }
    // RawValue borrows the original number; splice only those digits, not the opaque fields.
    let offset = input.as_ptr().addr().checked_sub(body.as_ptr().addr())?;
    let end = offset.checked_add(input.len())?;
    if body.get(offset..end)? != input.as_bytes() {
        return None;
    }
    if let Some(mark_start) = mark_start {
        *mark_start = true;
    }
    Some((offset..end, projected.to_string()))
}

fn project_frame(frame: &mut Vec<u8>, saved: u64, start_projected: &mut bool) {
    let (mut data, mut event) = (None, None);
    let mut offset = 0;
    for raw in frame.split_inclusive(|byte| matches!(byte, b'\r' | b'\n')) {
        let line = raw.strip_suffix(b"\n").unwrap_or(raw);
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.starts_with(b"\xef\xbb\xbf") || matches!(line, b"event" | b"data") {
            return;
        }
        if let Some(value) = line.strip_prefix(b"data:") {
            if data.replace((offset + 5, value)).is_some() {
                return;
            }
        } else if let Some(value) = line.strip_prefix(b"event:")
            && event
                .replace(value.strip_prefix(b" ").unwrap_or(value))
                .is_some()
        {
            return;
        }
        offset += raw.len();
    }
    if event.is_some_and(|value| !matches!(value, b"message_start" | b"message_delta")) {
        return;
    }
    let Some((offset, data)) = data else {
        return;
    };
    let event = Event {
        name: event,
        start_projected,
    };
    let Some((range, value)) = projection(data, saved, Some(event)) else {
        return;
    };
    frame.splice((offset + range.start)..(offset + range.end), value.bytes());
}

pub(crate) struct Stream<R> {
    upstream: BufReader<R>,
    frame: Cursor<Vec<u8>>,
    saved: u64,
    passthrough: bool,
    after_cr: bool,
    start_projected: bool,
    pending_error: Option<io::Error>,
}

impl<R: Read> Stream<R> {
    pub(crate) fn new(upstream: R, saved: u64) -> Self {
        Self {
            upstream: BufReader::new(upstream),
            frame: Cursor::new(Vec::new()),
            saved,
            passthrough: false,
            after_cr: false,
            start_projected: false,
            pending_error: None,
        }
    }
}

impl<R: Read> Read for Stream<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        let pending = self.frame.read(out)?;
        if pending != 0 {
            return Ok(pending);
        }
        if let Some(error) = self.pending_error.take() {
            return Err(error);
        }
        if self.passthrough {
            return self.upstream.read(out);
        }
        self.frame.set_position(0);
        let frame = self.frame.get_mut();
        frame.clear();
        // Buffer one complete SSE frame, never the whole response or an unbounded line.
        let mut line_start = 0;
        while frame.len() < MAX_EVENT_BYTES {
            let input = match self.upstream.fill_buf() {
                Ok([]) => break,
                Ok(input) => &input[..input.len().min(MAX_EVENT_BYTES - frame.len())],
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => {
                    self.passthrough = true;
                    if frame.is_empty() {
                        return Err(error);
                    }
                    self.pending_error = Some(error);
                    break;
                }
            };
            // CR ends a line immediately; a following LF belongs to that same delimiter.
            if std::mem::take(&mut self.after_cr) && input[0] == b'\n' {
                frame.push(b'\n');
                self.upstream.consume(1);
                line_start = frame.len();
                continue;
            }
            if let Some(end) = input.iter().position(|byte| matches!(byte, b'\r' | b'\n')) {
                self.after_cr = input[end] == b'\r';
                frame.extend_from_slice(&input[..=end]);
                self.upstream.consume(end + 1);
                if frame.len() - 1 == line_start {
                    project_frame(frame, self.saved, &mut self.start_projected);
                    return self.frame.read(out);
                }
                line_start = frame.len();
            } else {
                frame.extend_from_slice(input);
                let len = input.len();
                self.upstream.consume(len);
            }
        }
        self.passthrough = true;
        self.frame.read(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const START: &str = "event: message_start\r\ndata: {\"type\":\"message_start\",\"message\":{\"type\":\"message\",\"usage\":{\"input_tokens\":8}}}\r\n\r\n";

    #[test]
    fn malformed_and_unrepresentable_numbers_are_not_changed() {
        for usage in [
            r#"{"input_tokens":3,"input_tokens":4}"#,
            r#"{"input_tokens":"3"}"#,
            r#"{"input_tokens":9.0}"#,
            r#"{"input_tokens":9007199254740991}"#,
            r#"{"input_tokens":-1}"#,
            r#"[3]"#,
        ] {
            let original = format!(r#"{{"type":"message","usage":{usage}}}"#);
            let mut body = original.as_bytes().to_vec();
            assert!(!project(&mut body, 4), "{usage}");
            assert_eq!(body, original.as_bytes());
        }
    }

    #[test]
    fn the_first_sse_projection_is_independent_of_read_boundaries() {
        struct Split<R>(R);
        impl<R: Read> Read for Split<R> {
            fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
                let end = out.len().min(3);
                self.0.read(&mut out[..end])
            }
        }
        let source = START.repeat(2);
        let expected = source.replacen(r#""input_tokens":8"#, r#""input_tokens":12"#, 1);
        let mut reader = Stream::new(Split(source.as_bytes()), 4);
        let mut first = vec![0; expected.len() - START.len()];
        reader.read_exact(&mut first).unwrap();
        assert_eq!(first, expected.as_bytes()[..first.len()]);
        let mut rest = String::new();
        reader.read_to_string(&mut rest).unwrap();
        assert_eq!(rest, START);
    }

    #[test]
    fn oversized_and_ambiguous_sse_frames_preserve_bytes() {
        let oversized = format!(":{}\n{START}", "x".repeat(MAX_EVENT_BYTES));
        let multiline = START.replace("\r\n\r\n", "\r\ndata: ignored\r\n\r\n");
        let conflicting = START.replace("event: message_start", "\u{feff}event: ping");
        let truncated = START.trim_end();
        for source in [
            oversized.as_str(),
            multiline.as_str(),
            &conflicting,
            truncated,
        ] {
            let mut body = Vec::new();
            Stream::new(source.as_bytes(), 4)
                .read_to_end(&mut body)
                .unwrap();
            assert_eq!(body, source.as_bytes());
        }
    }

    #[test]
    fn bare_cr_heartbeat_is_forwarded_before_reading_the_next_frame() {
        struct Open;
        impl Read for Open {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                panic!("the complete heartbeat should be delivered before reading again");
            }
        }
        let heartbeat = b"event: ping\rdata: {\"type\":\"ping\"}\r\r";
        let mut reader = Stream::new(heartbeat.as_slice().chain(Open), 4);
        let mut out = vec![0; heartbeat.len()];
        reader.read_exact(&mut out).unwrap();
        assert_eq!(&out, heartbeat);
    }
}
