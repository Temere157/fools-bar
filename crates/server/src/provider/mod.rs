//! Where replies come from: the providers the server is configured with, the models each offers, and the one replies use.

mod echo;
mod openai;

use std::collections::BTreeMap;

use anyhow::{Context, bail};
use fools_bar_protocol::schema::{Report, Role};
use futures::FutureExt;
use futures::future::BoxFuture;
use futures::stream::BoxStream;

pub use echo::{ECHO_REASONING, Echo};
pub use openai::OpenAi;

/// A message of the conversation as a provider sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Turn {
    pub role: Role,
    pub text: String,
}

/// A new part of a reply, as a provider generates it.
#[derive(Clone, Debug, PartialEq)]
pub enum Piece {
    /// More of a reasoning model's thinking, which comes before the reply's text and isn't part of it.
    Reasoning(String),
    /// More of the reply's text.
    Text(String),
    /// What the provider reported about generating the reply, usually once it's finished; its fields add to and replace any reported earlier.
    Report(Report),
}

/// What to do with a reply cut off by a shutdown, a crash or a failed request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resume {
    /// Continue it in place: the provider is handed the partial reply to carry on from.
    Continue,
    /// Keep it but mark it interrupted, and start a new reply after it.
    Restart,
}

pub trait Provider: Send + Sync + 'static {
    /// Decides how `model` is to finish a reply that was cut off after writing `partial`.
    fn resume(&self, model: &str, conversation: &[Turn], partial: &str) -> Resume;

    /// Generates `model`'s reply to `conversation`, carrying on from `prefill`, which the reply's text already starts with.
    ///
    /// The stream yields the text that follows `prefill`, piece by piece, along with any reasoning the model does and whatever the provider reports about it.
    /// It ends once the reply is finished, or with an error if generating it fails; what it yielded before the error is kept, as a reply cut off by a crash would be.
    fn generate(
        &self,
        model: &str,
        conversation: &[Turn],
        prefill: &str,
    ) -> BoxStream<'static, anyhow::Result<Piece>>;

    /// The models the provider's API says it offers, or `None` if it has no way to list them.
    fn list_models(&self) -> BoxFuture<'static, anyhow::Result<Option<Vec<String>>>> {
        async { Ok(None) }.boxed()
    }
}

/// A model of a provider, by their names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelRef {
    /// The name the provider is configured under.
    pub provider: String,
    /// The model's id, as the provider knows it.
    pub model: String,
}

/// A configured provider.
pub struct ProviderEntry {
    pub provider: Box<dyn Provider>,
    /// The models to offer from it.
    ///
    /// For a provider that lists its models, this narrows the list to these; for one that can't, it is the list.
    /// `None` offers every model the provider lists, or any model at all if it lists none.
    pub models: Option<Vec<String>>,
}

/// Every configured provider, and the model replies come from.
pub struct Providers {
    providers: BTreeMap<String, ProviderEntry>,
    default: ModelRef,
}

impl Providers {
    /// Checks that `default` names one of `providers`, and one of its models if it has a list of them.
    ///
    /// Whether a provider's own list has the model can only be known once it answers, so that is left to [`Providers::models`].
    pub fn new(
        providers: impl IntoIterator<Item = (String, ProviderEntry)>,
        default: ModelRef,
    ) -> anyhow::Result<Self> {
        let providers: BTreeMap<_, _> = providers.into_iter().collect();
        let Some(entry) = providers.get(&default.provider) else {
            bail!(
                "the default provider {:?} isn't configured",
                default.provider
            );
        };
        if let Some(models) = &entry.models
            && !models.contains(&default.model)
        {
            bail!(
                "the default model {:?} isn't among provider {:?}'s models",
                default.model,
                default.provider
            );
        }
        Ok(Self { providers, default })
    }

    /// Just `provider`, offering just `model`, named `default`.
    pub fn single(provider: impl Provider, model: &str) -> Self {
        let entry = ProviderEntry {
            provider: Box::new(provider),
            models: Some(vec![model.to_owned()]),
        };
        let default = ModelRef {
            provider: "default".to_owned(),
            model: model.to_owned(),
        };
        Self::new([(default.provider.clone(), entry)], default)
            .expect("the default is the only model")
    }

    /// The model every reply comes from, as nothing chooses another yet.
    pub fn default_model(&self) -> &ModelRef {
        &self.default
    }

    /// The default model's provider.
    pub(crate) fn default_provider(&self) -> &dyn Provider {
        &*self.providers[&self.default.provider].provider
    }

    /// The names of the configured providers, in order.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.providers.keys().map(String::as_str)
    }

    /// The models `provider` offers: those its API lists, narrowed to its configured list if it has one, or else its configured list.
    ///
    /// `None` means neither says, so any model may be asked for.
    pub async fn models(&self, provider: &str) -> anyhow::Result<Option<Vec<String>>> {
        let entry = self
            .providers
            .get(provider)
            .with_context(|| format!("no provider is configured as {provider:?}"))?;
        let listed = entry.provider.list_models().await?;
        Ok(match (&entry.models, listed) {
            (Some(configured), Some(listed)) => Some(
                configured
                    .iter()
                    .filter(|m| listed.contains(m))
                    .cloned()
                    .collect(),
            ),
            (Some(configured), None) => Some(configured.clone()),
            (None, listed) => listed,
        })
    }
}
