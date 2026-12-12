use std::collections::HashSet;

use super::{RetrievalOutcome, RetrievedOriginal};
use crate::TokenFoldError;

const MAX_QUERY_BYTES: usize = 4096;

/// A lexical filter for explicitly requested originals, not permission to search the store.
pub struct RetrievalQuery {
    terms: HashSet<String>,
    max_term_bytes: usize,
}

impl RetrievalQuery {
    pub fn new(query: &str) -> Result<Self, TokenFoldError> {
        let invalid = || {
            TokenFoldError::InvalidInput(
                "retrieval query must contain a word and be at most 4096 bytes".into(),
            )
        };
        if query.len() > MAX_QUERY_BYTES {
            return Err(invalid());
        }
        let terms: HashSet<_> = words(query).map(str::to_lowercase).collect();
        let max_term_bytes = terms.iter().map(String::len).max().ok_or_else(invalid)?;
        Ok(Self {
            terms,
            max_term_bytes,
        })
    }

    /// Match whole words without normalizing or allocating a copy of the original body.
    pub fn matches(&self, bytes: &[u8]) -> bool {
        let Ok(text) = std::str::from_utf8(bytes) else {
            return false;
        };
        self.matches_text(text)
    }

    pub(crate) fn matches_text(&self, text: &str) -> bool {
        words(text).any(|word| {
            self.terms.contains(word)
                // Each UTF-8 input character costs at most four bytes and lowercases to
                // at least one. A longer word cannot match, even after folding case.
                || (word.len() <= 4 * self.max_term_bytes
                    && word.bytes().any(|byte| !byte.is_ascii() || byte.is_ascii_uppercase())
                    && self.terms.contains(&word.to_lowercase()))
        })
    }
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
}

impl RetrievalOutcome<RetrievedOriginal> {
    /// Filters only a completed lookup. Authorization, expiry and byte refusals are unchanged.
    pub fn filtered_by(self, query: Option<&RetrievalQuery>) -> Self {
        if let (Some(query), Self::Found(entry)) = (query, &self)
            && !query.matches(&entry.bytes)
        {
            return Self::Missing;
        }
        self
    }
}
