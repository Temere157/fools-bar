//! Replies from a model served over the OpenAI-compatible chat completions API, such as llama.cpp's `llama-server`.

use fools_bar_openai::{ChatRequest, Client, Message, Role as ApiRole, Summary, Update};
use fools_bar_protocol::schema::{Report, Role};
use futures::FutureExt;
use futures::future::BoxFuture;
use futures::stream::{self, BoxStream, StreamExt, TryStreamExt};

use super::{Piece, Provider, Resume, Turn};

pub struct OpenAi {
    client: Client,
    prefill: bool,
}

impl OpenAi {
    /// A provider for the API under `base_url`, such as `http://127.0.0.1:8080/v1`.
    ///
    /// `prefill` says whether the server continues a conversation that ends with the assistant's message, as llama.cpp does, so cut-off replies are carried on in place rather than started over.
    pub fn new(base_url: &str, api_key: Option<String>, prefill: bool) -> anyhow::Result<Self> {
        Ok(Self {
            client: Client::new(base_url, api_key)?,
            prefill,
        })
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
        conversation: &[Turn],
        prefill: &str,
    ) -> BoxStream<'static, anyhow::Result<Piece>> {
        let system = Some(system).filter(|s| !s.is_empty()).map(|s| Message {
            role: ApiRole::System,
            content: s.to_owned(),
        });
        let turns = conversation.iter().map(|turn| Message {
            role: match turn.role {
                Role::User => ApiRole::User,
                Role::Assistant => ApiRole::Assistant,
            },
            content: turn.render(),
        });
        let mut messages: Vec<Message> = system.into_iter().chain(turns).collect();
        if !prefill.is_empty() {
            messages.push(Message {
                role: ApiRole::Assistant,
                content: prefill.to_owned(),
            });
        }
        let request = ChatRequest {
            model: Some(model.to_owned()),
            messages,
        };
        let client = self.client.clone();
        stream::once(async move { client.stream_chat(&request).await })
            .try_flatten()
            .map_err(anyhow::Error::from)
            .map_ok(|update| {
                let pieces: Vec<Piece> = match update {
                    Update::Piece(piece) => {
                        let reasoning = Some(piece.reasoning)
                            .filter(|r| !r.is_empty())
                            .map(Piece::Reasoning);
                        let text = Some(piece.content)
                            .filter(|t| !t.is_empty())
                            .map(Piece::Text);
                        reasoning.into_iter().chain(text).collect()
                    }
                    Update::Done(summary) => vec![Piece::Report(report(summary))],
                };
                stream::iter(pieces.into_iter().map(Ok))
            })
            .try_flatten()
            .boxed()
    }

    fn list_models(&self) -> BoxFuture<'static, anyhow::Result<Option<Vec<String>>>> {
        let client = self.client.clone();
        async move { Ok(Some(client.list_models().await?)) }.boxed()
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
