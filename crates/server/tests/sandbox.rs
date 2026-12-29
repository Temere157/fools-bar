//! Sandboxes: agents' commands run through `shell` in a workspace of the session's own, created on first use, kept between commands, and cut off from the rest of the machine.

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use common::{Client, TestServer};
use fools_bar_protocol::SessionId;
use fools_bar_protocol::schema::{MessageStatus, Session};
use fools_bar_server::{Echo, Providers};
use serde_json::json;

/// An agents directory in `dir` whose `default` template gives `shell` and `list_sessions`.
fn agents(dir: &Path) -> PathBuf {
    let agents = dir.join("agents");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("default.md"),
        "---\ntools:\n  - shell\n  - list_sessions\n---\n",
    )
    .unwrap();
    agents
}

/// A server whose echo provider answers at once, since these tests run real commands on the real clock.
fn start(dir: &Path) -> TestServer {
    let echo = Echo {
        delay: Duration::ZERO,
        word_delay: Duration::ZERO,
        continues: true,
        reasons: false,
    };
    TestServer::with_agents(dir, Providers::single(echo, "test"), Some(agents(dir)))
}

/// Has the agent run `command` with `shell`, returning what it was handed of the result, which the echo provider replies with, short of the line saying when it finished.
async fn shell(client: &mut Client, session: &SessionId, command: &str) -> String {
    let before = client.session(session).messages.len();
    let call = format!("!call shell {}", json!({ "command": command }));
    client.post(session, &format!("m{before}"), &call).await;
    let s = wait_for_messages(client, session, before + 4).await;
    let text = &s.messages.last().unwrap().text;
    // The line saying when the command finished is the same for every call under the fixed clock.
    text.strip_suffix("\n\n(Finished at 2023-11-14T22:13:20Z.)")
        .unwrap_or_else(|| panic!("no finishing time in {text:?}"))
        .to_owned()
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

#[tokio::test]
async fn runs_commands_in_a_workspace_kept_between_them() {
    let dir = tempfile::tempdir().unwrap();
    let server = start(dir.path());
    let mut client = Client::connect(&server.socket).await;
    let session = client.create_session(1, "first").await;

    assert_eq!(
        shell(
            &mut client,
            &session,
            "pwd; echo kept > file; echo oops >&2"
        )
        .await,
        "/workspace\noops"
    );
    assert_eq!(shell(&mut client, &session, "cat file").await, "kept");
    assert_eq!(
        shell(&mut client, &session, "exit 3").await,
        "(exit status 3)"
    );

    let s = client.session(&session);
    let details = &s.messages[2].result.as_ref().unwrap().details;
    assert_eq!(
        details,
        &json!({
            "command": "pwd; echo kept > file; echo oops >&2",
            "output": "/workspace\noops\n",
            "exit_code": 0,
            "signal": null,
            "timed_out": false,
        })
    );
    server.stop().await;
}

#[tokio::test]
async fn creates_a_sandbox_only_when_a_command_runs() {
    let dir = tempfile::tempdir().unwrap();
    let server = start(dir.path());
    let mut client = Client::connect(&server.socket).await;
    let session = client.create_session(1, "first").await;
    let sandboxes = dir.path().join("state/sandboxes");

    client.post(&session, "m0", "!call list_sessions").await;
    wait_for_messages(&mut client, &session, 4).await;
    assert!(!sandboxes.exists(), "a sandbox was made without a command");

    shell(&mut client, &session, "true").await;
    assert!(sandboxes.join(session.as_str()).is_dir());
    server.stop().await;
}

#[tokio::test]
async fn keeps_commands_from_the_rest_of_the_machine() {
    let dir = tempfile::tempdir().unwrap();
    let server = start(dir.path());
    let mut client = Client::connect(&server.socket).await;
    let first = client.create_session(1, "first").await;
    let second = client.create_session(2, "second").await;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();

    shell(&mut client, &first, "echo secret > mine").await;
    let state = dir.path().join("state");
    let checks = [
        // Another session's workspace.
        "test -e /workspace/mine".to_owned(),
        // The server's state, where the documents are, and anything else of the host's.
        format!("test -e {}", state.display()),
        format!("test -e {}", std::env::current_dir().unwrap().display()),
        "test -e /etc/passwd".to_owned(),
        // The network, even the host's loopback.
        format!("exec 3<>/dev/tcp/127.0.0.1/{port}"),
        // Namespaces of its own, where most of the kernel's privilege escalations start.
        "unshare --user true".to_owned(),
        // The store, which is there to read.
        "touch /nix/store/written".to_owned(),
    ];
    for check in checks {
        let result = shell(&mut client, &second, &format!("{{ {check}; }} 2>/dev/null")).await;
        assert!(result.starts_with("(exit status"), "{check}: {result}");
    }
    assert_eq!(
        shell(
            &mut client,
            &second,
            "ls /nix/store | grep -c bash >/dev/null && echo store"
        )
        .await,
        "store"
    );
    server.stop().await;
}

#[tokio::test]
async fn stopping_the_session_kills_the_command_running() {
    let dir = tempfile::tempdir().unwrap();
    let server = start(dir.path());
    let mut client = Client::connect(&server.socket).await;
    let session = client.create_session(1, "first").await;

    let call = format!("!call shell {}", json!({ "command": "sleep 600" }));
    client.post(&session, "m1", &call).await;
    // The call's result is started, marked streaming, as its command starts.
    client
        .wait_session(&session, |s| (s.messages.len() == 3).then_some(()))
        .await;
    client.stop(&session, "s1").await;
    let s = client
        .wait_session(&session, |s| {
            let result = s.messages.get(2)?;
            (result.status == MessageStatus::Complete).then(|| s.clone())
        })
        .await;
    let result = s.messages[2].result.as_ref().unwrap();
    assert!(result.failed);
    assert_eq!(
        result.details,
        json!({ "error": "the user stopped the session while this was running, so it was cut off" })
    );

    // The agent carries on once the user writes again.
    client.post(&session, "m2", "hello").await;
    let s = wait_for_messages(&mut client, &session, 6).await;
    server.stop().await;
    assert!(s.messages[3].stop);
    assert_eq!(s.messages[5].text, "hello");
}
