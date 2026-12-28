//! A stand-in for a model, for trying the server out and for tests.

use std::time::Duration;

use fools_bar_protocol::schema::{Report, Role};
use futures::stream::{self, BoxStream, StreamExt};

use super::{Piece, Provider, Resume, ToolSpec, Turn};

/// What the echo provider thinks before replying, when it reasons.
pub const ECHO_REASONING: &str = "They want their words back, so I'll repeat them.";

/// Stands in for a model: replies with the last message handed to it as the user's, word by word, without the tag naming who wrote it.
///
/// A message of the user's reading `!call <tool> <arguments>` instead calls the tool, if it's offered, with the arguments, or none if there are none; the reply after it echoes what the model is handed of the result.
///
/// It reports on each reply as a model's server would, counting words as tokens, its delay before the first word as processing the prompt, and the rest as generating.
pub struct Echo {
    /// How long it waits before the first word.
    pub delay: Duration,
    /// How long it waits before each word.
    pub word_delay: Duration,
    /// Whether it continues a cut-off reply in place, like a provider that supports prefill, or starts over.
    pub continues: bool,
    /// Whether it reasons before starting a reply, like a reasoning model, thinking [`ECHO_REASONING`] word by word.
    pub reasons: bool,
}

impl Echo {
    fn target(conversation: &[Turn]) -> String {
        conversation
            .iter()
            .rev()
            .find(|t| t.role == Role::User)
            .and_then(|t| t.parts.last())
            .map(|p| p.text.clone())
            .unwrap_or_default()
    }
}

impl Provider for Echo {
    fn resume(&self, _model: &str, conversation: &[Turn], partial: &str) -> Resume {
        if self.continues && Self::target(conversation).starts_with(partial) {
            Resume::Continue
        } else {
            Resume::Restart
        }
    }

    fn generate(
        &self,
        _model: &str,
        _system: &str,
        tools: &[ToolSpec],
        conversation: &[Turn],
        prefill: &str,
    ) -> BoxStream<'static, anyhow::Result<Piece>> {
        let target = Self::target(conversation);
        let answering_result = conversation.last().is_some_and(|t| t.result_of.is_some());
        let call = target
            .strip_prefix("!call ")
            .filter(|_| !answering_result && prefill.is_empty())
            .map(|rest| rest.split_once(' ').unwrap_or((rest, "")))
            .filter(|(name, _)| tools.iter().any(|t| t.name == *name));
        if let Some((name, arguments)) = call {
            let pieces = vec![
                Piece::Call {
                    id: None,
                    name: name.to_owned(),
                },
                Piece::CallArguments(arguments.to_owned()),
                Piece::Report(Report {
                    finish_reason: Some("tool_calls".to_owned()),
                    ..Report::default()
                }),
            ];
            return stream::once(tokio::time::sleep(self.delay))
                .flat_map(move |()| stream::iter(pieces.clone().into_iter().map(Ok)))
                .boxed();
        }
        let rest = target.strip_prefix(prefill).unwrap_or(&target);
        // Like a reasoning model, it only thinks before the reply's text, so not when continuing it.
        let reasoning = if self.reasons && prefill.is_empty() {
            ECHO_REASONING
        } else {
            ""
        };
        let words: Vec<Piece> = reasoning
            .split_inclusive(' ')
            .map(|word| Piece::Reasoning(word.to_owned()))
            .chain(
                rest.split_inclusive(' ')
                    .map(|word| Piece::Text(word.to_owned())),
            )
            .collect();
        let prompt_tokens = conversation
            .iter()
            .flat_map(|t| &t.parts)
            .map(|p| p.text.as_str())
            .chain([prefill])
            .map(|text| text.split_whitespace().count() as u64)
            .sum();
        let completion_tokens = words.len() as u64;
        let (delay, word_delay) = (self.delay, self.word_delay);
        let started = tokio::time::Instant::now();
        stream::once(tokio::time::sleep(delay))
            .flat_map(move |()| {
                let generating = tokio::time::Instant::now();
                let words = stream::iter(words.clone()).then(move |word| async move {
                    tokio::time::sleep(word_delay).await;
                    Ok(word)
                });
                let report = stream::once(async move {
                    Ok(Piece::Report(Report {
                        finish_reason: Some("stop".to_owned()),
                        prompt_tokens: Some(prompt_tokens),
                        completion_tokens: Some(completion_tokens),
                        prompt_ms: Some(ms(generating - started)),
                        generation_ms: Some(ms(generating.elapsed())),
                        ..Report::default()
                    }))
                });
                words.chain(report)
            })
            .boxed()
    }
}

fn ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}
