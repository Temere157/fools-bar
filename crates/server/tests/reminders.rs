//! Reminders: set by agents with `remind_at` and `remind_in`, in UTC or the user's time zone, and delivered once due as notices that start a reply, even across a restart.

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use common::{Client, TestServer, TokioClock, echo};
use fools_bar_protocol::schema::{self, Author, MessageStatus, Session};
use fools_bar_protocol::{DocId, SessionId};
use fools_bar_server::Providers;
use serde_json::json;

/// An agents directory in `dir` whose `default` template gives the agent both reminder tools.
fn agents(dir: &Path) -> PathBuf {
    let agents = dir.join("agents");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("default.md"),
        "---\ntools: [remind_at, remind_in]\n---\n",
    )
    .unwrap();
    agents
}

fn start(dir: &Path, clock: TokioClock) -> TestServer {
    TestServer::with_clock(
        dir,
        Providers::single(echo(true), "test"),
        Some(agents(dir)),
        clock,
    )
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

#[tokio::test(start_paused = true)]
async fn delivers_a_reminder_once_due_starting_a_reply() {
    let dir = tempfile::tempdir().unwrap();
    let server = start(dir.path(), TokioClock::default());
    let mut client = Client::connect(&server.socket).await;
    let id = client.create_session(1, "reminders").await;

    let call = json!({ "after": "1h", "note": "check the build" });
    client
        .post(&id, "m1", &format!("!call remind_in {call}"))
        .await;
    let session = wait_for_messages(&mut client, &id, 4).await;
    let result = &session.messages[2];
    let details = &result.result.as_ref().unwrap().details;
    assert_eq!(
        details,
        &json!({ "due": "2023-11-14T23:13:21Z", "after": 3600, "note": "check the build" }),
        "set an hour after the call ran, a second in"
    );
    assert!(
        session.messages[3]
            .text
            .starts_with("Set a reminder for 2023-11-14T23:13:21Z, 1h from when it was set."),
        "{}",
        session.messages[3].text
    );

    tokio::time::sleep(Duration::from_secs(30 * 60)).await;
    assert_eq!(client.session(&id).messages.len(), 4, "it isn't due yet");
    tokio::time::sleep(Duration::from_secs(25 * 60)).await;

    let session = wait_for_messages(&mut client, &id, 6).await;
    server.stop().await;
    let [.., notice, reply] = &session.messages[..] else {
        unreachable!()
    };
    assert_eq!(notice.author, Author::System("scheduler".to_owned()));
    assert_eq!(notice.recipient, Some(Author::default_agent()));
    let text = "The reminder you set at 2023-11-14T22:13:21Z for 2023-11-14T23:13:21Z is due:\n\ncheck the build";
    assert_eq!(notice.text, text);
    assert_eq!(notice.created, 1_700_000_000_000 + 3_601_000);
    assert_eq!(reply.author, Author::default_agent());
    assert_eq!(reply.text, text, "the notice asked for a reply");
    let reminders = &session.reminders;
    assert_eq!(reminders.len(), 1);
    assert_eq!(reminders[0].delivered.as_deref(), Some(notice.id.as_str()));
}

#[tokio::test(start_paused = true)]
async fn sets_reminders_for_a_time_with_an_offset_refusing_past_ones() {
    let dir = tempfile::tempdir().unwrap();
    let server = start(dir.path(), TokioClock::default());
    let mut client = Client::connect(&server.socket).await;
    let id = client.create_session(1, "reminders").await;

    let past = json!({ "time": "2023-11-14T22:00:00Z", "note": "too late" });
    client
        .post(&id, "m1", &format!("!call remind_at {past}"))
        .await;
    let session = wait_for_messages(&mut client, &id, 4).await;
    let result = session.messages[2].result.as_ref().unwrap();
    assert!(result.failed);
    assert_eq!(
        result.details,
        json!({ "error": "2023-11-14T22:00:00Z has already passed: it's 2023-11-14T22:13:21Z now" })
    );

    // Noon in UTC+13 is eleven at night in UTC.
    let later = json!({ "time": "2023-11-15T12:00:00+13:00", "note": "stand-up" });
    client
        .post(&id, "m2", &format!("!call remind_at {later}"))
        .await;
    let session = wait_for_messages(&mut client, &id, 8).await;
    let result = session.messages[6].result.as_ref().unwrap();
    assert!(!result.failed, "{:?}", result.details);
    assert_eq!(result.details["due"], "2023-11-14T23:00:00Z");

    tokio::time::sleep(Duration::from_secs(40 * 60)).await;
    let session = wait_for_messages(&mut client, &id, 10).await;
    server.stop().await;
    assert_eq!(
        session.messages[8].created,
        1_700_000_000_000 + 46 * 60_000 + 40_000,
        "delivered when due"
    );
    assert!(session.messages[8].text.ends_with("stand-up"));
}

#[tokio::test(start_paused = true)]
async fn delivers_a_reminder_that_fell_due_while_the_server_was_down() {
    let dir = tempfile::tempdir().unwrap();
    let clock = TokioClock::default();
    let server = start(dir.path(), clock);
    let mut client = Client::connect(&server.socket).await;
    let id = client.create_session(1, "reminders").await;

    let call = json!({ "after": "10m", "note": "look again" });
    client
        .post(&id, "m1", &format!("!call remind_in {call}"))
        .await;
    wait_for_messages(&mut client, &id, 4).await;
    server.stop().await;

    tokio::time::sleep(Duration::from_secs(60 * 60)).await;
    // The clock carries on from where the first left off, as the machine's would.
    let server = start(dir.path(), clock);
    client.reconnect(&server.socket).await;
    let session = wait_for_messages(&mut client, &id, 6).await;
    server.stop().await;
    assert_eq!(
        session.messages[4].author,
        Author::System("scheduler".to_owned())
    );
    assert!(session.messages[4].text.ends_with("look again"));
}

#[tokio::test(start_paused = true)]
async fn sets_reminders_in_the_time_zone_the_user_was_last_seen_in() {
    let dir = tempfile::tempdir().unwrap();
    let server = start(dir.path(), TokioClock::default());
    let mut client = Client::connect(&server.socket).await;

    // Nothing has said where the user is yet.
    let elsewhere = client.create_session(1, "elsewhere").await;
    let lunch = json!({ "time": "2023-11-15T12:30[user]", "note": "lunch" });
    client
        .post(&elsewhere, "m1", &format!("!call remind_at {lunch}"))
        .await;
    let session = wait_for_messages(&mut client, &elsewhere, 4).await;
    let result = session.messages[2].result.as_ref().unwrap();
    assert!(result.failed);
    assert!(
        result.details["error"]
            .as_str()
            .unwrap()
            .starts_with("the user's time zone isn't known"),
        "{:?}",
        result.details
    );

    let here = client.create_session(2, "here").await;
    client
        .post_in_zone(&here, "m1", "hi", "Pacific/Auckland")
        .await;
    wait_for_messages(&mut client, &here, 2).await;
    assert_eq!(
        client
            .replica
            .doc(&DocId::Index)
            .map(schema::user_time_zone),
        Some(Some("Pacific/Auckland".to_owned()))
    );

    // Another session, where the user hasn't said, goes by where they were last seen.
    client
        .post(&elsewhere, "m2", &format!("!call remind_at {lunch}"))
        .await;
    let session = wait_for_messages(&mut client, &elsewhere, 8).await;
    let result = session.messages[6].result.as_ref().unwrap();
    assert!(!result.failed, "{:?}", result.details);
    assert_eq!(
        result.details,
        json!({
            "due": "2023-11-14T23:30:00Z",
            "local": "2023-11-15T12:30:00+13:00[Pacific/Auckland]",
            "after": 4567,
            "note": "lunch",
        })
    );

    // A reminder counted from now is told in the user's local time too.
    let soon = json!({ "after": "1h", "note": "tea" });
    client
        .post(&here, "m2", &format!("!call remind_in {soon}"))
        .await;
    let session = wait_for_messages(&mut client, &here, 6).await;
    let details = &session.messages[4].result.as_ref().unwrap().details;
    assert_eq!(
        details["local"],
        "2023-11-15T12:14:49+13:00[Pacific/Auckland]"
    );

    tokio::time::sleep(Duration::from_secs(70 * 60)).await;
    let session = wait_for_messages(&mut client, &elsewhere, 10).await;
    server.stop().await;
    assert_eq!(
        session.messages[8].text,
        "The reminder you set at 2023-11-14T22:13:53Z for 2023-11-14T23:30:00Z (2023-11-15T12:30:00+13:00[Pacific/Auckland]) is due:\n\nlunch"
    );
}
