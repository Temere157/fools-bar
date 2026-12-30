//! A client for the chat completions API that OpenAI defined and other servers copy, made for llama.cpp's `llama-server`.
//!
//! It covers what the server's provider needs and no more: listing the models, and one streamed completion at a time, yielding the reply's text, a reasoning model's thinking and its tool calls as they're generated, then what the server reported about the completion.
//! Beyond that API, it can ask `llama-server` how large its context is, lay a conversation out with its chat template, and tokenize text, which are how a prompt's tokens are counted exactly.
//! llama.cpp only offers the model tools when started with `--jinja`, and only for models whose chat template handles them.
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
    #[error("the server answered {status}: {}", Abridged(.body))]
    Status { status: u16, body: String },
    #[error("reading the event stream: {}", Abridged(.0))]
    Stream(String),
    #[error("parsing an event: {0}")]
    Json(#[from] serde_json::Error),
    #[error("the server reported an error: {}", Abridged(.0))]
    Api(String),
    #[error("the event stream ended before the reply finished")]
    Truncated,
}

/// How many bytes of what a server said an error shows.
///
/// A failed request's body can be a whole page, or the request echoed back with its conversation, which would flood the log each time a reply fails.
const SHOWN: usize = 500;

/// Text from a server, cut to its first [`SHOWN`] bytes when shown.
struct Abridged<'a>(&'a str);

impl std::fmt::Display for Abridged<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.0.len() <= SHOWN {
            return f.write_str(self.0);
        }
        let end = self.0.floor_char_boundary(SHOWN);
        let rest = self.0.len() - end;
        let unit = if rest == 1 { "byte" } else { "bytes" };
        write!(f, "{}… ({rest} more {unit})", &self.0[..end])
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
    /// A tool call's result.
    Tool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Message {
    pub role: Role,
    pub content: String,
    /// The calls an assistant's message made.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
    /// The call a tool's message is the result of.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

impl Message {
    /// A message of just text.
    pub fn text(role: Role, content: impl Into<String>) -> Self {
        Self {
            role,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }
}

/// A call an assistant's message made, as it's handed back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ToolCall {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: FunctionKind,
    pub function: FunctionCall,
}

/// The only kind of tool the API has.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FunctionKind {
    #[default]
    Function,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FunctionCall {
    pub name: String,
    /// The arguments as the JSON text the model wrote.
    pub arguments: String,
}

/// A tool offered to the model.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Tool {
    #[serde(rename = "type")]
    pub kind: FunctionKind,
    pub function: Function,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Function {
    pub name: String,
    pub description: String,
    /// A JSON Schema for the arguments, an object.
    pub parameters: serde_json::Value,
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
    /// The tools the model may call, in the order they're offered.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<Tool>,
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
    /// Once the server says the reply is finished, the stream yields a [`Summary`] of it and ends; it yields an error instead if the connection ends before that.
    pub async fn stream_chat(
        &self,
        request: &ChatRequest,
    ) -> Result<BoxStream<'static, Result<Update, Error>>, Error> {
        let response = self
            .request(reqwest::Method::POST, "chat/completions")
            .json(&Body {
                request,
                stream: true,
                stream_options: StreamOptions {
                    include_usage: true,
                },
            })
            .send()
            .await?;
        let response = checked(response).await?;
        let events = response.bytes_stream().eventsource().boxed();
        let state = State {
            events,
            summary: Summary::default(),
            finished: false,
        };
        let updates = stream::unfold(Some(state), |state| async move {
            let mut state = state?;
            loop {
                let event = match state.events.next().await {
                    Some(Ok(event)) => event,
                    Some(Err(e)) => return Some((Err(Error::Stream(e.to_string())), None)),
                    // A server that said the reply was finished but dropped the connection before `[DONE]` still sent all of it.
                    None if state.finished => return Some((Ok(Update::Done(state.summary)), None)),
                    None => return Some((Err(Error::Truncated), None)),
                };
                if event.data == "[DONE]" {
                    return Some((Ok(Update::Done(state.summary)), None));
                }
                let chunk = match serde_json::from_str::<Chunk>(&event.data) {
                    Ok(chunk) => chunk,
                    Err(e) => return Some((Err(e.into()), None)),
                };
                if let Some(error) = chunk.error {
                    return Some((Err(Error::Api(error.to_string())), None));
                }
                let summary = &mut state.summary;
                summary.id = chunk.id.or(summary.id.take());
                summary.model = chunk.model.or(summary.model.take());
                summary.system_fingerprint = chunk
                    .system_fingerprint
                    .or(summary.system_fingerprint.take());
                summary.usage = chunk.usage.or(summary.usage.take());
                summary.timings = chunk.timings.or(summary.timings.take());
                let mut piece = Piece::default();
                for choice in chunk.choices {
                    piece.reasoning.extend(choice.delta.reasoning_content);
                    piece.content.extend(choice.delta.content);
                    piece
                        .tool_calls
                        .extend(choice.delta.tool_calls.into_iter().flatten().map(|call| {
                            CallDelta {
                                index: call.index,
                                id: call.id,
                                name: call.function.as_ref().and_then(|f| f.name.clone()),
                                arguments: call
                                    .function
                                    .and_then(|f| f.arguments)
                                    .unwrap_or_default(),
                            }
                        }));
                    if let Some(reason) = choice.finish_reason {
                        summary.finish_reason = Some(reason);
                        state.finished = true;
                    }
                }
                if !piece.reasoning.is_empty()
                    || !piece.content.is_empty()
                    || !piece.tool_calls.is_empty()
                {
                    return Some((Ok(Update::Piece(piece)), Some(state)));
                }
            }
        });
        Ok(updates.boxed())
    }
}

/// Where a `llama-server`'s own endpoints are found, beside its OpenAI-compatible ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Native {
    /// The server is reached directly, its endpoints at the root the API's `v1` is under.
    LlamaServer,
    /// The server is behind `llama-swap`, which passes requests under `upstream/<model>/` on to the server running that model.
    LlamaSwap,
}

/// A token as `llama-server`'s tokenizer gives it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Token {
    /// The bytes of text it stands for, which may be part of a character.
    pub piece: Vec<u8>,
}

#[derive(Deserialize)]
struct Props {
    default_generation_settings: Option<GenerationSettings>,
}

#[derive(Deserialize)]
struct GenerationSettings {
    n_ctx: Option<u64>,
}

#[derive(Deserialize)]
struct Templated {
    prompt: String,
}

#[derive(Deserialize)]
struct Tokenized {
    tokens: Vec<TokenPiece>,
}

#[derive(Deserialize)]
struct TokenPiece {
    piece: RawPiece,
}

/// A piece is text where it's valid UTF-8 on its own, and otherwise its bytes.
#[derive(Deserialize)]
#[serde(untagged)]
enum RawPiece {
    Text(String),
    Bytes(Vec<u8>),
}

impl Client {
    /// The URL of `endpoint` among the own endpoints of the `llama-server` serving `model`, found as `native` says.
    fn native_url(&self, native: Native, model: &str, endpoint: &str) -> Url {
        let mut url = self.base.clone();
        {
            let mut segments = url.path_segments_mut().expect("base URLs are http");
            segments.pop_if_empty();
            if self.base.path().trim_end_matches('/').ends_with("/v1") {
                segments.pop();
            }
            if native == Native::LlamaSwap {
                segments.push("upstream").push(model);
            }
            segments.push(endpoint);
        }
        url
    }

    fn native(
        &self,
        method: reqwest::Method,
        native: Native,
        model: &str,
        endpoint: &str,
    ) -> reqwest::RequestBuilder {
        let builder = self
            .http
            .request(method, self.native_url(native, model, endpoint));
        match &self.api_key {
            Some(key) => builder.bearer_auth(key),
            None => builder,
        }
    }

    /// How many tokens the context of each of the server's slots holds, if it says.
    pub async fn context_size(&self, native: Native, model: &str) -> Result<Option<u64>, Error> {
        let request = self.native(reqwest::Method::GET, native, model, "props");
        let props: Props = checked(request.send().await?).await?.json().await?;
        Ok(props.default_generation_settings.and_then(|s| s.n_ctx))
    }

    /// `request`'s conversation as the server's chat template lays it out for the model, without generating anything.
    pub async fn apply_template(
        &self,
        native: Native,
        request: &ChatRequest,
    ) -> Result<String, Error> {
        let model = request.model.as_deref().unwrap_or_default();
        let request = self
            .native(reqwest::Method::POST, native, model, "apply-template")
            .json(request);
        let templated: Templated = checked(request.send().await?).await?.json().await?;
        Ok(templated.prompt)
    }

    /// `text` split into the tokens of `model`, reading special tokens written in it as such, as the server does a templated prompt, though without adding any at the start.
    pub async fn tokenize(
        &self,
        native: Native,
        model: &str,
        text: &str,
    ) -> Result<Vec<Token>, Error> {
        let request = self
            .native(reqwest::Method::POST, native, model, "tokenize")
            .json(&serde_json::json!({
                "content": text,
                // The prompt's own special tokens are its whole, so the pieces add up to it.
                "add_special": false,
                "parse_special": true,
                "with_pieces": true,
            }));
        let tokenized: Tokenized = checked(request.send().await?).await?.json().await?;
        Ok(tokenized
            .tokens
            .into_iter()
            .map(|t| Token {
                piece: match t.piece {
                    RawPiece::Text(text) => text.into_bytes(),
                    RawPiece::Bytes(bytes) => bytes,
                },
            })
            .collect())
    }
}

struct State {
    events: BoxStream<
        'static,
        Result<eventsource_stream::Event, eventsource_stream::EventStreamError<reqwest::Error>>,
    >,
    summary: Summary,
    /// Whether a choice has had a finish reason.
    finished: bool,
}

/// What a streamed completion yields.
#[derive(Clone, Debug, PartialEq)]
pub enum Update {
    Piece(Piece),
    /// The reply is finished; this is the last update.
    Done(Summary),
}

/// The new part of a streamed reply.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Piece {
    /// More of a reasoning model's thinking, which comes before the reply's text.
    pub reasoning: String,
    /// More of the reply's text.
    pub content: String,
    /// More of the reply's tool calls.
    pub tool_calls: Vec<CallDelta>,
}

/// More of a tool call: its first delta gives its id and name, and the rest more of its arguments.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CallDelta {
    /// Which of the reply's calls it's part of, counting from 0.
    pub index: usize,
    pub id: Option<String>,
    pub name: Option<String>,
    pub arguments: String,
}

/// What the server said about a finished completion, from the last chunk that said each part.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Summary {
    /// The completion's id.
    pub id: Option<String>,
    /// The model that answered, which llama.cpp gives as the one asked for, or its own alias for the one it serves.
    pub model: Option<String>,
    /// Identifies the server's build, which llama.cpp gives as its version and commit.
    pub system_fingerprint: Option<String>,
    /// Why the model stopped: `stop` when it finished, `tool_calls` when it called tools, `length` when it hit the token limit.
    pub finish_reason: Option<String>,
    pub usage: Option<Usage>,
    /// llama.cpp's own measure of how long the completion took, which servers other than llama.cpp don't send.
    pub timings: Option<Timings>,
}

/// The tokens a completion used.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct Usage {
    pub prompt_tokens: Option<u64>,
    pub completion_tokens: Option<u64>,
    pub prompt_tokens_details: Option<PromptTokensDetails>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct PromptTokensDetails {
    /// How many of the prompt's tokens were reused from the cache.
    pub cached_tokens: Option<u64>,
}

/// How long a completion took, as llama.cpp measures it.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Timings {
    /// How many of the prompt's tokens were taken from the cache rather than processed.
    pub cache_n: Option<u64>,
    /// How many of the prompt's tokens were processed.
    pub prompt_n: Option<u64>,
    pub prompt_ms: Option<f64>,
    /// How many tokens were generated.
    pub predicted_n: Option<u64>,
    pub predicted_ms: Option<f64>,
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
    stream_options: StreamOptions,
}

#[derive(Serialize)]
struct StreamOptions {
    /// Asks for a last chunk with the completion's usage, which llama.cpp only sends when asked.
    include_usage: bool,
}

/// One event of a streamed completion.
#[derive(Deserialize)]
struct Chunk {
    id: Option<String>,
    model: Option<String>,
    system_fingerprint: Option<String>,
    #[serde(default)]
    choices: Vec<Choice>,
    usage: Option<Usage>,
    timings: Option<Timings>,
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
    tool_calls: Option<Vec<ToolCallDelta>>,
}

#[derive(Deserialize)]
struct ToolCallDelta {
    #[serde(default)]
    index: usize,
    id: Option<String>,
    function: Option<FunctionDelta>,
}

#[derive(Deserialize)]
struct FunctionDelta {
    name: Option<String>,
    arguments: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shows_a_short_body_whole() {
        let error = Error::Status {
            status: 500,
            body: "out of memory".to_owned(),
        };
        assert_eq!(error.to_string(), "the server answered 500: out of memory");
    }

    #[test]
    fn cuts_a_long_body_short() {
        // A two-byte character straddling the cut is left out whole.
        let body = format!("{}é{}", "a".repeat(SHOWN - 1), "b".repeat(1000));
        let error = Error::Status { status: 400, body };
        assert_eq!(
            error.to_string(),
            format!(
                "the server answered 400: {}… (1002 more bytes)",
                "a".repeat(SHOWN - 1)
            )
        );
        let error = Error::Api("c".repeat(SHOWN + 1));
        assert_eq!(
            error.to_string(),
            format!(
                "the server reported an error: {}… (1 more byte)",
                "c".repeat(SHOWN)
            )
        );
    }
}
