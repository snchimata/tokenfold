//! RFC 6455 opening handshake only. Frame bytes never enter this parser.

use std::collections::HashSet;
use std::fmt::Write;

use base64::{Engine, engine::general_purpose::STANDARD};
use sha1::{Digest, Sha1};
use tiny_http::Header;
use ureq::http::{HeaderName, HeaderValue, Uri};

use crate::upstream::should_forward_header;

const SWITCH: &str = "Connection: Upgrade\r\nUpgrade: websocket\r\n";
const PROTOCOL: &str = "Sec-WebSocket-Protocol: ";

fn connection(value: &str) -> bool {
    let mut upgrade = false;
    for token in value.split(',').map(str::trim) {
        if !upgrade && token.eq_ignore_ascii_case("upgrade") {
            upgrade = true;
        } else if !token.eq_ignore_ascii_case("keep-alive") {
            return false;
        }
    }
    upgrade
}

pub(crate) fn offer(headers: &[Header], uri: &Uri) -> Option<(Vec<u8>, String)> {
    let mut request = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\n{SWITCH}Sec-WebSocket-Version: 13\r\n",
        uri.path_and_query()?,
        uri.authority()?
    );
    let mut seen = HashSet::new();
    let mut protocols = HashSet::new();
    let mut key = None;
    for header in headers {
        let name = header.field.as_str().as_str();
        let value = header.value.as_str();
        let lower = HeaderName::from_bytes(name.as_bytes()).ok()?;
        HeaderValue::from_bytes(value.as_bytes()).ok()?;
        if lower != "sec-websocket-protocol" && !seen.insert(lower.as_str().to_owned()) {
            return None;
        }
        match lower.as_str() {
            "origin" | "expect" | "transfer-encoding" | "sec-websocket-accept" => return None,
            "content-length" if value != "0" => return None,
            "connection" if !connection(value) => return None,
            "upgrade" if !value.eq_ignore_ascii_case("websocket") => return None,
            "sec-websocket-version" if value != "13" => return None,
            "sec-websocket-key" => {
                if value.len() != 24 || STANDARD.decode(value).ok()?.len() != 16 {
                    return None;
                }
                key = Some(value);
                write!(request, "Sec-WebSocket-Key: {value}\r\n").ok()?;
            }
            "sec-websocket-protocol" => {
                for token in value.split(',').map(str::trim) {
                    // Protocol identifiers use HTTP token syntax but are case-sensitive.
                    HeaderName::from_bytes(token.as_bytes()).ok()?;
                    if !protocols.insert(token) {
                        return None;
                    }
                }
                write!(request, "{PROTOCOL}{value}\r\n").ok()?;
            }
            "accept-encoding" | "forwarded" | "x-real-ip" | "http2-settings" => {}
            field if field.starts_with("sec-websocket-") || field.starts_with("x-forwarded-") => {}
            field if should_forward_header(field) => {
                write!(request, "{name}: {value}\r\n").ok()?;
            }
            _ => {}
        }
    }
    for required in ["connection", "upgrade", "sec-websocket-version"] {
        if !seen.contains(required) {
            return None;
        }
    }
    request.push_str("\r\n");
    let proof = Sha1::new()
        .chain_update(key?)
        .chain_update(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11")
        .finalize();
    Some((request.into_bytes(), STANDARD.encode(proof)))
}

pub(crate) fn accept(head: &[u8], expected: &str, request: &[u8]) -> Option<Vec<u8>> {
    let mut headers = [httparse::EMPTY_HEADER; 128];
    let mut response = httparse::Response::new(&mut headers);
    if !head.starts_with(b"HTTP/1.1 ")
        || !head.ends_with(b"\r\n\r\n")
        || head
            .split_inclusive(|&b| b == b'\n')
            .any(|line| !line.ends_with(b"\r\n"))
        || response.parse(head).ok()? != httparse::Status::Complete(head.len())
        || response.code != Some(101)
    {
        return None;
    }
    let mut fields = std::collections::HashMap::new();
    for header in response.headers.iter() {
        let name = header.name.to_ascii_lowercase();
        match name.as_str() {
            "content-length" | "transfer-encoding" | "sec-websocket-extensions" => return None,
            "connection" | "upgrade" | "sec-websocket-accept" | "sec-websocket-protocol" => {}
            _ => continue,
        }
        let value = std::str::from_utf8(header.value).ok()?;
        if fields.insert(name, value).is_some() {
            return None;
        }
    }
    if !connection(fields.get("connection")?)
        || !fields.get("upgrade")?.eq_ignore_ascii_case("websocket")
        || *fields.get("sec-websocket-accept")? != expected
    {
        return None;
    }
    let mut reply =
        format!("HTTP/1.1 101 Switching Protocols\r\n{SWITCH}Sec-WebSocket-Accept: {expected}\r\n");
    if let Some(&selected) = fields.get("sec-websocket-protocol") {
        let offered = std::str::from_utf8(request)
            .ok()?
            .lines()
            .filter_map(|line| line.strip_prefix(PROTOCOL))
            .flat_map(|list| list.split(','))
            .any(|token| token.trim() == selected);
        if !offered {
            return None;
        }
        write!(reply, "{PROTOCOL}{selected}\r\n").ok()?;
    }
    reply.push_str("\r\n");
    Some(reply.into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers() -> Vec<Header> {
        [
            ("Connection", "keep-alive, Upgrade"),
            ("Upgrade", "WebSocket"),
            ("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ=="),
            ("Sec-WebSocket-Version", "13"),
            ("Sec-WebSocket-Protocol", "Alpha, beta"),
            ("Sec-WebSocket-Extensions", "permessage-deflate"),
            ("Authorization", "Bearer fixture"),
            ("X-TokenFold-Token", "private"),
            ("X-Forwarded-For", "private"),
            ("Forwarded", "private"),
            ("Accept-Encoding", "private"),
        ]
        .into_iter()
        .map(|(k, v)| Header::from_bytes(k, v).unwrap())
        .collect()
    }

    #[test]
    fn websocket_rfc_proof_and_negotiation() {
        let uri = "https://example.org/p/responses?q=1".parse().unwrap();
        let (request, proof) = offer(&headers(), &uri).unwrap();
        assert_eq!(proof, "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
        let text = std::str::from_utf8(&request).unwrap();
        assert!(text.starts_with("GET /p/responses?q=1 HTTP/1.1\r\nHost: example.org\r\n"));
        assert!(text.contains("Authorization: Bearer fixture\r\n"));
        assert!(!text.contains("private") && !text.contains("permessage-deflate"));
        let head = format!(
            "HTTP/1.1 101 Switching Protocols\r\n{SWITCH}Sec-WebSocket-Accept: {proof}\r\n"
        );
        let valid = format!("{head}{PROTOCOL}beta\r\nSet-Cookie: private\r\n\r\n");
        let reply = accept(valid.as_bytes(), &proof, &request).unwrap();
        assert_eq!(reply, format!("{head}{PROTOCOL}beta\r\n\r\n").as_bytes());
        assert!(accept(valid.as_bytes(), "wrong", &request).is_none());
        assert!(accept(valid.replace("\r\n", "\n").as_bytes(), &proof, &request).is_none());
        for bad in [
            "Sec-WebSocket-Protocol: alpha",
            "Sec-WebSocket-Protocol: beta, Alpha",
            "Sec-WebSocket-Extensions: permessage-deflate",
            "Sec-WebSocket-Accept: duplicate",
            "Content-Length: 0",
            "Transfer-Encoding: chunked",
        ] {
            let invalid = format!("{head}{bad}\r\n\r\n");
            assert!(accept(invalid.as_bytes(), &proof, &request).is_none());
        }
    }

    #[test]
    fn websocket_rejects_ambiguous_offers() {
        let uri = "https://example.org/responses".parse().unwrap();
        for (name, value) in [
            ("Connection", "Upgrade, Authorization"),
            ("Sec-WebSocket-Key", "c2hvcnQ="),
            ("Sec-WebSocket-Version", "12"),
            ("Sec-WebSocket-Protocol", "beta, beta"),
            ("Sec-WebSocket-Protocol", "a b"),
            ("Origin", "https://example.org"),
            ("Content-Length", "1"),
            ("Transfer-Encoding", "chunked"),
            ("Expect", "100-continue"),
        ] {
            let mut fields = headers();
            fields.retain(|h| !h.field.equiv(name));
            fields.push(Header::from_bytes(name, value).unwrap());
            assert!(offer(&fields, &uri).is_none());
        }
        let mut fields = headers();
        fields.push(fields[2].clone());
        assert!(offer(&fields, &uri).is_none());
    }
}
