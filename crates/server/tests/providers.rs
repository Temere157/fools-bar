//! The models each configured provider offers, from its API's list, its configured list, or both.
//!
//! Clients can't see these yet, as nothing chooses a model but the default, so they're tested on the server's own types.

mod common;

use std::time::Duration;

use common::llama::FakeLlama;
use fools_bar_server::{Echo, ModelRef, OpenAi, Provider, ProviderEntry, Providers};

fn echo() -> Echo {
    Echo {
        delay: Duration::ZERO,
        word_delay: Duration::ZERO,
        continues: true,
        reasons: false,
    }
}

fn entry(provider: impl Provider, models: Option<&[&str]>) -> ProviderEntry {
    ProviderEntry {
        provider: Box::new(provider),
        models: models.map(|m| m.iter().map(|m| (*m).to_owned()).collect()),
        slots: None,
        context: None,
    }
}

fn model(provider: &str, model: &str) -> ModelRef {
    ModelRef {
        provider: provider.to_owned(),
        model: model.to_owned(),
    }
}

fn strings(models: &[&str]) -> Option<Vec<String>> {
    Some(models.iter().map(|m| (*m).to_owned()).collect())
}

#[tokio::test]
async fn lists_the_models_the_api_lists() {
    let llama = FakeLlama::serving(&["gemma", "qwen"], []).await;
    let openai = OpenAi::new(&llama.url, None, true).unwrap();
    let providers = Providers::new(
        [("llama".to_owned(), entry(openai, None))],
        model("llama", "qwen"),
    )
    .unwrap();
    assert_eq!(
        providers.models("llama").await.unwrap(),
        strings(&["gemma", "qwen"])
    );
}

#[tokio::test]
async fn narrows_the_listed_models_to_the_configured_ones() {
    let llama = FakeLlama::serving(&["gemma", "qwen", "llama"], []).await;
    let openai = OpenAi::new(&llama.url, None, true).unwrap();
    let providers = Providers::new(
        [(
            "llama".to_owned(),
            entry(openai, Some(&["qwen", "gemma", "missing"])),
        )],
        model("llama", "qwen"),
    )
    .unwrap();
    // In the configured order, without those the server doesn't list.
    assert_eq!(
        providers.models("llama").await.unwrap(),
        strings(&["qwen", "gemma"])
    );
}

#[tokio::test]
async fn takes_the_configured_models_from_a_provider_without_a_list() {
    let providers = Providers::new(
        [
            ("listed".to_owned(), entry(echo(), Some(&["a", "b"]))),
            ("open".to_owned(), entry(echo(), None)),
        ],
        model("listed", "a"),
    )
    .unwrap();
    assert_eq!(
        providers.models("listed").await.unwrap(),
        strings(&["a", "b"])
    );
    // Neither the provider nor the configuration says, so any model goes.
    assert_eq!(providers.models("open").await.unwrap(), None);
}

#[test]
fn refuses_a_default_that_isnt_configured() {
    let unknown_provider = Providers::new(
        [("echo".to_owned(), entry(echo(), None))],
        model("llama", "qwen"),
    );
    assert!(unknown_provider.is_err());

    let unlisted_model = Providers::new(
        [("echo".to_owned(), entry(echo(), Some(&["a"])))],
        model("echo", "b"),
    );
    assert!(unlisted_model.is_err());
}
