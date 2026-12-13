//! A stand-in for a model, for trying the server out and for tests.

use std::time::Duration;

use fools_bar_protocol::schema::Role;
use futures::stream::{self, BoxStream, StreamExt};

use super::{Piece, Provider, Resume, Turn};

/// What the echo provider thinks before replying, when it reasons.
pub const ECHO_REASONING: &str = "They want their words back, so I'll repeat them.";

/// Stands in for a model: replies with the last user message, word by word.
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
            .map(|t| t.text.clone())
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
        conversation: &[Turn],
        prefill: &str,
    ) -> BoxStream<'static, anyhow::Result<Piece>> {
        let target = Self::target(conversation);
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
        let (delay, word_delay) = (self.delay, self.word_delay);
        stream::once(tokio::time::sleep(delay))
            .flat_map(move |()| {
                stream::iter(words.clone()).then(move |word| async move {
                    tokio::time::sleep(word_delay).await;
                    Ok(word)
                })
            })
            .boxed()
    }
}
