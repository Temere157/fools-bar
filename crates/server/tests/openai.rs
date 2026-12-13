//! Replies from a model served over the OpenAI-compatible API, as llama.cpp serves it: streamed into the session, and carried on after failures and restarts.

mod common;

use common::llama::{FakeLlama, Step};
use common::{Client, TestServer};
use fools_bar_protocol::schema::{MessageStatus, Role};
use fools_bar_server::{ModelRef, OpenAi, ProviderEntry, Providers};
use serde_json::{Value, json};

use MessageStatus::{Complete, Interrupted};
use Role::{Assistant, User};

fn texts(messages: &[(Role, MessageStatus, String)]) -> Vec<(Role, MessageStatus, &str)> {
    messages
        .iter()
        .map(|(r, s, t)| (*r, *s, t.as_str()))
        .collect()
}

fn provider(llama: &FakeLlama, prefill: bool) -> OpenAi {
    OpenAi::new(&llama.url, None, prefill).unwrap()
}

/// The messages each request asked to have completed.
fn conversations(llama: &FakeLlama) -> Vec<Value> {
    llama
        .requests()
        .into_iter()
        .map(|r| r.body["messages"].clone())
        .collect()
}

#[tokio::test(start_paused = true)]
async fn streams_a_reply() {
    let llama = FakeLlama::start([Step::Reply(&["Hel", "lo", " there"])]).await;
    let dir = tempfile::tempdir().unwrap();
    let provider = OpenAi::new(&llama.url, Some("secret".to_owned()), true).unwrap();
    let providers = Providers::new(
        [(
            "llama".to_owned(),
            ProviderEntry {
                provider: Box::new(provider),
                models: Some(vec!["gemma".to_owned(), "qwen".to_owned()]),
            },
        )],
        ModelRef {
            provider: "llama".to_owned(),
            model: "qwen".to_owned(),
        },
    )
    .unwrap();
    let server = TestServer::with_providers(dir.path(), providers);
    let mut client = Client::connect(&server.socket).await;

    let session = client.create_session(1, "first").await;
    client.post(&session, "m1", "hi").await;
    let messages = client.wait_idle(&session).await;
    server.stop().await;

    assert_eq!(
        texts(&messages),
        [(User, Complete, "hi"), (Assistant, Complete, "Hello there")]
    );
    let requests = llama.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].body,
        json!({
            "model": "qwen",
            "messages": [{ "role": "user", "content": "hi" }],
            "stream": true,
        })
    );
    assert_eq!(requests[0].authorization.as_deref(), Some("Bearer secret"));
    assert_eq!(
        requests[0].user_agent.as_deref(),
        Some(concat!("fools-bar/", env!("CARGO_PKG_VERSION")))
    );
}

#[tokio::test(start_paused = true)]
async fn sends_the_whole_conversation() {
    let llama = FakeLlama::start([Step::Reply(&["one"]), Step::Reply(&["two"])]).await;
    let dir = tempfile::tempdir().unwrap();
    let server = TestServer::start(dir.path(), provider(&llama, true));
    let mut client = Client::connect(&server.socket).await;

    let session = client.create_session(1, "first").await;
    client.post(&session, "m1", "first").await;
    client.wait_idle(&session).await;
    client.post(&session, "m2", "second").await;
    client
        .wait_session(&session, |s| (s.messages.len() == 4).then_some(()))
        .await;
    client.wait_idle(&session).await;
    server.stop().await;

    let requests = llama.requests();
    assert_eq!(requests[1].body["model"], "test");
    assert_eq!(requests[1].authorization, None);
    assert_eq!(
        conversations(&llama)[1],
        json!([
            { "role": "user", "content": "first" },
            { "role": "assistant", "content": "one" },
            { "role": "user", "content": "second" },
        ])
    );
}

#[tokio::test(start_paused = true)]
async fn retries_a_failed_request() {
    let llama = FakeLlama::start([Step::Status(503), Step::Reply(&["hello"])]).await;
    let dir = tempfile::tempdir().unwrap();
    let server = TestServer::start(dir.path(), provider(&llama, true));
    let mut client = Client::connect(&server.socket).await;

    let session = client.create_session(1, "first").await;
    client.post(&session, "m1", "hi").await;
    let messages = client.wait_idle(&session).await;
    server.stop().await;

    // Nothing had been written, so the retry fills the same reply.
    assert_eq!(
        texts(&messages),
        [(User, Complete, "hi"), (Assistant, Complete, "hello")]
    );
    let conversations = conversations(&llama);
    assert_eq!(conversations.len(), 2);
    assert_eq!(conversations[0], conversations[1]);
}

#[tokio::test(start_paused = true)]
async fn continues_a_dropped_reply() {
    let llama = FakeLlama::start([Step::Drop(&["one ", "two "]), Step::Reply(&["three"])]).await;
    let dir = tempfile::tempdir().unwrap();
    let server = TestServer::start(dir.path(), provider(&llama, true));
    let mut client = Client::connect(&server.socket).await;

    let session = client.create_session(1, "first").await;
    client.post(&session, "m1", "count").await;
    let messages = client.wait_idle(&session).await;
    server.stop().await;

    assert_eq!(
        texts(&messages),
        [
            (User, Complete, "count"),
            (Assistant, Complete, "one two three")
        ]
    );
    assert_eq!(
        conversations(&llama)[1],
        json!([
            { "role": "user", "content": "count" },
            { "role": "assistant", "content": "one two " },
        ])
    );
}

#[tokio::test(start_paused = true)]
async fn restarts_a_dropped_reply_without_prefill() {
    let llama = FakeLlama::start([Step::Drop(&["one "]), Step::Reply(&["one two"])]).await;
    let dir = tempfile::tempdir().unwrap();
    let server = TestServer::start(dir.path(), provider(&llama, false));
    let mut client = Client::connect(&server.socket).await;

    let session = client.create_session(1, "first").await;
    client.post(&session, "m1", "count").await;
    let messages = client.wait_idle(&session).await;
    server.stop().await;

    assert_eq!(
        texts(&messages),
        [
            (User, Complete, "count"),
            (Assistant, Interrupted, "one "),
            (Assistant, Complete, "one two"),
        ]
    );
    let conversations = conversations(&llama);
    assert_eq!(conversations[0], conversations[1]);
}

#[tokio::test(start_paused = true)]
async fn continues_a_reply_cut_off_by_a_restart() {
    let llama = FakeLlama::start([Step::Hang(&["one "]), Step::Reply(&["two"])]).await;
    let dir = tempfile::tempdir().unwrap();
    let server = TestServer::start(dir.path(), provider(&llama, true));
    let mut client = Client::connect(&server.socket).await;
    let session = client.create_session(1, "first").await;
    client.post(&session, "m1", "count").await;
    client
        .wait_session(&session, |s| {
            let last = s.messages.last()?;
            (last.role == Assistant && last.text == "one ").then_some(())
        })
        .await;
    server.stop().await;

    let server = TestServer::start(dir.path(), provider(&llama, true));
    let mut client = Client::connect(&server.socket).await;
    client.open(&session).await;
    let messages = client.wait_idle(&session).await;
    server.stop().await;

    assert_eq!(
        texts(&messages),
        [(User, Complete, "count"), (Assistant, Complete, "one two")]
    );
    assert_eq!(
        conversations(&llama)[1],
        json!([
            { "role": "user", "content": "count" },
            { "role": "assistant", "content": "one " },
        ])
    );
}

#[tokio::test(start_paused = true)]
async fn records_reasoning_apart_from_the_reply() {
    let llama = FakeLlama::start([
        Step::Reason(&["Say ", "hi."], &["Hi"]),
        Step::Reply(&["Bye"]),
    ])
    .await;
    let dir = tempfile::tempdir().unwrap();
    let server = TestServer::start(dir.path(), provider(&llama, true));
    let mut client = Client::connect(&server.socket).await;

    let session = client.create_session(1, "first").await;
    client.post(&session, "m1", "hello").await;
    client.wait_idle(&session).await;
    client.post(&session, "m2", "goodbye").await;
    client
        .wait_session(&session, |s| (s.messages.len() == 4).then_some(()))
        .await;
    client.wait_idle(&session).await;
    server.stop().await;

    let reasoning: Vec<_> = client
        .session(&session)
        .messages
        .into_iter()
        .map(|m| (m.text, m.reasoning))
        .collect();
    assert_eq!(
        reasoning,
        [
            ("hello".into(), String::new()),
            ("Hi".into(), "Say hi.".into()),
            ("goodbye".into(), String::new()),
            ("Bye".into(), String::new()),
        ]
    );
    // The model isn't handed its earlier reasoning.
    assert_eq!(
        conversations(&llama)[1],
        json!([
            { "role": "user", "content": "hello" },
            { "role": "assistant", "content": "Hi" },
            { "role": "user", "content": "goodbye" },
        ])
    );
}

#[tokio::test(start_paused = true)]
async fn redoes_the_reasoning_of_a_reply_dropped_before_its_text() {
    let llama = FakeLlama::start([
        Step::DropReasoning(&["Hmm, "]),
        Step::Reason(&["Say ", "hi."], &["Hi"]),
    ])
    .await;
    let dir = tempfile::tempdir().unwrap();
    let server = TestServer::start(dir.path(), provider(&llama, true));
    let mut client = Client::connect(&server.socket).await;

    let session = client.create_session(1, "first").await;
    client.post(&session, "m1", "hello").await;
    client.wait_idle(&session).await;
    server.stop().await;

    let messages = client.session(&session).messages;
    assert_eq!(messages.len(), 2);
    assert_eq!(
        (messages[1].text.as_str(), messages[1].reasoning.as_str()),
        ("Hi", "Say hi.")
    );
    let conversations = conversations(&llama);
    assert_eq!(conversations[0], conversations[1]);
}
