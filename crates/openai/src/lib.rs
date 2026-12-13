//! A client for the chat completions API that OpenAI defined and other servers copy, made for llama.cpp's `llama-server`.
//!
//! It covers what the server's provider needs and no more: listing the models, and one streamed completion at a time, yielding the reply's text, and a reasoning model's thinking, as they're generated.
//! A conversation may end with an assistant message, which llama.cpp continues in place rather than answering, so a reply cut off partway can be carried on from where it stopped.

use eventsource_stream::Eventsource;
use futures::stream::{self, BoxStream, StreamExt};
use reqwest::Url;
use serde::{Deserialize, Serialize};

/// What the client tells servers it is.
pub const USER_AGENT: &str = concat!("fools-bar/", env!("CARGO_PKG_VERSION"));

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid base URL {0:?}")]
    BaseUrl(String),
    #[error(transparent)]
    Http(#[from] reqwest::Error),
    #[error("the server answered {status}: {body}")]
    Status { status: u16, body: String },
    #[error("reading the event stream: {0}")]
    Stream(String),
    #[error("parsing an event: {0}")]
    Json(#[from] serde_json::Error),
    #[error("the server reported an error: {0}")]
    Api(String),
    #[error("the event stream ended before the reply finished")]
    Truncated,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Message {
    pub role: Role,
    pub content: String,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct ChatRequest {
    /// The model to use; llama.cpp serves the one it was started with whatever this says, unless it was started to load models on demand.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The conversation, oldest first.
    ///
    /// If the last message is the assistant's, llama.cpp continues it, and the stream yields only what follows it.
    pub messages: Vec<Message>,
}

#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    /// The base URL, ending in `/` so endpoints join onto it.
    base: Url,
    api_key: Option<String>,
}

impl Client {
    /// A client for the API under `base_url`, such as `http://127.0.0.1:8080/v1` for a local `llama-server`.
    ///
    /// `api_key` is sent as a bearer token, as `llama-server --api-key` expects.
    pub fn new(base_url: &str, api_key: Option<String>) -> Result<Self, Error> {
        let base = Url::parse(&format!("{}/", base_url.trim_end_matches('/')))
            .map_err(|_| Error::BaseUrl(base_url.to_owned()))?;
        let http = reqwest::Client::builder().user_agent(USER_AGENT).build()?;
        Ok(Self {
            http,
            base,
            api_key,
        })
    }

    fn request(&self, method: reqwest::Method, endpoint: &str) -> reqwest::RequestBuilder {
        let url = self
            .base
            .join(endpoint)
            .expect("endpoints are relative paths");
        let builder = self.http.request(method, url);
        match &self.api_key {
            Some(key) => builder.bearer_auth(key),
            None => builder,
        }
    }

    /// The ids of the models the server offers; llama.cpp lists the one it serves, or every one it can load.
    pub async fn list_models(&self) -> Result<Vec<String>, Error> {
        let response = checked(self.request(reqwest::Method::GET, "models").send().await?).await?;
        let models: Models = response.json().await?;
        Ok(models.data.into_iter().map(|m| m.id).collect())
    }

    /// Starts a completion of `request`, streaming the reply piece by piece.
    ///
    /// The stream ends after the last piece once the server says the reply is finished, and yields an error instead if the connection ends before that.
    pub async fn stream_chat(
        &self,
        request: &ChatRequest,
    ) -> Result<BoxStream<'static, Result<Piece, Error>>, Error> {
        let response = self
            .request(reqwest::Method::POST, "chat/completions")
            .json(&Body {
                request,
                stream: true,
            })
            .send()
            .await?;
        let response = checked(response).await?;
        let events = response.bytes_stream().eventsource().boxed();
        let pieces = stream::unfold(Some((events, false)), |state| async move {
            let (mut events, mut finished) = state?;
            loop {
                let event = match events.next().await {
                    Some(Ok(event)) => event,
                    Some(Err(e)) => return Some((Err(Error::Stream(e.to_string())), None)),
                    // A server that said the reply was finished but dropped the connection before `[DONE]` still sent all of it.
                    None if finished => return None,
                    None => return Some((Err(Error::Truncated), None)),
                };
                if event.data == "[DONE]" {
                    return None;
                }
                let chunk = match serde_json::from_str::<Chunk>(&event.data) {
                    Ok(chunk) => chunk,
                    Err(e) => return Some((Err(e.into()), None)),
                };
                if let Some(error) = chunk.error {
                    return Some((Err(Error::Api(error.to_string())), None));
                }
                let mut piece = Piece::default();
                for choice in chunk.choices {
                    piece.reasoning.extend(choice.delta.reasoning_content);
                    piece.content.extend(choice.delta.content);
                    finished |= choice.finish_reason.is_some();
                }
                if !piece.reasoning.is_empty() || !piece.content.is_empty() {
                    return Some((Ok(piece), Some((events, finished))));
                }
            }
        });
        Ok(pieces.boxed())
    }
}

/// The new part of a streamed reply.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Piece {
    /// More of a reasoning model's thinking, which comes before the reply's text.
    pub reasoning: String,
    /// More of the reply's text.
    pub content: String,
}

/// The response, or an error holding what the server said if it failed.
async fn checked(response: reqwest::Response) -> Result<reqwest::Response, Error> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    Err(Error::Status {
        status: status.as_u16(),
        body: response.text().await.unwrap_or_default(),
    })
}

#[derive(Deserialize)]
struct Models {
    data: Vec<Model>,
}

#[derive(Deserialize)]
struct Model {
    id: String,
}

#[derive(Serialize)]
struct Body<'a> {
    #[serde(flatten)]
    request: &'a ChatRequest,
    stream: bool,
}

/// One event of a streamed completion.
#[derive(Deserialize)]
struct Chunk {
    #[serde(default)]
    choices: Vec<Choice>,
    /// What llama.cpp sends in place of a chunk when generation fails partway.
    error: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct Choice {
    #[serde(default)]
    delta: Delta,
    finish_reason: Option<String>,
}

/// The new part of the reply.
#[derive(Default, Deserialize)]
struct Delta {
    content: Option<String>,
    /// A reasoning model's thinking, as llama.cpp sends it when its `--reasoning-format` is left at the default.
    reasoning_content: Option<String>,
}
