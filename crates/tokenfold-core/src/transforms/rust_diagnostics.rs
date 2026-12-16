//! Reconstruct the default rustc palette from diagnostic structure. Any difference vetoes folding.
use crate::{TokenFoldError, sdk::MAX_RESTORE_BYTES};

pub const FOOTER: &str = "[rustc colors v1]\n";
const ERROR: &str = "\x1b[1m\x1b[91m";
const BUILD: &str = "\x1b[1m\x1b[92m   Compiling\x1b[0m ";

fn color(n: u8, s: &str) -> String {
    format!("\x1b[1m\x1b[{n}m{s}\x1b[0m")
}

fn blue(s: &str) -> String {
    color(94, s)
}
fn red(s: &str) -> String {
    color(91, s)
}
fn insert(s: &str) -> String {
    format!("\x1b[92m{s}\x1b[0m")
}
fn bold(s: &str) -> String {
    format!("\x1b[1m{s}\x1b[0m")
}

fn render(line: &str, next: &str, prev: &str, note: bool) -> Option<String> {
    let text = line.trim_start_matches(' ');
    let pad = &line[..line.len() - text.len()];
    if let Some(rest) = line.strip_prefix("   Compiling ") {
        return Some(color(92, "   Compiling") + " " + rest);
    }
    if line.starts_with("error[E") {
        let (id, msg) = line.split_once(':')?;
        return Some(red(id) + &bold(&format!(":{msg}")));
    }
    if line.starts_with("Some errors ") || line.starts_with("For more information ") {
        return Some(bold(line));
    }
    for (prefix, n) in [("error", 91), ("help", 96), ("note", 92)] {
        if let Some(rest) = line.strip_prefix(prefix).filter(|s| s.starts_with(':')) {
            return Some(color(n, prefix) + rest);
        }
    }
    if let Some(rest) = text.strip_prefix("--> ") {
        return Some(format!("{pad}{}{rest}", blue("--> ")));
    }
    if let Some(rest) = text.strip_prefix("= ") {
        let (kind, msg) = rest.split_once(':')?;
        return Some(format!("{pad}{}{}:{msg}", blue("= "), bold(kind)));
    }
    if line == "..." {
        return Some(blue(line));
    }
    if text.starts_with(|c: char| c.is_ascii_digit()) {
        let (num, code) = text.split_once(' ')?;
        let lead = blue(&format!("{pad}{num}")) + " ";
        if code.starts_with("~ ") {
            let (body, end) = code.split_at_checked(code.len() - 1)?;
            return Some(if next.trim_start().starts_with('|') {
                lead + &insert(body) + end
            } else {
                lead + &insert("~ ") + body.get(2..)? + &insert(end)
            });
        }
        let source = code.strip_prefix('|')?;
        if let Some(mark) = next.trim_start().strip_prefix('|').map(str::trim_start)
            && mark.starts_with('+')
            && mark.bytes().all(|b| b == b'+')
        {
            let start = next.len() - mark.len();
            return Some(
                lead + &blue("| ")
                    + line.get(pad.len() + num.len() + 3..start)?
                    + &insert(line.get(start..next.len())?)
                    + line.get(next.len()..)?,
            );
        }
        return Some(lead + &blue("|") + source);
    }
    let Some(after) = text.strip_prefix('|') else {
        return Some(line.into());
    };
    let msg = after.trim_start_matches(' ');
    let mut out = format!("{pad}{}{}", blue("|"), &after[..after.len() - msg.len()]);
    if msg.is_empty() {
        return Some(out);
    }
    if msg.starts_with('+') {
        return Some(out + &insert(msg));
    }
    if msg.starts_with('|') && msg.len() > 1 {
        return Some(out + &red("|") + &blue(&msg[1..]));
    }
    if msg.starts_with(['-', '^']) {
        let mut rest = msg;
        let mut tone = 94;
        while let Some(first @ ('-' | '^')) = rest.chars().next() {
            tone = if first == '-' {
                94
            } else if note {
                92
            } else {
                91
            };
            let tail = rest.trim_start_matches(first);
            out.push_str(&color(tone, &rest[..rest.len() - tail.len()]));
            rest = tail.trim_start_matches(' ');
            out.push_str(&tail[..tail.len() - rest.len()]);
        }
        if !rest.is_empty() {
            out.push_str(&color(tone, rest))
        }
        return Some(out);
    }
    Some(
        out + &color(
            if prev.trim_start().starts_with('|')
                && prev.matches('|').count() >= 2
                && !prev.ends_with('|')
            {
                91
            } else {
                94
            },
            msg,
        ),
    )
}

pub(super) fn is_frame(input: &[u8]) -> bool {
    (input.starts_with(b"   Compiling ") || input.starts_with(b"error[E"))
        && input.ends_with(FOOTER.as_bytes())
}

pub fn fold_checked(input: &str, expired: impl Fn() -> bool) -> Option<String> {
    if expired()
        || input.len() > MAX_RESTORE_BYTES
        || !input.starts_with(ERROR) && !input.starts_with(BUILD)
    {
        return None;
    }
    let mut frame = String::new();
    let mut last = 0;
    super::terminal::visit_controls(input, false, &expired, |span| {
        frame.push_str(&input[last..span.start]);
        last = span.end;
    })?;
    frame.push_str(&input[last..]);
    if frame.len() + FOOTER.len() >= input.len() {
        return None;
    }
    let bytes = unfold(&frame, input.len(), &expired).ok()??;
    if bytes != input.as_bytes() || expired() {
        return None;
    }
    frame.push_str(FOOTER);
    Some(frame)
}

pub(super) fn unfold(
    body: &str,
    limit: usize,
    mut expired: impl FnMut() -> bool,
) -> Result<Option<Vec<u8>>, TokenFoldError> {
    let invalid = || TokenFoldError::InvalidInput("invalid rustc diagnostic frame".into());
    if !body.ends_with('\n')
        || body.contains(FOOTER)
        || !(body.starts_with("   Compiling ") || body.starts_with("error[E"))
    {
        return Err(invalid());
    }
    let limit = limit.min(MAX_RESTORE_BYTES);
    let mut rows = body.split_terminator('\n').peekable();
    let mut out = Vec::new();
    let mut prev = "";
    let mut note = false;
    let mut diagnostic = false;
    while let Some(line) = rows.next() {
        if expired() {
            return Ok(None);
        }
        let next = rows.peek().copied().unwrap_or_default();
        if line.len() > 4096
            || next.len() > 4096
            || line.chars().any(|c| c.is_control() && c != '\t')
        {
            return Err(invalid());
        }
        if line.starts_with("note:") {
            note = true
        }
        if line.starts_with("error") || line.starts_with("help:") {
            note = false
        }
        if let Some(error) = line.strip_prefix("error[E") {
            let (code, _) = error.split_once("]: ").ok_or_else(invalid)?;
            if code.len() != 4 || !code.bytes().all(|b| b.is_ascii_digit()) {
                return Err(invalid());
            }
            diagnostic |= next.trim_start().starts_with("--> ");
        }
        let row = render(line, next, prev, note).ok_or_else(invalid)?;
        if row.len() + 1 > limit - out.len() {
            return Ok(None);
        }
        out.extend_from_slice(row.as_bytes());
        out.push(b'\n');
        prev = line;
    }
    if !diagnostic {
        return Err(invalid());
    }
    Ok((!expired()).then_some(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn different_palette_or_controls_keep_original() {
        let raw = "\x1b[1m\x1b[91merror[E0425]\x1b[0m\x1b[1m: missing binding\x1b[0m\n  \x1b[1m\x1b[94m--> \x1b[0msrc/λ.rs:2:4\n";
        let frame = fold_checked(raw, || false).unwrap();
        assert_eq!(
            frame,
            format!("error[E0425]: missing binding\n  --> src/λ.rs:2:4\n{FOOTER}")
        );
        assert_eq!(
            super::super::runs::unfold_checked(&frame, raw.len(), || false)
                .unwrap()
                .unwrap(),
            raw.as_bytes()
        );
        assert!(
            super::super::runs::unfold_checked(&frame, raw.len() - 1, || false)
                .unwrap()
                .is_none()
        );
        for bad in [
            raw.replace("94m", "95m"),
            format!("{raw}{FOOTER}"),
            format!("{raw}\x1b[2J\n"),
        ] {
            assert!(fold_checked(&bad, || false).is_none());
        }
        assert!(fold_checked(raw, || true).is_none());
        assert!(unfold("error[E1]: a\n1 ~ λ\n", 999, || false).is_err());
        assert!(unfold("error[E1]: a\n\x1b[0m\n", 999, || false).is_err());
    }
}
