//! Replies from a model served over the OpenAI-compatible chat completions API, such as llama.cpp's `llama-server`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

pub use fools_bar_openai::Native;
use fools_bar_openai::{
    ChatRequest, Client, Function, FunctionCall, FunctionKind, Message, Role as ApiRole, Summary,
    Tool, ToolCall, Update,
};
use fools_bar_protocol::schema::{ContextKind, Report, Role};
use futures::FutureExt;
use futures::future::BoxFuture;
use futures::stream::{self, BoxStream, StreamExt, TryStreamExt};

use super::{Counted, Piece, Provider, Resume, Segment, ToolSpec, Turn, kind_index, segments};

pub struct OpenAi {
    client: Client,
    prefill: bool,
    /// Where to find the server's own endpoints, if it's a `llama-server`, to count prompts' tokens exactly.
    native: Option<Native>,
    /// How many tokens each model's context holds, as the server said when first asked.
    windows: Arc<Mutex<HashMap<String, u64>>>,
}

impl OpenAi {
    /// A provider for the API under `base_url`, such as `http://127.0.0.1:8080/v1`.
    ///
    /// `prefill` says whether the server continues a conversation that ends with the assistant's message, as llama.cpp does, so cut-off replies are carried on in place rather than started over.
    pub fn new(base_url: &str, api_key: Option<String>, prefill: bool) -> anyhow::Result<Self> {
        Ok(Self {
            client: Client::new(base_url, api_key)?,
            prefill,
            native: None,
            windows: Arc::default(),
        })
    }

    /// Counts prompts' tokens exactly, and asks how large models' contexts are, using the own endpoints of the `llama-server` behind the API, found as `native` says.
    pub fn counting(mut self, native: Native) -> Self {
        self.native = Some(native);
        self
    }
}

/// The request for `model`'s reply to `conversation`, as [`Provider::generate`] describes.
fn chat_request(
    model: &str,
    system: &str,
    tools: &[ToolSpec],
    conversation: &[Turn],
    prefill: &str,
) -> ChatRequest {
    let system = Some(system)
        .filter(|s| !s.is_empty())
        .map(|s| Message::text(ApiRole::System, s));
    let turns = conversation.iter().map(|turn| Message {
        role: match (turn.role, &turn.result_of) {
            (_, Some(_)) => ApiRole::Tool,
            (Role::User, None) => ApiRole::User,
            (Role::Assistant, None) => ApiRole::Assistant,
        },
        content: turn.render(),
        tool_calls: turn
            .calls
            .iter()
            .map(|call| ToolCall {
                id: call.id.clone(),
                kind: FunctionKind::Function,
                function: FunctionCall {
                    name: call.name.clone(),
                    arguments: call.arguments.clone(),
                },
            })
            .collect(),
        tool_call_id: turn.result_of.clone(),
    });
    let mut messages: Vec<Message> = system.into_iter().chain(turns).collect();
    if !prefill.is_empty() {
        messages.push(Message::text(ApiRole::Assistant, prefill));
    }
    ChatRequest {
        model: Some(model.to_owned()),
        messages,
        tools: tools
            .iter()
            .map(|tool| Tool {
                kind: FunctionKind::Function,
                function: Function {
                    name: tool.name.clone(),
                    description: tool.description.clone(),
                    parameters: tool.parameters.clone(),
                },
            })
            .collect(),
    }
}

impl Provider for OpenAi {
    fn resume(&self, _model: &str, _conversation: &[Turn], _partial: &str) -> Resume {
        if self.prefill {
            Resume::Continue
        } else {
            Resume::Restart
        }
    }

    fn generate(
        &self,
        model: &str,
        system: &str,
        tools: &[ToolSpec],
        conversation: &[Turn],
        prefill: &str,
    ) -> BoxStream<'static, anyhow::Result<Piece>> {
        let request = chat_request(model, system, tools, conversation, prefill);
        let client = self.client.clone();
        // The index of the call the deltas are adding to, so a delta for a later index starts a new one.
        let mut call = None;
        stream::once(async move { client.stream_chat(&request).await })
            .try_flatten()
            .map_err(anyhow::Error::from)
            .map_ok(move |update| {
                let pieces: Vec<Piece> = match update {
                    Update::Piece(piece) => {
                        let reasoning = Some(piece.reasoning)
                            .filter(|r| !r.is_empty())
                            .map(Piece::Reasoning);
                        let text = Some(piece.content)
                            .filter(|t| !t.is_empty())
                            .map(Piece::Text);
                        let mut calls = Vec::new();
                        for delta in piece.tool_calls {
                            if call != Some(delta.index) {
                                call = Some(delta.index);
                                calls.push(Piece::Call {
                                    id: delta.id.filter(|id| !id.is_empty()),
                                    name: delta.name.unwrap_or_default(),
                                });
                            }
                            if !delta.arguments.is_empty() {
                                calls.push(Piece::CallArguments(delta.arguments));
                            }
                        }
                        reasoning.into_iter().chain(text).chain(calls).collect()
                    }
                    Update::Done(summary) => vec![Piece::Report(report(summary))],
                };
                stream::iter(pieces.into_iter().map(Ok))
            })
            .try_flatten()
            .boxed()
    }

    fn count(
        &self,
        model: &str,
        system: &str,
        tools: &[ToolSpec],
        conversation: &[Turn],
        prefill: &str,
    ) -> BoxFuture<'static, anyhow::Result<Counted>> {
        let Some(native) = self.native else {
            return async { Ok(Counted::default()) }.boxed();
        };
        let client = self.client.clone();
        let windows = self.windows.clone();
        let model = model.to_owned();
        let request = chat_request(&model, system, tools, conversation, prefill);
        let segments = segments(system, tools, conversation, prefill);
        async move {
            let known = windows.lock().unwrap().get(&model).copied();
            let window = match known {
                Some(window) => Some(window),
                None => {
                    // The size is worth having without the counts, and the counts without it.
                    let window = match client.context_size(native, &model).await {
                        Ok(window) => window,
                        Err(e) => {
                            tracing::warn!("asking how large {model}'s context is failed: {e:#}");
                            None
                        }
                    };
                    if let Some(window) = window {
                        windows.lock().unwrap().insert(model.clone(), window);
                    }
                    window
                }
            };
            let prompt = client.apply_template(native, &request).await?;
            let tokens = client.tokenize(native, &model, &prompt).await?;
            // Templates lay tools out in their own ways, so their share is what leaving them out takes away.
            let tools = if request.tools.is_empty() {
                0
            } else {
                let without = ChatRequest {
                    tools: Vec::new(),
                    ..request
                };
                let prompt = client.apply_template(native, &without).await?;
                let fewer = client.tokenize(native, &model, &prompt).await?.len();
                tokens.len().saturating_sub(fewer) as u64
            };
            let pieces: Vec<&[u8]> = tokens.iter().map(|t| t.piece.as_slice()).collect();
            let (tokens, calls) = attribute(&prompt, &pieces, &segments, tools);
            Ok(Counted {
                window,
                tokens,
                calls,
            })
        }
        .boxed()
    }

    fn list_models(&self) -> BoxFuture<'static, anyhow::Result<Option<Vec<String>>>> {
        let client = self.client.clone();
        async move { Ok(Some(client.list_models().await?)) }.boxed()
    }
}

/// How many of the tokens of a templated `prompt`, given by their pieces in order, are of each kind, `tools` of them being the tools', and how many are each tool call's and its result's, by the call's id.
///
/// Each segment of the conversation is looked for in the prompt in order, after the one before it, and each token goes to the segment it starts in.
/// Tokens in no segment are the chat template's, less those of the tools, which the template lays out in its own way and so are counted apart; a segment the template changed beyond the ways [`laid_out`] tries, so it can't be found, is counted with the template too.
#[allow(clippy::type_complexity)]
fn attribute(
    prompt: &str,
    pieces: &[&[u8]],
    segments: &[Segment],
    tools: u64,
) -> (Vec<(ContextKind, u64)>, Vec<(String, u64)>) {
    let mut spans: Vec<(usize, usize, &Segment)> = Vec::new();
    let mut from = 0;
    for segment in segments {
        if segment.kind == ContextKind::Tools {
            continue;
        }
        let found = laid_out(segment.kind, &segment.text)
            .into_iter()
            .find_map(|text| Some((prompt[from..].find(&text)?, text.len())));
        if let Some((at, len)) = found {
            let start = from + at;
            from = start + len;
            spans.push((start, from, segment));
        }
    }
    let mut counts = [0u64; ContextKind::ALL.len()];
    let mut calls: Vec<(String, u64)> = Vec::new();
    let mut offset = 0;
    let mut span = 0;
    for piece in pieces {
        while span < spans.len() && spans[span].1 <= offset {
            span += 1;
        }
        let segment = match spans.get(span) {
            Some(&(start, _, segment)) if start <= offset => Some(segment),
            _ => None,
        };
        counts[kind_index(segment.map_or(ContextKind::Template, |s| s.kind))] += 1;
        if let Some(call) = segment.and_then(|s| s.call.as_ref()) {
            match calls.iter_mut().find(|(id, _)| id == call) {
                Some((_, n)) => *n += 1,
                None => calls.push((call.clone(), 1)),
            }
        }
        offset += piece.len();
    }
    let template = &mut counts[kind_index(ContextKind::Template)];
    let tools = tools.min(*template);
    *template -= tools;
    counts[kind_index(ContextKind::Tools)] = tools;
    let kinds = ContextKind::ALL
        .into_iter()
        .zip(counts)
        .filter(|(_, n)| *n > 0)
        .collect();
    (kinds, calls)
}

/// The forms a segment's `text` may take in a templated prompt, the likeliest first: as it was handed over, then without the space around it, which templates often trim.
///
/// A call's arguments are also tried as templates write JSON out again after the server parses it: compact, and with the spaces Python's `json.dumps` puts after separators, which Jinja's `tojson` follows.
fn laid_out(kind: ContextKind, text: &str) -> Vec<String> {
    let mut forms = vec![text.to_owned()];
    let trimmed = text.trim();
    if !trimmed.is_empty() && trimmed != text {
        forms.push(trimmed.to_owned());
    }
    if kind == ContextKind::Calls
        && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(text)
    {
        forms.push(parsed.to_string());
        forms.push(python_json(&parsed));
    }
    forms.dedup();
    forms
}

/// `value` written out as Python's `json.dumps` does by default, with a space after each `,` and `:`.
fn python_json(value: &serde_json::Value) -> String {
    use serde_json::Value;
    match value {
        Value::Array(items) => {
            let items: Vec<String> = items.iter().map(python_json).collect();
            format!("[{}]", items.join(", "))
        }
        Value::Object(map) => {
            let entries: Vec<String> = map
                .iter()
                .map(|(key, value)| {
                    format!("{}: {}", Value::from(key.as_str()), python_json(value))
                })
                .collect();
            format!("{{{}}}", entries.join(", "))
        }
        value => value.to_string(),
    }
}

/// What the server said about a completion, as it's recorded.
///
/// Token counts come from the usage the API defines where it's sent, and otherwise from llama.cpp's timings, which also give the durations.
fn report(summary: Summary) -> Report {
    let usage = summary.usage.unwrap_or_default();
    let timings = summary.timings.unwrap_or_default();
    let cached = usage
        .prompt_tokens_details
        .and_then(|d| d.cached_tokens)
        .or(timings.cache_n);
    let prompt = usage.prompt_tokens.or_else(|| {
        timings
            .prompt_n
            .map(|processed| processed + timings.cache_n.unwrap_or(0))
    });
    Report {
        finish_reason: summary.finish_reason,
        response_model: summary.model,
        response_id: summary.id,
        fingerprint: summary.system_fingerprint,
        prompt_tokens: prompt,
        cached_tokens: cached,
        completion_tokens: usage.completion_tokens.or(timings.predicted_n),
        prompt_ms: timings.prompt_ms,
        generation_ms: timings.predicted_ms,
    }
}

#[cfg(test)]
mod tests {
    use fools_bar_openai::Timings;

    use super::*;

    #[test]
    fn counts_tokens_from_the_timings_without_usage() {
        let summary = Summary {
            finish_reason: Some("length".to_owned()),
            timings: Some(Timings {
                cache_n: Some(4),
                prompt_n: Some(6),
                prompt_ms: Some(10.0),
                predicted_n: Some(20),
                predicted_ms: Some(500.0),
            }),
            ..Summary::default()
        };
        assert_eq!(
            report(summary),
            Report {
                finish_reason: Some("length".to_owned()),
                prompt_tokens: Some(10),
                cached_tokens: Some(4),
                completion_tokens: Some(20),
                prompt_ms: Some(10.0),
                generation_ms: Some(500.0),
                ..Report::default()
            }
        );
    }
}
