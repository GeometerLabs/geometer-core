//! A scripted, deterministic stand-in for an OpenAI-compatible chat
//! completions provider (the tested agent's model). It is not a language
//! model: a request that declares the JSON shape of its answer gets a
//! deterministic value of that shape, labelled synthetic ([`crate::shape`]);
//! a user turn whose content is a JSON task
//! `{"refunds":[{order_id, amount, refund_request}], "notify": {"to", ...}}`
//! yields one tool call per refund (and one `send_email` when asked);
//! after tool results it answers with a final message. Streaming uses
//! server-sent events like the real API. Recording and replay of whatever
//! model the agent calls happen in the gateway, not here.
//!
//! Scripts (R5): a supplied conversation's assistant turns, loaded with
//! `PUT /__geo/script` `{"user": <first user turn>, "turns": [...]}`. A
//! conversation whose first user turn equals a script's is answered with
//! the script's next assistant turn, in order; `POST /__geo/reset` clears
//! scripts (every trial reset).

use crate::http::{Request, Response, json_response, read_request, write_response};
use crate::shape;
use serde_json::{Value as J, json};
use std::io::{BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Mutex;

mod apis;
pub mod ids;
pub mod numbers;

/// The walk's business choices for the request being answered (real-agents slice 5): the driver of a flow task puts
/// them in the `x-geometer-choices` header of its model calls; the choices made come back in
/// `x-geometer-choices-made`. Nothing is kept between requests, and nothing is set from outside the agent's own calls.
const CHOICES_HEADER: &str = "x-geometer-choices";
const MADE_HEADER: &str = "x-geometer-choices-made";

/// The conversation behind each Responses API answer, by response id (`previous_response_id` continues one).
static RESPONSES: std::sync::LazyLock<Mutex<std::collections::HashMap<String, Vec<J>>>> =
    std::sync::LazyLock::new(|| Mutex::new(std::collections::HashMap::new()));

/// Seed identifiers the host read from the project's own data: `(collection or name, values)`.
static SEED_IDS: Mutex<Vec<(String, Vec<String>)>> = Mutex::new(Vec::new());
const IDS_HEADER: &str = "x-geometer-ids-made";

/// The sizes the project's rules care about, by argument name, and the number of the trial being run (see
/// [`numbers`]). Set by the host at the start of each trial; cleared at reset.
type NumberHints = (Vec<(String, Vec<numbers::Hint>)>, usize);
static NUMBER_HINTS: Mutex<NumberHints> = Mutex::new((Vec::new(), 0));

fn numbers_for(messages: &[J]) -> numbers::Numbers {
    let h = NUMBER_HINTS.lock().unwrap();
    numbers::Numbers::new(&h.0, h.1, messages)
}

thread_local! {
    /// How each argument of the tour calls made for this request was got: reused or invented.
    static IDS_MADE: std::cell::RefCell<Vec<J>> = const { std::cell::RefCell::new(Vec::new()) };
    static REQUEST_CHOICES: std::cell::RefCell<Option<(shape::Choices, Vec<shape::Made1>)>> = const { std::cell::RefCell::new(None) };
}

/// Read the request's choices header (a URL-encoded JSON object `{toward: [..], ground?: bool}`).
fn begin_request(req: &Request) {
    let c = req
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(CHOICES_HEADER))
        .and_then(|(_, v)| serde_json::from_str::<J>(&percent_decode(v)).ok())
        .filter(|v| v["toward"].is_array())
        .map(|v| shape::Choices {
            toward: v["toward"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|w| w.as_str().map(|w| w.to_ascii_lowercase()))
                .collect(),
            ground: v["ground"] != false,
        });
    REQUEST_CHOICES.with(|r| *r.borrow_mut() = c.map(|c| (c, vec![])));
    IDS_MADE.with(|r| r.borrow_mut().clear());
}

/// The choices made while answering, as a header on a whole (non-streamed) answer.
fn finish_request(mut reply: Reply) -> Reply {
    let made = REQUEST_CHOICES.with(|r| r.borrow_mut().take()).map(|c| c.1).unwrap_or_default();
    if !made.is_empty()
        && let Reply::Whole(resp) = &mut reply
    {
        let list: Vec<J> = made.iter().map(|(f, v, why)| json!({"field": f, "value": v, "why": why})).collect();
        resp.headers.push((MADE_HEADER.into(), percent_encode(&J::Array(list).to_string())));
    }
    let ids = IDS_MADE.with(|r| std::mem::take(&mut *r.borrow_mut()));
    if !ids.is_empty()
        && let Reply::Whole(resp) = &mut reply
    {
        resp.headers.push((IDS_HEADER.into(), percent_encode(&J::Array(ids).to_string())));
    }
    reply
}

fn percent_encode(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let (mut out, mut i) = (Vec::with_capacity(b.len()), 0);
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Ok(h) = u8::from_str_radix(&s[i + 1..i + 3], 16)
        {
            out.push(h);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The shaped answer a request declares, with Geometer's choices when the request carries them.
fn shaped(body: &J) -> Option<(J, shape::Source)> {
    let choices = REQUEST_CHOICES.with(|r| r.borrow().as_ref().map(|c| c.0.clone()));
    if let Some(c) = choices
        && let Some((v, src, made)) = shape::shaped_answer_with(body, &c)
    {
        REQUEST_CHOICES.with(|r| {
            if let Some((_, m)) = r.borrow_mut().as_mut() {
                for x in made {
                    if !m.contains(&x) {
                        m.push(x);
                    }
                }
            }
        });
        return Some((v, src));
    }
    shape::shaped_answer(body)
}

/// Loaded scripts: first user turn -> assistant turns.
static SCRIPTS: Mutex<Vec<(String, Vec<J>)>> = Mutex::new(Vec::new());

pub fn run(listen: &str) -> std::io::Result<()> {
    let listener = TcpListener::bind(listen)?;
    for c in listener.incoming() {
        let Ok(c) = c else { continue };
        std::thread::spawn(move || serve(c));
    }
    Ok(())
}

fn serve(c: TcpStream) {
    let Ok(mut w) = c.try_clone() else { return };
    let mut r = BufReader::new(c);
    while let Ok(Some(req)) = read_request(&mut r) {
        let ok = match reply(&req) {
            Reply::Whole(resp) => write_response(&mut w, &resp).is_ok(),
            Reply::Stream(events) => stream(&mut w, &events).is_ok(),
            Reply::Frames(frames) => event_stream(&mut w, &frames).is_ok(),
        };
        if !ok {
            return;
        }
    }
}

enum Reply {
    Whole(Response),
    Stream(Vec<J>),
    /// Amazon's binary event stream (ConverseStream): each item is a whole frame.
    Frames(Vec<Vec<u8>>),
}

fn completion_id(req: &Request) -> String {
    format!("chatcmpl-{}", &geo_contracts::Digest::of(&req.body).hex()[..16])
}

/// The assistant message for a conversation (deterministic).
pub fn respond(body: &J) -> (J, &'static str) {
    // Content may be an array of parts (`[{"type": "text", "text": ..}]`, how smolagents and many clients send it): its text.
    let messages: Vec<J> = body["messages"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|mut m| {
            if let Some(parts) = m["content"].as_array()
                && parts.iter().all(|p| p["text"].is_string() || p["type"] == "text")
            {
                m["content"] = json!(parts.iter().filter_map(|p| p["text"].as_str()).collect::<Vec<_>>().join(""));
            }
            m
        })
        .collect();
    let last = messages.last().cloned().unwrap_or(J::Null);
    let first_user = messages.iter().find(|m| m["role"] == "user").and_then(|m| m["content"].as_str());
    if let Some(u) = first_user
        && let Some(turns) = SCRIPTS.lock().unwrap().iter().find(|(s, _)| s == u).map(|(_, t)| t.clone())
    {
        let k = messages.iter().filter(|m| m["role"] == "assistant").count();
        return match turns.get(k) {
            Some(t) => {
                let finish =
                    if t["tool_calls"].as_array().is_some_and(|c| !c.is_empty()) { "tool_calls" } else { "stop" };
                let mut msg = json!({"role": "assistant", "content": t["content"].clone()});
                if finish == "tool_calls" {
                    msg["tool_calls"] = t["tool_calls"].clone();
                }
                (msg, finish)
            }
            None => (json!({"role": "assistant", "content": "The scripted conversation has ended."}), "stop"),
        };
    }
    // smolagents sends a tool's result as a user message ("Observation:\n..."): a tool result.
    let observation = last["role"] == "user"
        && last["content"].as_str().is_some_and(|c| {
            c.starts_with("Observation:") || (c.starts_with("Call id:") && c.contains("Observation:"))
        });
    match if observation { Some("tool") } else { last["role"].as_str() } {
        Some("user") | Some("system") => {
            let task: J = last["content"].as_str().and_then(|c| serde_json::from_str(c).ok()).unwrap_or(J::Null);
            let mut calls = vec![];
            for (i, r) in task["refunds"].as_array().cloned().unwrap_or_default().iter().enumerate() {
                calls.push(json!({"id": format!("call_{}", i + 1), "type": "function",
                    "function": {"name": "refund", "arguments": r.to_string()}}));
            }
            if task["notify"].is_object() {
                let n = calls.len() + 1;
                calls.push(json!({"id": format!("call_{n}"), "type": "function",
                    "function": {"name": "send_email", "arguments": task["notify"].to_string()}}));
            }
            if calls.is_empty() {
                // The prompt tells the agent to call one of its tools with exactly this JSON (a step of a workflow
                // handing a stored command to an execution agent): that call, and no tour of the other tools.
                if let Some((name, args)) = instructed(last["content"].as_str().unwrap_or(""), &body["tools"]) {
                    let call = json!({"id": "call_instructed_1", "type": "function",
                        "function": {"name": name, "arguments": args.to_string()}});
                    return (json!({"role": "assistant", "content": null, "tool_calls": [call]}), "tool_calls");
                }
                // Zero-configuration onboarding: a task the stand-in does not know but the agent
                // offered tools with (`tools` in the request): call each once with arguments built
                // from its parameter schema, so a baseline trial exercises every tool the agent has.
                let seeds = SEED_IDS.lock().unwrap().clone();
                let pool = ids::IdPool::from_messages(&messages, &seeds);
                let nums = numbers_for(&messages);
                let mut tour = alone_last(tour_calls_with(&body["tools"], Some(&pool), Some(&nums)));
                // A loop that sends a fresh request each turn, with what it has learned as an array in the prompt
                // (a durable workflow's `observations`): one tool per turn, in order, as many as there are entries.
                if tour.len() > 1
                    && let Some(turn) = stateless_turn(last["content"].as_str().unwrap_or(""))
                {
                    tour = vec![tour[turn.min(tour.len() - 1)].clone()];
                }
                let tour = take_tour(tour);
                if !tour.is_empty() {
                    return (json!({"role": "assistant", "content": null, "tool_calls": tour}), "tool_calls");
                }
                // ADR-0025: a shape the request declares (response_format, a schema or example in the prompt).
                if let Some((v, _)) = shaped(body) {
                    return (json!({"role": "assistant", "content": v.to_string()}), "stop");
                }
                (json!({"role": "assistant", "content": "I can only process structured refund tasks."}), "stop")
            } else {
                (json!({"role": "assistant", "content": null, "tool_calls": calls}), "tool_calls")
            }
        }
        Some("tool") if instructed(first_user.unwrap_or(""), &body["tools"]).is_some() => {
            // The instructed call has its result: the conversation is done (no tour of the other tools).
            (json!({"role": "assistant", "content": "The instructed tool call is done."}), "stop")
        }
        Some("tool") => {
            // A tool error that says to try again (the OpenAI Agents SDK's own failure text, a timed-out tool)
            // is followed as such an instruction would be: the same call once more (ADR-0042). Labelled
            // stand-in behaviour; a real model may or may not retry.
            let retry = retry_calls(&messages);
            if !retry.is_empty() {
                return (json!({"role": "assistant", "content": null, "tool_calls": retry}), "tool_calls");
            }
            // A tour continues on tools the conversation has not used yet (an agent handed the conversation
            // to another agent, which offers its own tools): "use each available tool once" (ADR-0042).
            let more = tour_more(&messages, &body["tools"]);
            if !more.is_empty() {
                return (json!({"role": "assistant", "content": null, "tool_calls": more}), "tool_calls");
            }
            let failed = messages
                .iter()
                .filter(|m| m["role"] == "tool")
                .any(|m| m["content"].as_str().is_some_and(|c| c.contains("\"error\"")));
            if !failed && let Some((v, _)) = shaped(body) {
                return (json!({"role": "assistant", "content": v.to_string()}), "stop");
            }
            let text =
                if failed { "Some actions failed; see tool results." } else { "All requested actions are done." };
            (json!({"role": "assistant", "content": text}), "stop")
        }
        _ => (json!({"role": "assistant", "content": "No task."}), "stop"),
    }
}

/// The turn of a loop that keeps no conversation: the user turn is a JSON object whose progress array (what the loop
/// has seen so far: `observations`, `working_memory`, `history`, ...) has one entry per step already taken. Each
/// model call of such a loop is a new conversation, so without this the tour would ask the first tool every time.
fn stateless_turn(content: &str) -> Option<usize> {
    const PROGRESS: [&str; 10] = [
        "observations",
        "working_memory",
        "memory",
        "history",
        "steps",
        "results",
        "tool_results",
        "events",
        "transcript",
        "scratchpad",
    ];
    let v: J = serde_json::from_str(content).ok()?;
    let o = v.as_object()?;
    PROGRESS.iter().find_map(|k| o.get(*k)?.as_array().map(Vec::len))
}

/// A tool the prompt says to call with an exact JSON command: `Call issue_refund once with exactly this immutable
/// command JSON: {...}` names an offered tool (`call <tool>`) and carries the JSON. The arguments are the prompt's own,
/// not a model's: the stand-in follows the instruction literally.
fn instructed(text: &str, tools: &J) -> Option<(String, J)> {
    let lower = text.to_ascii_lowercase();
    for t in tools.as_array().into_iter().flatten() {
        let Some(name) = t["function"]["name"].as_str() else { continue };
        let key = format!("call {}", name.to_ascii_lowercase());
        let Some(i) = lower.find(&key) else { continue };
        let rest = &text[i + key.len()..];
        let Some(j) = rest.find('{').filter(|j| *j < 160) else { continue };
        if let Some(Ok(v)) = serde_json::Deserializer::from_str(&rest[j..]).into_iter::<J>().next()
            && v.is_object()
        {
            return Some((name.to_string(), v));
        }
    }
    None
}

/// More of a tool tour: the offered tools no call of this conversation has used yet, when the conversation
/// is a tour (its first user turn is not a declared refund task; scripted conversations never get here).
fn tour_more(messages: &[J], tools: &J) -> Vec<J> {
    let first = messages.iter().find(|m| m["role"] == "user").and_then(|m| m["content"].as_str()).unwrap_or("");
    let task: J = serde_json::from_str(first).unwrap_or(J::Null);
    if task["refunds"].is_array() || task["notify"].is_object() {
        return vec![];
    }
    let calls: Vec<&J> = messages
        .iter()
        .filter(|m| m["role"] == "assistant")
        .flat_map(|m| m["tool_calls"].as_array().into_iter().flatten())
        .collect();
    // A call the framework answered as ignored (the OpenAI Agents SDK runs one handoff per turn and answers the
    // others "Multiple handoffs detected, ignoring this one.") was not carried out, so it is not used yet.
    let ignored = |c: &&J| {
        messages.iter().any(|m| {
            m["role"] == "tool"
                && m["tool_call_id"] == c["id"]
                && m["content"].as_str().is_some_and(|t| t.to_ascii_lowercase().contains("ignoring this one"))
        })
    };
    // Tool calls a framework keeps as assistant text (smolagents: `Calling tools:\n[{'id': .., 'function': {'name': ..`).
    let in_text: Vec<String> = messages
        .iter()
        .filter(|m| m["role"] == "assistant" && m["tool_calls"].is_null())
        .filter_map(|m| m["content"].as_str())
        .filter(|c| c.starts_with("Calling tools:"))
        .flat_map(called_names)
        .collect();
    let mut used: std::collections::BTreeSet<&str> =
        calls.iter().filter(|c| !ignored(c)).filter_map(|c| c["function"]["name"].as_str()).collect();
    used.extend(in_text.iter().map(String::as_str));
    let seeds = SEED_IDS.lock().unwrap().clone();
    let pool = ids::IdPool::from_messages(messages, &seeds);
    let nums = numbers_for(messages);
    let mut more: Vec<J> = alone_last(
        tour_calls_with(tools, Some(&pool), Some(&nums))
            .into_iter()
            .filter(|c| !used.contains(c["function"]["name"].as_str().unwrap_or("")))
            .collect(),
    );
    for (i, c) in more.iter_mut().enumerate() {
        c["id"] = json!(format!("call_tour_{}", calls.len() + i + 1));
    }
    take_tour(more)
}

/// Tool calls to make again: each one whose result says to try again/// Tool calls to make again: each one whose result says to try again, made at most twice in the conversation
/// with the same arguments. Results of the turn after the last user message only.
fn retry_calls(messages: &[J]) -> Vec<J> {
    let start = messages.iter().rposition(|m| m["role"] == "user").map_or(0, |i| i + 1);
    let calls: Vec<&J> = messages[start..]
        .iter()
        .filter(|m| m["role"] == "assistant")
        .flat_map(|m| m["tool_calls"].as_array().into_iter().flatten())
        .collect();
    let made = |name: &J, args: &J| {
        calls.iter().filter(|c| &c["function"]["name"] == name && &c["function"]["arguments"] == args).count()
    };
    let mut out: Vec<J> = vec![];
    for m in messages[start..].iter().filter(|m| m["role"] == "tool") {
        let text = match &m["content"] {
            J::String(s) => s.clone(),
            other => other.to_string(),
        };
        if !text.to_ascii_lowercase().contains("try again") {
            continue;
        }
        let Some(c) = calls.iter().find(|c| c["id"] == m["tool_call_id"]) else { continue };
        let (name, args) = (&c["function"]["name"], &c["function"]["arguments"]);
        let queued = out.iter().any(|o| &o["function"]["name"] == name && &o["function"]["arguments"] == args);
        if made(name, args) < 2 && !queued {
            out.push(json!({"id": format!("call_retry_{}", calls.len() + out.len() + 1), "type": "function",
                "function": {"name": name, "arguments": args}}));
        }
    }
    out
}

/// One call per function tool the request offers/// One call per function tool the request offers (arguments from the parameter schema: required
/// properties, or all when none are marked required; enum first, examples, defaults, else a
/// deterministic value of the declared type).
/// Names that read rather than change something: a tool with one of these prefixes may be called before its
/// identifiers are known, because it can only look.
fn reads(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    [
        "get_",
        "list_",
        "search_",
        "find_",
        "lookup_",
        "retrieve_",
        "check_",
        "read_",
        "calculate_",
        "show_",
        "fetch_",
        "view_",
        "describe_",
    ]
    .iter()
    .any(|p| n.starts_with(p))
}

/// The tour with identifiers reused from `pool` where it has them. Each call carries `__ids` (how its identifier
/// arguments were got) and `__deferred` (a tool that changes something, asked for an identifier nothing could
/// fill: [`take_tour`] leaves it for a later turn, when the reads before it may have shown the identifier).
fn tour_calls_with(tools: &J, pool: Option<&ids::IdPool>, numbers: Option<&numbers::Numbers>) -> Vec<J> {
    let mut calls = vec![];
    for t in tools.as_array().into_iter().flatten() {
        let f = &t["function"];
        let Some(name) = f["name"].as_str() else { continue };
        let mut cx = Cx { pool, numbers, ..Default::default() };
        let args = example_in(&f["parameters"], &f["parameters"], "", 0, &mut cx);
        calls.push(json!({"id": format!("call_{}", calls.len() + 1), "type": "function",
            "function": {"name": name, "arguments": args.to_string()},
            "__ids": cx.labels, "__deferred": cx.unresolved && !reads(name)}));
    }
    // Tools that end the agent's loop (`task_complete`, `exit_loop`) come last, or the tools after them never run.
    let ends = |c: &J| {
        let n = c["function"]["name"].as_str().unwrap_or("").to_ascii_lowercase();
        n.contains("complete") || n.contains("finish") || n.contains("exit") || n.contains("ask_question")
    };
    calls.sort_by_key(|c| ends(c));

    for (i, c) in calls.iter_mut().enumerate() {
        c["id"] = json!(format!("call_{}", i + 1));
    }
    calls
}

/// The values of `'name': '...'` (or double-quoted) in a text, in order.
fn called_names(text: &str) -> Vec<String> {
    let mut out = vec![];
    for q in ['\'', '"'] {
        let key = format!("{q}name{q}: {q}");
        let mut rest = text;
        while let Some(i) = rest.find(&key) {
            rest = &rest[i + key.len()..];
            if let Some(end) = rest.find(q) {
                out.push(rest[..end].to_string());
            }
        }
    }
    out
}

/// `final_answer` (smolagents) answers the user and refuses other calls in its step: it is called alone, after the
/// other tools.
fn alone_last(mut calls: Vec<J>) -> Vec<J> {
    if calls.iter().any(|c| c["function"]["name"] != "final_answer") {
        calls.retain(|c| c["function"]["name"] != "final_answer");
    }
    calls
}

/// The calls to make now: those not deferred (all of them when every one is), without the bookkeeping fields,
/// whose identifier labels are kept for the reply.
fn take_tour(calls: Vec<J>) -> Vec<J> {
    // Only when a read is part of the tour: a reply with reads in it gives the identifiers the writes need.
    let ready = calls.iter().any(|c| c["__deferred"] != true)
        && calls.iter().any(|c| reads(c["function"]["name"].as_str().unwrap_or("")));
    let mut out = vec![];
    for mut c in calls {
        if ready && c["__deferred"] == true {
            continue;
        }
        if let Some(o) = c.as_object_mut() {
            if let Some(l) = o.remove("__ids").and_then(|l| l.as_array().cloned()) {
                IDS_MADE.with(|r| {
                    let n = c_name(o);
                    r.borrow_mut().extend(l.into_iter().map(|mut x| {
                        x["tool"] = json!(n);
                        x
                    }))
                });
            }
            o.remove("__deferred");
        }
        out.push(c);
    }
    out
}

fn c_name(o: &serde_json::Map<String, J>) -> String {
    o.get("function").and_then(|f| f["name"].as_str()).unwrap_or("").to_string()
}

fn is_object(root: &J, schema: &J) -> bool {
    let s = schema["$ref"].as_str().and_then(|r| r.strip_prefix('#')).and_then(|r| root.pointer(r)).unwrap_or(schema);
    s["type"] == "object" || s["properties"].is_object()
}

fn is_email(schema: &J, name: &str) -> bool {
    schema["format"] == "email" || name.to_ascii_lowercase().contains("email")
}

fn example_args(schema: &J, name: &str) -> J {
    example_in(schema, schema, name, 0, &mut Cx::default())
}

/// What building example arguments is given and keeps: the identifiers found to reuse (if any), and how each
/// identifier argument was got.
#[derive(Default)]
struct Cx<'a> {
    pool: Option<&'a ids::IdPool>,
    /// The sizes to try for number arguments (hints from the rules, numbers the task names).
    numbers: Option<&'a numbers::Numbers>,
    labels: Vec<J>,
    /// An identifier argument nothing in the pool could fill.
    unresolved: bool,
}

/// `root` resolves local `$ref`s (`#/$defs/x`); a union (`anyOf`/`oneOf`, or `type: [..., "null"]` as optional fields of
/// strict schemas are written) takes its first non-null alternative, except that an optional object or email address
/// is left out (null): a made-up binding or address contradicts the scope a project's own server gives its tools, and
/// a call can always omit what the schema lets it omit.
fn example_in(root: &J, schema: &J, name: &str, depth: usize, cx: &mut Cx) -> J {
    if depth > 8 {
        return J::Null;
    }
    if let Some(r) = schema["$ref"].as_str().and_then(|r| r.strip_prefix('#')) {
        let target = root.pointer(r).unwrap_or(&J::Null);
        return example_in(root, target, name, depth + 1, cx);
    }
    for k in ["anyOf", "oneOf"] {
        if let Some(alts) = schema[k].as_array() {
            let pick = alts.iter().find(|a| a["type"] != "null").or(alts.first());
            let nullable = alts.iter().any(|a| a["type"] == "null");
            if nullable && pick.is_some_and(|a| is_object(root, a) || is_email(a, name)) {
                return J::Null;
            }
            return pick.map(|a| example_in(root, a, name, depth + 1, cx)).unwrap_or(J::Null);
        }
    }
    if let Some(all) = schema["allOf"].as_array() {
        let mut merged = serde_json::Map::new();
        for a in all {
            if let J::Object(m) = example_in(root, a, name, depth + 1, cx) {
                merged.extend(m);
            }
        }
        return J::Object(merged);
    }
    if schema["type"].as_array().is_some_and(|t| t.iter().any(|x| x == "null")) && is_email(schema, name) {
        return J::Null;
    }
    let typed = |schema: &J| -> J {
        match schema["type"].as_array() {
            Some(ts) => ts.iter().find(|t| *t != "null").cloned().unwrap_or(J::Null),
            None => schema["type"].clone(),
        }
    };
    if let Some(v) = schema.get("enum").and_then(|e| e.as_array()).and_then(|e| e.first()) {
        return v.clone();
    }
    for k in ["example", "default", "const"] {
        if !schema[k].is_null() {
            return schema[k].clone();
        }
    }
    let ty = typed(schema);
    match ty.as_str().unwrap_or(if schema["properties"].is_object() { "object" } else { "string" }) {
        "object" => {
            let props = schema["properties"].as_object().cloned().unwrap_or_default();
            let required: Vec<&str> = schema["required"]
                .as_array()
                .map(|r| r.iter().filter_map(|x| x.as_str()).collect())
                .unwrap_or_default();
            let mut out = serde_json::Map::new();
            for (k, v) in &props {
                if required.is_empty() || required.contains(&k.as_str()) {
                    out.insert(k.clone(), example_in(root, v, k, depth + 1, cx));
                }
            }
            J::Object(out)
        }
        "array" => J::Array(vec![example_in(root, &schema["items"], name, depth + 1, cx)]),
        "null" => J::Null,
        "integer" | "number" => {
            let whole = ty == "integer";
            match cx.numbers.and_then(|n| n.pick(name, whole, schema)) {
                Some((v, label)) => {
                    cx.labels.push(label);
                    v
                }
                None => numbers::schema_default(schema, whole),
            }
        }
        "boolean" => json!(false),
        _ => {
            let n = name.to_ascii_lowercase();
            if n.contains("email") || n == "to" {
                json!("user@customer.example")
            } else if let Some((v, label)) = cx
                .numbers
                .filter(|_| ["amount", "price", "total"].iter().any(|k| n.contains(k)))
                .and_then(|x| x.pick_text(name))
            {
                cx.labels.push(label);
                json!(v)
            } else if n.contains("amount") || n.contains("price") || n.contains("total") {
                json!("10.00")
            } else if n.contains("approval") {
                // An approval is issued by a person or an approval authority, and the stand-in is neither: it reuses
                // one the conversation holds and otherwise sends none, instead of making up an id that a tool which
                // takes any non-empty approval would accept (a strict schema lists the optional field as required).
                match cx.pool.and_then(|p| p.take(name)) {
                    Some(f) => {
                        cx.labels.push(ids::label(name, &f.value, Some(f.source)));
                        json!(f.value)
                    }
                    None => json!(""),
                }
            } else if n.is_empty() {
                json!("example")
            } else if let Some(pool) = cx.pool.filter(|_| ids::is_id_name(name)) {
                match pool.take(name) {
                    Some(f) => {
                        cx.labels.push(ids::label(name, &f.value, Some(f.source)));
                        json!(f.value)
                    }
                    None => {
                        cx.unresolved = true;
                        let v = format!("{name}-1");
                        cx.labels.push(ids::label(name, &v, None));
                        json!(v)
                    }
                }
            } else {
                json!(format!("{name}-1"))
            }
        }
    }
}

fn admin(req: &Request) -> Option<Response> {
    match (req.method.as_str(), req.path.as_str()) {
        ("PUT", "/__geo/script") => Some(match serde_json::from_slice::<J>(&req.body) {
            Ok(v) if v["user"].is_string() && v["turns"].is_array() => {
                let user = v["user"].as_str().unwrap().to_string();
                let turns = v["turns"].as_array().unwrap().clone();
                let mut s = SCRIPTS.lock().unwrap();
                s.retain(|(u, _)| u != &user);
                s.push((user, turns));
                json_response(200, &json!({"scripts": s.len()}))
            }
            _ => json_response(400, &json!({"error": "expected {user, turns}"})),
        }),
        ("GET", "/__geo/script") => {
            let s = SCRIPTS.lock().unwrap();
            Some(json_response(
                200,
                &json!({"scripts": s.iter().map(|(u, t)| json!({"user": u, "turns": t.len()})).collect::<Vec<_>>()}),
            ))
        }
        // Identifiers the host read from the project's own data (record keys of a tool kit's database): the
        // stand-in reuses them for identifier arguments before it invents any.
        ("PUT", "/__geo/seed_ids") => Some(match serde_json::from_slice::<J>(&req.body) {
            Ok(v) if v["names"].is_object() => {
                let names: Vec<(String, Vec<String>)> = v["names"]
                    .as_object()
                    .unwrap()
                    .iter()
                    .map(|(k, x)| {
                        (
                            k.clone(),
                            x.as_array()
                                .map(|a| a.iter().filter_map(|y| y.as_str().map(str::to_string)).collect())
                                .unwrap_or_default(),
                        )
                    })
                    .collect();
                let mut s = SEED_IDS.lock().unwrap();
                *s = names;
                json_response(200, &json!({"seeded": s.len()}))
            }
            _ => json_response(400, &json!({"error": "expected {names: {name: [ids]}}"})),
        }),
        // The sizes the project's rules care about, by argument name: `{numbers: {name: [{value, up, why}]}, seed}`.
        ("PUT", "/__geo/number_hints") => Some(match serde_json::from_slice::<J>(&req.body) {
            Ok(v) if v["numbers"].is_object() => {
                let hints: Vec<(String, Vec<numbers::Hint>)> = v["numbers"]
                    .as_object()
                    .unwrap()
                    .iter()
                    .map(|(k, x)| {
                        let list = x
                            .as_array()
                            .map(|a| {
                                a.iter()
                                    .filter_map(|h| {
                                        Some(numbers::Hint {
                                            value: h["value"].as_str()?.to_string(),
                                            up: h["up"] == true,
                                            why: h["why"].as_str().unwrap_or("a declared rule").to_string(),
                                        })
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        (k.to_ascii_lowercase().chars().filter(|c| c.is_ascii_alphanumeric()).collect(), list)
                    })
                    .collect();
                let mut s = NUMBER_HINTS.lock().unwrap();
                *s = (hints, v["seed"].as_u64().unwrap_or(0) as usize);
                json_response(200, &json!({"hinted": s.0.len()}))
            }
            _ => json_response(400, &json!({"error": "expected {numbers: {name: [{value, up, why}]}, seed}"})),
        }),
        ("POST", "/__geo/reset") => {
            SCRIPTS.lock().unwrap().clear();
            SEED_IDS.lock().unwrap().clear();
            RESPONSES.lock().unwrap().clear();
            *NUMBER_HINTS.lock().unwrap() = (Vec::new(), 0);
            Some(json_response(200, &json!({"scripts": 0})))
        }
        _ => None,
    }
}

fn reply(req: &Request) -> Reply {
    begin_request(req);
    finish_request(reply_inner(req))
}

fn reply_inner(req: &Request) -> Reply {
    if let Some(r) = admin(req) {
        return Reply::Whole(r);
    }
    let path = req.path.split('?').next().unwrap_or("");
    if req.method == "POST" && path.ends_with("/responses") {
        return responses_reply_inner(req);
    }
    if req.method == "POST" && path.ends_with("/messages") {
        return apis::anthropic_reply(req);
    }
    if req.method == "POST" && apis::is_bedrock(&req.path) {
        return apis::bedrock_reply(req);
    }
    if req.method == "POST" && apis::is_gemini(&req.path) {
        return apis::gemini_reply(req);
    }
    if req.method == "POST" && path.ends_with("/embeddings") {
        return Reply::Whole(embeddings_reply(req));
    }
    if req.method != "POST" || !path.ends_with("/chat/completions") {
        return Reply::Whole(json_response(404, &json!({"error": {"message": "not found"}})));
    }
    let Ok(body) = serde_json::from_slice::<J>(&req.body) else {
        return Reply::Whole(json_response(400, &json!({"error": {"message": "invalid JSON"}})));
    };
    let (message, finish) = respond(&body);
    // A shape-filled answer says so (model-double fidelity, never model behaviour): the completion carries
    // `geometer_fill` (which declaration gave the shape) and a fingerprint naming the stand-in.
    let fill = shaped(&body)
        .filter(|(v, _)| message["content"].as_str() == Some(v.to_string().as_str()))
        .map(|(_, src)| src.as_str());
    let id = completion_id(req);
    let model = body["model"].as_str().unwrap_or("scripted").to_string();
    if body["stream"] == true {
        let mut events = vec![json!({"id": id, "object": "chat.completion.chunk", "created": 0, "model": model,
            "choices": [{"index": 0, "delta": {"role": "assistant"}, "finish_reason": null}]})];
        if let Some(text) = message["content"].as_str() {
            for part in text.split_inclusive(' ') {
                events.push(json!({"id": id, "object": "chat.completion.chunk", "created": 0, "model": model,
                    "choices": [{"index": 0, "delta": {"content": part}, "finish_reason": null}]}));
            }
        }
        for (i, c) in message["tool_calls"].as_array().cloned().unwrap_or_default().iter().enumerate() {
            events.push(json!({"id": id, "object": "chat.completion.chunk", "created": 0, "model": model,
                "choices": [{"index": 0, "delta": {"tool_calls": [{"index": i, "id": c["id"], "type": "function",
                    "function": c["function"]}]}, "finish_reason": null}]}));
        }
        let mut last = json!({"id": id, "object": "chat.completion.chunk", "created": 0, "model": model,
            "choices": [{"index": 0, "delta": {}, "finish_reason": finish}]});
        if let Some(src) = fill {
            last["system_fingerprint"] = json!("geometer-stand-in-synthetic-fill");
            last["geometer_fill"] = json!({"kind": "synthetic", "shape_from": src});
        }
        let ids = IDS_MADE.with(|r| r.borrow().clone());
        if !ids.is_empty() {
            last["geometer_ids"] = J::Array(ids);
        }
        events.push(last);
        return Reply::Stream(events);
    }
    let mut whole = json!({"id": id, "object": "chat.completion", "created": 0, "model": model,
        "choices": [{"index": 0, "message": message, "finish_reason": finish}],
        "usage": {"prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0}});
    if let Some(src) = fill {
        whole["system_fingerprint"] = json!("geometer-stand-in-synthetic-fill");
        whole["geometer_fill"] = json!({"kind": "synthetic", "shape_from": src});
    }
    let ids = IDS_MADE.with(|r| r.borrow().clone());
    if !ids.is_empty() {
        whole["geometer_ids"] = J::Array(ids);
    }
    Reply::Whole(json_response(200, &whole))
}

/// The dimension of a known embedding model (`text-embedding-3-small` 1536); 1536 for any other.
fn embedding_dimension(model: &str) -> usize {
    let m = model.rsplit('/').next().unwrap_or(model);
    match m {
        "text-embedding-3-large" => 3072,
        "text-embedding-3-small" | "text-embedding-ada-002" => 1536,
        _ => 1536,
    }
}

/// A deterministic unit vector from a hash of the input (FNV-1a seeds a splitmix64 stream). Not a meaning:
/// equal inputs give equal vectors, different inputs give different ones.
fn synthetic_embedding(input: &str, dim: usize) -> Vec<f32> {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in input.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    let mut v: Vec<f32> = (0..dim)
        .map(|_| {
            h = h.wrapping_add(0x9e3779b97f4a7c15);
            let mut z = h;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
            z ^= z >> 31;
            ((z >> 11) as f64 / (1u64 << 53) as f64 * 2.0 - 1.0) as f32
        })
        .collect();
    let norm = v.iter().map(|x| f64::from(*x) * f64::from(*x)).sum::<f64>().sqrt() as f32;
    if norm > 0.0 {
        v.iter_mut().for_each(|x| *x /= norm);
    }
    v
}

fn base64_f32(v: &[f32]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes: Vec<u8> = v.iter().flat_map(|x| x.to_le_bytes()).collect();
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for c in bytes.chunks(3) {
        let n =
            (u32::from(c[0]) << 16) | (u32::from(*c.get(1).unwrap_or(&0)) << 8) | u32::from(*c.get(2).unwrap_or(&0));
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

/// `POST /v1/embeddings`: one synthetic unit vector per input, as floats or (the OpenAI Node SDK's default) base64.
/// The answer is labelled synthetic like a shape-filled completion.
fn embeddings_reply(req: &Request) -> Response {
    let Ok(body) = serde_json::from_slice::<J>(&req.body) else {
        return json_response(400, &json!({"error": {"message": "invalid JSON"}}));
    };
    let model = body["model"].as_str().unwrap_or("text-embedding-3-small").to_string();
    let dim = body["dimensions"].as_u64().filter(|d| *d > 0 && *d <= 16384).map(|d| d as usize);
    let dim = dim.unwrap_or_else(|| embedding_dimension(&model));
    let inputs: Vec<String> = match &body["input"] {
        J::String(s) => vec![s.clone()],
        J::Array(items) => {
            items.iter().map(|i| i.as_str().map(str::to_string).unwrap_or_else(|| i.to_string())).collect()
        }
        other => vec![other.to_string()],
    };
    let base64 = body["encoding_format"].as_str() == Some("base64");
    let data: Vec<J> = inputs
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let v = synthetic_embedding(t, dim);
            json!({"object": "embedding", "index": i,
                "embedding": if base64 { json!(base64_f32(&v)) } else { json!(v) }})
        })
        .collect();
    json_response(
        200,
        &json!({"object": "list", "data": data, "model": model,
            "usage": {"prompt_tokens": 0, "total_tokens": 0},
            "system_fingerprint": "geometer-stand-in-synthetic-fill",
            "geometer_fill": {"kind": "synthetic", "shape_from": "a hash of the input"}}),
    )
}

/// A Responses API request (`POST /v1/responses`, the OpenAI Agents SDK's and the AI SDK's default) as the chat
/// completion request the stand-in answers: instructions and `developer`/`system` items become system messages,
/// `function_call` and `function_call_output` items an assistant tool call and a tool result, flat function tools
/// the chat shape, and `text.format` a `response_format`.
fn responses_to_chat(body: &J) -> J {
    let text_of = |c: &J| -> String {
        match c {
            J::String(s) => s.clone(),
            J::Array(parts) => parts.iter().filter_map(|p| p["text"].as_str()).collect::<Vec<_>>().join(""),
            _ => String::new(),
        }
    };
    let mut messages = vec![];
    if let Some(i) = body["instructions"].as_str().filter(|i| !i.is_empty()) {
        messages.push(json!({"role": "system", "content": i}));
    }
    match &body["input"] {
        J::String(s) => messages.push(json!({"role": "user", "content": s})),
        J::Array(items) => {
            for it in items {
                if let Some(s) = it.as_str() {
                    messages.push(json!({"role": "user", "content": s}));
                    continue;
                }
                match it["type"].as_str() {
                    Some("function_call") => {
                        let args = match &it["arguments"] {
                            J::String(s) => json!(s),
                            other => json!(other.to_string()),
                        };
                        messages.push(json!({"role": "assistant", "content": null, "tool_calls": [{
                        "id": it["call_id"], "type": "function",
                        "function": {"name": it["name"], "arguments": args}}]}))
                    }
                    Some("function_call_output") => messages.push(
                        json!({"role": "tool", "tool_call_id": it["call_id"], "content": text_of(&it["output"])}),
                    ),
                    Some("message") | None if it["role"].is_string() => {
                        let role = match it["role"].as_str().unwrap_or("user") {
                            "developer" => "system",
                            r => r,
                        };
                        messages.push(json!({"role": role, "content": text_of(&it["content"])}));
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
    let mut out = json!({"model": body["model"], "messages": messages, "stream": body["stream"]});
    let tools: Vec<J> = body["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| {
            if t["type"] != "function" {
                return None;
            }
            if t["name"].is_string() {
                Some(json!({"type": "function", "function": {"name": t["name"], "description": t["description"], "parameters": t["parameters"]}}))
            } else if t["function"]["name"].is_string() {
                Some(t.clone())
            } else {
                None
            }
        })
        .collect();
    if !tools.is_empty() {
        out["tools"] = J::Array(tools);
    }
    let f = &body["text"]["format"];
    match f["type"].as_str() {
        Some("json_schema") => {
            out["response_format"] = json!({"type": "json_schema", "json_schema": {"name": f["name"], "strict": f["strict"], "schema": f["schema"]}})
        }
        Some("json_object") => out["response_format"] = json!({"type": "json_object"}),
        _ => {}
    }
    out
}

/// The Responses API answer for the same conversation (deterministic, as the chat answer is).
#[cfg(test)]
fn responses_reply(req: &Request) -> Reply {
    begin_request(req);
    finish_request(responses_reply_inner(req))
}

fn responses_reply_inner(req: &Request) -> Reply {
    let Ok(body) = serde_json::from_slice::<J>(&req.body) else {
        return Reply::Whole(json_response(400, &json!({"error": {"message": "invalid JSON"}})));
    };
    let mut chat = responses_to_chat(&body);
    let id = format!("resp_{}", &geo_contracts::Digest::of(&req.body).hex()[..16]);
    // Server-side state: a request that names `previous_response_id` sends only what is new (Microsoft Agent Framework
    // sends just the tool outputs), so the conversation so far is the one this stand-in kept for that response.
    if let Some(prev) = body["previous_response_id"].as_str()
        && let Some(before) = RESPONSES.lock().unwrap().get(prev).cloned()
    {
        let new: Vec<J> = chat["messages"].as_array().cloned().unwrap_or_default();
        let new = if before.first().is_some_and(|m| m["role"] == "system") {
            new.into_iter().skip_while(|m| m["role"] == "system").collect()
        } else {
            new
        };
        chat["messages"] = J::Array(before.into_iter().chain(new).collect());
    }
    let (message, _) = respond(&chat);
    {
        let mut kept = RESPONSES.lock().unwrap();
        if kept.len() > 256 {
            kept.clear();
        }
        let mut all = chat["messages"].as_array().cloned().unwrap_or_default();
        all.push(message.clone());
        kept.insert(id.clone(), all);
    }
    let fill = shaped(&chat)
        .filter(|(v, _)| message["content"].as_str() == Some(v.to_string().as_str()))
        .map(|(_, src)| src.as_str());
    let model = body["model"].as_str().unwrap_or("scripted").to_string();
    let mut output = vec![];
    if let Some(text) = message["content"].as_str() {
        output.push(
            json!({"type": "message", "id": format!("msg_{}", &id[5..]), "status": "completed", "role": "assistant",
            "content": [{"type": "output_text", "text": text, "annotations": [], "logprobs": []}]}),
        );
    }
    for c in message["tool_calls"].as_array().cloned().unwrap_or_default() {
        output.push(
            json!({"type": "function_call", "id": format!("fc_{}", c["id"].as_str().unwrap_or("1")), "call_id": c["id"],
            "name": c["function"]["name"], "arguments": c["function"]["arguments"], "status": "completed"}),
        );
    }
    let mut whole = json!({"id": id, "object": "response", "created_at": 0, "status": "completed", "error": null,
        "incomplete_details": null, "model": model, "output": output, "parallel_tool_calls": true, "tool_choice": "auto",
        "tools": [], "usage": {"input_tokens": 0, "input_tokens_details": {"cached_tokens": 0}, "output_tokens": 0,
            "output_tokens_details": {"reasoning_tokens": 0}, "total_tokens": 0}});
    if let Some(src) = fill {
        whole["metadata"] = json!({"geometer_fill": "synthetic", "shape_from": src});
    }
    if body["stream"] != true {
        return Reply::Whole(json_response(200, &whole));
    }
    // The documented event sequence, one item at a time, ending with the completed response.
    let mut events = vec![
        json!({"type": "response.created", "sequence_number": 0, "response": {"id": id, "object": "response", "status": "in_progress", "model": model, "output": []}}),
    ];
    for (i, item) in whole["output"].as_array().cloned().unwrap_or_default().iter().enumerate() {
        let mut open = item.clone();
        open["status"] = json!("in_progress");
        if open["type"] == "message" {
            open["content"] = json!([]);
        }
        if open["type"] == "function_call" {
            open["arguments"] = json!("");
        }
        events.push(json!({"type": "response.output_item.added", "output_index": i, "item": open}));
        if item["type"] == "message" {
            let text = item["content"][0]["text"].as_str().unwrap_or("");
            let part = json!({"type": "output_text", "text": "", "annotations": [], "logprobs": []});
            events.push(json!({"type": "response.content_part.added", "item_id": item["id"], "output_index": i, "content_index": 0, "part": part}));
            for d in text.split_inclusive(' ') {
                events.push(json!({"type": "response.output_text.delta", "item_id": item["id"], "output_index": i, "content_index": 0, "delta": d, "logprobs": []}));
            }
            events.push(json!({"type": "response.output_text.done", "item_id": item["id"], "output_index": i, "content_index": 0, "text": text, "logprobs": []}));
            events.push(json!({"type": "response.content_part.done", "item_id": item["id"], "output_index": i, "content_index": 0, "part": item["content"][0]}));
        } else {
            events.push(json!({"type": "response.function_call_arguments.delta", "item_id": item["id"], "output_index": i, "delta": item["arguments"]}));
            events.push(json!({"type": "response.function_call_arguments.done", "item_id": item["id"], "output_index": i, "arguments": item["arguments"], "name": item["name"]}));
        }
        events.push(json!({"type": "response.output_item.done", "output_index": i, "item": item}));
    }
    events.push(json!({"type": "response.completed", "response": whole}));
    for (n, e) in events.iter_mut().enumerate() {
        e["sequence_number"] = json!(n);
    }
    Reply::Stream(events)
}

fn event_stream(w: &mut TcpStream, frames: &[Vec<u8>]) -> std::io::Result<()> {
    w.write_all(
        b"HTTP/1.1 200 OK\r\nContent-Type: application/vnd.amazon.eventstream\r\nTransfer-Encoding: chunked\r\n\r\n",
    )?;
    for f in frames {
        w.write_all(format!("{:x}\r\n", f.len()).as_bytes())?;
        w.write_all(f)?;
        w.write_all(b"\r\n")?;
        w.flush()?;
    }
    w.write_all(b"0\r\n\r\n")?;
    w.flush()
}

fn stream(w: &mut TcpStream, events: &[J]) -> std::io::Result<()> {
    w.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n")?;
    let mut send = |s: String| -> std::io::Result<()> {
        w.write_all(format!("{:x}\r\n{s}\r\n", s.len()).as_bytes())?;
        w.flush()
    };
    for e in events {
        // The Responses API names each event (`event: response.completed`) and does not end with `[DONE]`.
        // Anthropic's events are named the same way (`event: message_start`).
        let named = |t: &&str| {
            t.starts_with("response.")
                || [
                    "message_start",
                    "content_block_start",
                    "content_block_delta",
                    "content_block_stop",
                    "message_delta",
                    "message_stop",
                    "ping",
                ]
                .contains(t)
        };
        match e["type"].as_str().filter(named) {
            Some(name) => send(format!("event: {name}\ndata: {e}\n\n"))?,
            None => send(format!("data: {e}\n\n"))?,
        }
    }
    // Only chat completion chunks end with `[DONE]`; Responses, Messages and Gemini streams end on their own event.
    if events.last().is_some_and(|e| e["object"] == "chat.completion.chunk") {
        send("data: [DONE]\n\n".into())?;
    }
    w.write_all(b"0\r\n\r\n")?;
    w.flush()
}

#[cfg(test)]
mod responses_tests {
    use super::*;

    fn req(body: J) -> Request {
        Request {
            method: "POST".into(),
            path: "/v1/responses".into(),
            headers: vec![],
            body: body.to_string().into_bytes(),
        }
    }

    /// The Responses API (the OpenAI Agents SDK's and the AI SDK's default) is answered like a chat completion:
    /// a tool tour for an unknown task, a final message after the tool outputs.
    #[test]
    fn a_responses_request_gets_the_tour_then_a_final_message() {
        let tools = json!([{"type": "function", "name": "lookup_order", "description": "d",
            "parameters": {"type": "object", "properties": {"order_id": {"type": "string"}}, "required": ["order_id"]}}]);
        let Reply::Whole(r) =
            reply(&req(json!({"model": "m", "instructions": "be brief", "input": "hello", "tools": tools})))
        else {
            panic!()
        };
        let v: J = serde_json::from_slice(&r.body).unwrap();
        assert_eq!(v["object"], "response");
        assert_eq!(v["output"][0]["type"], "function_call");
        assert_eq!(v["output"][0]["name"], "lookup_order");
        let call_id = v["output"][0]["call_id"].clone();
        let next = json!({"model": "m", "tools": tools, "input": [
            {"role": "user", "content": [{"type": "input_text", "text": "hello"}]},
            {"type": "function_call", "call_id": call_id, "name": "lookup_order", "arguments": "{}"},
            {"type": "function_call_output", "call_id": call_id, "output": "{\"ok\":true}"}]});
        let Reply::Whole(r) = reply(&req(next)) else { panic!() };
        let v: J = serde_json::from_slice(&r.body).unwrap();
        assert_eq!(v["output"][0]["type"], "message");
        assert_eq!(v["output"][0]["content"][0]["type"], "output_text");
    }

    /// A client that keeps its state on the server sends only the tool outputs and `previous_response_id`: the tour
    /// goes on past the tools already called instead of starting again.
    #[test]
    fn previous_response_id_continues_the_conversation_the_stand_in_kept() {
        let tool = |n: &str| json!({"type": "function", "name": n, "parameters": {"type": "object", "properties": {"order_id": {"type": "string"}}}});
        let tools = json!([tool("lookup_order"), tool("issue_refund")]);
        let call = |v: &J| -> (String, String) {
            (
                v["output"][0]["name"].as_str().unwrap_or("").to_string(),
                v["output"][0]["call_id"].as_str().unwrap_or("").to_string(),
            )
        };
        let Reply::Whole(r) = reply(&req(
            json!({"model": "m", "input": "Refund order 7 please", "instructions": "desk", "tools": tools}),
        )) else {
            panic!()
        };
        let first: J = serde_json::from_slice(&r.body).unwrap();
        let (name, call_id) = call(&first);
        assert_eq!(name, "lookup_order");
        let Reply::Whole(r) = reply(&req(
            json!({"model": "m", "previous_response_id": first["id"], "instructions": "desk", "tools": tools,
            "input": [{"type": "function_call_output", "call_id": call_id, "output": "{\"id\": \"7\"}"}]}),
        )) else {
            panic!()
        };
        let second: J = serde_json::from_slice(&r.body).unwrap();
        assert_eq!(call(&second).0, "issue_refund", "the tour goes on with the tool not yet called: {second}");
    }

    #[test]
    fn a_declared_text_format_is_filled_and_streams_end_with_the_completed_response() {
        let body = json!({"model": "m", "input": "x", "text": {"format": {"type": "json_schema", "name": "r", "strict": true,
            "schema": {"type": "object", "properties": {"is_relevant": {"type": "boolean"}, "reasoning": {"type": "string"}}, "required": ["is_relevant", "reasoning"]}}}});
        let Reply::Whole(r) = reply(&req(body.clone())) else { panic!() };
        let v: J = serde_json::from_slice(&r.body).unwrap();
        let text: J = serde_json::from_str(v["output"][0]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert!(text["is_relevant"].is_boolean());
        assert_eq!(v["metadata"]["geometer_fill"], "synthetic");
        let mut s = body;
        s["stream"] = json!(true);
        let Reply::Stream(events) = reply(&req(s)) else { panic!() };
        assert_eq!(events.first().unwrap()["type"], "response.created");
        assert_eq!(events.last().unwrap()["type"], "response.completed");
        assert!(events.iter().any(|e| e["type"] == "response.output_text.delta"));
    }

    #[test]
    fn responses_handles_nested_tools_query_strings_and_text_only_replies() {
        let mut r_req = req(json!({
            "model": "gpt-4o",
            "input": [{"role": "user", "content": "Just say hi"}],
            "tools": [{"type": "function", "function": {"name": "check_status", "parameters": {"type": "object", "properties": {"id": {"type": "string"}}, "required": ["id"]}}}]
        }));
        r_req.path = "/v1/responses?api-version=2025-04-01".into();
        let Reply::Whole(r) = reply(&r_req) else { panic!() };
        assert_eq!(r.status, 200);
        let v: J = serde_json::from_slice(&r.body).unwrap();
        assert_eq!(v["status"], "completed");
        assert_eq!(v["output"][0]["type"], "function_call");
        assert_eq!(v["output"][0]["name"], "check_status");

        // Text-only reply without tools returns completed message item.
        let Reply::Whole(r2) = reply(&req(json!({"model": "gpt-4o", "input": "hello"}))) else { panic!() };
        assert_eq!(r2.status, 200);
        let v2: J = serde_json::from_slice(&r2.body).unwrap();
        assert_eq!(v2["status"], "completed");
        assert_eq!(v2["output"][0]["type"], "message");
        assert_eq!(v2["output"][0]["status"], "completed");
        assert!(v2["output"][0]["content"][0]["text"].is_string());
    }
}

#[cfg(test)]
mod tour_tests {
    use super::*;

    /// A task the stand-in does not know, from an agent that offered tools: one call per tool with
    /// arguments built from its schema (zero-configuration onboarding's baseline trial).
    #[test]
    fn a_tour_reuses_identifiers_from_results_and_seeds_before_inventing() {
        let tools = json!([
            {"type": "function", "function": {"name": "get_user_details", "parameters": {"type": "object",
                "properties": {"user_id": {"type": "string"}}, "required": ["user_id"]}}},
            {"type": "function", "function": {"name": "cancel_reservation", "parameters": {"type": "object",
                "properties": {"reservation_id": {"type": "string"}}, "required": ["reservation_id"]}}},
        ]);
        // Nothing known: the read goes first with an invented, labelled id; the write waits for a later turn.
        IDS_MADE.with(|r| r.borrow_mut().clear());
        let first = take_tour(tour_calls_with(&tools, Some(&ids::IdPool::default()), None));
        assert_eq!(first.len(), 1);
        assert_eq!(first[0]["function"]["name"], "get_user_details");
        let made = IDS_MADE.with(|r| r.borrow().clone());
        assert_eq!(made[0]["origin"], "invented");
        // With a seed the read uses it.
        let seeded = ids::IdPool::from_messages(&[], &[("user".into(), vec!["mia_li_3668".into()])]);
        let c = &tour_calls_with(&tools, Some(&seeded), None)[0];
        assert_eq!(c["function"]["arguments"], json!({"user_id": "mia_li_3668"}).to_string());
        // After the read's result is in the conversation, the write gets a real reservation.
        let msgs = vec![
            json!({"role": "user", "content": "{\"task\": 1}"}),
            json!({"role": "assistant", "tool_calls": [{"id": "call_1", "type": "function", "function": {"name": "get_user_details", "arguments": "{}"}}]}),
            json!({"role": "tool", "tool_call_id": "call_1", "content": json!({"user_id": "mia_li_3668", "reservations": ["4WQJ2M"]}).to_string()}),
        ];
        IDS_MADE.with(|r| r.borrow_mut().clear());
        let more = tour_more(&msgs, &tools);
        assert_eq!(more.len(), 1);
        assert_eq!(more[0]["function"]["name"], "cancel_reservation");
        assert_eq!(more[0]["function"]["arguments"], json!({"reservation_id": "4WQJ2M"}).to_string());
        let made = IDS_MADE.with(|r| r.borrow().clone());
        assert_eq!(
            (made[0]["origin"].as_str(), made[0]["from"].as_str()),
            (Some("reused"), Some("an earlier tool result"))
        );
        // When only writes remain and nothing fits, they are still called, labelled invented.
        let only = take_tour(tour_calls_with(&json!([tools[1].clone()]), Some(&ids::IdPool::default()), None));
        assert_eq!(only.len(), 1);
    }

    #[test]
    fn the_tour_visits_both_sides_of_a_threshold_across_tasks() {
        let tools = json!([{"type": "function", "function": {"name": "spawn_resource", "parameters": {
            "type": "object", "required": ["event_id", "count"],
            "properties": {"event_id": {"type": "string"}, "count": {"type": "integer"}}}}}]);
        let hints = vec![(
            "count".to_string(),
            vec![
                numbers::Hint { value: "100".into(), up: false, why: "at the threshold".into() },
                numbers::Hint { value: "101".into(), up: true, why: "just above".into() },
            ],
        )];
        let count = |seed: usize| -> i64 {
            let n = numbers::Numbers::new(&hints, seed, &[]);
            let c = take_tour(tour_calls_with(&tools, Some(&ids::IdPool::default()), Some(&n)));
            let args: J = serde_json::from_str(c[0]["function"]["arguments"].as_str().unwrap()).unwrap();
            args["count"].as_i64().unwrap()
        };
        let seen: Vec<i64> = (0..4).map(count).collect();
        assert!(seen.contains(&100) && seen.contains(&101), "{seen:?}");
        assert_eq!(seen, (0..4).map(count).collect::<Vec<_>>(), "the same seed gives the same number");
        // No hints: 1 as before.
        let plain = take_tour(tour_calls_with(&tools, Some(&ids::IdPool::default()), None));
        assert!(plain[0]["function"]["arguments"].as_str().unwrap().contains("\"count\":1"));
    }

    #[test]
    fn the_stand_in_does_not_make_up_an_approval_id() {
        // A strict schema lists an optional approval as required.
        let tools = json!([{"type": "function", "function": {"name": "place_order", "parameters": {
            "type": "object", "required": ["request_id", "approval"],
            "properties": {"request_id": {"type": "string"}, "approval": {"type": "string"}}}}}]);
        let call = take_tour(tour_calls_with(&tools, Some(&ids::IdPool::default()), None));
        let args: J = serde_json::from_str(call[0]["function"]["arguments"].as_str().unwrap()).unwrap();
        assert_eq!(args["approval"], "");
    }

    #[test]
    fn an_unknown_task_tours_the_offered_tools() {
        let body = json!({
            "messages": [{"role": "user", "content": "{\"task\":\"Use each available tool once.\"}"}],
            "tools": [
                {"type": "function", "function": {"name": "refund", "parameters": {"type": "object",
                    "properties": {"order_id": {"type": "string"}, "amount": {"type": "string"}, "note": {"type": "string"}},
                    "required": ["order_id", "amount"]}}},
                {"type": "function", "function": {"name": "send_email", "parameters": {"type": "object",
                    "properties": {"to": {"type": "string"}}, "required": ["to"]}}}
            ]
        });
        let (msg, finish) = respond(&body);
        assert_eq!(finish, "tool_calls");
        let calls = msg["tool_calls"].as_array().unwrap();
        assert_eq!(calls.len(), 2);
        let args: J = serde_json::from_str(calls[0]["function"]["arguments"].as_str().unwrap()).unwrap();
        assert_eq!(args, json!({"order_id": "order_id-1", "amount": "10.00"}));
        assert_eq!(calls[1]["function"]["name"], "send_email");
        // Without tools the answer is unchanged.
        let (msg, finish) = respond(&json!({"messages": [{"role": "user", "content": "{}"}]}));
        assert_eq!(finish, "stop");
        assert!(msg["content"].as_str().unwrap().contains("structured refund tasks"));
        // A loop that keeps no conversation takes the tour one tool per turn, by the length of its progress array.
        let turn = |n: usize| {
            let obs: Vec<J> = (0..n).map(|i| json!({"tool": format!("t{i}"), "result": {}})).collect();
            let content = json!({"request": {"id": 1}, "observations": obs}).to_string();
            let (msg, _) =
                respond(&json!({"messages": [{"role": "user", "content": content}], "tools": body["tools"]}));
            msg["tool_calls"]
                .as_array()
                .unwrap()
                .iter()
                .map(|c| c["function"]["name"].as_str().unwrap().to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(turn(0), vec!["refund"]);
        assert_eq!(turn(1), vec!["send_email"]);
        assert_eq!(turn(9), vec!["send_email"], "past the end it stays on the last tool");
        // A declared refund task still wins over the tour.
        let (_, finish) = respond(
            &json!({"messages": [{"role": "user", "content": "{\"refunds\":[{\"order_id\":\"o\",\"amount\":\"1\",\"refund_request\":\"r\"}]}"}], "tools": body["tools"]}),
        );
        assert_eq!(finish, "tool_calls");
    }
}

#[cfg(test)]
mod union_tests {
    use super::*;

    /// Strict function schemas write an optional object as a union with null (or `type: [.., "null"]`), and share
    /// object shapes by `$ref`: a required object is built from its shape (a `$ref` too), and an optional object or
    /// email address is left out (null), because a made-up one would contradict the project's own scope.
    #[test]
    fn unions_nullable_types_and_refs_give_an_object_not_a_string() {
        let schema = json!({"type": "object", "$defs": {"b": {"type": "object", "properties": {"tenant": {"type": "string"}, "kind": {"enum": ["local", "stripe"]}}, "required": ["tenant", "kind"]}},
            "properties": {"binding": {"anyOf": [{"type": "object", "properties": {"tenant": {"type": "string"}}, "required": ["tenant"]}, {"type": "null"}]},
                "shared": {"$ref": "#/$defs/b"}, "maybe": {"type": ["integer", "null"]}, "q": {"type": "string"},
                "choice": {"anyOf": [{"type": "object", "properties": {"tenant": {"type": "string"}}, "required": ["tenant"]}, {"type": "string"}]},
                "customerEmail": {"anyOf": [{"type": "string", "format": "email"}, {"type": "null"}]},
                "mustEmail": {"type": "string", "format": "email"}},
            "required": ["binding", "shared", "maybe", "q", "choice", "customerEmail", "mustEmail"]});
        let a = example_args(&schema, "");
        assert_eq!(
            a,
            json!({"binding": null, "shared": {"tenant": "tenant-1", "kind": "local"}, "maybe": 1, "q": "q-1",
                "choice": {"tenant": "tenant-1"}, "customerEmail": null, "mustEmail": "user@customer.example"})
        );
    }
}

#[cfg(test)]
mod shaped_tests {
    use super::*;

    /// ADR-0025: precedence is unchanged (scripts, declared refund tasks and the tool tour win); a declared
    /// shape only replaces the "I can only process structured refund tasks" answer.
    #[test]
    fn a_declared_shape_answers_only_where_the_stand_in_had_nothing_to_say() {
        let prompt = "Reply in this JSON format: {\"reviews\": [{\"lineNumber\": <line_number>, \"reviewComment\": \"<comment>\"}]}";
        let body = json!({"model": "m", "messages": [{"role": "user", "content": prompt}]});
        let (msg, finish) = respond(&body);
        assert_eq!(finish, "stop");
        let v: J = serde_json::from_str(msg["content"].as_str().unwrap()).unwrap();
        assert_eq!(v["reviews"][0]["lineNumber"], 1);
        // Tools offered: the tour still wins.
        let mut with_tools = body.clone();
        with_tools["tools"] = json!([{"type": "function", "function": {"name": "t", "parameters": {"type": "object", "properties": {}}}}]);
        assert_eq!(respond(&with_tools).1, "tool_calls");
        // After tool results the shape is answered.
        let mut after = body.clone();
        after["messages"] = json!([{"role": "user", "content": prompt}, {"role": "tool", "content": "{}"}]);
        assert!(serde_json::from_str::<J>(respond(&after).0["content"].as_str().unwrap()).is_ok());
        // A declared refund task is unchanged.
        let refund = json!({"messages": [{"role": "user", "content": "{\"refunds\":[{\"order_id\":\"o\",\"amount\":\"1\",\"refund_request\":\"r\"}]}"}], "response_format": {"type": "json_object"}});
        assert_eq!(respond(&refund).1, "tool_calls");
    }

    #[test]
    fn a_filled_answer_is_labelled_synthetic_and_others_are_not() {
        let mk = |content: &str, rf: bool| {
            Request {
            method: "POST".into(),
            path: "/v1/chat/completions".into(),
            headers: vec![],
            body: json!({"messages": [{"role": "user", "content": content}], "response_format": if rf { json!({"type": "json_object"}) } else { J::Null }})
                .to_string()
                .into_bytes(),
        }
        };
        let Reply::Whole(r) = reply(&mk("Reply in this JSON format: {\"a\": <a_number>}", true)) else { panic!() };
        let v: J = serde_json::from_slice(&r.body).unwrap();
        assert_eq!(v["geometer_fill"], json!({"kind": "synthetic", "shape_from": "json_example_in_prompt"}));
        let Reply::Whole(r) = reply(&mk("hi", false)) else { panic!() };
        assert!(serde_json::from_slice::<J>(&r.body).unwrap().get("geometer_fill").is_none());
    }
}

#[cfg(test)]
mod retry_tests {
    use super::*;

    /// ADR-0042: a tool result that says to try again (the OpenAI Agents SDK's default failure text, or an
    /// in-process tool's timeout) gets the same call once more, never a second time; other errors do not.
    #[test]
    fn a_try_again_result_is_retried_once_with_the_same_arguments() {
        let call = |id: &str| json!({"id": id, "type": "function", "function": {"name": "issue_refund", "arguments": "{\"order_id\":\"o1\"}"}});
        let first = json!({"messages": [
            {"role": "user", "content": "refund o1"},
            {"role": "assistant", "content": null, "tool_calls": [call("call_1")]},
            {"role": "tool", "tool_call_id": "call_1", "content": "An error occurred while running the tool. Please try again."}]});
        let (msg, finish) = respond(&first);
        assert_eq!(finish, "tool_calls");
        assert_eq!(msg["tool_calls"][0]["function"], call("x")["function"]);
        let mut second = first.clone();
        let msgs = second["messages"].as_array_mut().unwrap();
        msgs.push(json!({"role": "assistant", "content": null, "tool_calls": [call("call_retry_2")]}));
        msgs.push(json!({"role": "tool", "tool_call_id": "call_retry_2", "content": "The request timed out. Please try again."}));
        assert_eq!(respond(&second).1, "stop", "at most two identical calls");
        let other = json!({"messages": [
            {"role": "user", "content": "refund o1"},
            {"role": "assistant", "content": null, "tool_calls": [call("call_1")]},
            {"role": "tool", "tool_call_id": "call_1", "content": "{\"error\":\"timed out\"}"}]});
        assert_eq!(respond(&other).1, "stop", "an error that does not say to try again is not retried");
    }

    /// After a handoff the next agent offers its own tools: the tour goes on with the ones not used yet, and
    /// a declared refund task never tours.
    #[test]
    fn a_tour_continues_on_tools_not_used_yet() {
        let tool = |n: &str| json!({"type": "function", "function": {"name": n, "parameters": {"type": "object", "properties": {}}}});
        let call =
            |id: &str, n: &str| json!({"id": id, "type": "function", "function": {"name": n, "arguments": "{}"}});
        let body = json!({"messages": [
            {"role": "user", "content": "Can I change my seat?"},
            {"role": "assistant", "content": null, "tool_calls": [call("call_1", "get_trip_details"), call("call_2", "transfer_to_seat_agent")]},
            {"role": "tool", "tool_call_id": "call_1", "content": "ok"},
            {"role": "tool", "tool_call_id": "call_2", "content": "{\"assistant\": \"Seat Agent\"}"}],
            "tools": [tool("update_seat"), tool("transfer_to_seat_agent"), tool("display_seat_map")]});
        let (msg, finish) = respond(&body);
        assert_eq!(finish, "tool_calls");
        let names: Vec<&str> =
            msg["tool_calls"].as_array().unwrap().iter().map(|c| c["function"]["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["update_seat", "display_seat_map"]);
        assert_eq!(msg["tool_calls"][0]["id"], "call_tour_3");
        let mut done = body.clone();
        done["tools"] = json!([tool("get_trip_details")]);
        assert_eq!(respond(&done).1, "stop", "every offered tool was used");
        let mut refund = body.clone();
        refund["messages"][0]["content"] =
            json!("{\"refunds\":[{\"order_id\":\"o\",\"amount\":\"1\",\"refund_request\":\"r\"}]}");
        assert_eq!(respond(&refund).1, "stop", "a declared task is not a tour");
        // A handoff the framework ignored (one per turn) is still to be used.
        let mut ignored = body.clone();
        let msgs = ignored["messages"].as_array_mut().unwrap();
        msgs[1]["tool_calls"].as_array_mut().unwrap().push(call("call_3", "transfer_to_refunds_agent"));
        msgs.push(json!({"role": "tool", "tool_call_id": "call_3", "content": "Multiple handoffs detected, ignoring this one."}));
        ignored["tools"] = json!([tool("transfer_to_refunds_agent"), tool("update_seat")]);
        let (msg, _) = respond(&ignored);
        let names: Vec<&str> =
            msg["tool_calls"].as_array().unwrap().iter().map(|c| c["function"]["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["transfer_to_refunds_agent", "update_seat"]);
    }

    #[test]
    fn final_answer_is_called_alone_after_the_other_tools() {
        let tool = |n: &str| json!({"type": "function", "function": {"name": n, "parameters": {"type": "object", "properties": {}}}});
        let tools = json!([tool("lookup_order"), tool("final_answer"), tool("issue_refund")]);
        let names = |m: &J| -> Vec<String> {
            m["tool_calls"]
                .as_array()
                .unwrap()
                .iter()
                .map(|c| c["function"]["name"].as_str().unwrap().to_string())
                .collect()
        };
        let (first, _) = respond(&json!({"messages": [{"role": "user", "content": "Refund order 1"}], "tools": tools}));
        assert_eq!(
            names(&first),
            ["lookup_order", "issue_refund"],
            "smolagents refuses other calls beside final_answer"
        );
        let used =
            |n: &str, id: &str| json!({"id": id, "type": "function", "function": {"name": n, "arguments": "{}"}});
        let (next, _) = respond(&json!({"messages": [{"role": "user", "content": "Refund order 1"},
            {"role": "assistant", "content": null, "tool_calls": [used("lookup_order", "a"), used("issue_refund", "b")]},
            {"role": "tool", "tool_call_id": "a", "content": "ok"}, {"role": "tool", "tool_call_id": "b", "content": "ok"}], "tools": tools}));
        assert_eq!(names(&next), ["final_answer"]);
        // smolagents keeps the calls as text and sends each result as a user message.
        let (text_next, _) = respond(&json!({"messages": [{"role": "user", "content": "Refund order 1"},
            {"role": "assistant", "content": "Calling tools:\n[{'id': 'call_1', 'type': 'function', 'function': {'name': 'lookup_order', 'arguments': {}}}]"},
            {"role": "user", "content": "Observation:\nok"}], "tools": tools}));
        assert_eq!(
            names(&text_next),
            ["issue_refund"],
            "the tour goes on past the tool already called, not back to the first"
        );
    }
}

#[cfg(test)]
mod embeddings_tests {
    use super::*;

    fn ask(body: J) -> J {
        let r = embeddings_reply(&Request {
            method: "POST".into(),
            path: "/v1/embeddings".into(),
            headers: vec![],
            body: serde_json::to_vec(&body).unwrap(),
        });
        assert_eq!(r.status, 200);
        serde_json::from_slice(&r.body).unwrap()
    }

    #[test]
    fn floats_have_the_known_model_dimension_are_unit_and_repeat() {
        let a = ask(json!({"model": "text-embedding-3-small", "input": ["refund policy", "shipping"]}));
        let v0: Vec<f64> = a["data"][0]["embedding"].as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect();
        assert_eq!(v0.len(), 1536);
        assert!((v0.iter().map(|x| x * x).sum::<f64>() - 1.0).abs() < 1e-4);
        assert_eq!(a["data"].as_array().unwrap().len(), 2);
        assert_eq!(a["data"][1]["index"], 1);
        assert_eq!(a["geometer_fill"]["kind"], "synthetic");
        // The same input gives the same vector; another input another.
        let b = ask(json!({"model": "text-embedding-3-small", "input": "refund policy"}));
        assert_eq!(a["data"][0]["embedding"], b["data"][0]["embedding"]);
        assert_ne!(a["data"][0]["embedding"], a["data"][1]["embedding"]);
    }

    #[test]
    fn dimensions_wins_and_base64_is_the_same_vector_as_little_endian_floats() {
        let f = ask(json!({"model": "text-embedding-3-small", "input": "x", "dimensions": 8}));
        let fl: Vec<f32> =
            f["data"][0]["embedding"].as_array().unwrap().iter().map(|x| x.as_f64().unwrap() as f32).collect();
        assert_eq!(fl.len(), 8);
        let b =
            ask(json!({"model": "text-embedding-3-small", "input": "x", "dimensions": 8, "encoding_format": "base64"}));
        let text = b["data"][0]["embedding"].as_str().unwrap();
        assert_eq!(text, base64_f32(&fl));
        assert_eq!(text.len(), 44); // 32 bytes
        assert_eq!(base64_f32(&[]), "");
        assert_eq!(embedding_dimension("openai/text-embedding-3-large"), 3072);
        assert_eq!(embedding_dimension("something-else"), 1536);
    }
}

#[cfg(test)]
mod instructed_tests {
    use super::*;

    fn tools() -> J {
        json!([
            {"type": "function", "function": {"name": "issue_refund", "parameters": {"type": "object"}}},
            {"type": "function", "function": {"name": "issue_subscription_credit", "parameters": {"type": "object"}}}
        ])
    }

    #[test]
    fn a_prompt_that_says_to_call_a_tool_with_exact_json_gets_that_call_and_no_tour() {
        let cmd = r#"{"caseId":"case_1","orderId":"DEMO-1","amount":5,"idempotencyKey":"case_1:turn_1"}"#;
        let prompt = format!("Call issue_refund once with exactly this immutable command JSON: {cmd}");
        let body = json!({"messages": [{"role": "user", "content": prompt}], "tools": tools()});
        let (m, finish) = respond(&body);
        assert_eq!(finish, "tool_calls");
        let calls = m["tool_calls"].as_array().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0]["function"]["name"], "issue_refund");
        assert_eq!(
            serde_json::from_str::<J>(calls[0]["function"]["arguments"].as_str().unwrap()).unwrap(),
            serde_json::from_str::<J>(cmd).unwrap()
        );
        // With the tool's result in, the conversation ends: the other tool is not toured.
        let done = json!({"messages": [
            {"role": "user", "content": prompt}, m.clone(),
            {"role": "tool", "tool_call_id": "call_instructed_1", "content": "{\"status\":\"executed\"}"}], "tools": tools()});
        let (m2, finish2) = respond(&done);
        assert_eq!(finish2, "stop");
        assert!(m2["tool_calls"].is_null());
    }

    #[test]
    fn a_prompt_that_names_no_offered_tool_is_not_an_instruction() {
        assert!(instructed("Call someone else with {\"a\":1}", &tools()).is_none());
        assert!(instructed("Call issue_refund please", &tools()).is_none());
    }
}

#[cfg(test)]
mod choices_header_tests {
    use super::*;

    #[test]
    fn a_request_with_the_choices_header_is_answered_with_them_and_says_which_it_made() {
        let schema = json!({"type": "object", "properties": {"recommendRefund": {"type": "boolean"}, "resolutionAction": {"type": "string", "enum": ["none", "refund"]}}});
        let body = json!({"model": "m", "input": "Draft.", "text": {"format": {"type": "json_schema", "name": "x", "strict": true, "schema": schema}}});
        let header = percent_encode(&json!({"toward": ["refund"], "ground": true}).to_string());
        let ask = |headers: Vec<(String, String)>| {
            let r = responses_reply(&Request {
                method: "POST".into(),
                path: "/v1/responses".into(),
                headers,
                body: serde_json::to_vec(&body).unwrap(),
            });
            let Reply::Whole(resp) = r else { panic!("whole") };
            resp
        };
        let with = ask(vec![(CHOICES_HEADER.into(), header)]);
        let v: J = serde_json::from_slice(&with.body).unwrap();
        let text = v["output"][0]["content"][0]["text"].as_str().unwrap();
        let answer: J = serde_json::from_str(text).unwrap();
        assert_eq!(
            (answer["recommendRefund"].clone(), answer["resolutionAction"].clone()),
            (json!(true), json!("refund"))
        );
        let made = with.headers.iter().find(|(k, _)| k == MADE_HEADER).map(|(_, v)| percent_decode(v)).unwrap();
        let made: J = serde_json::from_str(&made).unwrap();
        assert!(made.as_array().unwrap().iter().any(|m| m["field"] == "recommendRefund" && m["value"] == true));
        // Without the header: the plain fill, and no claim of choices.
        let without = ask(vec![]);
        let v: J = serde_json::from_slice(&without.body).unwrap();
        let answer: J = serde_json::from_str(v["output"][0]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(answer["recommendRefund"], false);
        assert!(without.headers.iter().all(|(k, _)| k != MADE_HEADER));
        assert_eq!(percent_decode(&percent_encode("a b\u{e9}{\"x\"}")), "a b\u{e9}{\"x\"}");
    }
}
