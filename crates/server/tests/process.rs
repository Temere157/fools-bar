//! The server binary as systemd runs it: handed its socket and state directory, and killed outright.

mod common;

use std::os::fd::OwnedFd;
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::Stdio;

use command_fds::{CommandFdExt, FdMapping};
use common::Client;
use common::llama::{FakeLlama, Step};
use fools_bar_protocol::schema::{MessageStatus, Role};
use tokio::process::{Child, Command};

fn server() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_fools-bar-server"));
    command
        .env_clear()
        .env("RUST_LOG", "warn")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    // Where the CA certificates are, in a sandbox without them in the usual place.
    if let Some(certs) = std::env::var_os("SSL_CERT_FILE") {
        command.env("SSL_CERT_FILE", certs);
    }
    command
}

/// Starts the echoing server with `listener` as its only passed socket, as systemd would on the first connection.
fn activate(listener: &UnixListener, state: &Path) -> Child {
    let config = state.with_extension("toml");
    std::fs::write(
        &config,
        r#"
            default = { provider = "echo", model = "echo" }

            [providers.echo]
            kind = "echo"
            delay_ms = 0
            word_delay_ms = 300
        "#,
    )
    .unwrap();
    let mut command = server();
    command.arg("--config").arg(config);
    activate_with(command, listener, state)
}

fn activate_with(mut command: Command, listener: &UnixListener, state: &Path) -> Child {
    let fd: OwnedFd = listener.try_clone().unwrap().into();
    command
        .env("LISTEN_FDS", "1")
        .env("STATE_DIRECTORY", state)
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
async fn replies_from_an_openai_compatible_server() {
    let llama = FakeLlama::start([Step::Reply(&["hello"])]).await;
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("server.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    // As `ConfigurationDirectory=` and `LoadCredential=llama-api-key:...` pass them.
    let configuration = dir.path().join("configuration");
    std::fs::create_dir(&configuration).unwrap();
    std::fs::write(
        configuration.join("config.toml"),
        format!(
            r#"
                default = {{ provider = "llama", model = "qwen" }}

                [providers.llama]
                kind = "openai"
                url = "{}"
                models = ["gemma", "qwen"]

                [providers.echo]
                kind = "echo"
            "#,
            llama.url
        ),
    )
    .unwrap();
    let credentials = dir.path().join("credentials");
    std::fs::create_dir(&credentials).unwrap();
    std::fs::write(credentials.join("llama-api-key"), "secret\n").unwrap();

    let mut command = server();
    command
        .env("CONFIGURATION_DIRECTORY", &configuration)
        .env("CREDENTIALS_DIRECTORY", &credentials);
    let mut child = activate_with(command, &listener, &dir.path().join("state"));
    let messages = tokio::select! {
        status = child.wait() => panic!("the server exited: {}", status.unwrap()),
        messages = async {
            let mut client = Client::connect(&socket).await;
            let session = client.create_session(1, "llama").await;
            client.post(&session, "m1", "hi").await;
            client.wait_idle(&session).await
        } => messages,
    };
    child.kill().await.unwrap();

    assert_eq!(messages[1].2, "hello");
    let request = &llama.requests()[0];
    assert_eq!(request.body["model"], "qwen");
    assert_eq!(request.authorization.as_deref(), Some("Bearer secret"));
}

#[tokio::test]
async fn refuses_unknown_settings() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.toml");
    std::fs::write(
        &config,
        r#"
            default = { provider = "llama", model = "qwen" }

            [providers.llama]
            kind = "openai"
            modles = ["qwen"]
        "#,
    )
    .unwrap();
    let output = server()
        .env("LISTEN_FDS", "0")
        .env("STATE_DIRECTORY", dir.path())
        .arg("--config")
        .arg(&config)
        .output()
        .await
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("modles"), "{stderr}");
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
