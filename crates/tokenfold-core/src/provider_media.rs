//! Describe provider-shaped opaque media without interpreting its bytes.

use serde_json::Value;

use crate::{InputFormat, fit::TokenCount, report::PassthroughMedia};

pub fn audio_passthrough(body: &Value, format: InputFormat) -> Vec<PassthroughMedia> {
    passthrough(body, format)
        .into_iter()
        .filter(|p| p.kind == "audio")
        .collect()
}

pub fn openai_audio_passthrough(body: &Value, responses: bool) -> Vec<PassthroughMedia> {
    openai_passthrough(body, responses)
        .into_iter()
        .filter(|p| p.kind == "audio")
        .collect()
}

pub fn passthrough(body: &Value, format: InputFormat) -> Vec<PassthroughMedia> {
    let key = match format {
        InputFormat::Json => "contents",
        InputFormat::AnthropicJson => "messages",
        InputFormat::OpenAiJson if body["messages"].is_array() => "messages",
        InputFormat::OpenAiJson => "input",
        _ => return Vec::new(),
    };
    passthrough_in(body, format, key)
}

/// Use the known OpenAI protocol rather than inferring it from other envelope fields.
pub fn openai_passthrough(body: &Value, responses: bool) -> Vec<PassthroughMedia> {
    let key = if responses { "input" } else { "messages" };
    passthrough_in(body, InputFormat::OpenAiJson, key)
}

fn passthrough_in(body: &Value, format: InputFormat, key: &str) -> Vec<PassthroughMedia> {
    let mut media = Vec::new();
    let mut record = |kind: &str, path| {
        media.push(PassthroughMedia {
            kind: kind.into(),
            path,
            token_count: TokenCount::unavailable(),
        });
    };
    if format == InputFormat::Json {
        // Gemini REST supports both inline data and file references. Do not read either.
        for (index, turn) in array(&body[key]).iter().enumerate() {
            for (part_index, part) in array(&turn["parts"]).iter().enumerate() {
                if let Some(kind) = gemini_kind(part) {
                    record(kind, format!("/contents/{index}/parts/{part_index}"));
                }
                // Only attached parts are media; the function's response is arbitrary JSON.
                for field in ["functionResponse", "function_response"] {
                    for (nested, child) in array(&part[field]["parts"]).iter().enumerate() {
                        if let Some(kind) = gemini_kind(child) {
                            record(
                                kind,
                                format!(
                                    "/contents/{index}/parts/{part_index}/{field}/parts/{nested}"
                                ),
                            );
                        }
                    }
                }
            }
        }
        return media;
    }
    for (index, item) in array(&body[key]).iter().enumerate() {
        if format == InputFormat::OpenAiJson
            && key == "messages"
            && item["role"] == "assistant"
            && item["audio"].is_object()
        {
            record("audio", format!("/messages/{index}/audio"));
        }
        if key == "input" && item["type"] == "computer_call_output" {
            if item["output"]["type"] == "computer_screenshot" {
                record("image", format!("/input/{index}/output"));
            }
            continue;
        }
        let field = if key == "input"
            && matches!(
                item["type"].as_str(),
                Some("function_call_output" | "custom_tool_call_output")
            ) {
            "output"
        } else {
            "content"
        };
        for (part_index, part) in array(&item[field]).iter().enumerate() {
            if let Some(kind) = media_kind(part, format, key) {
                record(kind, format!("/{key}/{index}/{field}/{part_index}"));
            } else if format == InputFormat::AnthropicJson && part["type"] == "tool_result" {
                for (nested, child) in array(&part["content"]).iter().enumerate() {
                    if let Some(kind) = media_kind(child, format, key) {
                        record(
                            kind,
                            format!("/{key}/{index}/{field}/{part_index}/content/{nested}"),
                        );
                    }
                }
            }
        }
    }
    media
}

fn array(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

fn gemini_kind(part: &Value) -> Option<&'static str> {
    let data = ["inlineData", "fileData", "inline_data", "file_data"]
        .iter()
        .find_map(|key| part.get(*key))?;
    let family = ["mimeType", "mime_type"]
        .iter()
        .find_map(|key| {
            let (family, _) = data[*key].as_str()?.trim_start().split_once('/')?;
            Some(family)
        })
        .unwrap_or_default();
    Some(if family.eq_ignore_ascii_case("audio") {
        "audio"
    } else if family.eq_ignore_ascii_case("image") {
        "image"
    } else if family.eq_ignore_ascii_case("video") {
        "video"
    } else if family.eq_ignore_ascii_case("application") || family.eq_ignore_ascii_case("text") {
        "document"
    } else {
        // A file URI alone does not identify its media type or its token cost.
        "file"
    })
}

fn media_kind(value: &Value, format: InputFormat, key: &str) -> Option<&'static str> {
    match (format, key, value["type"].as_str()?) {
        (_, _, "input_audio" | "audio") => Some("audio"),
        (InputFormat::OpenAiJson, "input", "input_image")
        | (InputFormat::OpenAiJson, "messages", "image_url")
        | (InputFormat::AnthropicJson, "messages", "image") => Some("image"),
        (InputFormat::OpenAiJson, "input", "input_file")
        | (InputFormat::OpenAiJson, "messages", "file")
        | (InputFormat::AnthropicJson, "messages", "document") => Some("document"),
        _ => None,
    }
}
