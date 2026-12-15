//! Explicit image preparation only touches direct image parts in the final user turn.
#[cfg(feature = "image-resize")]
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::Value;

const INVALID: &str = "unsupported or ambiguous image request";

pub(super) fn prepare(
    request: &mut Value,
    provider: &str,
    _max_edge: u32,
) -> Result<usize, &'static str> {
    let (key, content) = match provider {
        "openai" if request.get("input").is_some() => ("input", "content"),
        "openai" | "anthropic" => ("messages", "content"),
        "gemini" => ("contents", "parts"),
        _ => return Err(INVALID),
    };
    if ["input", "messages", "contents"]
        .iter()
        .any(|&k| k != key && request.get(k).is_some())
    {
        return Err(INVALID);
    }
    let turn = request
        .get_mut(key)
        .and_then(Value::as_array_mut)
        .and_then(|turns| turns.last_mut())
        .ok_or(INVALID)?;
    if turn["role"] != "user"
        || turn
            .get("type")
            .is_some_and(|t| key != "input" || t != "message")
    {
        return Ok(0);
    }
    if !only(turn, &["role", "type", "name", content]) || turn[content].is_string() {
        return Ok(0);
    }
    let parts = turn[content].as_array_mut().ok_or(INVALID)?;
    // Do not change a signed turn, including its otherwise ordinary sibling parts.
    if parts.iter().any(|part| {
        [
            "thought",
            "thoughtSignature",
            "thought_signature",
            "signature",
        ]
        .iter()
        .any(|&k| part.get(k).is_some())
    }) {
        return Ok(0);
    }

    // Stage edits so an invalid later image cannot leave a partially changed request.
    let mut edits = Vec::new();
    let mut remaining = 8_u8;
    let mut count_candidate = || {
        remaining = remaining
            .checked_sub(1)
            .ok_or("at most 8 images per request")?;
        Ok::<_, &'static str>(())
    };
    for part in parts {
        match provider {
            "openai" => {
                let image = match (key, part["type"].as_str()) {
                    ("messages", Some("image_url"))
                        if only(part, &["type", "image_url"])
                            && only(&part["image_url"], &["url", "detail"])
                            && present(&part["image_url"]["url"]) =>
                    {
                        &mut part["image_url"]
                    }
                    ("input", Some("input_image"))
                        if only(part, &["type", "image_url", "file_id", "detail"])
                            && matches!((part.get("image_url"), part.get("file_id")), (Some(v), None) | (None, Some(v)) if present(v)) =>
                    {
                        part
                    }
                    (_, Some("image_url" | "input_image")) => return Err(INVALID),
                    _ => continue,
                };
                count_candidate()?;
                match image.get("detail") {
                    Some(v) if v == "low" => continue,
                    Some(v) if !matches!(v.as_str(), Some("auto" | "high" | "original")) => {
                        return Err(INVALID);
                    }
                    _ => edits.push((image, "detail", "low".to_owned())),
                }
            }
            #[cfg(feature = "image-resize")]
            "anthropic" if part["type"] == "image" => {
                if !only(part, &["type", "source"])
                    || part["source"]["type"] != "base64"
                    || !only(&part["source"], &["type", "media_type", "data"])
                {
                    return Err(INVALID);
                }
                count_candidate()?;
                if let Some(data) = resize(&part["source"], "media_type", _max_edge)? {
                    edits.push((&mut part["source"], "data", data));
                }
            }
            #[cfg(feature = "image-resize")]
            "gemini" => {
                let (inline, mime) = if part.get("inlineData").is_some() {
                    ("inlineData", "mimeType")
                } else if part.get("inline_data").is_some() {
                    ("inline_data", "mime_type")
                } else {
                    continue;
                };
                if !only(part, &[inline]) || !only(&part[inline], &[mime, "data"]) {
                    return Err(INVALID);
                }
                if !part[inline][mime]
                    .as_str()
                    .ok_or(INVALID)?
                    .starts_with("image/")
                {
                    continue;
                }
                count_candidate()?;
                if let Some(data) = resize(&part[inline], mime, _max_edge)? {
                    edits.push((&mut part[inline], "data", data));
                }
            }
            _ => {}
        }
    }
    let count = edits.len();
    for (object, key, value) in edits {
        object[key] = Value::String(value);
    }
    Ok(count)
}

fn only(value: &Value, fields: &[&str]) -> bool {
    value
        .as_object()
        .is_some_and(|map| map.keys().all(|key| fields.contains(&key.as_str())))
}

fn present(value: &Value) -> bool {
    value.as_str().is_some_and(|value| !value.trim().is_empty())
}

#[cfg(feature = "image-resize")]
fn resize(blob: &Value, mime: &str, max_edge: u32) -> Result<Option<String>, &'static str> {
    let mime = blob[mime].as_str().ok_or(INVALID)?;
    let data = blob["data"].as_str().ok_or(INVALID)?;
    if data.len() > 16_777_216_usize.div_ceil(3) * 4 {
        return Err("encoded image exceeds size limit");
    }
    let bytes = STANDARD.decode(data).map_err(|_| "invalid base64 image")?;
    Ok(tokenfold_image::downscale(&bytes, mime, max_edge)?.map(|output| STANDARD.encode(output)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn openai_changes_only_detail_without_decoding_or_reading_history() {
        let image = json!({"type":"image_url","image_url":{"url":"data:image/png;base64,not-decoded","detail":"high"}});
        let mut chat = json!({"messages":[
            {"role":"user","content":[image]},
            {"role":"assistant","content":"prior"},
            {"role":"user","content":[image]}
        ]});
        let mut expected = chat.clone();
        expected["messages"][2]["content"][0]["image_url"]["detail"] = json!("low");
        assert_eq!(prepare(&mut chat, "openai", 32), Ok(1));
        assert_eq!(chat, expected);
        assert_eq!(prepare(&mut chat, "openai", 32), Ok(0));
        let mut responses = json!({"input":[{"type":"message","role":"user","content":[
            {"type":"input_image","file_id":"file-A"},
            {"type":"input_image","image_url":"https://example.invalid/image.png"}]}]});
        assert_eq!(prepare(&mut responses, "openai", 32), Ok(2));
        assert_eq!(responses["input"][0]["content"][0]["detail"], "low");
        assert_eq!(responses["input"][0]["content"][1]["detail"], "low");
    }

    #[test]
    fn invalid_or_excess_images_do_not_commit_prior_edits() {
        let image = json!({"type":"input_image","file_id":"file-A"});
        for parts in [
            vec![
                image.clone(),
                json!({"type":"input_image","file_id":"A","image_url":"B"}),
            ],
            vec![image; 9],
        ] {
            let mut request = json!({"input":[{"role":"user","content":parts}]});
            let before = request.clone();
            assert!(prepare(&mut request, "openai", 32).is_err());
            assert_eq!(request, before);
        }
    }

    #[cfg(feature = "image-resize")]
    #[test]
    fn opaque_non_user_tool_and_signed_parts_are_not_decoded() {
        let blob = json!({"inlineData":{"mimeType":"image/png","data":"!"}});
        for turn in [
            json!({"role":"model","parts":[blob]}),
            json!({"role":"user","parts":[{"text":"signed","thoughtSignature":"opaque"},blob]}),
            json!({"role":"user","parts":[{"functionResponse":{"parts":[blob]}}]}),
            json!({"role":"user","parts":[{"inlineData":{"mimeType":"application/pdf","data":"!"}}]}),
        ] {
            let mut request = json!({"contents":[turn]});
            let before = request.clone();
            assert_eq!(prepare(&mut request, "gemini", 32), Ok(0));
            assert_eq!(request, before);
        }
        let mut request = json!({"contents":[{"role":"user","parts":[blob]}]});
        assert!(prepare(&mut request, "gemini", 32).is_err());
    }

    #[cfg(feature = "image-resize")]
    #[test]
    fn inline_images_resize_without_touching_documents() {
        // Solid 128x128 RGB PNG.
        const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAIAAAACACAIAAABMXPacAAAA+UlEQVR4nO3RQQkAMAzAwIqoiPlXOBl95CACAjf7VofN+UE8AADaAQDQDgCAdgAAtAMAoB0AAO0AAGgHAEA7AADaAQDQDgCAdgAAtAMAoB0AAO0AAGgHAEA7AADaAQDQDgCAdgAAtAMAoB0AAO0AAGgHAEA7AADaAQDQDgCAdgAAtAMAoB0AAO0AAGgHAEA7AADaAQDQDgCAdgAAtAMAoB0AAO0AAGgHAEA7AADaAQDQDgCAdgAAtAMAoB0AAO0AAGgHAEA7AADaAQDQDgCAdgAAtAMAoB0AAO0AAGgHAEA7AADaAQDQDgCAdgAAtAMAoB0AAO0AAGj3AZIfAS38pHLOAAAAAElFTkSuQmCC";
        let document = json!({"type":"document","source":{"type":"base64","media_type":"application/pdf","data":"!"}});
        let mut messages = json!({"messages":[{"role":"user","content":[document,
            {"type":"image","source":{"type":"base64","media_type":"image/png","data":PNG}}]}]});
        assert_eq!(prepare(&mut messages, "anthropic", 16), Ok(1));
        assert_eq!(messages["messages"][0]["content"][0], document);
        let data = &messages["messages"][0]["content"][1]["source"]["data"];
        assert_ne!(data, PNG);
        let mut gemini = json!({"contents":[{"role":"user","parts":[
            {"inlineData":{"mimeType":"image/png","data":PNG}},
            {"inline_data":{"mime_type":"image/png","data":PNG}}]}]});
        assert_eq!(prepare(&mut gemini, "gemini", 16), Ok(2));
        assert_eq!(
            &gemini["contents"][0]["parts"][0]["inlineData"]["data"],
            data
        );
        assert_eq!(
            &gemini["contents"][0]["parts"][1]["inline_data"]["data"],
            data
        );
    }
}
