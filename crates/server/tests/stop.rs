//! Stopping a session: the user's stop cuts off the reply or tool running, finishes off what it cut off, and holds the session until the user writes again.

mod common;

use std::time::Duration;

use common::llama::{FakeLlama, Step};
use common::{Client, FixedClock, TestServer};
use fools_bar_protocol::DocId;
use fools_bar_protocol::SessionId;
use fools_bar_protocol::schema::{self, Author, Index, MessageStatus, Role, SessionStatus};
use fools_bar_server::{Clock, OpenAi};
use serde_json::{Value, json};

fn provider(llama: &FakeLlama) -> OpenAi {
    OpenAi::new(&llama.url, None, true).unwrap()
}

/// The messages each request asked to have completed, after the system prompt.
fn conversations(llama: &FakeLlama) -> Vec<Value> {
    llama
        .requests()
        .into_iter()
        .map(|r| Value::Array(r.body["messages"].as_array().unwrap()[1..].to_vec()))
        .collect()
}

async fn wait_status(client: &mut Client, id: &SessionId, status: SessionStatus) {
    client
        .wait_for(|r| {
            let index = Index::read(r.doc(&DocId::Index)?).ok()?;
            (index.get(id)?.status == status).then_some(())
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn stops_a_reply_and_waits_for_the_user() {
    let llama = FakeLlama::start([Step::Hang(&["one "]), Step::Reply(&["two"])]).await;
    let dir = tempfile::tempdir().unwrap();
    let server = TestServer::start(dir.path(), provider(&llama));
    let mut client = Client::connect(&server.socket).await;

    let session = client.create_session(1, "first").await;
    client.post(&session, "m1", "count").await;
    client
        .wait_session(&session, |s| {
            let last = s.messages.last()?;
            (last.role == Role::Assistant && last.text == "one ").then_some(())
        })
        .await;
    client.stop(&session, "s1").await;
    // The reply is kept as far as it got, since the user saw it.
    client
        .wait_session(&session, |s| {
            (s.messages[1].status == MessageStatus::Complete).then_some(())
        })
        .await;
    wait_status(&mut client, &session, SessionStatus::Idle).await;

    // Nothing more happens until the user writes.
    tokio::time::sleep(Duration::from_secs(60)).await;
    client.flush().await;
    let s = client.session(&session);
    assert_eq!(s.messages.len(), 3, "{:?}", s.messages);
    assert!(s.messages[2].stop);
    assert!(s.messages[2].metadata.received.is_some());
    assert!(s.stopped());
    assert_eq!(llama.requests().len(), 1);

    client.post(&session, "m2", "go on").await;
    client
        .wait_session(&session, |s| {
            let last = s.messages.last()?;
            (s.messages.len() == 5 && last.status == MessageStatus::Complete).then_some(())
        })
        .await;
    server.stop().await;

    assert_eq!(client.session(&session).messages[4].text, "two");
    // The agent is told where the user stopped it.
    assert_eq!(
        conversations(&llama)[1],
        json!([
            { "role": "user", "content": "<message from=\"user\" time=\"2023-11-14T22:13:20Z\">\ncount\n</message>" },
            { "role": "assistant", "content": "one " },
            {
                "role": "user",
                "content": "<message from=\"system\" source=\"stop\" time=\"2023-11-14T22:13:20Z\">\nThe user stopped the session here, cutting off whatever you were doing.\n</message>\n\n\
                    <message from=\"user\" time=\"2023-11-14T22:13:20Z\">\ngo on\n</message>",
            },
        ])
    );
}

#[tokio::test(start_paused = true)]
async fn stops_retrying_a_failed_reply() {
    // Failing again and again, so the stop comes while the reply is being retried.
    let failures = (0..20).map(|_| Step::Status(503));
    let llama = FakeLlama::start(failures.chain([Step::Reply(&["hello"])])).await;
    let dir = tempfile::tempdir().unwrap();
    let server = TestServer::start(dir.path(), provider(&llama));
    let mut client = Client::connect(&server.socket).await;

    let session = client.create_session(1, "first").await;
    client.post(&session, "m1", "hi").await;
    client
        .wait_session(&session, |s| (s.messages.len() == 2).then_some(()))
        .await;
    client.stop(&session, "s1").await;
    // A reply with nothing in it yet is left out of the conversation.
    client
        .wait_session(&session, |s| {
            (s.messages[1].status == MessageStatus::Interrupted).then_some(())
        })
        .await;
    wait_status(&mut client, &session, SessionStatus::Idle).await;
    // No retry follows, however long it would have waited.
    let tried = llama.requests().len();
    tokio::time::sleep(Duration::from_secs(120)).await;
    client.flush().await;
    server.stop().await;

    assert_eq!(llama.requests().len(), tried);
    assert_eq!(client.session(&session).messages.len(), 3);
}

#[tokio::test(start_paused = true)]
async fn a_stop_while_idle_holds_messages_from_other_sessions() {
    let llama = FakeLlama::start([Step::Reply(&["one"])]).await;
    let dir = tempfile::tempdir().unwrap();
    let server = TestServer::start(dir.path(), provider(&llama));
    let mut client = Client::connect(&server.socket).await;

    let session = client.create_session(1, "first").await;
    client.stop(&session, "s1").await;
    let elsewhere =
        fools_bar_protocol::schema::Author::in_session(&SessionId::from_bytes([2; 16]), "lead");
    client
        .post_all(&session, &[("m1", elsewhere, None, "are you there?")])
        .await;
    tokio::time::sleep(Duration::from_secs(60)).await;
    client.flush().await;
    server.stop().await;

    assert!(llama.requests().is_empty());
    assert_eq!(client.session(&session).messages.len(), 2);
}

#[tokio::test(start_paused = true)]
async fn acts_on_a_stop_the_user_wrote_after() {
    let llama = FakeLlama::start([Step::Hang(&["one "]), Step::Reply(&["two"])]).await;
    let dir = tempfile::tempdir().unwrap();
    let server = TestServer::start(dir.path(), provider(&llama));
    let mut client = Client::connect(&server.socket).await;

    let session = client.create_session(1, "first").await;
    client.post(&session, "m1", "count").await;
    client
        .wait_session(&session, |s| {
            let last = s.messages.last()?;
            (last.role == Role::Assistant && last.text == "one ").then_some(())
        })
        .await;
    // Both arrive at once, as from a client that was offline, so the session is never held.
    client
        .replica
        .change(&DocId::Session(session.clone()), |tx| {
            schema::push_stop(tx, "s1", FixedClock.now_ms());
            schema::push_message(
                tx,
                "m2",
                &Author::User,
                "go on",
                MessageStatus::Complete,
                FixedClock.now_ms(),
            );
        });
    client.flush().await;
    let s = client
        .wait_session(&session, |s| {
            let last = s.messages.last()?;
            (s.messages.len() == 5 && last.status == MessageStatus::Complete).then(|| s.clone())
        })
        .await;
    server.stop().await;

    assert_eq!(s.messages[1].status, MessageStatus::Complete);
    assert_eq!(s.messages[1].text, "one ");
    assert!(s.messages[2].metadata.received.is_some());
    assert_eq!(s.messages[4].text, "two");
    assert_eq!(llama.requests().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn answers_calls_a_stop_left_unrun() {
    let dir = tempfile::tempdir().unwrap();
    let server = TestServer::start(dir.path(), common::echo(true));
    let mut client = Client::connect(&server.socket).await;

    let session = client.create_session(1, "first").await;
    // A reply whose call hadn't run when the user stopped the session, all seen by the server at once.
    client
        .replica
        .change(&DocId::Session(session.clone()), |tx| {
            let now = FixedClock.now_ms();
            schema::push_message(
                tx,
                "m1",
                &Author::User,
                "list them",
                MessageStatus::Complete,
                now,
            );
            schema::push_message(
                tx,
                "r1",
                &Author::default_agent(),
                "",
                MessageStatus::Complete,
                now,
            );
            schema::push_call(tx, "r1", "c1", "list_sessions");
            schema::append_call_arguments(tx, "r1", "{}");
            schema::push_stop(tx, "s1", now);
        });
    client.flush().await;
    let s = client
        .wait_session(&session, |s| s.result("c1").map(|_| s.clone()))
        .await;
    wait_status(&mut client, &session, SessionStatus::Idle).await;
    tokio::time::sleep(Duration::from_secs(60)).await;
    client.flush().await;
    server.stop().await;

    let result = s.result("c1").unwrap();
    assert_eq!(result.status, MessageStatus::Complete);
    let details = &result.result.as_ref().unwrap();
    assert!(details.failed);
    assert_eq!(
        details.details,
        json!({ "error": "the user stopped the session before this ran, so it wasn't run" })
    );
    assert_eq!(client.session(&session).messages.len(), 4);
}
