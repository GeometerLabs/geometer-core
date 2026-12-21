//! Anthropic Messages (`POST /v1/messages`) and Google Gemini (`POST /v1beta/models/{model}:generateContent`,
//! `:streamGenerateContent`) answered by the same stand-in as the OpenAI shapes (real-agents slice 6, ADR-0050 (e)).
//! The request is translated to the chat request the stand-in answers ([`super::respond`]); the answer is put back in
//! the API's own shape, whole or as its stream events. It is a stand-in, not Claude or Gemini: an answer made from a
//! declared shape carries `geometer_fill`, and nothing here reaches a provider.

use super::*;

fn blocks_text(c: &J) -> String {
    match c {
        J::String(s) => s.clone(),
        J::Array(parts) => parts.iter().filter_map(|p| p["text"].as_str()).collect::<Vec<_>>().join(""),
        _ => String::new(),
    }
}

// ---------------------------------------------------------------- Anthropic Messages

/// A Messages request as the chat request the stand-in answers: `system` (text or blocks, `cache_control` ignored)
/// a system message; `tool_use` blocks an assistant tool call and `tool_result` blocks a tool message (the pairing
/// is by `tool_use_id`, kept as the call id); `input_schema` tools the chat tool shape; a forced tool or an output
/// format a `response_format`.
pub(super) fn anthropic_to_chat(body: &J) -> J {
    let mut messages = vec![];
    let sys = blocks_text(&body["system"]);
    if !sys.is_empty() {
        messages.push(json!({"role": "system", "content": sys}));
    }
    for m in body["messages"].as_array().into_iter().flatten() {
        let role = m["role"].as_str().unwrap_or("user");
        let blocks = match &m["content"] {
            J::String(s) => vec![json!({"type": "text", "text": s})],
            J::Array(a) => a.clone(),
            _ => vec![],
        };
        let mut text = String::new();
        let mut calls = vec![];
        let mut results = vec![];
        for b in &blocks {
            match b["type"].as_str() {
                Some("text") => text.push_str(b["text"].as_str().unwrap_or("")),
                Some("tool_use") => calls.push(json!({"id": b["id"], "type": "function",
                    "function": {"name": b["name"], "arguments": b["input"].to_string()}})),
                Some("tool_result") => {
                    let mut c = blocks_text(&b["content"]);
                    if b["is_error"] == true && !c.contains("\"error\"") {
                        c = json!({"error": c}).to_string();
                    }
                    results.push(json!({"role": "tool", "tool_call_id": b["tool_use_id"], "content": c}));
                }
                _ => {}
            }
        }
        // Claude Code puts `system` messages inside `messages` (`<total_tokens>...</total_tokens>`, `[Tool use interrupted]`):
        // a note after a tool result is not a new turn.
        if role == "system" {
            let note = text.trim();
            if messages.last().is_some_and(|l| l["role"] == "tool") || (note.starts_with('<') && note.ends_with('>')) {
                continue;
            }
        }
        if role == "assistant" {
            if !calls.is_empty() {
                messages
                    .push(json!({"role": "assistant", "content": if text.is_empty() { J::Null } else { json!(text) },
                    "tool_calls": calls}));
            } else {
                messages.push(json!({"role": "assistant", "content": text}));
            }
        } else {
            // Claude Code adds `<system-reminder>` blocks beside a tool's result; they are not a new user turn.
            let text = if results.is_empty() { text } else { without_reminders(&text) };
            messages.extend(results);
            if !text.trim().is_empty() || messages.last().is_none_or(|l| l["role"] != "tool") {
                messages.push(json!({"role": "user", "content": text}));
            }
        }
    }
    let mut out = json!({"model": body["model"], "messages": messages, "stream": body["stream"]});
    let tools: Vec<J> = body["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|t| t["name"].is_string() && t["input_schema"].is_object())
        .map(|t| json!({"type": "function", "function": {"name": t["name"], "description": t["description"], "parameters": t["input_schema"]}}))
        .collect();
    if !tools.is_empty() {
        out["tools"] = J::Array(tools);
    }
    let fmt = if body["output_config"]["format"].is_object() {
        &body["output_config"]["format"]
    } else {
        &body["output_format"]
    };
    if fmt["type"] == "json_schema" {
        out["response_format"] =
            json!({"type": "json_schema", "json_schema": {"name": "output", "schema": fmt["schema"]}});
    }
    out
}

/// The text without its `<system-reminder>...</system-reminder>` spans.
fn without_reminders(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(i) = rest.find("<system-reminder>") {
        out.push_str(&rest[..i]);
        match rest[i..].find("</system-reminder>") {
            Some(j) => rest = &rest[i + j + "</system-reminder>".len()..],
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

fn stop_reason(finish: &str) -> &'static str {
    match finish {
        "tool_calls" => "tool_use",
        "length" => "max_tokens",
        _ => "end_turn",
    }
}

pub(super) fn anthropic_reply(req: &Request) -> Reply {
    let Ok(body) = serde_json::from_slice::<J>(&req.body) else {
        return Reply::Whole(json_response(
            400,
            &json!({"type": "error", "error": {"type": "invalid_request_error", "message": "invalid JSON"}}),
        ));
    };
    if !body["messages"].is_array() || !body["max_tokens"].is_number() {
        return Reply::Whole(json_response(
            400,
            &json!({"type": "error", "error": {"type": "invalid_request_error",
                "message": "messages and max_tokens are required"}}),
        ));
    }
    let chat = anthropic_to_chat(&body);
    let (mut message, mut finish) = respond(&chat);
    // A forced tool (the AI SDK's object mode, `tool_choice: {type: tool, name}`) is answered with that call.
    if body["tool_choice"]["type"] == "tool"
        && let Some(name) = body["tool_choice"]["name"].as_str()
        && chat["messages"].as_array().and_then(|m| m.last()).is_none_or(|l| l["role"] != "tool")
        && let Some(t) = chat["tools"].as_array().into_iter().flatten().find(|t| t["function"]["name"] == name)
    {
        let args = example_args(&t["function"]["parameters"], name);
        message = json!({"role": "assistant", "content": null, "tool_calls": [{"id": "call_forced_1", "type": "function",
            "function": {"name": name, "arguments": args.to_string()}}]});
        finish = "tool_calls";
    }
    let fill = shaped(&chat)
        .filter(|(v, _)| message["content"].as_str() == Some(v.to_string().as_str()))
        .map(|(_, src)| src.as_str());
    let id = format!("msg_{}", &geo_contracts::Digest::of(&req.body).hex()[..16]);
    let model = body["model"].as_str().unwrap_or("scripted").to_string();
    let mut content = vec![];
    if let Some(t) = message["content"].as_str().filter(|t| !t.is_empty()) {
        content.push(json!({"type": "text", "text": t}));
    }
    for c in message["tool_calls"].as_array().cloned().unwrap_or_default() {
        let input: J =
            c["function"]["arguments"].as_str().and_then(|a| serde_json::from_str(a).ok()).unwrap_or(json!({}));
        content.push(json!({"type": "tool_use", "id": c["id"], "name": c["function"]["name"], "input": input}));
    }
    let usage = json!({"input_tokens": 0, "output_tokens": 0});
    let mut whole = json!({"id": id, "type": "message", "role": "assistant", "model": model, "content": content,
        "stop_reason": stop_reason(finish), "stop_sequence": null, "usage": usage});
    if let Some(src) = fill {
        whole["geometer_fill"] = json!({"kind": "synthetic", "shape_from": src});
    }
    if body["stream"] != true {
        return Reply::Whole(json_response(200, &whole));
    }
    let mut start = whole.clone();
    start["content"] = json!([]);
    start["stop_reason"] = J::Null;
    let mut events = vec![json!({"type": "message_start", "message": start}), json!({"type": "ping"})];
    for (i, b) in whole["content"].as_array().cloned().unwrap_or_default().iter().enumerate() {
        if b["type"] == "text" {
            events.push(
                json!({"type": "content_block_start", "index": i, "content_block": {"type": "text", "text": ""}}),
            );
            for d in b["text"].as_str().unwrap_or("").split_inclusive(' ') {
                events.push(
                    json!({"type": "content_block_delta", "index": i, "delta": {"type": "text_delta", "text": d}}),
                );
            }
        } else {
            events.push(json!({"type": "content_block_start", "index": i,
                "content_block": {"type": "tool_use", "id": b["id"], "name": b["name"], "input": {}}}));
            events.push(json!({"type": "content_block_delta", "index": i,
                "delta": {"type": "input_json_delta", "partial_json": b["input"].to_string()}}));
        }
        events.push(json!({"type": "content_block_stop", "index": i}));
    }
    events.push(json!({"type": "message_delta", "delta": {"stop_reason": stop_reason(finish), "stop_sequence": null},
        "usage": {"output_tokens": 0}}));
    events.push(json!({"type": "message_stop"}));
    Reply::Stream(events)
}

// ---------------------------------------------------------------- Gemini generateContent

/// `OBJECT`/`STRING` (Gemini's schema dialect) as the lower-case JSON Schema the shape filler reads.
fn lower_types(v: &J) -> J {
    match v {
        J::Object(m) => J::Object(
            m.iter()
                .map(|(k, x)| {
                    let x = match (k.as_str(), x) {
                        ("type", J::String(t)) => J::String(t.to_ascii_lowercase()),
                        _ => lower_types(x),
                    };
                    (k.clone(), x)
                })
                .collect(),
        ),
        J::Array(a) => J::Array(a.iter().map(lower_types).collect()),
        o => o.clone(),
    }
}

/// A Gemini request as a chat request. Gemini names no call ids: a call is `call_<name>_<n>` and a
/// `functionResponse` takes the id of the earlier call of the same name that has no answer yet.
pub(super) fn gemini_to_chat(body: &J, model: &str) -> J {
    let mut messages = vec![];
    let sys_in =
        if body["systemInstruction"].is_object() { &body["systemInstruction"] } else { &body["system_instruction"] };
    let sys = blocks_text(&sys_in["parts"]);
    if !sys.is_empty() {
        messages.push(json!({"role": "system", "content": sys}));
    }
    let mut open: Vec<(String, String)> = vec![]; // (name, id) of calls without a response yet
    let mut n = 0;
    for c in body["contents"].as_array().into_iter().flatten() {
        let parts = c["parts"].as_array().cloned().unwrap_or_default();
        let mut text = String::new();
        let mut calls = vec![];
        let mut results = vec![];
        for p in &parts {
            if let Some(t) = p["text"].as_str() {
                text.push_str(t);
            } else if p["functionCall"].is_object() {
                n += 1;
                let name = p["functionCall"]["name"].as_str().unwrap_or("").to_string();
                let id = format!("call_{name}_{n}");
                open.push((name.clone(), id.clone()));
                calls.push(json!({"id": id, "type": "function",
                    "function": {"name": name, "arguments": p["functionCall"]["args"].to_string()}}));
            } else if p["functionResponse"].is_object() {
                let name = p["functionResponse"]["name"].as_str().unwrap_or("");
                let id = open
                    .iter()
                    .position(|(n, _)| n == name)
                    .map(|i| open.remove(i).1)
                    .unwrap_or_else(|| format!("call_{name}_0"));
                results.push(json!({"role": "tool", "tool_call_id": id, "content": p["functionResponse"]["response"].to_string()}));
            }
        }
        if c["role"] == "model" {
            let content = if text.is_empty() { J::Null } else { json!(text) };
            if calls.is_empty() {
                messages.push(json!({"role": "assistant", "content": content}));
            } else {
                messages.push(json!({"role": "assistant", "content": content, "tool_calls": calls}));
            }
        } else {
            messages.extend(results);
            if !text.is_empty() {
                messages.push(json!({"role": "user", "content": text}));
            }
        }
    }
    let mut out = json!({"model": model, "messages": messages});
    let tools: Vec<J> = body["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|t| t["functionDeclarations"].as_array().cloned().unwrap_or_default())
        .filter(|f| f["name"].is_string())
        .map(|f| {
            // The schema is `parametersJsonSchema` on the wire; the Python SDK (Google ADK) sends the snake_case name.
            let params = [&f["parametersJsonSchema"], &f["parameters_json_schema"]]
                .into_iter()
                .find(|p| p.is_object())
                .cloned()
                .unwrap_or_else(|| lower_types(&f["parameters"]));
            json!({"type": "function", "function": {"name": f["name"], "description": f["description"], "parameters": params}})
        })
        .collect();
    if !tools.is_empty() {
        out["tools"] = J::Array(tools);
    }
    let g = if body["generationConfig"].is_object() { &body["generationConfig"] } else { &body["generation_config"] };
    let schema = if g["responseJsonSchema"].is_object() {
        g["responseJsonSchema"].clone()
    } else {
        lower_types(&g["responseSchema"])
    };
    if schema.is_object() {
        out["response_format"] = json!({"type": "json_schema", "json_schema": {"name": "output", "schema": schema}});
    } else if g["responseMimeType"] == "application/json" {
        out["response_format"] = json!({"type": "json_object"});
    }
    out
}

/// The model named in `/v1beta/models/{model}:generateContent`.
fn gemini_model(path: &str) -> String {
    let p = path.split('?').next().unwrap_or("");
    let seg = p.rsplit('/').next().unwrap_or("");
    seg.split(':').next().unwrap_or("").to_string()
}

pub(super) fn is_gemini(path: &str) -> bool {
    let p = path.split('?').next().unwrap_or("");
    p.ends_with(":generateContent") || p.ends_with(":streamGenerateContent")
}

pub(super) fn gemini_reply(req: &Request) -> Reply {
    let Ok(body) = serde_json::from_slice::<J>(&req.body) else {
        return Reply::Whole(json_response(
            400,
            &json!({"error": {"code": 400, "message": "invalid JSON", "status": "INVALID_ARGUMENT"}}),
        ));
    };
    let model = gemini_model(&req.path);
    let streaming = req.path.split('?').next().unwrap_or("").ends_with(":streamGenerateContent");
    let chat = gemini_to_chat(&body, &model);
    let (message, finish) = respond(&chat);
    let fill = shaped(&chat)
        .filter(|(v, _)| message["content"].as_str() == Some(v.to_string().as_str()))
        .map(|(_, src)| src.as_str());
    let mut parts = vec![];
    if let Some(t) = message["content"].as_str().filter(|t| !t.is_empty()) {
        parts.push(json!({"text": t}));
    }
    for c in message["tool_calls"].as_array().cloned().unwrap_or_default() {
        let args: J =
            c["function"]["arguments"].as_str().and_then(|a| serde_json::from_str(a).ok()).unwrap_or(json!({}));
        parts.push(json!({"functionCall": {"name": c["function"]["name"], "args": args}}));
    }
    let finish_reason = if finish == "length" { "MAX_TOKENS" } else { "STOP" };
    let usage = json!({"promptTokenCount": 0, "candidatesTokenCount": 0, "totalTokenCount": 0});
    let rid = format!("resp_{}", &geo_contracts::Digest::of(&req.body).hex()[..16]);
    let chunk = |parts: Vec<J>, done: bool| {
        let mut cand = json!({"content": {"role": "model", "parts": parts}, "index": 0});
        if done {
            cand["finishReason"] = json!(finish_reason);
        }
        let mut c = json!({"candidates": [cand], "usageMetadata": usage, "modelVersion": model, "responseId": rid});
        if done && let Some(src) = fill {
            c["geometer_fill"] = json!({"kind": "synthetic", "shape_from": src});
        }
        c
    };
    if !streaming {
        return Reply::Whole(json_response(200, &chunk(parts, true)));
    }
    let mut events = vec![];
    for p in &parts {
        if let Some(t) = p["text"].as_str() {
            for d in t.split_inclusive(' ') {
                events.push(chunk(vec![json!({"text": d})], false));
            }
        } else {
            events.push(chunk(vec![p.clone()], false));
        }
    }
    events.push(chunk(vec![], true));
    Reply::Stream(events)
}

// ---------------------------------------------------------------- Amazon Bedrock Runtime Converse

/// Whether the path is Bedrock Runtime's `POST /model/{modelId}/converse` or `/converse-stream`. The model id is
/// percent-encoded in the path (`us.anthropic.claude-...:0` has a colon).
pub(super) fn is_bedrock(path: &str) -> bool {
    let p = path.split('?').next().unwrap_or("");
    p.starts_with("/model/") && (p.ends_with("/converse") || p.ends_with("/converse-stream"))
}

fn bedrock_model(path: &str) -> String {
    let p = path.split('?').next().unwrap_or("");
    let id = p.trim_start_matches("/model/").rsplit_once('/').map_or("", |x| x.0);
    percent_decode(id)
}

/// A Converse request as the chat request the stand-in answers: `system` blocks a system message, `toolUse` blocks an
/// assistant tool call, `toolResult` blocks a tool message (paired by `toolUseId`, a result with `status: error` an
/// error result), `toolConfig.tools[].toolSpec` the chat tool shape. Requests are signed with SigV4; the stand-in does
/// not check the signature.
pub(super) fn bedrock_to_chat(body: &J, model: &str) -> J {
    let mut messages = vec![];
    let sys = body["system"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|b| b["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    if !sys.is_empty() {
        messages.push(json!({"role": "system", "content": sys}));
    }
    for m in body["messages"].as_array().into_iter().flatten() {
        let mut text = String::new();
        let mut calls = vec![];
        let mut results = vec![];
        for b in m["content"].as_array().into_iter().flatten() {
            if let Some(t) = b["text"].as_str() {
                text.push_str(t);
            } else if b["toolUse"].is_object() {
                let u = &b["toolUse"];
                calls.push(json!({"id": u["toolUseId"], "type": "function",
                    "function": {"name": u["name"], "arguments": u["input"].to_string()}}));
            } else if b["toolResult"].is_object() {
                let r = &b["toolResult"];
                let mut c = r["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|x| x["text"].as_str().map_or_else(|| x["json"].to_string(), String::from))
                    .collect::<Vec<_>>()
                    .join("");
                if r["status"] == "error" && !c.contains("\"error\"") {
                    c = json!({"error": c}).to_string();
                }
                results.push(json!({"role": "tool", "tool_call_id": r["toolUseId"], "content": c}));
            }
        }
        if m["role"] == "assistant" {
            if calls.is_empty() {
                messages.push(json!({"role": "assistant", "content": text}));
            } else {
                messages
                    .push(json!({"role": "assistant", "content": if text.is_empty() { J::Null } else { json!(text) },
                    "tool_calls": calls}));
            }
        } else {
            messages.extend(results);
            if !text.is_empty() || messages.last().is_none_or(|l| l["role"] != "tool") {
                messages.push(json!({"role": "user", "content": text}));
            }
        }
    }
    let mut out = json!({"model": model, "messages": messages});
    let tools: Vec<J> = body["toolConfig"]["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|t| t["toolSpec"]["name"].is_string())
        .map(|t| {
            let s = &t["toolSpec"];
            json!({"type": "function", "function": {"name": s["name"], "description": s["description"],
                "parameters": s["inputSchema"]["json"]}})
        })
        .collect();
    if !tools.is_empty() {
        out["tools"] = J::Array(tools);
    }
    out
}

// The AWS event stream binary framing: total length, headers length, CRC32 of those 8 bytes, the headers, the payload,
// and a CRC32 of everything before it. botocore checks both checksums.

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for b in data {
        crc ^= u32::from(*b);
        for _ in 0..8 {
            crc = if crc & 1 == 1 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

fn event_frame(event_type: &str, payload: &J) -> Vec<u8> {
    let mut headers = vec![];
    for (name, value) in
        [(":event-type", event_type), (":content-type", "application/json"), (":message-type", "event")]
    {
        headers.push(name.len() as u8);
        headers.extend_from_slice(name.as_bytes());
        headers.push(7); // a string
        headers.extend_from_slice(&(value.len() as u16).to_be_bytes());
        headers.extend_from_slice(value.as_bytes());
    }
    let body = payload.to_string().into_bytes();
    let total = (12 + headers.len() + body.len() + 4) as u32;
    let mut f = Vec::with_capacity(total as usize);
    f.extend_from_slice(&total.to_be_bytes());
    f.extend_from_slice(&(headers.len() as u32).to_be_bytes());
    let prelude = crc32(&f);
    f.extend_from_slice(&prelude.to_be_bytes());
    f.extend_from_slice(&headers);
    f.extend_from_slice(&body);
    let all = crc32(&f);
    f.extend_from_slice(&all.to_be_bytes());
    f
}

pub(super) fn bedrock_reply(req: &Request) -> Reply {
    let Ok(body) = serde_json::from_slice::<J>(&req.body) else {
        return Reply::Whole(json_response(400, &json!({"message": "invalid JSON"})));
    };
    if !body["messages"].is_array() {
        return Reply::Whole(json_response(400, &json!({"message": "messages is required"})));
    }
    let model = bedrock_model(&req.path);
    let chat = bedrock_to_chat(&body, &model);
    let (mut message, mut finish) = respond(&chat);
    // A forced tool (`toolChoice: {tool: {name}}`, how Strands asks for structured output) is answered with that call.
    if let Some(name) = body["toolConfig"]["toolChoice"]["tool"]["name"].as_str()
        && chat["messages"].as_array().and_then(|m| m.last()).is_none_or(|l| l["role"] != "tool")
        && let Some(t) = chat["tools"].as_array().into_iter().flatten().find(|t| t["function"]["name"] == name)
    {
        let args = example_args(&t["function"]["parameters"], name);
        message = json!({"role": "assistant", "content": null, "tool_calls": [{"id": "tooluse_forced_1", "type": "function",
            "function": {"name": name, "arguments": args.to_string()}}]});
        finish = "tool_calls";
    }
    let mut content = vec![];
    if let Some(t) = message["content"].as_str().filter(|t| !t.is_empty()) {
        content.push(json!({"text": t}));
    }
    for c in message["tool_calls"].as_array().cloned().unwrap_or_default() {
        let input: J =
            c["function"]["arguments"].as_str().and_then(|a| serde_json::from_str(a).ok()).unwrap_or(json!({}));
        content.push(json!({"toolUse": {"toolUseId": c["id"], "name": c["function"]["name"], "input": input}}));
    }
    let stop = match finish {
        "tool_calls" => "tool_use",
        "length" => "max_tokens",
        _ => "end_turn",
    };
    let usage = json!({"inputTokens": 0, "outputTokens": 0, "totalTokens": 0});
    if !req.path.split('?').next().unwrap_or("").ends_with("/converse-stream") {
        return Reply::Whole(json_response(
            200,
            &json!({"output": {"message": {"role": "assistant", "content": content}},
            "stopReason": stop, "usage": usage, "metrics": {"latencyMs": 0}}),
        ));
    }
    let mut frames = vec![event_frame("messageStart", &json!({"role": "assistant"}))];
    for (i, b) in content.iter().enumerate() {
        if let Some(t) = b["text"].as_str() {
            for d in t.split_inclusive(' ') {
                frames.push(event_frame("contentBlockDelta", &json!({"delta": {"text": d}, "contentBlockIndex": i})));
            }
        } else {
            let u = &b["toolUse"];
            frames.push(event_frame("contentBlockStart", &json!({"start": {"toolUse": {"toolUseId": u["toolUseId"], "name": u["name"]}}, "contentBlockIndex": i})));
            frames.push(event_frame(
                "contentBlockDelta",
                &json!({"delta": {"toolUse": {"input": u["input"].to_string()}}, "contentBlockIndex": i}),
            ));
        }
        frames.push(event_frame("contentBlockStop", &json!({"contentBlockIndex": i})));
    }
    frames.push(event_frame("messageStop", &json!({"stopReason": stop})));
    frames.push(event_frame("metadata", &json!({"usage": usage, "metrics": {"latencyMs": 0}})));
    Reply::Frames(frames)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn post(path: &str, body: J) -> Request {
        Request { method: "POST".into(), path: path.into(), headers: vec![], body: body.to_string().into_bytes() }
    }
    fn whole(r: Reply) -> J {
        let Reply::Whole(r) = r else { panic!("expected a whole answer") };
        serde_json::from_slice(&r.body).unwrap()
    }
    fn events(r: Reply) -> Vec<J> {
        let Reply::Stream(e) = r else { panic!("expected a stream") };
        e
    }
    fn tools() -> J {
        json!([{"name": "lookup_order", "description": "d",
            "input_schema": {"type": "object", "properties": {"order_id": {"type": "string"}}, "required": ["order_id"]}}])
    }

    /// The official Messages request (system blocks with cache_control, a tool) gets a tool_use block, and its
    /// tool_result in the next turn pairs by id and ends the conversation with a text block.
    #[test]
    fn anthropic_messages_tool_use_and_tool_result_pair_by_id() {
        let first = json!({"model": "claude-sonnet-4-5", "max_tokens": 1024,
            "system": [{"type": "text", "text": "be brief", "cache_control": {"type": "ephemeral"}}],
            "messages": [{"role": "user", "content": [{"type": "text", "text": "hello"}]}], "tools": tools()});
        let v = whole(reply(&post("/v1/messages", first)));
        assert_eq!(v["type"], "message");
        assert_eq!(v["role"], "assistant");
        assert_eq!(v["stop_reason"], "tool_use");
        assert_eq!(v["content"][0]["type"], "tool_use");
        assert_eq!(v["content"][0]["name"], "lookup_order");
        assert!(v["content"][0]["input"]["order_id"].is_string());
        let id = v["content"][0]["id"].clone();
        let next = json!({"model": "claude-sonnet-4-5", "max_tokens": 1024, "tools": tools(), "messages": [
            {"role": "user", "content": "hello"},
            {"role": "assistant", "content": v["content"].clone()},
            {"role": "user", "content": [{"type": "tool_result", "tool_use_id": id, "content": [{"type": "text", "text": "{\"ok\":true}"}]}]}]});
        let chat = anthropic_to_chat(&next);
        assert_eq!(chat["messages"][2]["role"], "tool");
        assert_eq!(chat["messages"][2]["tool_call_id"], id);
        let v = whole(reply(&post("/v1/messages", next)));
        assert_eq!(v["stop_reason"], "end_turn");
        assert_eq!(v["content"][0]["type"], "text");
    }

    #[test]
    fn anthropic_stream_events_come_in_the_documented_order_and_name_themselves() {
        let body = json!({"model": "claude-sonnet-4-5", "max_tokens": 64, "stream": true, "tools": tools(),
            "messages": [{"role": "user", "content": "hello"}]});
        let e = events(reply(&post("/v1/messages", body)));
        let kinds: Vec<&str> = e.iter().map(|x| x["type"].as_str().unwrap()).collect();
        assert_eq!(
            kinds,
            [
                "message_start",
                "ping",
                "content_block_start",
                "content_block_delta",
                "content_block_stop",
                "message_delta",
                "message_stop"
            ]
        );
        assert_eq!(e[2]["content_block"]["type"], "tool_use");
        assert_eq!(e[3]["delta"]["type"], "input_json_delta");
        assert!(serde_json::from_str::<J>(e[3]["delta"]["partial_json"].as_str().unwrap()).unwrap().is_object());
        assert_eq!(e[5]["delta"]["stop_reason"], "tool_use");
        assert_eq!(e[0]["message"]["stop_reason"], J::Null);
    }

    /// Claude Code sends `<system-reminder>` text beside a tool_result: the conversation still ends with the tool result.
    #[test]
    fn a_system_reminder_beside_a_tool_result_is_not_a_new_user_turn() {
        let body = json!({"model": "m", "max_tokens": 10, "tools": tools(), "messages": [
            {"role": "user", "content": "Look up order 1"},
            {"role": "assistant", "content": [{"type": "tool_use", "id": "t1", "name": "lookup_order", "input": {"order_id": "1"}}]},
            {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": "ok"},
                {"type": "text", "text": "<system-reminder>Be brief.</system-reminder>"}]}]});
        let chat = anthropic_to_chat(&body);
        assert_eq!(chat["messages"].as_array().unwrap().last().unwrap()["role"], "tool");
        // A `system` message inside `messages` after the result (a token count) is a note too.
        let mut with_note = body.clone();
        with_note["messages"].as_array_mut().unwrap().push(json!({"role": "system", "content": [{"type": "text", "text": "<total_tokens>9 tokens left</total_tokens>"}]}));
        assert_eq!(anthropic_to_chat(&with_note)["messages"].as_array().unwrap().last().unwrap()["role"], "tool");
    }

    #[test]
    fn anthropic_without_max_tokens_is_refused_as_the_api_does() {
        let r = whole(reply(&post("/v1/messages", json!({"model": "m", "messages": []}))));
        assert_eq!(r["type"], "error");
        assert_eq!(r["error"]["type"], "invalid_request_error");
    }

    #[test]
    fn anthropic_forced_tool_and_output_format_are_answered_in_shape() {
        let schema =
            json!({"type": "object", "properties": {"is_relevant": {"type": "boolean"}}, "required": ["is_relevant"]});
        let forced = json!({"model": "m", "max_tokens": 9, "messages": [{"role": "user", "content": "x"}],
            "tools": [{"name": "json", "description": "j", "input_schema": schema}], "tool_choice": {"type": "tool", "name": "json"}});
        let v = whole(reply(&post("/v1/messages", forced)));
        assert_eq!(v["content"][0]["name"], "json");
        assert!(v["content"][0]["input"]["is_relevant"].is_boolean());
        let fmt = json!({"model": "m", "max_tokens": 9, "messages": [{"role": "user", "content": "x"}],
            "output_config": {"format": {"type": "json_schema", "schema": schema}}});
        let v = whole(reply(&post("/v1/messages", fmt)));
        let text: J = serde_json::from_str(v["content"][0]["text"].as_str().unwrap()).unwrap();
        assert!(text["is_relevant"].is_boolean());
        assert_eq!(v["geometer_fill"]["kind"], "synthetic");
    }

    fn gem_tools() -> J {
        json!([{"functionDeclarations": [{"name": "lookup_order", "description": "d",
            "parameters": {"type": "OBJECT", "properties": {"order_id": {"type": "STRING"}}, "required": ["order_id"]}}]}])
    }

    #[test]
    fn gemini_generate_content_calls_a_tool_then_answers_after_its_response() {
        let path = "/v1beta/models/gemini-2.5-flash:generateContent";
        let first = json!({"systemInstruction": {"parts": [{"text": "be brief"}]},
            "contents": [{"role": "user", "parts": [{"text": "hello"}]}], "tools": gem_tools()});
        let v = whole(reply(&post(path, first)));
        let call = &v["candidates"][0]["content"]["parts"][0]["functionCall"];
        assert_eq!(call["name"], "lookup_order");
        assert!(call["args"]["order_id"].is_string());
        assert_eq!(v["candidates"][0]["finishReason"], "STOP");
        assert_eq!(v["modelVersion"], "gemini-2.5-flash");
        let next = json!({"tools": gem_tools(), "contents": [
            {"role": "user", "parts": [{"text": "hello"}]},
            {"role": "model", "parts": [{"functionCall": call.clone()}]},
            {"role": "user", "parts": [{"functionResponse": {"name": "lookup_order", "response": {"ok": true}}}]}]});
        let chat = gemini_to_chat(&next, "m");
        assert_eq!(chat["messages"][2]["tool_call_id"], chat["messages"][1]["tool_calls"][0]["id"]);
        let v = whole(reply(&post(path, next)));
        assert!(v["candidates"][0]["content"]["parts"][0]["text"].is_string());
    }

    #[test]
    fn vertex_paths_are_answered_like_the_developer_api() {
        // google-genai with `vertexai=True` and GOOGLE_VERTEX_BASE_URL: the model sits under a project and location, or
        // under `publishers/google` in express mode.
        for path in [
            "/v1beta1/publishers/google/models/gemini-2.5-flash:generateContent",
            "/v1/projects/p/locations/us-central1/publishers/google/models/gemini-2.5-flash:generateContent",
        ] {
            assert!(is_gemini(path));
            let body = json!({"contents": [{"role": "user", "parts": [{"text": "hello"}]}], "tools": gem_tools()});
            let v = whole(reply(&post(path, body)));
            assert_eq!(v["modelVersion"], "gemini-2.5-flash", "{path}");
            assert!(v["candidates"][0]["content"]["parts"][0]["functionCall"]["name"].is_string());
        }
    }

    #[test]
    fn gemini_snake_case_json_schema_of_the_python_sdk_gives_real_arguments() {
        let req = json!({"contents": [{"role": "user", "parts": [{"text": "x"}]}], "tools": [{"functionDeclarations": [
            {"name": "lookup_order", "description": "d", "parameters_json_schema":
                {"type": "object", "properties": {"order_id": {"type": "string"}}, "required": ["order_id"]}}]}]});
        let a = whole(gemini_reply(&post("/v1beta/models/gemini-2.0-flash:generateContent", req)));
        let call = &a["candidates"][0]["content"]["parts"][0]["functionCall"];
        assert_eq!(call["name"], "lookup_order");
        assert!(call["args"]["order_id"].is_string(), "{call}");
    }

    #[test]
    fn gemini_stream_and_response_schema_are_answered() {
        let path = "/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse";
        let body = json!({"contents": [{"role": "user", "parts": [{"text": "x"}]}],
            "generationConfig": {"responseMimeType": "application/json",
                "responseSchema": {"type": "OBJECT", "properties": {"ok": {"type": "BOOLEAN"}}, "required": ["ok"]}}});
        let e = events(reply(&post(path, body)));
        assert!(e.len() >= 2);
        assert!(e[..e.len() - 1].iter().all(|c| c["candidates"][0]["finishReason"].is_null()));
        let last = e.last().unwrap();
        assert_eq!(last["candidates"][0]["finishReason"], "STOP");
        let text: String =
            e.iter().filter_map(|c| c["candidates"][0]["content"]["parts"][0]["text"].as_str()).collect();
        assert!(serde_json::from_str::<J>(&text).unwrap()["ok"].is_boolean());
    }

    // ------------------------------------------------------------ Bedrock Converse

    fn frames(r: Reply) -> Vec<Vec<u8>> {
        let Reply::Frames(f) = r else { panic!("expected event stream frames") };
        f
    }

    /// One frame read back the way botocore reads it: both CRC32s checked, the event type from the headers.
    fn read_frame(f: &[u8]) -> (String, J) {
        let total = u32::from_be_bytes(f[0..4].try_into().unwrap()) as usize;
        let hlen = u32::from_be_bytes(f[4..8].try_into().unwrap()) as usize;
        assert_eq!(total, f.len());
        assert_eq!(u32::from_be_bytes(f[8..12].try_into().unwrap()), crc32(&f[0..8]), "prelude CRC");
        assert_eq!(u32::from_be_bytes(f[total - 4..].try_into().unwrap()), crc32(&f[..total - 4]), "message CRC");
        let mut h = &f[12..12 + hlen];
        let mut event = String::new();
        while !h.is_empty() {
            let n = h[0] as usize;
            let name = String::from_utf8(h[1..1 + n].to_vec()).unwrap();
            assert_eq!(h[1 + n], 7);
            let vl = u16::from_be_bytes(h[2 + n..4 + n].try_into().unwrap()) as usize;
            if name == ":event-type" {
                event = String::from_utf8(h[4 + n..4 + n + vl].to_vec()).unwrap();
            }
            h = &h[4 + n + vl..];
        }
        (event, serde_json::from_slice(&f[12 + hlen..total - 4]).unwrap())
    }

    fn bedrock_tools() -> J {
        json!({"tools": [{"toolSpec": {"name": "lookup_order", "description": "d",
            "inputSchema": {"json": {"type": "object", "properties": {"order_id": {"type": "string"}}, "required": ["order_id"]}}}}]})
    }

    #[test]
    fn bedrock_paths_are_told_from_the_others_and_the_encoded_model_id_is_read() {
        assert!(is_bedrock("/model/us.anthropic.claude-sonnet-4-5-20250929-v1%3A0/converse"));
        assert!(is_bedrock("/model/amazon.nova-pro-v1%3A0/converse-stream"));
        assert!(!is_bedrock("/v1/messages") && !is_bedrock("/model/x/invoke"));
        assert_eq!(
            bedrock_model("/model/us.anthropic.claude-sonnet-4-5-20250929-v1%3A0/converse"),
            "us.anthropic.claude-sonnet-4-5-20250929-v1:0"
        );
    }

    #[test]
    fn bedrock_converse_calls_a_tool_and_its_tool_result_pairs_by_id_and_ends_with_text() {
        let first = json!({"messages": [{"role": "user", "content": [{"text": "Look up order 1"}]}],
            "system": [{"text": "You are a desk."}], "toolConfig": bedrock_tools(), "inferenceConfig": {"maxTokens": 100}});
        let a = whole(bedrock_reply(&post("/model/m/converse", first.clone())));
        let msg = &a["output"]["message"];
        assert_eq!((msg["role"].as_str(), a["stopReason"].as_str()), (Some("assistant"), Some("tool_use")));
        let u = &msg["content"][0]["toolUse"];
        assert_eq!(u["name"], "lookup_order");
        assert!(u["input"]["order_id"].is_string() && u["toolUseId"].is_string());
        let mut second = first;
        second["messages"].as_array_mut().unwrap().push(msg.clone());
        second["messages"].as_array_mut().unwrap().push(json!({"role": "user", "content": [{"toolResult":
            {"toolUseId": u["toolUseId"], "content": [{"json": {"status": "shipped"}}], "status": "success"}}]}));
        let b = whole(bedrock_reply(&post("/model/m/converse", second)));
        assert_eq!(b["stopReason"], "end_turn");
        assert!(b["output"]["message"]["content"][0]["text"].is_string());
    }

    #[test]
    fn bedrock_converse_stream_is_aws_event_stream_frames_in_the_documented_order() {
        let req = json!({"messages": [{"role": "user", "content": [{"text": "Look up order 1"}]}], "toolConfig": bedrock_tools()});
        let got: Vec<(String, J)> =
            frames(bedrock_reply(&post("/model/m/converse-stream", req))).iter().map(|f| read_frame(f)).collect();
        let names: Vec<&str> = got.iter().map(|g| g.0.as_str()).collect();
        assert_eq!(
            names,
            ["messageStart", "contentBlockStart", "contentBlockDelta", "contentBlockStop", "messageStop", "metadata"]
        );
        assert_eq!(got[1].1["start"]["toolUse"]["name"], "lookup_order");
        let input = got[2].1["delta"]["toolUse"]["input"].as_str().unwrap();
        assert!(serde_json::from_str::<J>(input).unwrap()["order_id"].is_string());
        assert_eq!(got[4].1["stopReason"], "tool_use");
    }

    #[test]
    fn bedrock_forced_tool_choice_and_a_missing_messages_array_are_answered_in_shape() {
        let forced = json!({"messages": [{"role": "user", "content": [{"text": "x"}]}], "toolConfig":
            {"tools": bedrock_tools()["tools"], "toolChoice": {"tool": {"name": "lookup_order"}}}});
        let a = whole(bedrock_reply(&post("/model/m/converse", forced)));
        assert_eq!(a["output"]["message"]["content"][0]["toolUse"]["name"], "lookup_order");
        assert_eq!(
            match bedrock_reply(&post("/model/m/converse", json!({}))) {
                Reply::Whole(r) => r.status,
                _ => 0,
            },
            400
        );
    }
}
