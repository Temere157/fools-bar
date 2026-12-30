//! Archiving a session, which holds it until it's brought back, and deleting one, which removes it for good, however long a client held a copy of it.

mod common;

use std::path::Path;
use std::time::Duration;

use common::llama::{FakeLlama, Step};
use common::{Client, FixedClock, TestServer, echo};
use fools_bar_protocol::schema::{self, Author, Index, MessageStatus, Role, SessionStatus};
use fools_bar_protocol::{DocId, SessionId};
use fools_bar_server::{Clock, OpenAi};

async fn wait_status(client: &mut Client, id: &SessionId, status: SessionStatus) {
    client
        .wait_for(|r| {
            let index = Index::read(r.doc(&DocId::Index)?).ok()?;
            (index.get(id)?.status == status).then_some(())
        })
        .await;
}

async fn set_archived(client: &mut Client, id: &SessionId, archived: bool) {
    client.replica.change(&DocId::Index, |tx| {
        if archived {
            schema::archive_session(tx, id, FixedClock.now_ms());
        } else {
            schema::unarchive_session(tx, id);
        }
    });
    client.flush().await;
}

async fn delete(client: &mut Client, id: &SessionId) {
    client.replica.change(&DocId::Index, |tx| {
        schema::delete_session(tx, id, FixedClock.now_ms())
    });
    client.flush().await;
}

/// The file the server keeps a session's document in.
fn document(dir: &Path, id: &SessionId) -> std::path::PathBuf {
    dir.join("state/docs").join(format!(
        "{}.automerge",
        DocId::Session(id.clone()).file_stem()
    ))
}

#[tokio::test(start_paused = true)]
async fn holds_an_archived_session_until_it_is_brought_back() {
    let dir = tempfile::tempdir().unwrap();
    let server = TestServer::start(dir.path(), echo(true));
    let mut client = Client::connect(&server.socket).await;
    let session = client.create_session(1, "first").await;
    client.post(&session, "m1", "hello").await;
    client.wait_idle(&session).await;

    set_archived(&mut client, &session, true).await;
    // Neither the user's messages, posted by a client that doesn't bring it back, nor another session's are answered.
    let other = Author::in_session(&SessionId::from_bytes([2; 8]), "default");
    client
        .post_all(
            &session,
            &[
                ("m2", Author::User, None, "still there?"),
                ("m3", other, None, "and from elsewhere"),
            ],
        )
        .await;
    tokio::time::sleep(Duration::from_secs(60)).await;
    client.flush().await;
    let index = client.index();
    let entry = index.get(&session).unwrap();
    assert_eq!(entry.archived, Some(FixedClock.now_ms()));
    assert!(index.tree().is_empty());
    assert_eq!(index.archived_tree()[0].entry.id, session);
    assert_eq!(client.session(&session).messages.len(), 4);

    // Brought back, it answers what it's owed, in one reply.
    set_archived(&mut client, &session, false).await;
    let messages = client
        .wait_session(&session, |s| {
            let last = s.messages.get(4)?;
            (last.status == MessageStatus::Complete).then(|| s.messages.clone())
        })
        .await;
    server.stop().await;
    assert_eq!(messages.len(), 5);
    assert_eq!(messages[4].author, Author::Agent("default".to_owned()));
    assert_eq!(client.index().get(&session).unwrap().archived, None);
}

#[tokio::test(start_paused = true)]
async fn archiving_cuts_off_the_reply_being_written() {
    let llama = FakeLlama::start([Step::Hang(&["one "]), Step::Reply(&["two"])]).await;
    let dir = tempfile::tempdir().unwrap();
    let server = TestServer::start(dir.path(), OpenAi::new(&llama.url, None, true).unwrap());
    let mut client = Client::connect(&server.socket).await;
    let session = client.create_session(1, "first").await;
    client.post(&session, "m1", "count").await;
    client
        .wait_session(&session, |s| {
            let last = s.messages.last()?;
            (last.role == Role::Assistant && last.text == "one ").then_some(())
        })
        .await;

    set_archived(&mut client, &session, true).await;
    // The reply is kept as far as it got, as a stop would keep it.
    client
        .wait_session(&session, |s| {
            (s.messages[1].status == MessageStatus::Complete).then_some(())
        })
        .await;
    wait_status(&mut client, &session, SessionStatus::Idle).await;
    tokio::time::sleep(Duration::from_secs(60)).await;
    client.flush().await;
    assert_eq!(client.session(&session).messages.len(), 2);
    assert_eq!(llama.requests().len(), 1);
    server.stop().await;
}

#[tokio::test(start_paused = true)]
async fn deletes_a_session_for_good() {
    let dir = tempfile::tempdir().unwrap();
    let server = TestServer::start(dir.path(), echo(true));
    let mut client = Client::connect(&server.socket).await;
    let first = client.create_session(1, "first").await;
    let second = client.create_session(2, "second").await;
    client.post(&first, "m1", "hello").await;
    client.wait_idle(&first).await;
    assert!(document(dir.path(), &first).exists());

    delete(&mut client, &first).await;
    // A client with it open is told it's gone, and drops its copy.
    let doc = DocId::Session(first.clone());
    client.wait_for(|r| r.is_gone(&doc).then_some(())).await;
    assert!(!client.replica.is_open(&doc));
    assert!(!document(dir.path(), &first).exists());
    let index = client.index();
    assert_eq!(
        index.sessions.iter().map(|e| &e.id).collect::<Vec<_>>(),
        [&second]
    );
    assert_eq!(index.deleted[0].id, first);
    assert_eq!(index.title(&first), "first (deleted)");

    // Another client asking for it is told the same, even after a restart.
    server.stop().await;
    let server = TestServer::start(dir.path(), echo(true));
    let mut other = Client::connect(&server.socket).await;
    other.replica.open(doc.clone());
    other.flush().await;
    other.wait_for(|r| r.is_gone(&doc).then_some(())).await;
    assert!(!document(dir.path(), &first).exists());
    // The session left is untouched.
    other.open(&second).await;
    server.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_copy_held_offline_does_not_bring_a_deleted_session_back() {
    let dir = tempfile::tempdir().unwrap();
    let server = TestServer::start(dir.path(), echo(true));
    let mut offline = Client::connect(&server.socket).await;
    let session = offline.create_session(1, "first").await;
    offline.post(&session, "m1", "hello").await;
    offline.wait_idle(&session).await;
    server.stop().await;

    // Deleted while the client holding it can't reach the server, which writes in it meanwhile.
    let server = TestServer::start(dir.path(), echo(true));
    let mut client = Client::connect(&server.socket).await;
    client.open(&session).await;
    delete(&mut client, &session).await;
    let doc = DocId::Session(session.clone());
    client.wait_for(|r| r.is_gone(&doc).then_some(())).await;
    assert!(!document(dir.path(), &session).exists());
    // Written while it can't reach the server, so not sent yet.
    offline.replica.change(&doc, |tx| {
        schema::push_message(
            tx,
            "m2",
            &Author::User,
            "anyone?",
            MessageStatus::Complete,
            FixedClock.now_ms(),
        )
    });

    // Reconnecting sends its copy, which the server refuses.
    offline.reconnect(&server.socket).await;
    offline.flush().await;
    offline.wait_for(|r| r.is_gone(&doc).then_some(())).await;
    offline
        .wait_for(|r| {
            Index::read(r.doc(&DocId::Index)?)
                .ok()?
                .is_deleted(&session)
                .then_some(())
        })
        .await;
    tokio::time::sleep(Duration::from_secs(10)).await;
    client.flush().await;
    assert!(!document(dir.path(), &session).exists());
    server.stop().await;
}
