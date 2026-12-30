//! Sessions as a client sees them: created by writing documents, answered by the server, and carried on across restarts.

mod common;

use common::{Client, TestServer, echo};
use fools_bar_protocol::DocId;
use fools_bar_protocol::schema::{Index, MessageStatus, Metadata, Report, Role, SessionStatus};

use MessageStatus::{Complete, Interrupted};
use Role::{Assistant, User};

fn texts(messages: &[(Role, MessageStatus, String)]) -> Vec<(Role, MessageStatus, &str)> {
    messages
        .iter()
        .map(|(r, s, t)| (*r, *s, t.as_str()))
        .collect()
}

#[tokio::test(start_paused = true)]
async fn replies_by_echoing() {
    let dir = tempfile::tempdir().unwrap();
    let server = TestServer::start(dir.path(), echo(true));
    let mut client = Client::connect(&server.socket).await;

    let session = client.create_session(1, "first").await;
    client.post(&session, "m1", "hello there world").await;
    client
        .wait_for(|r| {
            let index = Index::read(r.doc(&DocId::Index)?).ok()?;
            (index.get(&session)?.status == SessionStatus::Streaming).then_some(())
        })
        .await;
    let messages = client.wait_idle(&session).await;

    assert_eq!(
        texts(&messages),
        [
            (User, Complete, "hello there world"),
            (Assistant, Complete, "hello there world"),
        ]
    );
    // The echo provider counts words as tokens, the whole prompt's and each kind's, and takes a second before the first and for each one.
    let metadata = client.session(&session).messages[1].metadata.clone();
    let prompt: u64 = metadata.context.tokens.iter().map(|(_, n)| n).sum();
    assert!(
        metadata
            .context
            .tokens
            .contains(&(fools_bar_protocol::schema::ContextKind::User, 3 + 4)),
        "the user's three words, and those of the tag around them: {:?}",
        metadata.context.tokens
    );
    assert_eq!(
        metadata,
        Metadata {
            provider: Some("default".to_owned()),
            model: Some("test".to_owned()),
            template: Some("default".to_owned()),
            finished: Some(1_700_000_000_000),
            report: Report {
                finish_reason: Some("stop".to_owned()),
                prompt_tokens: Some(prompt),
                completion_tokens: Some(3),
                prompt_ms: Some(1000.0),
                generation_ms: Some(3000.0),
                ..Report::default()
            },
            // What the prompt is made of is checked against a model's server, which is handed the same.
            context: metadata.context.clone(),
            ..Metadata::default()
        }
    );
    client
        .wait_for(|r| {
            let index = Index::read(r.doc(&DocId::Index)?).ok()?;
            (index.get(&session)?.status == SessionStatus::Idle).then_some(())
        })
        .await;
    // The reply is new to the user until a client records them seeing it.
    let entry = client.index().get(&session).cloned().unwrap();
    server.stop().await;
    assert_eq!((entry.posted, entry.seen), (1, 0));
    assert!(entry.unseen());
}

#[tokio::test(start_paused = true)]
async fn replies_to_each_message_in_turn() {
    let dir = tempfile::tempdir().unwrap();
    let server = TestServer::start(dir.path(), echo(true));
    let mut client = Client::connect(&server.socket).await;

    let session = client.create_session(1, "first").await;
    client.post(&session, "m1", "one two three").await;
    client
        .wait_session(&session, |s| {
            let last = s.messages.last()?;
            (last.role == Assistant && !last.text.is_empty()).then_some(())
        })
        .await;
    // Posted while the first reply is still being written.
    client.post(&session, "m2", "four five").await;
    // The server records seeing it straight away, not once the reply is done.
    let reply_status = client
        .wait_session(&session, |s| {
            s.messages
                .get(2)?
                .metadata
                .received
                .map(|_| s.messages[1].status)
        })
        .await;
    assert_eq!(reply_status, MessageStatus::Streaming);
    client
        .wait_session(&session, |s| (s.messages.len() == 4).then_some(()))
        .await;
    let messages = client.wait_idle(&session).await;

    assert_eq!(
        texts(&messages),
        [
            (User, Complete, "one two three"),
            (Assistant, Complete, "one two three"),
            (User, Complete, "four five"),
            (Assistant, Complete, "four five"),
        ]
    );
    server.stop().await;
}

#[tokio::test(start_paused = true)]
async fn clients_share_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let server = TestServer::start(dir.path(), echo(true));
    let mut alice = Client::connect(&server.socket).await;
    let mut bob = Client::connect(&server.socket).await;

    let session = alice.create_session(1, "shared").await;
    alice.post(&session, "m1", "from alice").await;
    // Sync takes a few round trips, so a client only sends its changes while it keeps listening.
    alice.wait_idle(&session).await;

    let title = bob
        .wait_for(|r| {
            Some(
                Index::read(r.doc(&DocId::Index)?)
                    .ok()?
                    .get(&session)?
                    .title
                    .clone(),
            )
        })
        .await;
    assert_eq!(title, "shared");
    bob.open(&session).await;
    bob.wait_idle(&session).await;
    bob.post(&session, "m2", "from bob").await;
    bob.wait_session(&session, |s| {
        (s.messages.len() == 4 && s.messages[3].status == Complete).then_some(())
    })
    .await;

    let messages = alice
        .wait_session(&session, |s| {
            (s.messages.len() == 4 && s.messages[3].status == Complete).then(|| s.clone())
        })
        .await;
    let got: Vec<_> = messages
        .messages
        .iter()
        .map(|m| (m.role, m.text.as_str()))
        .collect();
    assert_eq!(
        got,
        [
            (User, "from alice"),
            (Assistant, "from alice"),
            (User, "from bob"),
            (Assistant, "from bob"),
        ]
    );
    server.stop().await;
}

/// Waits until a reply has started but not finished, then shuts the server down and starts a new one on the same state.
async fn restart_mid_reply(continues: bool) -> Vec<(Role, MessageStatus, String)> {
    let dir = tempfile::tempdir().unwrap();
    let server = TestServer::start(dir.path(), echo(continues));
    let mut client = Client::connect(&server.socket).await;
    let session = client.create_session(1, "interrupted").await;
    client.post(&session, "m1", "one two three four").await;
    client
        .wait_session(&session, |s| {
            let last = s.messages.last()?;
            (last.role == Assistant && last.text == "one two ").then_some(())
        })
        .await;
    server.stop().await;

    let server = TestServer::start(dir.path(), echo(continues));
    let mut client = Client::connect(&server.socket).await;
    client.open(&session).await;
    let messages = client.wait_idle(&session).await;
    server.stop().await;
    messages
}

#[tokio::test(start_paused = true)]
async fn continues_a_cut_off_reply() {
    let messages = restart_mid_reply(true).await;
    assert_eq!(
        texts(&messages),
        [
            (User, Complete, "one two three four"),
            (Assistant, Complete, "one two three four"),
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn restarts_a_cut_off_reply() {
    let messages = restart_mid_reply(false).await;
    assert_eq!(
        texts(&messages),
        [
            (User, Complete, "one two three four"),
            (Assistant, Interrupted, "one two "),
            (Assistant, Complete, "one two three four"),
        ]
    );
}
