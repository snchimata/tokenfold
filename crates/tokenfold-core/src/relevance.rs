//! Deterministic Okapi BM25 retrieval over in-memory text chunks.
//!
//! Shared by deterministic relevance consumers, including `tokenfold-rag`. It never paraphrases
//! or truncates chunk text: retrieved text is always byte-identical to the original
//! [`Chunk::text`] it was built from.

use std::collections::HashMap;
use std::fmt;

/// BM25 term-frequency saturation parameter.
const K1: f64 = 1.2;
/// BM25 document-length normalization parameter.
const B: f64 = 0.75;

#[derive(Clone, PartialEq)]
pub(crate) struct PruningQuery(String);

impl PruningQuery {
    pub(crate) fn new(query: &str) -> Option<Self> {
        (query.len() <= 4096 && query.chars().any(char::is_alphanumeric))
            .then(|| Self(query.to_owned()))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for PruningQuery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PruningQuery").finish_non_exhaustive()
    }
}

/// A unit of retrievable text, identified by a caller-assigned id.
#[derive(Debug, Clone)]
pub struct Chunk {
    pub id: String,
    pub text: String,
}

/// A chunk returned from [`Bm25Index::retrieve`], carrying its BM25 relevance score.
///
/// `text` is always byte-identical to the [`Chunk::text`] it was built from.
#[derive(Debug, Clone)]
pub struct RetrievedChunk {
    pub id: String,
    pub text: String,
    pub score: f64,
}

/// An in-memory Okapi BM25 index over a fixed corpus of [`Chunk`]s.
pub struct Bm25Index {
    tokenizer: fn(&str) -> Vec<String>,
    /// Chunk ids in original corpus order; parallel to `term_freqs` and `doc_lengths`.
    doc_ids: Vec<String>,
    /// Per-document term frequency (term -> count within that document), one map per document.
    term_freqs: Vec<HashMap<String, usize>>,
    /// Document frequency: term -> number of documents containing that term at least once.
    doc_freqs: HashMap<String, usize>,
    /// Token-count length of each document, parallel to `doc_ids`.
    doc_lengths: Vec<usize>,
    /// Average document length (in tokens) across the corpus.
    avg_doc_length: f64,
    /// Original chunks keyed by id, for exact-text lookup at retrieval time (citation grounding).
    chunks_by_id: HashMap<String, Chunk>,
}

/// Lowercase and split on runs of non-alphanumeric characters. No regex needed.
fn tokenize(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

fn tokenize_prose(text: &str) -> Vec<String> {
    let mut terms = Vec::new();
    visit_prose_terms(text, |term| terms.push(term.to_owned()));
    terms
}

fn visit_prose_terms(text: &str, mut visit: impl FnMut(&str)) {
    if text.is_ascii() {
        let lower = text.to_ascii_lowercase();
        lower
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|term| !term.is_empty())
            .for_each(visit);
        return;
    }
    let mut word = String::new();
    let mut cjk = [0_u8; 8];
    let mut previous: Option<char> = None;
    for character in text.chars() {
        if is_cjk(character) {
            if !word.is_empty() {
                visit(&word);
                word.clear();
            }
            visit(character.encode_utf8(&mut cjk));
            if let Some(prior) = previous {
                let first = prior.encode_utf8(&mut cjk).len();
                let second = character.encode_utf8(&mut cjk[first..]).len();
                visit(std::str::from_utf8(&cjk[..first + second]).expect("encoded UTF-8 pair"));
            }
            previous = Some(character);
        } else {
            previous = None;
            if character.is_alphanumeric() {
                word.extend(character.to_lowercase());
            } else if !word.is_empty() {
                visit(&word);
                word.clear();
            }
        }
    }
    if !word.is_empty() {
        visit(&word);
    }
}

fn is_cjk(character: char) -> bool {
    matches!(
        character as u32,
        0x3041..=0x30fa | 0x31f0..=0x31ff | 0xff66..=0xff9d
            | 0x3400..=0x4dbf | 0x4e00..=0x9fff | 0xf900..=0xfaff
            | 0x20000..=0x2fa1f | 0x30000..=0x323af
            | 0x1100..=0x11ff | 0x3130..=0x318f | 0xac00..=0xd7a3
    )
}

fn inverse_document_frequency(docs: f64, df: f64) -> f64 {
    ((docs - df + 0.5) / (df + 0.5) + 1.0).ln()
}

fn bm25_weight(tf: usize, idf: f64, norm_len: f64) -> f64 {
    let tf = tf as f64;
    let denominator = tf + K1 * (1.0 - B + B * norm_len);
    idf * (tf * (K1 + 1.0)) / denominator
}

/// Score borrowed spans without indexing unqueried terms or copying retrieval text.
pub(crate) fn score_prose_checked<'a>(
    texts: impl ExactSizeIterator<Item = &'a str>,
    query: &str,
    expired: &(impl Fn() -> bool + ?Sized),
) -> Option<Vec<f64>> {
    if expired() {
        return None;
    }
    let terms = tokenize_prose(query);
    if terms.is_empty() || texts.len() == 0 {
        return (!expired()).then(Vec::new);
    }
    let mut indexes = HashMap::new();
    let order: Vec<_> = terms
        .iter()
        .map(|term| {
            let next = indexes.len();
            *indexes.entry(term.as_str()).or_insert(next)
        })
        .collect();
    let mut document_freq = vec![0_usize; indexes.len()];
    let mut documents = Vec::with_capacity(texts.len());
    let mut total_len = 0_usize;
    for text in texts {
        if expired() {
            return None;
        }
        let mut term_freq = HashMap::<usize, usize>::new();
        let mut len = 0_usize;
        visit_prose_terms(text, |term| {
            len += 1;
            if let Some(&index) = indexes.get(term) {
                *term_freq.entry(index).or_default() += 1;
            }
        });
        for &index in term_freq.keys() {
            document_freq[index] += 1;
        }
        total_len += len;
        documents.push((len, term_freq));
    }
    let doc_count = documents.len() as f64;
    let average = total_len as f64 / doc_count;
    let idfs: Vec<_> = document_freq
        .into_iter()
        .map(|df| inverse_document_frequency(doc_count, df as f64))
        .collect();
    documents
        .into_iter()
        .map(|(len, term_freq)| {
            if expired() {
                return None;
            }
            if term_freq.is_empty() {
                return Some(0.0);
            }
            let norm_len = len as f64 / average;
            // Keep the original query order and repeated terms for exact ranking parity.
            Some(order.iter().fold(0.0, |acc, index| {
                if let Some(&tf) = term_freq.get(index) {
                    acc + bm25_weight(tf, idfs[*index], norm_len)
                } else {
                    acc
                }
            }))
        })
        .collect()
}

impl Bm25Index {
    /// Build a BM25 index over `chunks`, computing document frequencies, per-document term
    /// frequencies, document lengths, and the corpus average document length.
    pub fn build(chunks: &[Chunk]) -> Self {
        Self::build_with(chunks, tokenize)
    }

    pub(crate) fn build_for_prose(chunks: &[Chunk]) -> Self {
        Self::build_with(chunks, tokenize_prose)
    }

    fn build_with(chunks: &[Chunk], tokenizer: fn(&str) -> Vec<String>) -> Self {
        let mut doc_ids = Vec::with_capacity(chunks.len());
        let mut term_freqs = Vec::with_capacity(chunks.len());
        let mut doc_freqs: HashMap<String, usize> = HashMap::new();
        let mut doc_lengths = Vec::with_capacity(chunks.len());
        let mut chunks_by_id = HashMap::with_capacity(chunks.len());

        for chunk in chunks {
            let tokens = tokenizer(&chunk.text);
            doc_lengths.push(tokens.len());

            let mut tf: HashMap<String, usize> = HashMap::new();
            for token in tokens {
                *tf.entry(token).or_insert(0) += 1;
            }
            for term in tf.keys() {
                *doc_freqs.entry(term.clone()).or_insert(0) += 1;
            }

            term_freqs.push(tf);
            doc_ids.push(chunk.id.clone());
            chunks_by_id.insert(chunk.id.clone(), chunk.clone());
        }

        let avg_doc_length = if doc_lengths.is_empty() {
            0.0
        } else {
            doc_lengths.iter().sum::<usize>() as f64 / doc_lengths.len() as f64
        };

        Self {
            tokenizer,
            doc_ids,
            term_freqs,
            doc_freqs,
            doc_lengths,
            avg_doc_length,
            chunks_by_id,
        }
    }

    /// Score every chunk against `query` using Okapi BM25, and return the top `top_k` by
    /// descending score. Returns an empty `Vec` (never panics) for an empty query or an empty
    /// index. Every returned chunk's `text` is byte-identical to the original `Chunk::text`.
    pub fn retrieve(&self, query: &str, top_k: usize) -> Vec<RetrievedChunk> {
        if top_k == 0 || self.doc_ids.is_empty() {
            return Vec::new();
        }

        let mut scored: Vec<_> = self.scores(query).into_iter().enumerate().collect();

        // Descending by score; ties broken by original corpus order for determinism.
        scored.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.0.cmp(&b.0))
        });

        scored
            .into_iter()
            .take(top_k)
            .map(|(doc_idx, score)| {
                let id = &self.doc_ids[doc_idx];
                let chunk = &self.chunks_by_id[id];
                RetrievedChunk {
                    id: chunk.id.clone(),
                    text: chunk.text.clone(),
                    score,
                }
            })
            .collect()
    }

    pub(crate) fn scores(&self, query: &str) -> Vec<f64> {
        let query_terms = (self.tokenizer)(query);
        if query_terms.is_empty() {
            return Vec::new();
        }
        let doc_count = self.doc_ids.len() as f64;
        (0..self.doc_ids.len())
            .map(|doc_idx| {
                let doc_len = self.doc_lengths[doc_idx] as f64;
                let tf_map = &self.term_freqs[doc_idx];

                query_terms.iter().fold(0.0, |acc, term| {
                    let Some(&tf) = tf_map.get(term) else {
                        return acc;
                    };
                    let df = match self.doc_freqs.get(term) {
                        Some(&df) if df > 0 => df as f64,
                        _ => return acc,
                    };
                    let idf = inverse_document_frequency(doc_count, df);
                    let norm_len = if self.avg_doc_length > 0.0 {
                        doc_len / self.avg_doc_length
                    } else {
                        0.0
                    };
                    acc + bm25_weight(tf, idf, norm_len)
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prose_tokenization_keeps_mixed_words_and_adjacent_cjk_pairs() {
        assert_eq!(
            tokenize_prose("AbC 𠀀𠀁漢。ｶﾅ 한국 café Σ"),
            [
                "abc", "𠀀", "𠀁", "𠀀𠀁", "漢", "𠀁漢", "ｶ", "ﾅ", "ｶﾅ", "한", "국", "한국",
                "café", "σ"
            ],
        );
    }

    #[test]
    fn score_only_prose_matches_indexed_bm25_bit_for_bit() {
        let texts = [
            "# Escalation",
            "歐洲工單的重試延遲為七秒。",
            "Escalation port 4821. café 𠀀𠀁漢 한국。",
            "",
            "eScAlAtIoN port 4821. café 𠀀𠀁漢 한국。",
            "A paragraph without relevant tokens.",
        ];
        let chunks: Vec<_> = texts
            .iter()
            .enumerate()
            .map(|(i, text)| Chunk {
                id: i.to_string(),
                text: (*text).into(),
            })
            .collect();
        let index = Bm25Index::build_for_prose(&chunks);
        for query in [
            "ESCALATION escalation 4821",
            "工單重試遲工單",
            "𠀀𠀁漢 한국 CAFÉ",
            "absent",
            "🦀",
        ] {
            let bits = |scores: Vec<f64>| scores.into_iter().map(f64::to_bits).collect::<Vec<_>>();
            assert_eq!(
                bits(score_prose_checked(texts.into_iter(), query, &|| false).unwrap()),
                bits(index.scores(query)),
                "{query}"
            );
        }
    }

    /// Six chunks, each about a clearly distinct topic, using vocabulary that is
    /// characteristic of that topic and largely disjoint from the others.
    fn sample_chunks() -> Vec<Chunk> {
        vec![
            Chunk {
                id: "rust-ownership".to_string(),
                text: "Rust's borrow checker enforces ownership rules at compile time, \
                       ensuring every value has a single owner and preventing data races \
                       through exclusive mutable borrows and shared immutable borrows \
                       without a garbage collector."
                    .to_string(),
            },
            Chunk {
                id: "python-gil".to_string(),
                text: "The Python Global Interpreter Lock, or GIL, is a mutex that allows \
                       only one thread to execute Python bytecode at a time in CPython, \
                       which limits true parallelism for CPU-bound multithreaded programs."
                    .to_string(),
            },
            Chunk {
                id: "btree-index".to_string(),
                text: "A B-tree database index organizes keys into balanced multi-way nodes \
                       so that range queries and point lookups both complete in logarithmic \
                       time, and the tree stays balanced automatically as rows are inserted \
                       or deleted."
                    .to_string(),
            },
            Chunk {
                id: "tcp-congestion".to_string(),
                text: "TCP congestion control uses algorithms like slow start and congestion \
                       avoidance to adjust the sender's window size, backing off when packet \
                       loss signals network congestion and probing for more bandwidth \
                       otherwise."
                    .to_string(),
            },
            Chunk {
                id: "http-caching".to_string(),
                text: "HTTP caching headers such as Cache-Control, ETag, and Last-Modified \
                       let browsers and proxies reuse a previously fetched response instead \
                       of revalidating with the origin server on every request."
                    .to_string(),
            },
            Chunk {
                id: "json-serialization".to_string(),
                text: "JSON serialization converts in-memory objects into a lightweight text \
                       format using key-value pairs, arrays, strings, numbers, booleans, and \
                       null, making it a common interchange format between services."
                    .to_string(),
            },
        ]
    }

    #[test]
    fn retrieval_qa() {
        let chunks = sample_chunks();
        let index = Bm25Index::build(&chunks);

        let cases = [
            (
                "borrow checker ownership rules garbage collector",
                "rust-ownership",
            ),
            (
                "Global Interpreter Lock GIL CPython bytecode thread",
                "python-gil",
            ),
            (
                "congestion control slow start window size packet loss",
                "tcp-congestion",
            ),
            (
                "B-tree balanced nodes range queries logarithmic",
                "btree-index",
            ),
            (
                "Cache-Control ETag Last-Modified revalidating origin server",
                "http-caching",
            ),
            (
                "JSON key-value pairs arrays booleans interchange format",
                "json-serialization",
            ),
        ];

        for (query, expected_id) in cases {
            let results = index.retrieve(query, 1);
            assert_eq!(
                results.len(),
                1,
                "expected exactly one result for query {query:?}"
            );
            assert_eq!(
                results[0].id, expected_id,
                "query {query:?} should retrieve chunk {expected_id:?}, got {:?}",
                results[0].id
            );
        }
    }

    #[test]
    fn citation_grounding() {
        let chunks = sample_chunks();
        let index = Bm25Index::build(&chunks);
        let valid_ids: std::collections::HashSet<&str> =
            chunks.iter().map(|c| c.id.as_str()).collect();

        for chunk in &chunks {
            let results = index.retrieve(&chunk.text, 3);
            assert!(
                !results.is_empty(),
                "expected at least one result when querying with chunk {}'s own text",
                chunk.id
            );
            assert_eq!(
                results[0].text, chunk.text,
                "top result text must be byte-identical to source chunk {}",
                chunk.id
            );

            for result in &results {
                assert!(
                    valid_ids.contains(result.id.as_str()),
                    "retrieved id {:?} is not present in the original chunk list",
                    result.id
                );
                let original = chunks.iter().find(|c| c.id == result.id).unwrap();
                assert_eq!(
                    result.text, original.text,
                    "retrieved text for id {:?} must be byte-identical to the original chunk",
                    result.id
                );
            }
        }
    }

    #[test]
    fn empty_query_and_empty_index_do_not_panic() {
        let chunks = sample_chunks();
        let index = Bm25Index::build(&chunks);
        assert!(index.retrieve("", 5).is_empty());

        let empty_index = Bm25Index::build(&[]);
        assert!(empty_index.retrieve("rust ownership", 5).is_empty());
        assert!(empty_index.retrieve("", 5).is_empty());
    }
}
