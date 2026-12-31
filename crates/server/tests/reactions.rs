//! Reactions: the user's handed to agents without asking them for a reply, and agents adding their own with `react`.

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use common::llama::{FakeLlama, Step};
use common::{Client, TestServer, TickingClock};
use fools_bar_protocol::SessionId;
use fools_bar_protocol::schema::{Author, MessageStatus, Session};
use fools_bar_server::{ModelRef, OpenAi, ProviderEntry, Providers};
use serde_json::Value as Json;

/// An agents directory in `dir` whose `default` template gives the agent `react`.
fn agents(dir: &Path) -> PathBuf {
    let agents = dir.join("agents");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(agents.join("default.md"), "---\ntools: [react]\n---\n").unwrap();
    agents
}

/// Waits until the session holds `n` messages and its last is finished.
async fn wait_for_messages(client: &mut Client, id: &SessionId, n: usize) -> Session {
    client
        .wait_session(id, |s| {
            let last = s.messages.last()?;
            (s.messages.len() == n && last.status != MessageStatus::Streaming).then(|| s.clone())
        })
        .await
}

/// Waits until the server has recorded seeing every reaction of the user's.
async fn wait_for_stamps(client: &mut Client, id: &SessionId) {
    client
        .wait_session(id, |s| {
            s.messages
                .iter()
                .flat_map(|m| &m.reactions)
                .all(|r| r.by != Author::User || r.received.is_some())
                .then_some(())
        })
        .await;
}

fn llama_providers(llama: &FakeLlama) -> Providers {
    let entry = ProviderEntry {
        provider: Box::new(OpenAi::new(&llama.url, None, true).unwrap()),
        models: None,
        slots: None,
        context: None,
    };
    let default = ModelRef {
        provider: "llama".to_owned(),
        model: "qwen".to_owned(),
    };
    Providers::new([("llama".to_owned(), entry)], default).unwrap()
}

/// The messages of a request, as `(role, content)`.
fn messages(body: &Json) -> Vec<(String, String)> {
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| {
            (
                m["role"].as_str().unwrap().to_owned(),
                m["content"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect()
}

#[tokio::test(start_paused = true)]
async fn hands_the_users_reactions_to_the_agent_without_asking_for_a_reply() {
    let llama = FakeLlama::start([
        Step::Reply(&["hi there"]),
        Step::Reply(&["ok"]),
        Step::Reply(&["done"]),
    ])
    .await;
    let dir = tempfile::tempdir().unwrap();
    let server = TestServer::with_clock(
        dir.path(),
        llama_providers(&llama),
        None,
        TickingClock::default(),
    );
    let mut client = Client::connect(&server.socket).await;
    let id = client.create_session(1, "reactions").await;

    client.post(&id, "m1", "hello").await;
    let session = wait_for_messages(&mut client, &id, 2).await;
    let r1 = session.messages[1].id.clone();

    // On the reply the agent last wrote, so it goes right after it.
    client.react(&id, &r1, "👍").await;
    wait_for_stamps(&mut client, &id).await;
    // On a message already cached before that reply, so it goes where it was added.
    client.react(&id, "m1", "🎉").await;
    wait_for_stamps(&mut client, &id).await;
    tokio::time::sleep(Duration::from_secs(30)).await;
    assert_eq!(
        client.session(&id).messages.len(),
        2,
        "a reaction asks for no reply"
    );

    client.post(&id, "m2", "next").await;
    let session = wait_for_messages(&mut client, &id, 4).await;
    let r2 = session.messages[3].id.clone();
    // On a reply the agent has written another after, so it goes where it was added.
    client.react(&id, &r1, "✅").await;
    wait_for_stamps(&mut client, &id).await;
    client.post(&id, "m3", "more").await;
    wait_for_messages(&mut client, &id, 6).await;
    server.stop().await;

    let requests = llama.requests();
    let second = messages(&requests[1].body);
    let third = messages(&requests[2].body);
    assert_eq!(second.last().unwrap().0, "user");
    let notices = &second.last().unwrap().1;
    assert!(
        notices.starts_with(
            "<message from=\"system\" source=\"reactions\" time=\"2023-11-14T22:13:20Z\">\n\
             The user reacted 👍 to your message starting \"hi there\".\n</message>\n\n\
             <message from=\"system\" source=\"reactions\" time=\"2023-11-14T22:13:20Z\">\n\
             The user reacted 🎉 to the user's message starting \"hello\".\n</message>\n\n\
             <message from=\"user\""
        ),
        "{notices}"
    );
    // What was handed over before is handed over the same way, so the provider's cache holds.
    assert_eq!(third[..second.len()], second[..]);
    assert_eq!(
        third[second.len()],
        ("assistant".to_owned(), "ok".to_owned())
    );
    let last = &third.last().unwrap().1;
    assert!(
        last.starts_with(
            "<message from=\"system\" source=\"reactions\" time=\"2023-11-14T22:13:20Z\">\n\
             The user reacted ✅ to your message starting \"hi there\".\n</message>\n\n\
             <message from=\"user\""
        ),
        "{last}"
    );
    assert!(!last.contains(&r2));
}

#[tokio::test(start_paused = true)]
async fn agent_reacts_to_the_latest_message_before_its_reply() {
    let llama = FakeLlama::start([
        Step::Call("react", &[r#"{"emoji":":+1:"}"#]),
        Step::Reply(&["reacted"]),
        Step::Call("react", &[r#"{"emoji":"nope"}"#]),
        Step::Reply(&["couldn't"]),
    ])
    .await;
    let dir = tempfile::tempdir().unwrap();
    let server = TestServer::with_agents(
        dir.path(),
        llama_providers(&llama),
        Some(agents(dir.path())),
    );
    let mut client = Client::connect(&server.socket).await;
    let id = client.create_session(1, "reactions").await;

    // A notice of the server's after it, as it posts about repositories just before replying, isn't what the agent reacts to.
    let notice = Author::System("scheduler".to_owned());
    client
        .post_all(
            &id,
            &[
                ("m1", Author::User, None, "well done"),
                ("n1", notice, None, "a notice"),
            ],
        )
        .await;
    let session = wait_for_messages(&mut client, &id, 5).await;
    client.post(&id, "m2", "thanks").await;
    let failed = wait_for_messages(&mut client, &id, 9).await;
    server.stop().await;

    let result = session.messages[3].result.as_ref().unwrap();
    assert!(!result.failed, "{result:?}");
    let reactions = &session.messages[0].reactions;
    assert_eq!(reactions.len(), 1, "{reactions:?}");
    assert_eq!(reactions[0].emoji, "👍");
    assert_eq!(reactions[0].by, Author::default_agent());
    assert!(session.messages[1].reactions.is_empty());
    let requests = llama.requests();
    let handed = messages(&requests[1].body);
    assert_eq!(
        handed.last().unwrap().1,
        "Reacted 👍 on the message starting \"well done\".\n\n(Finished at 2023-11-14T22:13:20Z.)"
    );
    let result = failed.messages[7].result.as_ref().unwrap();
    assert!(result.failed, "{result:?}");
    assert!(failed.messages[5].reactions.is_empty());
}
