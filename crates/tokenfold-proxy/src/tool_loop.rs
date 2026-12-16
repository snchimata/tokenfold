//! Only complete, retrieval-only turns may be hidden from the client.
use std::collections::BTreeMap;

use serde_json::{Value, json, value::RawValue};
use tokenfold_adapters::{AdapterFormat, tools::RETRIEVE_TOOL_NAME};
use tokenfold_core::safety::parse_unambiguous_json;

const MAX_BODY: usize = 8 * 1024 * 1024;
const MAX_CALLS: usize = 8;

fn only(value: &Value, fields: &[&str]) -> Option<()> {
    value
        .as_object()?
        .keys()
        .all(|key| fields.contains(&key.as_str()))
        .then_some(())
}

fn calls(format: AdapterFormat, response: &Value) -> Option<&[Value]> {
    if !response["error"].is_null() || response.get("delta").is_some() {
        return None;
    }
    if ["choices", "content", "output"]
        .iter()
        .filter(|&&key| response.get(key).is_some())
        .count()
        != 1
    {
        return None;
    }
    let items = match format {
        AdapterFormat::OpenAiChat => {
            let [choice] = response["choices"].as_array()?.as_slice() else {
                return None;
            };
            let msg = &choice["message"];
            only(
                msg,
                &["role", "content", "tool_calls", "refusal", "annotations"],
            )?;
            if response
                .get("object")
                .is_some_and(|v| v != "chat.completion")
                || choice["finish_reason"] != "tool_calls"
                || choice.get("delta").is_some()
                || choice.get("index").is_some_and(|v| v != 0)
                || msg["role"] != "assistant"
                || !msg["refusal"].is_null()
                || msg
                    .get("annotations")
                    .is_some_and(|a| a.as_array().is_none_or(|v| !v.is_empty()))
                || !(msg["content"].is_null() || msg["content"] == "")
            {
                return None;
            }
            &msg["tool_calls"]
        }
        AdapterFormat::OpenAiResponses
            if response["status"] == "completed"
                && response.get("object").is_none_or(|v| v == "response")
                && response["incomplete_details"].is_null() =>
        {
            &response["output"]
        }
        AdapterFormat::AnthropicMessages
            if response["role"] == "assistant"
                && response.get("type").is_none_or(|v| v == "message")
                && response["stop_reason"] == "tool_use" =>
        {
            &response["content"]
        }
        _ => return None,
    };
    let list = items.as_array()?;
    (1..=MAX_CALLS).contains(&list.len()).then_some(list)
}

fn arguments(format: AdapterFormat, call: &Value) -> Option<Value> {
    let function = match format {
        AdapterFormat::OpenAiChat if call["type"] == "function" => {
            only(call, &["type", "id", "function"])?;
            only(&call["function"], &["name", "arguments"])?;
            &call["function"]
        }
        AdapterFormat::OpenAiResponses
            if call["type"] == "function_call"
                && call.get("status").is_none_or(|s| s == "completed") =>
        {
            only(
                call,
                &["type", "id", "call_id", "name", "arguments", "status"],
            )?;
            call
        }
        AdapterFormat::AnthropicMessages if call["type"] == "tool_use" => {
            only(call, &["type", "id", "name", "input"])?;
            call
        }
        _ => return None,
    };
    if function["name"] != RETRIEVE_TOOL_NAME {
        return None;
    }
    let args = if format == AdapterFormat::AnthropicMessages {
        function["input"].clone()
    } else {
        let parsed = parse_unambiguous_json(function["arguments"].as_str()?.as_bytes()).ok()?;
        parsed.get("query")?;
        parsed
    };
    only(&args, &["ref", "query"])?;
    if args["ref"].as_str()?.trim().is_empty()
        || !(args["query"].is_null() || args["query"].is_string())
    {
        return None;
    }
    let reference = args["ref"].as_str()?.trim();
    if reference.starts_with('{') {
        let value = parse_unambiguous_json(reference.as_bytes()).ok()?;
        let marker = value.get("$tf_ref").unwrap_or(&value);
        if (value.get("$tf_ref").is_some() && value.get("hash").is_some())
            || ["namespace", "alg"]
                .iter()
                .any(|&key| marker.get(key).is_some_and(|v| !v.is_string()))
        {
            return None;
        }
        marker["hash"].as_str()?;
    } else if reference.contains("tokenfold:retrieve")
        && !(reference.starts_with("[tokenfold:retrieve ") && reference.ends_with(']'))
    {
        return None;
    }
    Some(args)
}

pub(crate) fn followup(
    format: AdapterFormat,
    request: &[u8],
    response: &[u8],
    mut resolve: impl FnMut(&str, Option<&str>) -> Option<String>,
) -> Option<Vec<u8>> {
    if request.len() > MAX_BODY || response.len() > 1024 * 1024 {
        return None;
    }
    let response = parse_unambiguous_json(response).ok()?;
    let calls = calls(format, &response)?;
    let wire = parse_unambiguous_json(request).ok()?;
    if wire.get("stream").is_some_and(|v| v != false)
        || wire.get("n").is_some_and(|v| v != 1)
        || wire.get("background").is_some_and(|v| v != false)
        || !wire["conversation"].is_null()
    {
        return None;
    }
    let responses = format == AdapterFormat::OpenAiResponses;
    let key = if responses { "input" } else { "messages" };
    let history = wire[key].as_array()?;
    if history.is_empty() {
        return None;
    }

    // Validate the entire batch before touching the store, including ids from earlier hops.
    let mut ids = Vec::new();
    let mut batch = Vec::new();
    for call in calls {
        let id = call[if responses { "call_id" } else { "id" }].as_str()?;
        for value in std::iter::once(id).chain(if responses && call.get("id").is_some() {
            Some(call["id"].as_str()?)
        } else {
            None
        }) {
            if value.is_empty()
                || value.len() > 256
                || !value.bytes().all(|b| b.is_ascii_graphic())
                || ids.contains(&value)
            {
                return None;
            }
            ids.push(value);
        }
        batch.push((id, arguments(format, call)?));
    }
    let seen = |v: &Value| v.as_str().is_some_and(|s| ids.contains(&s));
    let blocks = if format == AdapterFormat::OpenAiChat {
        "tool_calls"
    } else {
        "content"
    };
    if history.iter().any(|item| {
        seen(&item["id"])
            || seen(&item["call_id"])
            || seen(&item["tool_call_id"])
            || item[blocks].as_array().is_some_and(|parts| {
                parts
                    .iter()
                    .any(|part| seen(&part["id"]) || seen(&part["tool_use_id"]))
            })
    }) {
        return None;
    }
    let mut results = Vec::new();
    let mut remaining = MAX_BODY - request.len();
    for (id, args) in batch {
        let content = resolve(args["ref"].as_str()?, args["query"].as_str())?;
        remaining = remaining.checked_sub(content.len())?;
        results.push(match format {
            AdapterFormat::OpenAiChat => json!({"role":"tool","tool_call_id":id,"content":content}),
            AdapterFormat::OpenAiResponses => {
                json!({"type":"function_call_output","call_id":id,"output":content})
            }
            AdapterFormat::AnthropicMessages => {
                json!({"type":"tool_result","tool_use_id":id,"content":content})
            }
            _ => return None,
        });
    }
    // Append at the borrowed closing bracket; never normalize existing request bytes.
    let fields: BTreeMap<String, &RawValue> = serde_json::from_slice(request).ok()?;
    let array = fields.get(key)?.get();
    let end = array.as_ptr().addr().checked_sub(request.as_ptr().addr())? + array.len() - 1;
    if request.get(end) != Some(&b']') {
        return None;
    }
    let mut body = request[..end].to_vec();
    let mut append = |item: &Value| {
        body.push(b',');
        serde_json::to_writer(&mut body, item).ok()?;
        (body.len() <= MAX_BODY - (request.len() - end)).then_some(())
    };
    match format {
        AdapterFormat::OpenAiChat => append(&response["choices"][0]["message"])?,
        AdapterFormat::OpenAiResponses => {
            for call in calls {
                append(call)?;
            }
        }
        AdapterFormat::AnthropicMessages => {
            append(&json!({"role":"assistant","content":calls}))?;
            append(&json!({"role":"user","content":results}))?;
        }
        _ => return None,
    }
    if format != AdapterFormat::AnthropicMessages {
        for result in results {
            append(&result)?;
        }
    }
    body.extend_from_slice(&request[end..]);
    Some(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use AdapterFormat::{AnthropicMessages, OpenAiChat, OpenAiResponses};

    const REQUEST: &[u8] = br#"{"messages":[ {"role":"user","content":"hi"}  ], "opaque":1.00e+2}"#;
    fn chat() -> Value {
        json!({"choices":[{"index":0,"finish_reason":"tool_calls","message":{"role":"assistant","content":null,"tool_calls":[
            {"type":"function","id":"a","function":{"name":RETRIEVE_TOOL_NAME,"arguments":r#"{"ref":"one","query":null}"#}}
        ]}}]})
    }

    #[test]
    fn replay_links_all_results_and_preserves_request_bytes() {
        let mut response = chat();
        let calls = response["choices"][0]["message"]["tool_calls"]
            .as_array_mut()
            .unwrap();
        let mut second = calls[0].clone();
        second["id"] = json!("b");
        second["function"]["arguments"] = json!(r#"{"ref":"two","query":"needle"}"#);
        calls.push(second);
        let bytes = serde_json::to_vec(&response).unwrap();
        let next = followup(OpenAiChat, REQUEST, &bytes, |key, query| {
            Some(format!("{}:{}", key, query.unwrap_or("")))
        })
        .unwrap();
        assert!(next.starts_with(br#"{"messages":[ {"role":"user","content":"hi"}  ,"#));
        assert!(next.ends_with(br#"], "opaque":1.00e+2}"#));
        let value = parse_unambiguous_json(&next).unwrap();
        let msgs = &value["messages"];
        assert_eq!(
            msgs[1]["tool_calls"],
            response["choices"][0]["message"]["tool_calls"]
        );
        assert_eq!(
            msgs[2],
            json!({"role":"tool","tool_call_id":"a","content":"one:"})
        );
        assert_eq!(
            msgs[3],
            json!({"role":"tool","tool_call_id":"b","content":"two:needle"})
        );
        assert!(followup(OpenAiChat, &next, &bytes, |_, _| panic!("reused id")).is_none());
    }

    #[test]
    fn native_responses_and_anthropic_pairs() {
        let item = json!({"type":"function_call","call_id":"c","id":"fc_1","name":RETRIEVE_TOOL_NAME,"arguments":r#"{"ref":"one","query":null}"#,"status":"completed"});
        let response = json!({"status":"completed","output":[item]});
        let next = followup(
            OpenAiResponses,
            br#"{"input":[{"role":"user","content":"hi"}]}"#,
            response.to_string().as_bytes(),
            |_, _| Some("ok".into()),
        )
        .unwrap();
        let value = parse_unambiguous_json(&next).unwrap();
        assert_eq!(value["input"][1], item);
        assert_eq!(
            value["input"][2],
            json!({"type":"function_call_output","call_id":"c","output":"ok"})
        );
        let response = json!({"type":"message","role":"assistant","stop_reason":"tool_use","content":[{"type":"tool_use","id":"d","name":RETRIEVE_TOOL_NAME,"input":{"ref":"one"}}]});
        let next = followup(
            AnthropicMessages,
            REQUEST,
            response.to_string().as_bytes(),
            |_, _| Some("ok".into()),
        )
        .unwrap();
        let value = parse_unambiguous_json(&next).unwrap();
        assert_eq!(value["messages"][1]["content"], response["content"]);
        assert_eq!(
            value["messages"][2],
            json!({"role":"user","content":[{"type":"tool_result","tool_use_id":"d","content":"ok"}]})
        );
    }

    #[test]
    fn ambiguous_or_mixed_batches_never_read_the_store() {
        let reject = |req: &[u8], resp: &[u8]| {
            assert!(followup(OpenAiChat, req, resp, |_, _| panic!("unexpected lookup")).is_none())
        };
        let bytes = chat().to_string();
        reject(br#"{"messages":[{}],"stream":true}"#, bytes.as_bytes());
        reject(
            REQUEST,
            bytes
                .replace(r#""index":0"#, r#""index":1,"index":0"#)
                .as_bytes(),
        );
        let mut multiple = chat();
        multiple["choices"]
            .as_array_mut()
            .unwrap()
            .push(chat()["choices"][0].clone());
        reject(REQUEST, multiple.to_string().as_bytes());
        for (id, name, args) in [
            ("a", RETRIEVE_TOOL_NAME, r#"{"ref":"x","query":null}"#),
            ("b", "other", r#"{"ref":"x","query":null}"#),
            (
                "b",
                RETRIEVE_TOOL_NAME,
                r#"{"ref":"x","ref":"y","query":null}"#,
            ),
            ("b", RETRIEVE_TOOL_NAME, r#"{"ref":"x","query":true}"#),
            (
                "b",
                RETRIEVE_TOOL_NAME,
                r#"{"ref":"x","query":null,"namespace":"other"}"#,
            ),
        ] {
            let mut response = chat();
            response["choices"][0]["message"]["tool_calls"]
                .as_array_mut()
                .unwrap()
                .push(json!({"type":"function","id":id,"function":{"name":name,"arguments":args}}));
            reject(REQUEST, response.to_string().as_bytes());
        }
        assert!(followup(OpenAiChat, REQUEST, bytes.as_bytes(), |_, _| None).is_none());
        assert!(
            followup(OpenAiChat, REQUEST, bytes.as_bytes(), |_, _| Some(
                "x".repeat(MAX_BODY)
            ))
            .is_none()
        );
    }
}
