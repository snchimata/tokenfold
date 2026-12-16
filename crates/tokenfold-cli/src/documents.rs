//! Count document parts in place. File IDs, URIs and inline bytes remain opaque.
use serde_json::{Value, json};
use std::io::Write;
use tokenfold_core::{TokenFoldError, safety::parse_unambiguous_json};

#[derive(clap::Args)]
pub(super) struct Args {
    /// Positive page count for each document in request order. Repeat per document.
    #[arg(long, requires = "tokens_per_page", value_parser = clap::value_parser!(u64).range(1..))]
    pages: Vec<u64>,
    /// Caller-selected estimate, not a provider or billing measurement.
    #[arg(long, requires = "pages", value_parser = clap::value_parser!(u64).range(1..))]
    tokens_per_page: Option<u64>,
}

const INVALID: &str = "invalid or ambiguous document request";

pub(super) fn run(args: Args) -> Result<i32, TokenFoldError> {
    let raw = super::read_provider_stdin()?;
    let request =
        parse_unambiguous_json(&raw).map_err(|_| TokenFoldError::InvalidInput(INVALID.into()))?;
    let result = report(&request, &args).map_err(|e| TokenFoldError::InvalidInput(e.into()))?;
    writeln!(
        std::io::stdout().lock(),
        "{}",
        super::json_compact(&result)?
    )?;
    Ok(0)
}

fn report(request: &Value, args: &Args) -> Result<Value, &'static str> {
    let mut envelopes = ["messages", "input", "contents"]
        .into_iter()
        .filter(|k| request.get(*k).is_some());
    let key = envelopes.next().ok_or(INVALID)?;
    if envelopes.next().is_some() {
        return Err(INVALID);
    }
    let turns = match &request[key] {
        Value::Array(items) => items.as_slice(),
        Value::String(_) if key == "input" => &[],
        _ => return Err(INVALID),
    };
    let (mut documents, mut pdfs) = (0usize, 0usize);
    for turn in turns {
        if !turn.is_object() {
            return Err(INVALID);
        }
        let parts = match key {
            "contents" => &turn["parts"],
            "input"
                if matches!(
                    turn["type"].as_str(),
                    Some("function_call_output" | "custom_tool_call_output")
                ) =>
            {
                &turn["output"]
            }
            "input" if !matches!(turn["type"].as_str(), None | Some("message")) => continue,
            _ => &turn["content"],
        };
        let Some(parts) = parts.as_array() else {
            if parts.is_string()
                || (key == "messages" && parts.is_null() && turn["tool_calls"].is_array())
            {
                continue;
            }
            return Err(INVALID);
        };
        for part in parts {
            let nested = if key == "messages" && part["type"] == "tool_result" {
                part["content"]
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or_default()
            } else if key == "contents"
                && (part.get("functionResponse").is_some()
                    || part.get("function_response").is_some())
            {
                let response = part
                    .get("functionResponse")
                    .xor(part.get("function_response"))
                    .ok_or(INVALID)?;
                if !response.is_object()
                    || ["inlineData", "inline_data", "fileData", "file_data"]
                        .iter()
                        .any(|k| part.get(*k).is_some())
                {
                    return Err(INVALID);
                }
                match response.get("parts") {
                    Some(parts) => parts.as_array().ok_or(INVALID)?.as_slice(),
                    None => &[],
                }
            } else {
                std::slice::from_ref(part)
            };
            for block in nested {
                if let Some(pdf) = document(block, key)? {
                    documents += 1;
                    pdfs += usize::from(pdf);
                }
            }
        }
    }
    let (pages, estimate) = match args.tokens_per_page {
        None if args.pages.is_empty() => (None, None),
        Some(rate) if documents > 0 && args.pages.len() == documents => {
            let total = args
                .pages
                .iter()
                .copied()
                .try_fold(0u64, u64::checked_add)
                .ok_or("page count overflow")?;
            let tokens = total
                .checked_mul(rate)
                .ok_or("document estimate overflow")?;
            (Some(total), Some(tokens))
        }
        _ => return Err("supply --tokens-per-page and one --pages value per document"),
    };
    Ok(
        json!({"document_count":documents,"pdf_count":pdfs,"pages":pages,
        "tokens_per_page":args.tokens_per_page,"estimated_tokens":estimate}),
    )
}

// Some(false) includes opaque file IDs: do not infer PDF status from the provider.
fn document(part: &Value, key: &str) -> Result<Option<bool>, &'static str> {
    let source = match (key, part["type"].as_str()) {
        ("messages", Some("document")) => &part["source"],
        ("messages", Some("file")) => &part["file"],
        ("input", Some("input_file")) => part,
        ("contents", _) => {
            let mut blobs = ["fileData", "file_data", "inlineData", "inline_data"]
                .iter()
                .filter_map(|k| part.get(*k));
            let Some(blob) = blobs.next() else {
                return Ok(None);
            };
            if blobs.next().is_some()
                || (blob.get("mimeType").is_some() && blob.get("mime_type").is_some())
            {
                return Err(INVALID);
            }
            let mime = blob
                .get("mimeType")
                .or_else(|| blob.get("mime_type"))
                .and_then(Value::as_str)
                .ok_or(INVALID)?;
            let mime = mime.split(';').next().unwrap_or_default().trim();
            let (family, subtype) = mime.split_once('/').ok_or(INVALID)?;
            if subtype.is_empty() {
                return Err(INVALID);
            }
            return Ok((family.eq_ignore_ascii_case("application")
                || family.eq_ignore_ascii_case("text"))
            .then_some(mime.eq_ignore_ascii_case("application/pdf")));
        }
        _ => return Ok(None),
    };
    if !source.is_object() {
        return Err(INVALID);
    }
    if let Some(mime) = source.get("media_type") {
        return Ok(Some(
            mime.as_str()
                .ok_or(INVALID)?
                .eq_ignore_ascii_case("application/pdf"),
        ));
    }
    const PDF_DATA: &str = "data:application/pdf;";
    let pdf = source["file_data"]
        .as_str()
        .and_then(|s| s.get(..PDF_DATA.len()))
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(PDF_DATA))
        || ["filename", "file_url", "url"]
            .iter()
            .filter_map(|&k| source[k].as_str())
            .filter_map(|s| s.split(['?', '#']).next())
            .any(|path| {
                path.get(path.len().saturating_sub(4)..)
                    .is_some_and(|suffix| suffix.eq_ignore_ascii_case(".pdf"))
            });
    Ok(Some(pdf))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_only_document_slots_and_keeps_all_sources_opaque() {
        let cases = [
            json!({"messages":[{"role":"user","content":[
                {"type":"file","file":{"file_data":"data:application/pdf;base64,opaque"}},
                {"type":"tool_result","content":[{"type":"document","source":{"type":"file","file_id":"private"}}]},
                {"type":"text","text":"file.pdf"}]}]}),
            json!({"input":[{"role":"user","content":[{"type":"input_file","file_url":"https://private/a.PDF?signature=secret"}]},
                {"type":"function_call_output","output":[{"type":"input_file","file_id":"private"}]}]}),
            json!({"input":[{"type":"custom_tool_call_output","output":[
                {"type":"input_file","filename":"private.pdf"},
                {"type":"input_file","file_id":"opaque"}]}]}),
            json!({"contents":[{"parts":[{"functionResponse":{"name":"fetch","parts":[
                {"inlineData":{"mimeType":"application/pdf","data":"opaque"}},
                {"inlineData":{"mimeType":"text/plain","data":"opaque"}}],
                "response":{"inlineData":{"mimeType":"application/pdf"}}}}]}]}),
            json!({"contents":[{"parts":[{"inlineData":{"mimeType":"application/pdf","data":"opaque"}},
                {"file_data":{"mime_type":"text/plain","file_uri":"private"}},
                {"fileData":{"mimeType":"image/png","fileUri":"private"}},
                {"functionCall":{"args":{"fileData":{"mimeType":"application/pdf"}}}}]}]}),
        ];
        for request in cases {
            let before = request.clone();
            assert_eq!(
                report(
                    &request,
                    &Args {
                        pages: vec![],
                        tokens_per_page: None
                    }
                )
                .unwrap(),
                json!({"document_count":2,"pdf_count":1,"pages":null,"tokens_per_page":null,"estimated_tokens":null})
            );
            assert_eq!(
                report(
                    &request,
                    &Args {
                        pages: vec![3, 4],
                        tokens_per_page: Some(100)
                    }
                )
                .unwrap(),
                json!({"document_count":2,"pdf_count":1,"pages":7,"tokens_per_page":100,"estimated_tokens":700})
            );
            assert_eq!(request, before);
            for pages in [vec![3], vec![u64::MAX, 1], vec![u64::MAX - 1, 1]] {
                assert!(
                    report(
                        &request,
                        &Args {
                            pages,
                            tokens_per_page: Some(2)
                        }
                    )
                    .is_err()
                );
            }
        }
    }

    #[test]
    fn refuses_ambiguous_envelopes_and_blobs() {
        for request in [
            json!({"messages":[],"contents":[]}),
            json!({"contents":[{"parts":[{"functionResponse":{},"function_response":{}}]}]}),
            json!({"contents":[{"parts":[{"functionResponse":{"parts":{}}}]}]}),
            json!({"contents":[{"parts":[{"fileData":{},"inlineData":{}}]}]}),
            json!({"contents":[{"parts":[{"inlineData":{"mimeType":"application/pdf","mime_type":"text/plain"}}]}]}),
        ] {
            assert!(
                report(
                    &request,
                    &Args {
                        pages: vec![],
                        tokens_per_page: None
                    }
                )
                .is_err()
            );
        }
    }
}
