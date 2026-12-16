//! Dense, sorted path listings. Brace syntax is data, never a shell expression.
use super::runs::path_component;
use crate::{TokenFoldError, sdk::MAX_RESTORE_BYTES};

pub const HEADER: &str = "Exact paths (brace expansion):\n";
pub(super) const PREVIOUS_HEADER: &str = "Paths (brace expansion v2):\n";

pub fn fold_checked(input: &str, expired: impl FnMut() -> bool) -> Option<String> {
    encode(input, HEADER, expired)
}

fn encode(input: &str, header: &str, mut expired: impl FnMut() -> bool) -> Option<String> {
    if expired() || input.len() > MAX_RESTORE_BYTES.min(1 << 20) {
        return None;
    }
    let mut rows = Vec::new();
    let mut previous = "";
    let mut dirs = 0;
    let mut extension = "";
    for path in input.strip_suffix('\n')?.split('\n') {
        if expired() || path <= previous || path.len() > 4096 {
            return None;
        }
        let (dir, name) = path.rsplit_once('/')?;
        let (stem, ext) = name.rsplit_once('.')?;
        if !dir.contains('/')
            || !dir.split('/').all(path_component)
            || !path_component(stem)
            || ext.is_empty()
            || !ext.bytes().all(|b| b.is_ascii_alphanumeric())
            || (!extension.is_empty() && ext != extension)
        {
            return None;
        }
        if previous.rsplit_once('/').map(|p| p.0) != Some(dir) {
            dirs += 1;
        }
        rows.push((dir, stem, path));
        previous = path;
        extension = ext;
    }
    if dirs < 2 || rows.len() < 4 * dirs {
        return None;
    }
    let mut frame = format!("{header}{}\n", rows[0].2);
    let end = rows.len() - 2;
    for group in rows[1..end].chunk_by(|a, b| a.0 == b.0) {
        if group.len() == 1 {
            frame.push_str(group[0].2);
        } else {
            frame.push_str(group[0].0);
            frame.push_str("/{");
            for (_, stem, _) in group {
                if expired() {
                    return None;
                }
                frame.push_str(stem);
                frame.push(',');
            }
            frame.pop();
            frame.push_str("}.");
            frame.push_str(extension);
        }
        frame.push('\n');
    }
    for (_, _, path) in &rows[end..] {
        frame.push_str(path);
        frame.push('\n');
    }
    (frame.len() < input.len() && !expired()).then_some(frame)
}

pub(super) fn unfold(
    header: &str,
    body: &str,
    limit: usize,
    mut expired: impl FnMut() -> bool,
) -> Result<Option<Vec<u8>>, TokenFoldError> {
    let invalid = || TokenFoldError::InvalidInput("invalid dense path frame".into());
    let limit = limit.min(MAX_RESTORE_BYTES).min(1 << 20);
    if body.len() > limit || expired() {
        return Ok(None);
    }
    let mut raw = String::new();
    for line in body.split_terminator('\n') {
        if expired() {
            return Ok(None);
        }
        if let Some((dir, rest)) = line.split_once("/{") {
            let (names, ext) = rest.split_once("}.").ok_or_else(invalid)?;
            for stem in names.split(',') {
                if expired() || dir.len() + stem.len() + ext.len() + 3 > limit - raw.len() {
                    return Ok(None);
                }
                raw.push_str(dir);
                raw.push('/');
                raw.push_str(stem);
                raw.push('.');
                raw.push_str(ext);
                raw.push('\n');
            }
        } else {
            if line.len() >= limit - raw.len() {
                return Ok(None);
            }
            raw.push_str(line);
            raw.push('\n');
        }
    }
    let frame = encode(&raw, header, &mut expired);
    if expired() {
        return Ok(None);
    }
    if frame.as_deref().and_then(|s| s.strip_prefix(header)) != Some(body) {
        return Err(invalid());
    }
    Ok(Some(raw.into_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_canonical_dense_listings_round_trip() {
        let raw = ["src/alpha", "src/beta"]
            .iter()
            .flat_map(|d| (0..5).map(move |n| format!("{d}/file{n}.rs\n")))
            .collect::<String>();
        let frame = fold_checked(&raw, || false).unwrap();
        let body = frame.strip_prefix(HEADER).unwrap();
        let old = format!("{PREVIOUS_HEADER}{body}");
        assert!(super::super::runs::is_frame(old.as_bytes()));
        assert_eq!(
            super::super::runs::unfold_checked(&old, raw.len(), || false)
                .unwrap()
                .unwrap(),
            raw.as_bytes()
        );
        assert!(body.starts_with("src/alpha/file0.rs\nsrc/alpha/{file1,file2,file3,file4}.rs\n"));
        assert!(body.ends_with("src/beta/file3.rs\nsrc/beta/file4.rs\n"));
        assert_eq!(
            unfold(HEADER, body, raw.len(), || false).unwrap().unwrap(),
            raw.as_bytes()
        );
        assert!(
            unfold(HEADER, body, raw.len() - 1, || false)
                .unwrap()
                .is_none()
        );
        assert!(unfold(HEADER, body, raw.len(), || true).unwrap().is_none());
        assert!(unfold(HEADER, &body.replace("file2", ".."), raw.len(), || false).is_err());
        for bad in [
            raw.replace("file1", "file0"),
            raw.replace("alpha", ".."),
            raw.replacen(".rs", ".js", 1),
            raw.replace("beta", "aaa"),
        ] {
            assert!(fold_checked(&bad, || false).is_none());
        }
    }
}
