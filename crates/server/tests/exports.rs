//! Exports: a branch's commits kept as they were when an agent exported them, served to the user as a patch, and brought into other sessions' clones of the same repository by their agents.

mod common;

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use common::{Client, TestServer, http_get};
use fools_bar_protocol::SessionId;
use fools_bar_protocol::schema::{Author, MessageStatus, Session, ToolResult};
use fools_bar_server::{Echo, Providers, SandboxConfig};
use serde_json::{Value as Json, json};

/// The server's git, run on the host as the tests' stand-in for the user's.
fn git(dir: &Path, args: &[&str]) -> String {
    git_with_input(dir, args, &[])
}

fn git_with_input(dir: &Path, args: &[&str], input: &[u8]) -> String {
    use std::io::Write as _;
    let program = std::env::var_os("FOOLS_BAR_GIT").expect("FOOLS_BAR_GIT is set");
    let mut child = std::process::Command::new(program)
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=user",
            "-c",
            "user.email=user@example.invalid",
            "-c",
            "init.defaultBranch=main",
            "-c",
            "protocol.file.allow=always",
        ])
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

/// A bare repository in `dir` standing in for one on a forge, with a commit on `main`, returning its URL.
fn upstream(dir: &Path) -> String {
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    git(&work, &["init", "-q"]);
    std::fs::write(work.join("file"), "one\n").unwrap();
    git(&work, &["add", "file"]);
    git(&work, &["commit", "-qm", "first"]);
    git(dir, &["clone", "-q", "--bare", "work", "project.git"]);
    format!("file://{}", dir.join("project.git").display())
}

/// Adds a commit to the upstream's `main`, as someone else working on it would.
fn advance_upstream(dir: &Path) {
    let work = dir.join("work");
    std::fs::write(work.join("other"), "upstream\n").unwrap();
    git(&work, &["add", "other"]);
    git(&work, &["commit", "-qm", "upstream"]);
    git(&work, &["push", "-q", "../project.git", "main"]);
}

/// An agents directory in `dir` whose `default` template gives `shell`, `export` and `import`.
fn agents(dir: &Path) -> PathBuf {
    let agents = dir.join("agents");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("default.md"),
        "---\ntools:\n  - shell\n  - export\n  - import\n---\n",
    )
    .unwrap();
    agents
}

fn start(dir: &Path) -> TestServer {
    let echo = Echo {
        delay: Duration::ZERO,
        word_delay: Duration::ZERO,
        continues: true,
        reasons: false,
    };
    TestServer::with_sandbox(
        dir,
        Providers::single(echo, "test"),
        Some(agents(dir)),
        SandboxConfig::from_env(),
    )
}

/// Has the agent call `tool` with `arguments`, returning the result once the agent has replied to it.
///
/// Any repository added before it is noticed first, as a notice arriving after the call would be answered instead of it.
async fn call(client: &mut Client, session: &SessionId, tool: &str, arguments: Json) -> ToolResult {
    client
        .wait_session(session, |s| {
            s.repositories
                .iter()
                .all(|r| !r.needs_notice())
                .then_some(())
        })
        .await;
    let before = client.session(session).messages.len();
    let text = format!("!call {tool} {arguments}");
    client.post(session, &format!("m{before}"), &text).await;
    let s: Session = client
        .wait_session(session, |s| {
            let last = s.messages.last()?;
            let result = s.messages[before..].iter().find_map(|m| m.result.as_ref());
            (result.is_some()
                && last.author == Author::Agent("default".to_owned())
                && last.status == MessageStatus::Complete
                && last.calls.is_empty())
            .then(|| s.clone())
        })
        .await;
    s.messages[before..]
        .iter()
        .find_map(|m| m.result.clone())
        .unwrap()
}

/// Runs `command` with `shell`, returning its output, trimmed.
async fn shell(client: &mut Client, session: &SessionId, command: &str) -> String {
    let result = call(client, session, "shell", json!({ "command": command })).await;
    assert!(!result.failed, "{result:?}");
    result.details["output"].as_str().unwrap().trim().to_owned()
}

/// Has the agent export a branch, returning the export's details.
async fn export(client: &mut Client, session: &SessionId, arguments: Json) -> Json {
    let result = call(client, session, "export", arguments).await;
    assert!(!result.failed, "{result:?}");
    result.details
}

/// The error a call fails with.
async fn failure(client: &mut Client, session: &SessionId, tool: &str, arguments: Json) -> String {
    let result = call(client, session, tool, arguments).await;
    assert!(result.failed, "{result:?}");
    result.details["error"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn keeps_an_export_as_it_was_and_serves_it_as_a_patch() {
    let dir = tempfile::tempdir().unwrap();
    let url = upstream(dir.path());
    let server = start(dir.path());
    let mut client = Client::connect(&server.socket).await;
    let session = client.create_session(1, "first").await;
    client.add_repository(&session, &url, None).await;

    // Nothing to export yet.
    shell(&mut client, &session, "true").await;
    let error = failure(&mut client, &session, "export", json!({})).await;
    assert!(
        error.contains("no commits after the session's base"),
        "{error}"
    );

    shell(
        &mut client,
        &session,
        "cd project && echo two > file && git commit -qam second",
    )
    .await;
    let details = export(
        &mut client,
        &session,
        json!({ "description": "makes it two" }),
    )
    .await;
    let id = details["id"].as_str().unwrap().to_owned();
    let tip = shell(&mut client, &session, "cd project && git rev-parse HEAD").await;
    let base = git(&dir.path().join("work"), &["rev-parse", "main"]);
    assert_eq!(details["repository"], "project");
    assert_eq!(details["branch"], "main");
    assert_eq!(details["base"], base.as_str());
    assert_eq!(details["tip"], tip.as_str());
    assert_eq!(
        details["commits"],
        json!([{ "id": tip, "subject": "second" }])
    );
    // Where it's served isn't recorded, so the server's paths can move.
    assert_eq!(details.get("patch"), None);
    let path = format!("api/sessions/{session}/exports/{id}.patch");

    // The session records it for clients.
    let exports = client.session(&session).exports;
    assert_eq!(exports.len(), 1);
    assert_eq!(exports[0].id, id);
    assert_eq!(exports[0].tip, tip);
    assert_eq!(exports[0].commits, 1);
    assert_eq!(exports[0].agent.as_deref(), Some("default"));
    assert_eq!(exports[0].description.as_deref(), Some("makes it two"));

    // The patch applies onto the base, giving the tree the agent committed.
    let (status, patch) = http_get(&server.socket, &format!("/{path}")).await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&patch));
    assert!(String::from_utf8_lossy(&patch).contains("Subject: [PATCH] second"));
    let review = dir.path().join("review");
    git(dir.path(), &["clone", "-q", &url, "review"]);
    git_with_input(&review, &["am", "-q"], &patch);
    assert_eq!(
        git(&review, &["rev-parse", "HEAD^{tree}"]),
        shell(
            &mut client,
            &session,
            "cd project && git rev-parse HEAD^{tree}"
        )
        .await
    );

    // Rewriting the branch changes the live patch but not the export's.
    shell(
        &mut client,
        &session,
        "cd project && git commit -q --amend -m rewritten && git commit -q --allow-empty -m third",
    )
    .await;
    let (_, live) = http_get(
        &server.socket,
        &format!("/api/sessions/{session}/repositories/project.patch"),
    )
    .await;
    assert!(String::from_utf8_lossy(&live).contains("rewritten"));
    let (status, again) = http_get(&server.socket, &format!("/{path}")).await;
    assert_eq!((status, again), (200, patch));

    for path in [
        format!("/api/sessions/{session}/exports/missing.patch"),
        format!("/api/sessions/{session}/exports/{id}"),
        format!(
            "/api/sessions/{}/exports/{id}.patch",
            SessionId::from_bytes([9; 8])
        ),
    ] {
        let (status, _) = http_get(&server.socket, &path).await;
        assert_eq!(status, 404, "{path}");
    }
    server.stop().await;
}

#[tokio::test]
async fn brings_an_export_into_another_sessions_clone() {
    let dir = tempfile::tempdir().unwrap();
    let url = upstream(dir.path());
    let server = start(dir.path());
    let mut client = Client::connect(&server.socket).await;

    let maker = client.create_session(1, "maker").await;
    client.add_repository(&maker, &url, None).await;
    shell(
        &mut client,
        &maker,
        "cd project && echo two > file && git commit -qam second && echo three > file && git commit -qam third",
    )
    .await;
    let details = export(&mut client, &maker, json!({ "repository": "project" })).await;
    let id = details["id"].as_str().unwrap().to_owned();
    let base = details["base"].as_str().unwrap().to_owned();
    let tip = details["tip"].as_str().unwrap().to_owned();

    // One session starts from the same commit as the export, another from a newer one, which the export's base is behind.
    let same = client.create_session(2, "same base").await;
    client.add_repository(&same, &url, None).await;
    // Cloned now, by a command, before the upstream moves on.
    shell(&mut client, &same, "true").await;
    advance_upstream(dir.path());
    let newer = client.create_session(3, "newer base").await;
    client.add_repository(&newer, &url, None).await;

    for session in [&same, &newer] {
        let arguments = json!({ "session": maker.as_str(), "export": id });
        let result = call(&mut client, session, "import", arguments.clone()).await;
        assert!(!result.failed, "{result:?}");
        assert_eq!(result.details["repository"], "project");
        assert_eq!(result.details["reference"], format!("imports/{maker}/{id}"));
        assert_eq!(result.details["title"], "maker");
        let subjects: Vec<_> = result.details["commits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["subject"].as_str().unwrap())
            .collect();
        assert_eq!(subjects, ["second", "third"]);
        // The commits keep their ids, and can be applied onto the session's own branch.
        let picked = shell(
            &mut client,
            session,
            &format!(
                "cd project && git rev-parse imports/{maker}/{id} && git cherry-pick {base}..imports/{maker}/{id} >/dev/null && git log --format=%s -3 && cat file"
            ),
        )
        .await;
        let first = if session == &same {
            "first"
        } else {
            "upstream"
        };
        assert_eq!(picked, format!("{tip}\nthird\nsecond\n{first}\nthree"));
        // Importing again changes nothing.
        let again = call(&mut client, session, "import", arguments).await;
        assert!(!again.failed, "{again:?}");
        assert_eq!(again.details["tip"], tip.as_str());
    }

    // A session that already has the commits, since they reached the upstream, still gets the ref.
    let mirrors: Vec<_> = std::fs::read_dir(dir.path().join("state/mirrors"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    let mirror = mirrors[0].display().to_string();
    git(
        &dir.path().join("project.git"),
        &[
            "fetch",
            "-q",
            &mirror,
            &format!("+refs/sessions/{maker}/project/exports/{id}/tip:refs/heads/main"),
        ],
    );
    let merged = client.create_session(5, "merged").await;
    client.add_repository(&merged, &url, None).await;
    let result = call(
        &mut client,
        &merged,
        "import",
        json!({ "session": maker.as_str(), "export": id }),
    )
    .await;
    assert!(!result.failed, "{result:?}");
    assert_eq!(
        shell(
            &mut client,
            &merged,
            &format!("cd project && git rev-parse imports/{maker}/{id} HEAD")
        )
        .await,
        format!("{tip}\n{tip}")
    );

    // A session without the repository can't import it, nor can the session that made it, nor an export that isn't there.
    let other = client.create_session(4, "other").await;
    let error = failure(
        &mut client,
        &other,
        "import",
        json!({ "session": maker.as_str(), "export": id }),
    )
    .await;
    assert!(error.contains("has no repository from"), "{error}");
    let error = failure(
        &mut client,
        &maker,
        "import",
        json!({ "session": maker.as_str(), "export": id }),
    )
    .await;
    assert_eq!(error, "that's this session");
    let error = failure(
        &mut client,
        &same,
        "import",
        json!({ "session": maker.as_str(), "export": "missing" }),
    )
    .await;
    assert_eq!(error, format!("session {maker} has no export missing"));
    server.stop().await;
}
