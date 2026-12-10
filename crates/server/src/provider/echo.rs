//! A stand-in for a model, for trying the server out and for tests.

use std::time::Duration;

use fools_bar_protocol::schema::Role;
use futures::stream::{self, BoxStream, StreamExt};

use super::{Provider, Resume, Turn};

/// Stands in for a model: replies with the last user message, word by word.
pub struct Echo {
    /// How long it waits before the first word.
    pub delay: Duration,
    /// How long it waits before each word.
    pub word_delay: Duration,
    /// Whether it continues a cut-off reply in place, like a provider that supports prefill, or starts over.
    pub continues: bool,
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
    ) -> BoxStream<'static, anyhow::Result<String>> {
        let target = Self::target(conversation);
        let rest = target.strip_prefix(prefill).unwrap_or(&target);
        let words: Vec<String> = rest.split_inclusive(' ').map(str::to_owned).collect();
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
