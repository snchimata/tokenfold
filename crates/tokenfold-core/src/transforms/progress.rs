//! Lossless package progress redraws with unchanged first and final counters.
use crate::{TokenFoldError, sdk::MAX_RESTORE_BYTES};

pub const HEADER: &str = "Progress v1\n";

fn number(value: &str) -> bool {
    (1..=10).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_digit())
}

pub fn fold_checked(input: &str, expired: impl Fn() -> bool) -> Option<String> {
    if expired() || input.len() > MAX_RESTORE_BYTES {
        return None;
    }
    let mut rows = input.strip_prefix("Packages: +")?.split('\r');
    let resolved = rows.next()?.strip_suffix('\n')?;
    if !number(resolved) {
        return None;
    }
    let first = rows.next()?;
    let last = rows.next_back()?;
    let prefix = format!("Progress: resolved {resolved}, ");
    let mut frame = format!("{HEADER}Packages: +{resolved}\n\r{first}");
    for row in rows {
        if expired() || row.len() > 128 {
            return None;
        }
        frame.push('\r');
        frame.push_str(&row.strip_prefix(&prefix)?.replace(", added ", " -> added "));
    }
    frame.push('\r');
    frame.push_str(last);
    if frame.len() >= input.len() {
        return None;
    }
    let restored = unfold(&frame[HEADER.len()..], input.len(), &expired).ok()??;
    (restored == input.as_bytes() && !expired()).then_some(frame)
}

pub(super) fn unfold(
    body: &str,
    limit: usize,
    mut expired: impl FnMut() -> bool,
) -> Result<Option<Vec<u8>>, TokenFoldError> {
    let invalid = || TokenFoldError::InvalidInput("invalid package progress frame".into());
    let limit = limit.min(MAX_RESTORE_BYTES);
    if expired() || body.len() > limit {
        return Ok(None);
    }
    let (head, rest) = body.split_once("\n\r").ok_or_else(invalid)?;
    let resolved = head
        .strip_prefix("Packages: +")
        .filter(|s| number(s))
        .ok_or_else(invalid)?;
    let (updates, tail) = rest.split_once(", done\n").ok_or_else(invalid)?;
    if tail
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
    {
        return Err(invalid());
    }
    let prefix = format!("Progress: resolved {resolved}, reused ");
    let mut out = format!("{head}\n");
    let mut rows = updates.split('\r').peekable();
    let mut count = 0;
    while let Some(row) = rows.next() {
        if expired() {
            return Ok(None);
        }
        let edge = count == 0 || rows.peek().is_none();
        count += 1;
        if row.len() > 128 || count > 4096 {
            return Err(invalid());
        }
        let counters = row
            .strip_prefix(if edge { &prefix } else { "reused " })
            .ok_or_else(invalid)?;
        let (a, rest) = counters.split_once(", downloaded ").ok_or_else(invalid)?;
        let (b, c) = rest
            .split_once(if edge { ", added " } else { " -> added " })
            .ok_or_else(invalid)?;
        if ![a, b, c].into_iter().all(number) {
            return Err(invalid());
        }
        let raw = format!("\r{prefix}{a}, downloaded {b}, added {c}");
        if raw.len() > limit - out.len() {
            return Ok(None);
        }
        out.push_str(&raw);
    }
    if count < 3 {
        return Err(invalid());
    }
    if expired() || tail.len() + ", done\n".len() > limit - out.len() {
        return Ok(None);
    }
    out.push_str(", done\n");
    out.push_str(tail);
    Ok(Some(out.into_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redraws_require_complete_matching_counters() {
        let edge = "\rProgress: resolved 30, reused 1, downloaded 2, added 3";
        let raw = format!("Packages: +30\n{edge}{edge}{edge}, done\n\n+ package\n");
        let frame = fold_checked(&raw, || false).unwrap();
        let body = frame.strip_prefix(HEADER).unwrap();
        assert_eq!(
            body,
            format!(
                "Packages: +30\n{edge}\rreused 1, downloaded 2 -> added 3{edge}, done\n\n+ package\n"
            )
        );
        assert_eq!(
            unfold(body, raw.len(), || false).unwrap().unwrap(),
            raw.as_bytes()
        );
        assert!(unfold(body, raw.len() - 1, || false).unwrap().is_none());
        assert!(unfold(body, raw.len(), || true).unwrap().is_none());
        for bad in [
            body.replace("resolved 30", "resolved 31"),
            body.replace(" -> added 3", " -> added -3"),
            body.replace(", done", ""),
            format!("{body}\r"),
        ] {
            assert!(unfold(&bad, 1024, || false).is_err());
        }
    }
}
