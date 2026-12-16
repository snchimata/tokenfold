use std::collections::HashMap;
use std::ops::Range;

use tiktoken_rs::{CoreBPE, ENDOFPROMPT, ENDOFTEXT, FIM_MIDDLE, FIM_PREFIX, FIM_SUFFIX, Rank};

use crate::errors::TokenFoldError;

const CL100K: &[u8] = include_bytes!("../../tokenizers/cl100k_base.rankpairs");
const CL100K_ROWS: Rank = 100_256;
const CL100K_WIDTH: usize = 744_086;
const O200K: &[u8] = include_bytes!("../../tokenizers/o200k_base.rankpairs");
const O200K_ROWS: Rank = 199_998;
const O200K_WIDTH: usize = 1_597_668;

// Mirror the pinned tiktoken-rs 0.7.0 openai_public.rs factories
// (upstream 7c20dc69d6d71efceecd20daa7067fa92edea3ba). CoreBPE::new accepts
// ranks but the named factories always embed the original text tables.
pub(super) fn cl100k_base() -> Result<CoreBPE, TokenFoldError> {
    core_bpe(
        CL100K,
        CL100K_ROWS,
        CL100K_WIDTH,
        &[
            (ENDOFTEXT, 100257),
            (FIM_PREFIX, 100258),
            (FIM_MIDDLE, 100259),
            (FIM_SUFFIX, 100260),
            (ENDOFPROMPT, 100276),
        ],
        r"(?i:'s|'t|'re|'ve|'m|'ll|'d)|[^\r\n\p{L}\p{N}]?\p{L}+|\p{N}{1,3}| ?[^\s\p{L}\p{N}]+[\r\n]*|\s*[\r\n]+|\s+(?!\S)|\s+",
    )
}

pub(super) fn o200k_base() -> Result<CoreBPE, TokenFoldError> {
    core_bpe(
        O200K,
        O200K_ROWS,
        O200K_WIDTH,
        &[(ENDOFTEXT, 199999), (ENDOFPROMPT, 200018)],
        concat!(
            r"[^\r\n\p{L}\p{N}]?[\p{Lu}\p{Lt}\p{Lm}\p{Lo}\p{M}]*[\p{Ll}\p{Lm}\p{Lo}\p{M}]+(?i:'s|'t|'re|'ve|'m|'ll|'d)?",
            "|",
            r"[^\r\n\p{L}\p{N}]?[\p{Lu}\p{Lt}\p{Lm}\p{Lo}\p{M}]+[\p{Ll}\p{Lm}\p{Lo}\p{M}]*(?i:'s|'t|'re|'ve|'m|'ll|'d)?",
            "|",
            r"\p{N}{1,3}| ?[^\s\p{L}\p{N}]+[\r\n/]*|\s*[\r\n]+|\s+(?!\S)|\s+",
        ),
    )
}

fn core_bpe(
    data: &[u8],
    rows: Rank,
    width: usize,
    specials: &[(&str, Rank)],
    pattern: &str,
) -> Result<CoreBPE, TokenFoldError> {
    let expanded = expand(data, rows, width)?;
    let mut data = expanded.as_slice();
    let mut encoder = HashMap::default();
    for rank in 0..rows {
        let (&len, rest) = data
            .split_first()
            .ok_or_else(|| invalid("missing expanded token"))?;
        let (token, next) = rest
            .split_at_checked(usize::from(len))
            .ok_or_else(|| invalid("truncated expanded token"))?;
        if encoder.insert(token.to_vec(), rank).is_some() {
            return Err(invalid("duplicate token"));
        }
        data = next;
    }
    drop(expanded);

    let mut special_tokens = HashMap::default();
    for &(token, rank) in specials {
        special_tokens.insert(token.to_owned(), rank);
    }
    CoreBPE::new(encoder, special_tokens, pattern)
        .map_err(|error| TokenFoldError::EstimatorError(error.to_string()))
}

fn invalid(reason: &str) -> TokenFoldError {
    TokenFoldError::EstimatorError(format!("invalid compact tokenizer data: {reason}"))
}

fn number(data: &mut &[u8]) -> Result<usize, TokenFoldError> {
    let mut value = 0;
    for shift in [0, 7, 14] {
        let (&part, rest) = data
            .split_first()
            .ok_or_else(|| invalid("truncated number"))?;
        *data = rest;
        value |= usize::from(part & 127) << shift;
        if part < 128 {
            if shift != 0 && part == 0 {
                return Err(invalid("noncanonical number"));
            }
            return Ok(value);
        }
    }
    Err(invalid("overlong number"))
}

// In rank order: tags 1..=128 encode a literal length; 129+left followed by
// right concatenates two earlier tokens. Both numbers use canonical ULEB128.
fn expand(mut data: &[u8], rows: Rank, width: usize) -> Result<Vec<u8>, TokenFoldError> {
    let mut expanded = Vec::<u8>::with_capacity(width);
    let mut offsets = Vec::<u32>::with_capacity(rows as usize);
    for _ in 0..rows {
        let tag = number(&mut data)?;
        let offset = expanded.len();
        let remaining = width - offset;
        match tag {
            0 => return Err(invalid("reserved tag")),
            1..=128 => {
                if remaining <= tag || data.len() < tag {
                    return Err(invalid("literal exceeds its bound"));
                }
                let (token, rest) = data.split_at(tag);
                data = rest;
                expanded.push(tag as u8);
                expanded.extend_from_slice(token);
            }
            _ => {
                let right_rank = number(&mut data)?;
                let span = |rank: usize| -> Result<Range<usize>, TokenFoldError> {
                    let start = *offsets
                        .get(rank)
                        .ok_or_else(|| invalid("reference must name an earlier rank"))?
                        as usize;
                    let len = usize::from(expanded[start]);
                    Ok(start + 1..start + 1 + len)
                };
                let left = span(tag - 129)?;
                let right = span(right_rank)?;
                let len = left.len() + right.len();
                if len > 128 || remaining <= len {
                    return Err(invalid("pair exceeds its bound"));
                }
                expanded.push(len as u8);
                expanded.extend_from_within(left);
                expanded.extend_from_within(right);
            }
        }
        offsets.push(u32::try_from(offset).map_err(|_| invalid("rank offset exceeds its bound"))?);
    }
    if !data.is_empty() || expanded.len() != width {
        return Err(invalid("length mismatch"));
    }
    Ok(expanded)
}

#[cfg(test)]
mod tests {
    use sha2::{Digest, Sha256};

    use super::*;

    #[test]
    fn bundled_rankpair_streams_have_pinned_fingerprints() {
        for (data, rows, width, compact_sha, expanded_sha) in [
            (
                CL100K,
                CL100K_ROWS,
                CL100K_WIDTH,
                "700fde0f2e034cff5895d7163ab11bfa753bd59615356b65d23fac696ccf1c4e",
                "6bfd43f7b31b50b645b3228413547e662af1ae4801e9b192b9791680a71d650c",
            ),
            (
                O200K,
                O200K_ROWS,
                O200K_WIDTH,
                "391b96d24c26711bc21ba64a8285aa6749c40679efea2a06d30eb2c3ae948c51",
                "bac143fe7fe950090c6e4ed9a2f80de5412a92495758b52becbbe5a7eea25ecb",
            ),
        ] {
            assert_eq!(format!("{:x}", Sha256::digest(data)), compact_sha);
            let expanded = expand(data, rows, width).unwrap();
            assert_eq!(format!("{:x}", Sha256::digest(&expanded)), expanded_sha);
        }
    }

    #[test]
    fn compact_bpes_match_every_pinned_rank_and_special_id() {
        fn verify(compact: CoreBPE, reference: CoreBPE, rows: Rank) {
            let ranks = (0..rows).collect::<Vec<_>>();
            let actual = compact._decode_native_and_split(ranks.clone());
            let expected = reference._decode_native_and_split(ranks);
            let mut matched = 0;
            for (rank, (a, b)) in actual.zip(expected).enumerate() {
                assert_eq!(a, b, "token bytes at rank {rank}");
                matched += 1;
            }
            assert_eq!(matched, rows as usize, "decoded rank count");

            let special = reference.special_tokens();
            assert_eq!(compact.special_tokens(), special);
            for name in special {
                let expected = reference.encode_with_special_tokens(name);
                assert_eq!(expected.len(), 1);
                let actual = compact.encode_with_special_tokens(name);
                assert_eq!(actual, expected, "special rank for {name}");
                assert_eq!(
                    compact.decode(actual).unwrap(),
                    reference.decode(expected).unwrap()
                );
            }

            for text in [
                " Multilingual café/東京; e\u{301} Ελληνικά हिन्दी",
                "You won't: sub-12345.67\t🛠️\r\n   next ",
                r#"{"token":"\u1234","a":1234,"b":[true]}"#,
                "<|endoftext|><|fim_middle|>words<|endofprompt|>",
            ] {
                assert_eq!(
                    compact.encode_ordinary(text),
                    reference.encode_ordinary(text)
                );
                assert_eq!(
                    compact.encode_with_special_tokens(text),
                    reference.encode_with_special_tokens(text)
                );
            }
        }

        verify(
            cl100k_base().unwrap(),
            tiktoken_rs::cl100k_base().unwrap(),
            CL100K_ROWS,
        );
        verify(
            o200k_base().unwrap(),
            tiktoken_rs::o200k_base().unwrap(),
            O200K_ROWS,
        );
    }

    #[test]
    fn rank_pairs_expand_literals_and_previous_rows_only() {
        assert_eq!(
            expand(&[1, b'a', 1, b'b', 0x81, 1, 1, 0x83, 1, 0], 4, 11).unwrap(),
            [1, b'a', 1, b'b', 2, b'a', b'b', 3, b'a', b'b', b'a']
        );
    }

    #[test]
    fn malformed_rank_pairs_fail_within_fixed_bounds() {
        let cases: &[(&[u8], Rank, usize)] = &[
            (&[], 1, 2),                          // missing row
            (&[0], 1, 2),                         // reserved tag
            (&[2, b'a'], 1, 3),                   // truncated literal
            (&[0x80], 1, 2),                      // truncated tag
            (&[0x81, 0, b'a'], 1, 2),             // redundant tag group
            (&[0x80, 0x80, 0x80, 0], 1, 2),       // overlong number
            (&[0x81, 1, 0], 1, 4),                // left reference before first row
            (&[1, b'a', 0x81, 1, 1], 2, 5),       // right reference to current row
            (&[1, b'a', 0x81, 1], 2, 5),          // missing right reference
            (&[1, b'a', 0x81, 1, 0x80, 0], 2, 5), // noncanonical right reference
            (&[1, b'a', 0x81, 1, 0], 2, 4),       // pair exceeds total output limit
            (&[1, b'a'], 1, 1),                   // literal exceeds total output limit
            (&[1, b'a'], 1, 3),                   // wrong final output length
            (&[1, b'a', 0], 1, 2),                // extra input
        ];
        for &(data, rows, width) in cases {
            assert!(matches!(
                expand(data, rows, width),
                Err(TokenFoldError::EstimatorError(_))
            ));
        }

        let mut oversized_token = vec![0x80, 1]; // literal width 128
        oversized_token.extend([b'a'; 128]);
        oversized_token.extend([0x81, 1, 0]); // rank 0 + rank 0, width 256
        assert!(expand(&oversized_token, 2, 386).is_err());
    }
}
