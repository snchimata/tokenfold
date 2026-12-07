use ureq::http::uri::PathAndQuery;

// PathAndQuery stores its query offset in a u16 and reserves the maximum as a sentinel.
pub const MAX_URI_BYTES: usize = (u16::MAX - 1) as usize;

pub fn request_target(raw: &str) -> Option<PathAndQuery> {
    if raw.len() > MAX_URI_BYTES || !raw.starts_with('/') || raw.contains(['#', '\\']) {
        return None;
    }
    let target: PathAndQuery = raw.parse().ok()?;
    let path = target.path();
    let mut escapes = path.as_bytes().windows(3).filter(|bytes| bytes[0] == b'%');
    if escapes
        .clone()
        .any(|bytes| bytes.eq_ignore_ascii_case(b"%2e") || bytes.eq_ignore_ascii_case(b"%5c"))
    {
        return None;
    }
    // Some upstreams interpret escaped slashes as separators. Validate that interpretation
    // without rewriting encoded resource names on the wire.
    let decoded_slashes = escapes
        .any(|bytes| bytes.eq_ignore_ascii_case(b"%2f"))
        .then(|| path.replace("%2f", "/").replace("%2F", "/"));
    let checked_path = decoded_slashes.as_deref().unwrap_or(path);
    if checked_path.starts_with("//")
        || checked_path
            .split('/')
            .any(|segment| matches!(segment, "." | ".."))
    {
        return None;
    }
    Some(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_origin_paths_and_preserves_queries() {
        let raw = "/v1/models/team%2Fdemo.json?format=text%2Fplain&q=a%2Eb";
        assert_eq!(request_target(raw).unwrap().as_str(), raw);
        assert_eq!(request_target("/").unwrap().as_str(), "/");
    }

    #[test]
    fn refuses_an_overlong_request_target() {
        let raw = format!("/{}", "a".repeat(65_535));
        assert!(request_target(&raw).is_none());
    }

    #[test]
    fn rejects_unsupported_request_target_forms() {
        for raw in [
            "",
            "*",
            "models",
            "/models#section",
            "/models name",
            "/models/.",
        ] {
            assert!(request_target(raw).is_none(), "accepted {raw:?}");
        }
    }
}
