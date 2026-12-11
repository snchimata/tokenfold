//! Describe provider-shaped opaque media without interpreting its bytes.

use serde_json::Value;

use crate::{InputFormat, fit::TokenCount, report::PassthroughMedia};

pub fn audio_passthrough(body: &Value, format: InputFormat) -> Vec<PassthroughMedia> {
    let key = match format {
        InputFormat::Json => "contents",
        InputFormat::AnthropicJson => "messages",
        InputFormat::OpenAiJson if body["messages"].is_array() => "messages",
        InputFormat::OpenAiJson => "input",
        _ => return Vec::new(),
    };
    audio_passthrough_in(body, format, key)
}

/// Use the known OpenAI protocol rather than inferring it from other envelope fields.
pub fn openai_audio_passthrough(body: &Value, responses: bool) -> Vec<PassthroughMedia> {
    let key = if responses { "input" } else { "messages" };
    audio_passthrough_in(body, InputFormat::OpenAiJson, key)
}

fn audio_passthrough_in(body: &Value, format: InputFormat, key: &str) -> Vec<PassthroughMedia> {
    let mut audio = Vec::new();
    let mut record = |path| {
        audio.push(PassthroughMedia {
            kind: "audio".into(),
            path,
            token_count: TokenCount::unavailable(),
        });
    };
    if format == InputFormat::Json {
        // Gemini REST supports both inline audio and file references. Do not read either.
        for (index, turn) in array(&body[key]).iter().enumerate() {
            for (part_index, part) in array(&turn["parts"]).iter().enumerate() {
                if ["inlineData", "fileData", "inline_data", "file_data"]
                    .iter()
                    .any(|key| {
                        let data = &part[*key];
                        ["mimeType", "mime_type"].iter().any(|key| {
                            data[*key].as_str().is_some_and(|mime| {
                                mime.get(..6)
                                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case("audio/"))
                            })
                        })
                    })
                {
                    record(format!("/contents/{index}/parts/{part_index}"));
                }
            }
        }
        return audio;
    }
    for (index, item) in array(&body[key]).iter().enumerate() {
        if format == InputFormat::OpenAiJson
            && key == "messages"
            && item["role"] == "assistant"
            && item["audio"].is_object()
        {
            record(format!("/messages/{index}/audio"));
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
            if audio_part(part) {
                record(format!("/{key}/{index}/{field}/{part_index}"));
            } else if format == InputFormat::AnthropicJson && part["type"] == "tool_result" {
                for (nested, child) in array(&part["content"]).iter().enumerate() {
                    if audio_part(child) {
                        record(format!(
                            "/{key}/{index}/{field}/{part_index}/content/{nested}"
                        ));
                    }
                }
            }
        }
    }
    audio
}

fn array(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

fn audio_part(value: &Value) -> bool {
    matches!(value["type"].as_str(), Some("input_audio" | "audio"))
}
