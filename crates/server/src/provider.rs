//! Where replies come from.

use std::time::Duration;

use fools_bar_protocol::schema::Role;
use futures::stream::{self, BoxStream, StreamExt};

/// A message of the conversation as a provider sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Turn {
    pub role: Role,
    pub text: String,
}

/// What to do with a reply a shutdown or crash cut off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resume {
    /// Continue it in place: the provider is handed the partial reply to carry on from.
    Continue,
    /// Keep it but mark it interrupted, and start a new reply after it.
    Restart,
}

pub trait Provider: Send + Sync + 'static {
    /// Decides how to finish a reply that was cut off after writing `partial`.
    fn resume(&self, conversation: &[Turn], partial: &str) -> Resume;

    /// Generates the reply to `conversation`, carrying on from `prefill`, which the reply already starts with.
    ///
    /// The stream yields the text that follows `prefill`, piece by piece.
    fn generate(&self, conversation: &[Turn], prefill: &str) -> BoxStream<'static, String>;
}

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
    fn resume(&self, conversation: &[Turn], partial: &str) -> Resume {
        if self.continues && Self::target(conversation).starts_with(partial) {
            Resume::Continue
        } else {
            Resume::Restart
        }
    }

    fn generate(&self, conversation: &[Turn], prefill: &str) -> BoxStream<'static, String> {
        let target = Self::target(conversation);
        let rest = target.strip_prefix(prefill).unwrap_or(&target);
        let words: Vec<String> = rest.split_inclusive(' ').map(str::to_owned).collect();
        let (delay, word_delay) = (self.delay, self.word_delay);
        stream::once(tokio::time::sleep(delay))
            .flat_map(move |()| {
                stream::iter(words.clone()).then(move |word| async move {
                    tokio::time::sleep(word_delay).await;
                    word
                })
            })
            .boxed()
    }
}
