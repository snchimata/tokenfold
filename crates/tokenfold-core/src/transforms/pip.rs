//! Exact two-state Rich download bars. The visible text keeps the size and rate.
use std::sync::LazyLock;

use regex::Regex;

use crate::{TokenFoldError, sdk::MAX_RESTORE_BYTES};

pub const HEADER: &str = "Pip output (terminal v1):\n";

const HIDE: &str = "\x1b[?25l";
const SHOW: &str = "\x1b[?25h";
const TAG: &str = "\x1b[1m[\x1b[0m\x1b[34;49mnotice\x1b[0m\x1b[1;39;49m]\x1b[0m";
const RELEASE: &str = " A new release of pip is available: ";
const UPDATE: &str = " To update, run: ";

/// The captured fields only propose a preview. The inverse must prove every byte.
pub fn fold_pip_checked(input: &str, expired: impl Fn() -> bool) -> Option<String> {
    if expired()
        || input.len() > MAX_RESTORE_BYTES
        || !input.contains(HIDE)
        || super::runs::is_frame(input.as_bytes())
    {
        return None;
    }
    static BAR: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"\A\x1b\[\?25l( {1,8}).*\r\x1b\[2K.*?/([0-9.]+ [kM]B)",
            r"\x1b\[0m \x1b\[31m([0-9.]+ [kM]B/s)\x1b",
        ))
        .unwrap()
    });
    let mut frame = String::from(HEADER);
    for line in input.split_inclusive('\n') {
        if expired() || line.len() > 4096 {
            return None;
        }
        let line = line.strip_prefix(SHOW).unwrap_or(line);
        if line.starts_with(HIDE) {
            let m = BAR.captures(line)?;
            frame.push_str(&format!("{}Complete: {} at {}\n", &m[1], &m[2], &m[3]));
        } else if line.starts_with(TAG) {
            let mut start = 0;
            super::terminal::visit_controls(line, false, &expired, |span| {
                frame.push_str(&line[start..span.start]);
                start = span.end;
            })?;
            frame.push_str(&line[start..]);
        } else {
            frame.push_str(line);
        }
    }
    if frame.len() >= input.len() {
        return None;
    }
    let bytes = unfold(&frame[HEADER.len()..], input.len(), &expired).ok()??;
    (bytes == input.as_bytes() && !expired()).then_some(frame)
}

fn expand_bar(line: &str) -> Option<String> {
    static ROW: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"\A( {1,8})Complete: ([0-9]{1,6}\.[0-9]) ([kM]B) at ([0-9]{1,6}\.[0-9] [kM]B/s)\n\z",
        )
        .unwrap()
    });
    let (_, [indent, size, unit, rate]) = ROW.captures(line)?.extract();
    let bar = format!("{indent}\x1b[90m{}\x1b[0m \x1b[32m", "━".repeat(40));
    let part = |value: &str, speed: &str, eta: &str| {
        format!("{bar}{value}/{size} {unit}\x1b[0m \x1b[31m{speed}\x1b[0m eta \x1b[36m{eta}\x1b[0m")
    };
    Some(format!(
        "{HIDE}{}\r\x1b[2K{}\n{SHOW}",
        part("0.0", "?", "-:--:--"),
        part(size, rate, "0:00:00")
    ))
}

fn expand_notice(line: &str) -> Option<String> {
    let text = line.strip_prefix("[notice]")?.strip_suffix('\n')?;
    let value = if let Some(versions) = text.strip_prefix(RELEASE) {
        let (old, new) = versions.split_once(" -> ")?;
        if ![old, new].iter().all(|s| {
            (1..=18).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        }) {
            return None;
        }
        format!("{RELEASE}\x1b[0m\x1b[31;49m{old}\x1b[0m\x1b[39;49m -> \x1b[0m\x1b[32;49m{new}")
    } else {
        let command = text.strip_prefix(UPDATE)?;
        format!("{UPDATE}\x1b[0m\x1b[32;49m{command}")
    };
    Some(format!("{TAG}\x1b[39;49m{value}\x1b[0m\n"))
}

pub(super) fn unfold(
    body: &str,
    limit: usize,
    mut expired: impl FnMut() -> bool,
) -> Result<Option<Vec<u8>>, TokenFoldError> {
    let invalid = || TokenFoldError::InvalidInput("invalid terminal progress frame".into());
    let limit = limit.min(MAX_RESTORE_BYTES);
    let mut out = Vec::new();
    let mut progress = false;
    for line in body.split_inclusive('\n') {
        if expired() {
            return Ok(None);
        }
        if line.len() > 4096
            || line
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
        {
            return Err(invalid());
        }
        let expanded;
        let text = if line.trim_start().starts_with("Complete:") {
            progress = true;
            expanded = expand_bar(line).ok_or_else(invalid)?;
            &expanded
        } else if line.starts_with("[notice]") {
            expanded = expand_notice(line).ok_or_else(invalid)?;
            &expanded
        } else {
            line
        };
        if text.len() > limit - out.len() {
            return Ok(None);
        }
        out.extend_from_slice(text.as_bytes());
    }
    if !progress {
        return Err(invalid());
    }
    Ok((!expired()).then_some(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transforms::runs;

    #[test]
    fn exact_redraw_and_notices_round_trip() {
        let row = "  Complete: 7.2 MB at 123.4 kB/s\n";
        let release = "[notice] A new release of pip is available: 1.3 -> 2.0\n";
        let update = "[notice] To update, run: python -m pip install -U pip\n";
        let raw = format!(
            "Downloading λ\n{}{}{}{}",
            expand_bar(row).unwrap(),
            expand_bar(row).unwrap(),
            expand_notice(release).unwrap(),
            expand_notice(update).unwrap()
        );
        let frame = fold_pip_checked(&raw, || false).unwrap();
        assert_eq!(
            frame,
            format!("{HEADER}Downloading λ\n{row}{row}{release}{update}")
        );
        assert!(runs::is_frame(frame.as_bytes()));
        assert_eq!(
            runs::unfold_checked(&frame, raw.len(), || false)
                .unwrap()
                .unwrap(),
            raw.as_bytes()
        );
        assert!(
            runs::unfold_checked(&frame, raw.len() - 1, || false)
                .unwrap()
                .is_none()
        );
        let mut polls = 0;
        assert!(
            runs::unfold_checked(&frame, raw.len(), || {
                polls += 1;
                polls > 2
            })
            .unwrap()
            .is_none()
        );
        assert!(fold_pip_checked(&raw, || true).is_none());
        for bad in [
            raw.replacen("0.0/", "1.0/", 1),
            raw.replacen("━", "", 1),
            raw.replacen("2K", "2J", 1),
            raw.replacen(SHOW, "", 1),
            format!("{HEADER}{raw}"),
            format!("{row}{raw}"),
            format!("{raw}\x1b[31m"),
        ] {
            assert!(fold_pip_checked(&bad, || false).is_none());
        }
    }

    #[test]
    fn malformed_rows_never_decode() {
        for bad in [
            "no bars\n",
            "  Complete: x at y\n",
            "  Complete: 2.8 MB at 4.5 MB/s\n\x1b[0m",
            "  Complete: 2.8 MB at 4.5 MB/s\n[notice] invalid",
        ] {
            assert!(runs::unfold_checked(&format!("{HEADER}{bad}"), 4096, || false).is_err());
        }
    }
}
