//! A stand-in for llama.cpp's `llama-server`, answering chat completions as each test scripts them.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use futures::stream::{self, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpListener;

/// How to answer one request.
pub enum Step {
    /// Fail with this status before streaming anything.
    Status(u16),
    /// Stream these pieces, then say the reply is finished.
    Reply(&'static [&'static str]),
    /// Stream these pieces, then close the connection as if the server had died.
    Drop(&'static [&'static str]),
    /// Stream these pieces, then keep the connection open without sending more.
    Hang(&'static [&'static str]),
    /// Stream the first pieces as reasoning and the second as the reply, then say the reply is finished.
    Reason(&'static [&'static str], &'static [&'static str]),
    /// Stream these pieces as reasoning, then close the connection as if the server had died.
    DropReasoning(&'static [&'static str]),
    /// Stream a call to the tool named first, its arguments in the pieces that follow, then say the reply is finished with tool calls.
    Call(&'static str, &'static [&'static str]),
    /// Stream a call as [`Step::Call`] does, then say the reply is finished at the token limit, as when a model runs out of context partway through a call.
    CutOffCall(&'static str, &'static [&'static str]),
    /// Stream the first pieces as the reply's text, then a call as [`Step::Call`] does.
    SayThenCall(
        &'static [&'static str],
        &'static str,
        &'static [&'static str],
    ),
}

/// The id the fake gives every tool call.
pub const CALL_ID: &str = "call_fake";

/// A request as the fake received it.
#[derive(Clone, Debug)]
pub struct Request {
    pub body: Value,
    pub authorization: Option<String>,
    pub user_agent: Option<String>,
}

#[derive(Default)]
struct Shared {
    models: Vec<String>,
    script: Mutex<VecDeque<Step>>,
    requests: Mutex<Vec<Request>>,
}

pub struct FakeLlama {
    /// The base URL to give the provider.
    pub url: String,
    shared: Arc<Shared>,
}

impl FakeLlama {
    /// Starts a fake serving one model, `fake`, that answers its requests with `script`, in order, and panics on any past its end.
    pub async fn start(script: impl IntoIterator<Item = Step>) -> Self {
        Self::serving(&["fake"], script).await
    }

    /// Starts a fake listing `models`, that answers its requests with `script`.
    pub async fn serving(models: &[&str], script: impl IntoIterator<Item = Step>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let shared = Arc::new(Shared {
            models: models.iter().map(|m| (*m).to_owned()).collect(),
            script: Mutex::new(script.into_iter().collect()),
            requests: Mutex::default(),
        });
        let router = Router::new()
            .route("/v1/models", get(list_models))
            .route("/v1/chat/completions", post(completions))
            .with_state(shared.clone());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self { url, shared }
    }

    /// The requests received so far, oldest first.
    pub fn requests(&self) -> Vec<Request> {
        self.shared.requests.lock().unwrap().clone()
    }
}

async fn list_models(State(shared): State<Arc<Shared>>) -> Response {
    let data: Vec<Value> = shared
        .models
        .iter()
        .map(|id| json!({ "id": id, "object": "model", "owned_by": "llamacpp" }))
        .collect();
    axum::Json(json!({ "object": "list", "data": data })).into_response()
}

async fn completions(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    body: String,
) -> Response {
    shared.requests.lock().unwrap().push(Request {
        body: serde_json::from_str(&body).unwrap(),
        authorization: headers
            .get(header::AUTHORIZATION)
            .map(|v| v.to_str().unwrap().to_owned()),
        user_agent: headers
            .get(header::USER_AGENT)
            .map(|v| v.to_str().unwrap().to_owned()),
    });
    // Like llama.cpp, a request is refused before anything is generated if any call it hands back has arguments that don't parse.
    let messages = shared.requests.lock().unwrap().last().unwrap().body["messages"].clone();
    let unparsed = messages
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|m| m["tool_calls"].as_array().into_iter().flatten())
        .filter_map(|call| call["function"]["arguments"].as_str())
        .any(|arguments| serde_json::from_str::<Value>(arguments).is_err());
    if unparsed {
        let error = json!({ "error": { "code": 500, "message": "Failed to parse tool call arguments as JSON" } });
        return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response();
    }
    let step = shared
        .script
        .lock()
        .unwrap()
        .pop_front()
        .expect("a request past the end of the script");
    let call = match step {
        Step::Call(name, arguments) => Some((&[][..], name, arguments, "tool_calls")),
        Step::CutOffCall(name, arguments) => Some((&[][..], name, arguments, "length")),
        Step::SayThenCall(text, name, arguments) => Some((text, name, arguments, "tool_calls")),
        _ => None,
    };
    if let Some((text, name, arguments, finish_reason)) = call {
        let first = json!({ "tool_calls": [{
                "index": 0,
                "id": CALL_ID,
                "type": "function",
                "function": { "name": name, "arguments": "" },
            }] });
        let events: Vec<String> = text
            .iter()
            .map(|piece| chunk(json!({ "content": piece }), Value::Null))
            .chain([chunk(first, Value::Null)])
            .chain(arguments.iter().map(|piece| {
                let delta = json!({ "tool_calls": [{
                        "index": 0,
                        "function": { "arguments": piece },
                    }] });
                chunk(delta, Value::Null)
            }))
            .chain([
                chunk(json!({}), json!(finish_reason)),
                "data: [DONE]\n\n".to_owned(),
            ])
            .collect();
        let body = stream::iter(events).map(Ok::<_, std::convert::Infallible>);
        return (
            [(header::CONTENT_TYPE, "text/event-stream")],
            Body::from_stream(body),
        )
            .into_response();
    }
    let (reasoning, pieces, end): (&[&str], &[&str], _) = match step {
        Step::Call(..) | Step::CutOffCall(..) | Step::SayThenCall(..) => {
            unreachable!("calls are answered above")
        }
        Step::Status(status) => {
            return (StatusCode::from_u16(status).unwrap(), "scripted failure").into_response();
        }
        Step::Reply(pieces) => (&[], pieces, Some(true)),
        Step::Drop(pieces) => (&[], pieces, Some(false)),
        Step::Hang(pieces) => (&[], pieces, None),
        Step::Reason(reasoning, pieces) => (reasoning, pieces, Some(true)),
        Step::DropReasoning(reasoning) => (reasoning, &[], Some(false)),
    };
    let mut events: Vec<String> = reasoning
        .iter()
        .map(|piece| chunk(json!({ "reasoning_content": piece }), Value::Null))
        .chain(
            pieces
                .iter()
                .map(|piece| chunk(json!({ "content": piece }), Value::Null)),
        )
        .collect();
    if end == Some(true) {
        events.push(chunk(json!({}), json!("stop")));
        let include_usage = shared.requests.lock().unwrap().last().unwrap().body["stream_options"]
            ["include_usage"]
            == json!(true);
        let timings = json!({
            "cache_n": 2,
            "prompt_n": 5,
            "prompt_ms": 12.5,
            "prompt_per_token_ms": 2.5,
            "prompt_per_second": 400.0,
            "predicted_n": reasoning.len() + pieces.len(),
            "predicted_ms": 250.0,
            "predicted_per_token_ms": 50.0,
            "predicted_per_second": 20.0,
        });
        // Like llama.cpp, the timings go on the last chunk: the usage chunk if asked for, or else the one that finishes.
        if include_usage {
            let usage = json!({
                "completion_tokens": reasoning.len() + pieces.len(),
                "prompt_tokens": 7,
                "total_tokens": 7 + reasoning.len() + pieces.len(),
                "prompt_tokens_details": { "cached_tokens": 2 },
            });
            let mut last = envelope(json!([]));
            last["usage"] = usage;
            last["timings"] = timings;
            events.push(format!("data: {last}\n\n"));
        } else {
            let mut last = envelope(json!([{ "index": 0, "delta": {}, "finish_reason": "stop" }]));
            last["timings"] = timings;
            *events.last_mut().unwrap() = format!("data: {last}\n\n");
        }
        events.push("data: [DONE]\n\n".to_owned());
    }
    let body = stream::iter(events).map(Ok::<_, std::convert::Infallible>);
    let body = match end {
        None => Body::from_stream(body.chain(stream::pending())),
        Some(_) => Body::from_stream(body),
    };
    ([(header::CONTENT_TYPE, "text/event-stream")], body).into_response()
}

/// The id the fake gives every completion.
pub const COMPLETION_ID: &str = "chatcmpl-fake";

/// The fingerprint the fake gives every chunk, in llama.cpp's form.
pub const FINGERPRINT: &str = "b7000-0123abcd";

/// An event carrying one chunk of a streamed completion, as llama.cpp sends it.
fn chunk(delta: Value, finish_reason: Value) -> String {
    let chunk = envelope(json!([{ "index": 0, "delta": delta, "finish_reason": finish_reason }]));
    format!("data: {chunk}\n\n")
}

/// A chunk with `choices`, and the fields llama.cpp puts on every chunk.
fn envelope(choices: Value) -> Value {
    json!({
        "choices": choices,
        "created": 1_700_000_000,
        "id": COMPLETION_ID,
        "model": "fake-served",
        "system_fingerprint": FINGERPRINT,
        "object": "chat.completion.chunk",
    })
}
