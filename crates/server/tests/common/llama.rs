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
}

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
    let step = shared
        .script
        .lock()
        .unwrap()
        .pop_front()
        .expect("a request past the end of the script");
    let (reasoning, pieces, end): (&[&str], &[&str], _) = match step {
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
        events.push("data: [DONE]\n\n".to_owned());
    }
    let body = stream::iter(events).map(Ok::<_, std::convert::Infallible>);
    let body = match end {
        None => Body::from_stream(body.chain(stream::pending())),
        Some(_) => Body::from_stream(body),
    };
    ([(header::CONTENT_TYPE, "text/event-stream")], body).into_response()
}

/// An event carrying one chunk of a streamed completion, as llama.cpp sends it.
fn chunk(delta: Value, finish_reason: Value) -> String {
    let chunk = json!({
        "object": "chat.completion.chunk",
        "choices": [{ "index": 0, "delta": delta, "finish_reason": finish_reason }],
    });
    format!("data: {chunk}\n\n")
}
