//! Asking a session to continue: the user's message with no text asks the agent for a reply, ending whatever held the session, and the agent is told it was asked to carry on only where nothing else follows its own message.

mod common;

use std::time::Duration;

use common::llama::{FakeLlama, Step};
use common::{Client, FixedClock, TestServer};
use fools_bar_protocol::schema::{self, Author, MessageStatus, Session};
use fools_bar_protocol::{DocId, SessionId};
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

/// Waits for the session to hold `count` messages, the last a finished reply.
async fn wait_replied(client: &mut Client, id: &SessionId, count: usize) -> Session {
    client
        .wait_session(id, |s| {
            let last = s.messages.last()?;
            (s.messages.len() == count
                && matches!(last.author, Author::Agent(_))
                && last.status == MessageStatus::Complete)
                .then(|| s.clone())
        })
        .await
}

const NOTICE: &str = "<message from=\"system\" source=\"continue\" time=\"2023-11-14T22:13:20Z\">\nThe user asked you to continue from here without writing anything, so carry on with what you were doing, without waiting for an answer to anything you've asked them.\n</message>";

#[tokio::test(start_paused = true)]
async fn replies_again_after_a_finished_reply() {
    let llama = FakeLlama::start([Step::Reply(&["shall I?"]), Step::Reply(&["done"])]).await;
    let dir = tempfile::tempdir().unwrap();
    let server = TestServer::start(dir.path(), provider(&llama));
    let mut client = Client::connect(&server.socket).await;

    let session = client.create_session(1, "first").await;
    client.post(&session, "m1", "fix it").await;
    wait_replied(&mut client, &session, 2).await;
    client.continue_session(&session, "c1").await;
    let s = wait_replied(&mut client, &session, 4).await;
    server.stop().await;

    assert!(s.messages[2].continues);
    assert!(s.messages[2].metadata.received.is_some());
    assert_eq!(s.messages[3].text, "done");
    assert_eq!(
        conversations(&llama)[1],
        json!([
            { "role": "user", "content": "<message from=\"user\" time=\"2023-11-14T22:13:20Z\">\nfix it\n</message>" },
            { "role": "assistant", "content": "shall I?" },
            { "role": "user", "content": NOTICE },
        ])
    );
}

#[tokio::test(start_paused = true)]
async fn tells_the_agent_nothing_after_another_notice() {
    let llama = FakeLlama::start([Step::Reply(&["shall I?"]), Step::Reply(&["done"])]).await;
    let dir = tempfile::tempdir().unwrap();
    let server = TestServer::start(dir.path(), provider(&llama));
    let mut client = Client::connect(&server.socket).await;

    let session = client.create_session(1, "first").await;
    client.post(&session, "m1", "fix it").await;
    wait_replied(&mut client, &session, 2).await;
    // The notice already follows the agent's reply, so the continues add nothing to what it's handed.
    client
        .replica
        .change(&DocId::Session(session.clone()), |tx| {
            let now = FixedClock.now_ms();
            schema::push_informing_notice(tx, "n1", "repositories", "cloned", now);
            schema::push_continue(tx, "c1", now);
            schema::push_continue(tx, "c2", now);
        });
    client.flush().await;
    wait_replied(&mut client, &session, 6).await;
    server.stop().await;

    assert_eq!(llama.requests().len(), 2);
    assert_eq!(
        conversations(&llama)[1],
        json!([
            { "role": "user", "content": "<message from=\"user\" time=\"2023-11-14T22:13:20Z\">\nfix it\n</message>" },
            { "role": "assistant", "content": "shall I?" },
            {
                "role": "user",
                "content": "<message from=\"system\" source=\"repositories\" time=\"2023-11-14T22:13:20Z\">\ncloned\n</message>",
            },
        ])
    );
}

#[tokio::test(start_paused = true)]
async fn carries_on_after_a_stop() {
    let llama = FakeLlama::start([Step::Hang(&["one "]), Step::Reply(&["two"])]).await;
    let dir = tempfile::tempdir().unwrap();
    let server = TestServer::start(dir.path(), provider(&llama));
    let mut client = Client::connect(&server.socket).await;

    let session = client.create_session(1, "first").await;
    client.post(&session, "m1", "count").await;
    client
        .wait_session(&session, |s| {
            (s.messages.last()?.text == "one ").then_some(())
        })
        .await;
    client.stop(&session, "s1").await;
    client
        .wait_session(&session, |s| {
            (s.messages[1].status == MessageStatus::Complete).then_some(())
        })
        .await;
    client.continue_session(&session, "c1").await;
    let s = wait_replied(&mut client, &session, 5).await;
    server.stop().await;

    assert_eq!(s.messages[4].text, "two");
    assert_eq!(
        conversations(&llama)[1],
        json!([
            { "role": "user", "content": "<message from=\"user\" time=\"2023-11-14T22:13:20Z\">\ncount\n</message>" },
            { "role": "assistant", "content": "one " },
            {
                "role": "user",
                // The stop already gives it something to answer, so it isn't told more.
                "content": "<message from=\"system\" source=\"stop\" time=\"2023-11-14T22:13:20Z\">\nThe user stopped the session here, cutting off whatever you were doing.\n</message>",
            },
        ])
    );
}

#[tokio::test(start_paused = true)]
async fn tries_again_after_giving_up_on_refusals() {
    let llama = FakeLlama::start(
        std::iter::repeat_with(|| Step::Status(500))
            .take(6)
            .chain([Step::Reply(&["hello"])]),
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let server = TestServer::start(dir.path(), provider(&llama));
    let mut client = Client::connect(&server.socket).await;

    let session = client.create_session(1, "first").await;
    client.post(&session, "m1", "hi").await;
    client
        .wait_session(&session, |s| {
            matches!(s.messages.last()?.author, Author::System(_)).then_some(())
        })
        .await;
    tokio::time::sleep(Duration::from_secs(3600)).await;
    assert_eq!(llama.requests().len(), 6);

    client.continue_session(&session, "c1").await;
    let s = wait_replied(&mut client, &session, 5).await;
    server.stop().await;

    assert_eq!(s.messages[4].text, "hello");
    // The reply given up on and the notice it gave up with are left out, leaving the user's message last, so nothing is added for continuing.
    assert_eq!(
        conversations(&llama)[6],
        json!([
            { "role": "user", "content": "<message from=\"user\" time=\"2023-11-14T22:13:20Z\">\nhi\n</message>" },
        ])
    );
}

#[tokio::test(start_paused = true)]
async fn continues_a_reply_given_up_on_partway() {
    let llama = FakeLlama::start(
        [Step::Drop(&["one "])]
            .into_iter()
            .chain(std::iter::repeat_with(|| Step::Status(500)).take(6))
            .chain([Step::Reply(&["two"])]),
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let server = TestServer::start(dir.path(), provider(&llama));
    let mut client = Client::connect(&server.socket).await;

    let session = client.create_session(1, "first").await;
    client.post(&session, "m1", "count").await;
    client
        .wait_session(&session, |s| {
            matches!(s.messages.last()?.author, Author::System(_)).then_some(())
        })
        .await;

    client.continue_session(&session, "c1").await;
    let s = wait_replied(&mut client, &session, 5).await;
    server.stop().await;

    assert_eq!(s.messages[1].text, "one ");
    assert_eq!(s.messages[4].text, "two");
    // The notice it gave up with is left out, so the reply kept as far as it got is followed by being told to continue.
    let conversations = conversations(&llama);
    assert_eq!(conversations.len(), 8);
    assert_eq!(
        conversations[7],
        json!([
            { "role": "user", "content": "<message from=\"user\" time=\"2023-11-14T22:13:20Z\">\ncount\n</message>" },
            { "role": "assistant", "content": "one " },
            { "role": "user", "content": NOTICE },
        ])
    );
}
