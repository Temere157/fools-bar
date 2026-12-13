//! Replies from a model served over the OpenAI-compatible chat completions API, such as llama.cpp's `llama-server`.

use fools_bar_openai::{ChatRequest, Client, Message, Role as ApiRole};
use fools_bar_protocol::schema::Role;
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
        conversation: &[Turn],
        prefill: &str,
    ) -> BoxStream<'static, anyhow::Result<Piece>> {
        let mut messages: Vec<Message> = conversation
            .iter()
            .map(|turn| Message {
                role: match turn.role {
                    Role::User => ApiRole::User,
                    Role::Assistant => ApiRole::Assistant,
                },
                content: turn.text.clone(),
            })
            .collect();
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
            .map_ok(|piece| {
                let reasoning = Some(piece.reasoning)
                    .filter(|r| !r.is_empty())
                    .map(Piece::Reasoning);
                let text = Some(piece.content)
                    .filter(|t| !t.is_empty())
                    .map(Piece::Text);
                stream::iter(reasoning.into_iter().chain(text).map(Ok))
            })
            .try_flatten()
            .boxed()
    }

    fn list_models(&self) -> BoxFuture<'static, anyhow::Result<Option<Vec<String>>>> {
        let client = self.client.clone();
        async move { Ok(Some(client.list_models().await?)) }.boxed()
    }
}
