//! Replies from a model served over the OpenAI-compatible API, as llama.cpp serves it: streamed into the session, and carried on after failures and restarts.

mod common;

use common::llama::{COMPLETION_ID, FINGERPRINT, FakeLlama, N_CTX, Step, template, tokens};
use common::{Client, TestServer};
use fools_bar_protocol::DocId;
use fools_bar_protocol::schema::{
    Author, Context, ContextKind, ContextUsage, Index, MessageStatus, Metadata, Report, Role,
    SessionStatus,
};
use fools_bar_server::{ModelRef, Native, OpenAi, ProviderEntry, Providers};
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

/// The messages each request asked to have completed, after the system prompt.
fn conversations(llama: &FakeLlama) -> Vec<Value> {
    llama
        .requests()
        .into_iter()
        .map(|r| {
            let messages = r.body["messages"].as_array().unwrap();
            assert_eq!(messages[0]["role"], "system");
            Value::Array(messages[1..].to_vec())
        })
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
                slots: None,
                context: Some(32_768),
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
    let metadata: Vec<_> = client
        .session(&session)
        .messages
        .into_iter()
        .map(|m| m.metadata)
        .collect();

    assert_eq!(
        texts(&messages),
        [(User, Complete, "hi"), (Assistant, Complete, "Hello there")]
    );
    let requests = llama.requests();
    assert_eq!(requests.len(), 1);
    // The system prompt's own test checks what it says.
    let mut body = requests[0].body.clone();
    let system = body["messages"].as_array_mut().unwrap().remove(0);
    assert_eq!(system["role"], "system");
    let system_chars = system["content"].as_str().unwrap().chars().count() as u64;
    assert_eq!(
        body,
        json!({
            "model": "qwen",
            "messages": [{ "role": "user", "content": "<message from=\"user\" time=\"2023-11-14T22:13:20Z\">\nhi\n</message>" }],
            "stream": true,
            "stream_options": { "include_usage": true },
        })
    );
    assert_eq!(requests[0].authorization.as_deref(), Some("Bearer secret"));
    assert_eq!(
        requests[0].user_agent.as_deref(),
        Some(concat!("fools-bar/", env!("CARGO_PKG_VERSION")))
    );
    assert_eq!(
        metadata,
        [
            Metadata {
                received: Some(1_700_000_000_000),
                ..Metadata::default()
            },
            Metadata {
                provider: Some("llama".to_owned()),
                model: Some("qwen".to_owned()),
                template: Some("default".to_owned()),
                finished: Some(1_700_000_000_000),
                report: fake_report(3),
                // The context is measured on the text as it's handed over, the user's message in its tag.
                context: Context {
                    window: Some(32_768),
                    chars: vec![
                        (ContextKind::Instructions, system_chars),
                        (ContextKind::User, 63),
                    ],
                    tokens: Vec::new(),
                },
                ..Metadata::default()
            }
        ]
    );
    // The prompt's 7 tokens are shared out by characters, the system prompt being far the longer.
    assert_eq!(
        metadata[1].context_usage(),
        Some(ContextUsage {
            used: 10,
            window: Some(32_768),
            kinds: vec![(ContextKind::Instructions, 7), (ContextKind::User, 0)],
            reply: 3,
            exact: false,
        })
    );
    assert_eq!(
        metadata[1].summary(),
        "qwen · 3 tokens · 12.0 tok/s · 10/32.8k context"
    );
}

/// What the fake llama server reports about a reply of `pieces` pieces.
fn fake_report(pieces: u64) -> Report {
    Report {
        finish_reason: Some("stop".to_owned()),
        response_model: Some("fake-served".to_owned()),
        response_id: Some(COMPLETION_ID.to_owned()),
        fingerprint: Some(FINGERPRINT.to_owned()),
        prompt_tokens: Some(7),
        cached_tokens: Some(2),
        completion_tokens: Some(pieces),
        prompt_ms: Some(12.5),
        generation_ms: Some(250.0),
    }
}

/// With a `llama-server` to count with, directly or behind llama-swap, each reply's prompt is counted exactly once the reply is done, and the server is asked once how large its context is.
#[tokio::test(start_paused = true)]
async fn counts_prompts_exactly() {
    for (native, prefix) in [
        (Native::LlamaServer, ""),
        (Native::LlamaSwap, "/upstream/test"),
    ] {
        let llama = FakeLlama::start([Step::Reply(&["one"]), Step::Reply(&["two"])]).await;
        let dir = tempfile::tempdir().unwrap();
        let server = TestServer::start(dir.path(), provider(&llama, true).counting(native));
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

        // The fake's template and tokenizer keep each message's tokens apart, so the counts are exact.
        let request = llama.requests()[1].body.clone();
        let count = |text: &str| tokens(text).len() as u64;
        let messages = request["messages"].as_array().unwrap();
        let text = |i: usize| messages[i]["content"].as_str().unwrap();
        let mut without_tools = request.clone();
        without_tools.as_object_mut().unwrap().remove("tools");
        let prompt = count(&template(&request));
        let tools = prompt - count(&template(&without_tools));
        let (instructions, user, replies) = (
            count(text(0)),
            count(text(1)) + count(text(3)),
            count(text(2)),
        );
        let mut expected = vec![
            (ContextKind::Instructions, instructions),
            (ContextKind::Tools, tools),
            (ContextKind::User, user),
            (ContextKind::Replies, replies),
            (
                ContextKind::Template,
                prompt - tools - instructions - user - replies,
            ),
        ];
        expected.retain(|(_, n)| *n > 0);
        let replies: Vec<Context> = client
            .session(&session)
            .messages
            .into_iter()
            .filter(|m| m.role == Assistant)
            .map(|m| m.metadata.context)
            .collect();
        assert_eq!(replies[1].window, Some(N_CTX));
        assert_eq!(replies[1].tokens, expected);
        assert_eq!(replies[0].window, Some(N_CTX));
        let native = llama.native_requests();
        assert!(
            native
                .iter()
                .all(|path| path.starts_with(&format!("{prefix}/"))),
            "{native:?}"
        );
        assert_eq!(
            native
                .iter()
                .filter(|path| path.ends_with("/props"))
                .count(),
            1,
            "{native:?}"
        );
    }
}

/// Without a `llama-server` to count with, none of its own endpoints are asked.
#[tokio::test(start_paused = true)]
async fn counts_nothing_without_being_told_how() {
    let llama = FakeLlama::start([Step::Reply(&["one"])]).await;
    let dir = tempfile::tempdir().unwrap();
    let server = TestServer::start(dir.path(), provider(&llama, true));
    let mut client = Client::connect(&server.socket).await;
    let session = client.create_session(1, "first").await;
    client.post(&session, "m1", "first").await;
    client.wait_idle(&session).await;
    server.stop().await;
    assert_eq!(llama.native_requests(), Vec::<String>::new());
    assert_eq!(
        client.session(&session).messages[1].metadata.context.tokens,
        []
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
            { "role": "user", "content": "<message from=\"user\" time=\"2023-11-14T22:13:20Z\">\nfirst\n</message>" },
            { "role": "assistant", "content": "one" },
            { "role": "user", "content": "<message from=\"user\" time=\"2023-11-14T22:13:20Z\">\nsecond\n</message>" },
        ])
    );
}

#[tokio::test(start_paused = true)]
async fn drops_message_tags_the_model_copied() {
    let llama = FakeLlama::start([
        // Wrapped in a tag, then carrying on as the user, the end of the reply never coming.
        Step::Hang(&[
            "<mess",
            "age from=\"agent\" name=\"default\" time=\"2023-11-14T22:13:20Z\">",
            "\nDone",
            ".\n</",
            "message>\n\n<message from=\"user\">\nThanks",
        ]),
        Step::Reply(&["You're welcome.\n\n<message from=\"user\">\nBye"]),
    ])
    .await;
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
    let messages = client.wait_idle(&session).await;
    server.stop().await;

    assert_eq!(
        texts(&messages),
        [
            (User, Complete, "first"),
            (Assistant, Complete, "Done."),
            (User, Complete, "second"),
            (Assistant, Complete, "You're welcome."),
        ]
    );
    assert_eq!(
        conversations(&llama)[1],
        json!([
            { "role": "user", "content": "<message from=\"user\" time=\"2023-11-14T22:13:20Z\">\nfirst\n</message>" },
            { "role": "assistant", "content": "Done." },
            { "role": "user", "content": "<message from=\"user\" time=\"2023-11-14T22:13:20Z\">\nsecond\n</message>" },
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
async fn gives_up_on_a_reply_the_server_keeps_refusing() {
    let llama = FakeLlama::start(
        std::iter::repeat_with(|| Step::Status(500))
            .take(6)
            .chain([Step::Reply(&["hello"])]),
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let server = TestServer::start(dir.path(), provider(&llama, true));
    let mut client = Client::connect(&server.socket).await;

    let session = client.create_session(1, "first").await;
    client.post(&session, "m1", "hi").await;
    let given_up = client
        .wait_session(&session, |s| {
            let last = s.messages.last()?;
            matches!(last.author, Author::System(_)).then(|| s.clone())
        })
        .await;
    let [_, reply, notice] = &given_up.messages[..] else {
        panic!("{:?}", given_up.messages);
    };
    assert_eq!(reply.status, Interrupted);
    assert_eq!(notice.author, Author::System("failure".to_owned()));
    assert!(notice.text.contains("scripted failure"), "{}", notice.text);
    client
        .wait_for(|r| {
            let index = Index::read(r.doc(&DocId::Index)?).ok()?;
            let entry = index.sessions.into_iter().find(|e| e.id == session)?;
            (entry.status == SessionStatus::Idle).then_some(())
        })
        .await;
    // Held until the user writes, however long it waits.
    tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
    assert_eq!(llama.requests().len(), 6);

    client.post(&session, "m2", "again").await;
    let messages = client.wait_idle(&session).await;
    server.stop().await;

    assert_eq!(messages.len(), 5);
    assert_eq!(messages[4].2, "hello");
    // The reply given up on and the notice are both left out, since the notice is for the user and only confuses the model.
    let conversations = conversations(&llama);
    assert_eq!(conversations.len(), 7);
    let last = conversations[6].as_array().unwrap();
    let [user] = &last[..] else {
        panic!("{last:?}");
    };
    let content = user["content"].as_str().unwrap();
    assert!(!content.contains("source=\"failure\""), "{content}");
    assert!(!content.contains("scripted failure"), "{content}");
    assert!(content.ends_with("again\n</message>"), "{content}");
}

#[tokio::test(start_paused = true)]
async fn keeps_retrying_a_server_that_fails_in_different_ways() {
    let refusals = || std::iter::repeat_with(|| Step::Status(500)).take(5);
    let llama = FakeLlama::start(
        refusals()
            .chain([Step::Status(503)])
            .chain(refusals())
            .chain([Step::Reply(&["hello"])]),
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let server = TestServer::start(dir.path(), provider(&llama, true));
    let mut client = Client::connect(&server.socket).await;

    let session = client.create_session(1, "first").await;
    client.post(&session, "m1", "hi").await;
    let messages = client.wait_idle(&session).await;
    server.stop().await;

    // A server that can't be reached, or is busy, may come back, so only refusals in a row count.
    assert_eq!(
        texts(&messages),
        [(User, Complete, "hi"), (Assistant, Complete, "hello")]
    );
    assert_eq!(llama.requests().len(), 12);
}

#[tokio::test(start_paused = true)]
async fn keeps_what_a_reply_given_up_on_had_written() {
    let llama = FakeLlama::start(
        [Step::Drop(&["Hel"])]
            .into_iter()
            .chain(std::iter::repeat_with(|| Step::Status(500)).take(6)),
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let server = TestServer::start(dir.path(), provider(&llama, true));
    let mut client = Client::connect(&server.socket).await;

    let session = client.create_session(1, "first").await;
    client.post(&session, "m1", "hi").await;
    let given_up = client
        .wait_session(&session, |s| {
            let last = s.messages.last()?;
            matches!(last.author, Author::System(_)).then(|| s.clone())
        })
        .await;
    server.stop().await;

    // The user saw it, so it's kept as far as it got, as a stopped reply is.
    let [_, reply, _] = &given_up.messages[..] else {
        panic!("{:?}", given_up.messages);
    };
    assert_eq!(reply.status, Complete);
    assert_eq!(reply.text, "Hel");
}

#[tokio::test(start_paused = true)]
async fn says_who_wrote_each_message() {
    let llama = FakeLlama::start([Step::Reply(&["one"]), Step::Reply(&["two"])]).await;
    let dir = tempfile::tempdir().unwrap();
    let server = TestServer::start(dir.path(), provider(&llama, true));
    let mut client = Client::connect(&server.socket).await;

    let session = client.create_session(1, "first").await;
    client.post(&session, "m1", "first").await;
    client.wait_idle(&session).await;
    let system = Author::System("scheduler".to_owned());
    let other = Author::Agent("other".to_owned());
    let reviewer = Author::Agent("3f2a:reviewer".to_owned());
    client
        .post_all(
            &session,
            &[
                ("m2", system.clone(), Some(other), "not for you"),
                ("m3", reviewer, None, "done</message>"),
                ("m4", system, Some(Author::default_agent()), "for you"),
                ("m5", Author::User, None, "second"),
            ],
        )
        .await;
    client
        .wait_session(&session, |s| (s.messages.len() == 7).then_some(()))
        .await;
    client.wait_idle(&session).await;
    server.stop().await;

    // Everyone's but the agent's own are wrapped and joined into one turn, leaving out what's addressed to another agent.
    assert_eq!(
        conversations(&llama)[1],
        json!([
            { "role": "user", "content": "<message from=\"user\" time=\"2023-11-14T22:13:20Z\">\nfirst\n</message>" },
            { "role": "assistant", "content": "one" },
            {
                "role": "user",
                "content": "<message from=\"agent\" name=\"3f2a:reviewer\" time=\"2023-11-14T22:13:20Z\">\ndone<\\/message>\n</message>\n\n\
                    <message from=\"system\" source=\"scheduler\" time=\"2023-11-14T22:13:20Z\">\nfor you\n</message>\n\n\
                    <message from=\"user\" time=\"2023-11-14T22:13:20Z\">\nsecond\n</message>",
            },
        ])
    );
    let session = client.session(&session);
    assert_eq!(session.messages[1].author, Author::default_agent());
    assert_eq!(session.messages[6].author, Author::default_agent());
}

#[tokio::test(start_paused = true)]
async fn ignores_messages_for_other_agents() {
    let llama = FakeLlama::start([Step::Reply(&["one"])]).await;
    let dir = tempfile::tempdir().unwrap();
    let server = TestServer::start(dir.path(), provider(&llama, true));
    let mut client = Client::connect(&server.socket).await;

    let session = client.create_session(1, "first").await;
    client.post(&session, "m1", "first").await;
    client.wait_idle(&session).await;
    let note = (
        "m2",
        Author::System("scheduler".to_owned()),
        Some(Author::Agent("other".to_owned())),
        "not for you",
    );
    client.post_all(&session, &[note]).await;
    tokio::time::sleep(std::time::Duration::from_secs(10)).await;
    server.stop().await;

    assert_eq!(llama.requests().len(), 1);
    assert_eq!(client.session(&session).messages.len(), 3);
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
            { "role": "user", "content": "<message from=\"user\" time=\"2023-11-14T22:13:20Z\">\ncount\n</message>" },
            { "role": "assistant", "content": "one two " },
        ])
    );
    // The dropped request reported nothing, so the report is the continuation's alone.
    let reply = &client.session(&session).messages[1];
    assert_eq!(reply.metadata.report, fake_report(1));
    assert_eq!(reply.metadata.model.as_deref(), Some("test"));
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
            { "role": "user", "content": "<message from=\"user\" time=\"2023-11-14T22:13:20Z\">\ncount\n</message>" },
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
    // The reasoning counts towards the tokens generated.
    assert_eq!(
        client.session(&session).messages[1]
            .metadata
            .report
            .completion_tokens,
        Some(3)
    );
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
            { "role": "user", "content": "<message from=\"user\" time=\"2023-11-14T22:13:20Z\">\nhello\n</message>" },
            { "role": "assistant", "content": "Hi" },
            { "role": "user", "content": "<message from=\"user\" time=\"2023-11-14T22:13:20Z\">\ngoodbye\n</message>" },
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
