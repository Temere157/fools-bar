//! Sessions sharing a provider with few slots: each keeps the slot it's given while it runs, through its tool calls, rather than taking turns reply by reply.

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use common::{Client, TestServer, echo};
use fools_bar_protocol::schema::{Index, MessageStatus, Session, SessionStatus};
use fools_bar_protocol::{DocId, SessionId};
use fools_bar_server::{ModelRef, ProviderEntry, Providers, Slots};

/// An agents directory in `dir` whose `default` template can list sessions, so a reply can make a call and reply again to its result.
fn agents(dir: &Path) -> PathBuf {
    let agents = dir.join("agents");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("default.md"),
        "---\ntools:\n  - list_sessions\n---\n",
    )
    .unwrap();
    agents
}

/// The echo provider with a single slot, given up after `share_after` to a session waiting.
fn one_slot(share_after: Duration) -> Providers {
    let entry = ProviderEntry {
        provider: Box::new(echo(true)),
        models: Some(vec!["test".to_owned()]),
        slots: Some(Slots::new(1, share_after)),
    };
    let default = ModelRef {
        provider: "default".to_owned(),
        model: "test".to_owned(),
    };
    Providers::new([("default".to_owned(), entry)], default).unwrap()
}

fn read(replica: &fools_bar_protocol::Replica, id: &SessionId) -> Option<Session> {
    Session::read(replica.doc(&DocId::Session(id.clone()))?).ok()
}

/// Whether the session holds `n` messages, the last finished.
fn finished(session: &Session, n: usize) -> bool {
    session.messages.len() == n
        && session
            .messages
            .last()
            .is_some_and(|m| m.status == MessageStatus::Complete)
}

/// Starts session `a` on a call, and once its reply has started, writes in session `b`, which has to wait for the slot.
async fn start_both(client: &mut Client) -> (SessionId, SessionId) {
    let a = client.create_session(1, "a").await;
    let b = client.create_session(2, "b").await;
    client.post(&a, "m1", "!call list_sessions").await;
    client
        .wait_session(&a, |s| (s.messages.len() > 1).then_some(()))
        .await;
    client.post(&b, "m2", "hi").await;
    (a, b)
}

#[tokio::test(start_paused = true)]
async fn keeps_a_slot_through_a_run_of_tool_calls() {
    let dir = tempfile::tempdir().unwrap();
    let providers = one_slot(Duration::from_secs(3600));
    let server = TestServer::with_agents(dir.path(), providers, Some(agents(dir.path())));
    let mut client = Client::connect(&server.socket).await;
    let (a, b) = start_both(&mut client).await;

    // How far session a had got when b's reply started: its call, the call's result and its reply to that.
    let mut a_when_b_started = None;
    client
        .wait_for(|r| {
            let (a, b) = (read(r, &a)?, read(r, &b)?);
            if b.messages.len() > 1 && a_when_b_started.is_none() {
                a_when_b_started = Some(finished(&a, 4));
            }
            (finished(&a, 4) && finished(&b, 2)).then_some(())
        })
        .await;
    // Only replies with text count as new, not the call or its result.
    let posted = client
        .wait_for(|r| {
            let index = Index::read(r.doc(&DocId::Index)?).ok()?;
            let (a, b) = (index.get(&a)?, index.get(&b)?);
            (a.status == SessionStatus::Idle && b.status == SessionStatus::Idle)
                .then_some((a.posted, b.posted))
        })
        .await;
    server.stop().await;

    assert_eq!(a_when_b_started, Some(true));
    assert_eq!(posted, (1, 1));
}

#[tokio::test(start_paused = true)]
async fn gives_a_slot_up_to_a_session_waiting_once_held_long_enough() {
    let dir = tempfile::tempdir().unwrap();
    let providers = one_slot(Duration::ZERO);
    let server = TestServer::with_agents(dir.path(), providers, Some(agents(dir.path())));
    let mut client = Client::connect(&server.socket).await;
    let (a, b) = start_both(&mut client).await;

    // Whether session b had finished when a's reply to its call's result started.
    let mut b_when_a_replied = None;
    client
        .wait_for(|r| {
            let (a, b) = (read(r, &a)?, read(r, &b)?);
            if a.messages.len() > 3 && b_when_a_replied.is_none() {
                b_when_a_replied = Some(finished(&b, 2));
            }
            (finished(&a, 4) && finished(&b, 2)).then_some(())
        })
        .await;
    server.stop().await;

    assert_eq!(b_when_a_replied, Some(true));
}

#[tokio::test(start_paused = true)]
async fn stopping_a_session_waiting_for_a_slot_stops_its_wait() {
    let dir = tempfile::tempdir().unwrap();
    let providers = one_slot(Duration::from_secs(3600));
    let server = TestServer::with_agents(dir.path(), providers, Some(agents(dir.path())));
    let mut client = Client::connect(&server.socket).await;
    let a = client.create_session(1, "a").await;
    let b = client.create_session(2, "b").await;
    client
        .post(&a, "m1", "one two three four five six seven eight nine ten")
        .await;
    client
        .wait_session(&a, |s| (s.messages.len() > 1).then_some(()))
        .await;
    client.post(&b, "m2", "hi").await;
    // Shown as queued behind a, which is writing its reply in the slot.
    let a_status = client
        .wait_for(|r| {
            let index = Index::read(r.doc(&DocId::Index)?).ok()?;
            (index.get(&b)?.status == SessionStatus::Queued).then(|| index.get(&a).unwrap().status)
        })
        .await;
    assert_eq!(a_status, SessionStatus::Streaming);
    client.stop(&b, "m3").await;

    // Idle again while a still holds the slot, so it left the queue rather than waiting its turn to finish off the stop.
    let a_finished = client
        .wait_for(|r| {
            let entry = Index::read(r.doc(&DocId::Index)?).ok()?;
            (entry.get(&b)?.status == SessionStatus::Idle)
                .then(|| finished(&read(r, &a).unwrap(), 2))
        })
        .await;
    let a_finished_after = client.wait_idle(&a).await;
    server.stop().await;

    assert!(!a_finished);
    assert_eq!(a_finished_after.len(), 2);
    let b = client.session(&b);
    assert_eq!(b.messages.len(), 2, "{:?}", b.messages);
    assert!(b.messages[1].metadata.received.is_some());
}

#[tokio::test(start_paused = true)]
async fn messages_written_while_waiting_for_a_slot_get_one_reply() {
    let dir = tempfile::tempdir().unwrap();
    let providers = one_slot(Duration::from_secs(3600));
    let server = TestServer::with_agents(dir.path(), providers, Some(agents(dir.path())));
    let mut client = Client::connect(&server.socket).await;
    let a = client.create_session(1, "a").await;
    let b = client.create_session(2, "b").await;
    client
        .post(&a, "m1", "one two three four five six seven eight nine ten")
        .await;
    client
        .wait_session(&a, |s| (s.messages.len() > 1).then_some(()))
        .await;
    client.post(&b, "m2", "first").await;
    client
        .wait_for(|r| {
            let entry = Index::read(r.doc(&DocId::Index)?).ok()?;
            (entry.get(&b)?.status == SessionStatus::Queued).then_some(())
        })
        .await;
    client.post(&b, "m3", "second").await;
    client.post(&b, "m4", "third").await;
    let messages = client.wait_idle(&b).await;
    server.stop().await;

    let texts: Vec<_> = messages.iter().map(|(_, _, t)| t.as_str()).collect();
    assert_eq!(texts, ["first", "second", "third", "third"]);
}
