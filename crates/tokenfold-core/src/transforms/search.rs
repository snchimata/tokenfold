//! Exact path folding for unambiguous `path:line[:column]:excerpt` search output.

use std::collections::HashMap;

use crate::TokenFoldError;

pub const TRANSFORM_ID: &str = "search_fold";
pub const TRANSFORM_VERSION: &str = "1.0.0";
pub(crate) const HEADER: &str = "__tf_searchfold1__\n";

pub(crate) fn fold_checked(input: &str, mut expired: impl FnMut() -> bool) -> Option<String> {
    if input.len() > crate::sdk::MAX_RESTORE_BYTES
        || input.starts_with(HEADER)
        || input.contains('\0')
    {
        return Some(input.into());
    }
    let mut paths = Vec::new();
    let mut by_path = HashMap::new();
    let mut hits = Vec::new();
    for line in input.split_inclusive('\n') {
        if expired() {
            return None;
        }
        let Some((path, suffix)) = crate::router::search_parts(line) else {
            return Some(input.into());
        };
        let index = *by_path.entry(path).or_insert_with(|| {
            paths.push(path);
            paths.len() - 1
        });
        hits.push((index, suffix));
    }
    if paths.len() == hits.len() {
        return Some(input.into());
    }
    let payload = serde_json::to_string(&(paths, hits)).ok()?;
    if expired() {
        return None;
    }
    if HEADER.len() + payload.len() >= input.len() {
        return Some(input.into());
    }
    Some(format!("{HEADER}{payload}"))
}

/// `None` means the bounded inverse exceeded its byte or time allowance.
pub(crate) fn unfold_checked(
    input: &str,
    max_bytes: usize,
    mut expired: impl FnMut() -> bool,
) -> Result<Option<Vec<u8>>, TokenFoldError> {
    let invalid = || TokenFoldError::InvalidInput("invalid Tokenfold search frame".into());
    let payload = input.strip_prefix(HEADER).ok_or_else(invalid)?;
    if input.len() > max_bytes || expired() {
        return Ok(None);
    }
    let (paths, hits): (Vec<String>, Vec<(usize, String)>) =
        serde_json::from_str(payload).map_err(|_| invalid())?;
    if hits.is_empty()
        || paths
            .iter()
            .any(|path| path.is_empty() || path.contains(['\r', '\n', '\0']))
    {
        return Err(invalid());
    }
    let mut bytes = Vec::new();
    let hit_count = hits.len();
    for (position, (index, suffix)) in hits.into_iter().enumerate() {
        if expired() {
            return Ok(None);
        }
        let path = paths.get(index).ok_or_else(invalid)?;
        let valid_line = suffix
            .strip_prefix(':')
            .and_then(|rest| rest.split_once(':'))
            .is_some_and(|(number, _)| {
                !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit())
            });
        if !valid_line
            || suffix.contains('\0')
            || suffix.strip_suffix('\n').unwrap_or(&suffix).contains('\n')
            || (position + 1 < hit_count && !suffix.ends_with('\n'))
        {
            return Err(invalid());
        }
        if bytes
            .len()
            .saturating_add(path.len())
            .saturating_add(suffix.len())
            > max_bytes
        {
            return Ok(None);
        }
        bytes.extend_from_slice(path.as_bytes());
        bytes.extend_from_slice(suffix.as_bytes());
    }
    Ok((!expired()).then_some(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixed_lines_and_unshared_paths_stay_inline() {
        for input in [
            "src/a.rs:1:needle\nwarning: no continuation permitted\n",
            "src/a.rs:1:needle\nsrc/b.rs:2:other hit\n",
        ] {
            assert_eq!(fold_checked(input, || false).unwrap(), input);
        }
    }

    #[test]
    fn inverse_rejects_invalid_indices_and_obeys_budget() {
        let invalid = format!("{HEADER}[[\"src/a.rs\"],[[1,\":1:hit\"]]]");
        assert!(unfold_checked(&invalid, 4096, || false).is_err());
        let input =
            "src/toolchain/compilation/reporting/known-issues/target/configuration.txt:006:hit\r\n"
                .repeat(10);
        let frame = fold_checked(&input, || false).unwrap();
        assert!(frame.starts_with(HEADER));
        assert_eq!(
            unfold_checked(&frame, input.len() - 1, || false).unwrap(),
            None
        );
        assert_eq!(
            unfold_checked(&frame, input.len(), || false).unwrap(),
            Some(input.into_bytes())
        );
    }
}
