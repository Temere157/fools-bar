//! The server binary as systemd runs it: handed its socket and state directory, and killed outright.

mod common;

use std::os::fd::OwnedFd;
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::Stdio;

use command_fds::{CommandFdExt, FdMapping};
use common::Client;
use fools_bar_protocol::schema::{MessageStatus, Role};
use tokio::process::{Child, Command};

fn server() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_fools-bar-server"));
    command
        .env_clear()
        .env("RUST_LOG", "warn")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    command
}

/// Starts the server with `listener` as its only passed socket, as systemd would on the first connection.
fn activate(listener: &UnixListener, state: &Path) -> Child {
    let fd: OwnedFd = listener.try_clone().unwrap().into();
    let mut command = server();
    command
        .env("LISTEN_FDS", "1")
        .env("STATE_DIRECTORY", state)
        .args(["--echo-delay-ms", "0", "--echo-word-delay-ms", "300"])
        .fd_mappings(vec![FdMapping {
            parent_fd: fd,
            child_fd: 3,
        }])
        .unwrap();
    command.spawn().unwrap()
}

#[tokio::test]
async fn resumes_after_being_killed() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("server.sock");
    let state = dir.path().join("state");
    // Like a .socket unit's, the socket outlives each run of the server.
    let listener = UnixListener::bind(&socket).unwrap();

    let mut child = activate(&listener, &state);
    let mut client = Client::connect(&socket).await;
    let session = client.create_session(1, "killed").await;
    client.post(&session, "m1", "one two three four five").await;
    client
        .wait_session(&session, |s| {
            let last = s.messages.last()?;
            (last.role == Role::Assistant && last.text.starts_with("one two ")).then_some(())
        })
        .await;
    child.kill().await.unwrap();

    let mut child = activate(&listener, &state);
    client.reconnect(&socket).await;
    let messages = client.wait_idle(&session).await;
    child.kill().await.unwrap();

    let assistant: Vec<_> = messages
        .iter()
        .filter(|(role, ..)| *role == Role::Assistant)
        .collect();
    // Continued in place: one reply, with every word exactly once.
    assert_eq!(
        assistant,
        [&(
            Role::Assistant,
            MessageStatus::Complete,
            "one two three four five".to_owned()
        )]
    );
}

#[tokio::test]
async fn refuses_to_run_without_socket_activation() {
    let dir = tempfile::tempdir().unwrap();
    let output = server()
        .env("STATE_DIRECTORY", dir.path())
        .output()
        .await
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("LISTEN_FDS"), "{stderr}");
}

#[tokio::test]
async fn refuses_to_run_without_a_state_directory() {
    let output = server().env("LISTEN_FDS", "0").output().await.unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("STATE_DIRECTORY"), "{stderr}");
}
