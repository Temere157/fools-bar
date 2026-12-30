//! Repositories: added to a session by URL, cloned into its sandbox by the next command, and their branches pulled back out as patches, with nothing the sandbox wrote running on the host.

mod common;

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use common::{Client, TestServer, http_get};
use fools_bar_protocol::schema::{self, Author, MessageStatus, Session};
use fools_bar_protocol::{DocId, SessionId};
use fools_bar_server::{Commits, Echo, Providers, SandboxConfig};
use serde_json::json;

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
        ])
        .args([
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

/// A bare repository in `dir` standing in for one on a forge, with a commit on `main` and a branch `dev` beside it, returning its URL.
fn upstream(dir: &Path) -> String {
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    git(&work, &["init", "-q"]);
    std::fs::write(work.join("file"), "one\n").unwrap();
    git(&work, &["add", "file"]);
    git(&work, &["commit", "-qm", "first"]);
    git(&work, &["branch", "dev"]);
    let bare = dir.join("project.git");
    git(dir, &["clone", "-q", "--bare", "work", "project.git"]);
    format!("file://{}", bare.display())
}

/// An agents directory in `dir` whose `default` template gives `shell`.
fn agents(dir: &Path) -> PathBuf {
    let agents = dir.join("agents");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(agents.join("default.md"), "---\ntools:\n  - shell\n---\n").unwrap();
    agents
}

fn start(dir: &Path) -> TestServer {
    start_with(dir, Commits::default())
}

/// Starts a server whose agents commit as `commits` says.
fn start_with(dir: &Path, commits: Commits) -> TestServer {
    let sandbox = SandboxConfig {
        commits,
        ..SandboxConfig::from_env().expect("the sandbox's programs are set")
    };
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
        Some(sandbox),
    )
}

/// Has the agent run `command` with `shell`, returning its output, trimmed, once the agent has replied to the result.
///
/// The output is read from the result itself, since the agent's echo answers the last thing it was handed, which may be a notice of a repository cloned for the command.
/// Any repository added before it is noticed first, as a notice arriving after the command would be answered instead of it.
async fn shell(client: &mut Client, session: &SessionId, command: &str) -> String {
    client
        .wait_session(session, |s| {
            s.repositories
                .iter()
                .all(|r| !r.needs_notice())
                .then_some(())
        })
        .await;
    let before = client.session(session).messages.len();
    let call = format!("!call shell {}", json!({ "command": command }));
    client.post(session, &format!("m{before}"), &call).await;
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
    let result = s.messages[before..]
        .iter()
        .find_map(|m| m.result.as_ref())
        .unwrap();
    assert!(!result.failed, "{result:?}");
    let output = result.details["output"].as_str().unwrap().trim();
    if output.is_empty() {
        "(no output)".to_owned()
    } else {
        output.to_owned()
    }
}

/// What the session's agent has been told of its repositories, oldest first.
fn notices(client: &Client, session: &SessionId) -> Vec<String> {
    client
        .session(session)
        .messages
        .into_iter()
        .filter(|m| m.author == Author::System("repositories".to_owned()))
        .map(|m| m.text)
        .collect()
}

#[tokio::test]
async fn clones_repositories_in_and_serves_their_branches_as_patches() {
    let dir = tempfile::tempdir().unwrap();
    let url = upstream(dir.path());
    let server = start(dir.path());
    let mut client = Client::connect(&server.socket).await;
    let session = client.create_session(1, "first").await;

    // The sandbox exists before the repository is added, so it's the next command that clones it.
    shell(&mut client, &session, "true").await;
    client.add_repository(&session, &url, None).await;
    assert_eq!(
        shell(
            &mut client,
            &session,
            "cd project && git log --format=%s && git status -sb"
        )
        .await,
        "first\n## main...origin/main"
    );
    let repository = client.session(&session).repositories.remove(0);
    let main = git(&dir.path().join("work"), &["rev-parse", "main"]);
    assert_eq!(repository.name, "project");
    assert_eq!(repository.base.as_deref(), Some(main.as_str()));
    assert_eq!(repository.error, None);
    // The agent is told of it once it's added, and once it's cloned.
    assert_eq!(
        notices(&client, &session),
        [
            format!(
                "The repository project was added to this session, from {url}, its default branch. It will be cloned into /workspace/project before the next command runs."
            ),
            format!(
                "The repository project, from {url}, its default branch, was cloned into /workspace/project at commit {main}."
            ),
        ]
    );

    // The agent commits as itself.
    assert_eq!(
        shell(
            &mut client,
            &session,
            "cd project && echo two > file && git commit -qam second && git log -1 --format='%an <%ae>'"
        )
        .await,
        format!("default <default@{session}.fools-bar.invalid>")
    );
    let (status, patch) = http_get(
        &server.socket,
        &format!("/api/sessions/{session}/repositories/project.patch"),
    )
    .await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&patch));
    assert!(String::from_utf8_lossy(&patch).contains("Subject: [PATCH] second"));

    // The patch applies onto the base, giving the tree the agent committed.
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

    // A branch with nothing after the base has an empty patch, and one that isn't there has none.
    shell(
        &mut client,
        &session,
        "cd project && git branch idle origin/main",
    )
    .await;
    let (status, patch) = http_get(
        &server.socket,
        &format!("/api/sessions/{session}/repositories/project/idle.patch"),
    )
    .await;
    assert_eq!((status, patch.as_slice()), (200, &b""[..]));
    for (path, expected) in [
        ("project/gone.patch", 422),
        ("project/..x.patch", 422),
        ("other.patch", 404),
    ] {
        let (status, _) = http_get(
            &server.socket,
            &format!("/api/sessions/{session}/repositories/{path}"),
        )
        .await;
        assert_eq!(status, expected, "{path}");
    }
    let unknown = SessionId::from_bytes([9; 8]);
    let (status, _) = http_get(
        &server.socket,
        &format!("/api/sessions/{unknown}/repositories/project.patch"),
    )
    .await;
    assert_eq!(status, 404);
    server.stop().await;
}

#[tokio::test]
async fn pulls_nothing_out_of_a_sandbox_but_the_branch_asked_for() {
    let dir = tempfile::tempdir().unwrap();
    let url = upstream(dir.path());
    let server = start(dir.path());
    let mut client = Client::connect(&server.socket).await;
    let session = client.create_session(1, "first").await;
    client.add_repository(&session, &url, Some("dev")).await;

    // Everything git in the sandbox's clone could be told to run, were it run on the host.
    let marker = dir.path().join("ran");
    let marker = marker.display();
    let hostile = format!(
        "exec 2>/dev/null; cd project && \
         git config core.fsmonitor 'touch {marker}' && \
         git config diff.evil.command 'touch {marker}' && \
         git config diff.evil.textconv 'touch {marker}' && \
         git config filter.evil.clean 'touch {marker}' && \
         printf '#!/bin/sh\\ntouch {marker}\\n' > .git/hooks/post-checkout && \
         chmod +x .git/hooks/post-checkout && \
         echo '* diff=evil filter=evil' > .gitattributes && \
         ln -s / root && \
         git add -A && git commit -qm hostile && \
         git update-ref refs/heads/main HEAD && \
         git status -sb | head -1"
    );
    assert_eq!(
        shell(&mut client, &session, &hostile).await,
        "## dev...origin/dev [ahead 1]"
    );
    let (status, patch) = http_get(
        &server.socket,
        &format!("/api/sessions/{session}/repositories/project.patch"),
    )
    .await;
    let patch = String::from_utf8_lossy(&patch);
    assert_eq!(status, 200, "{patch}");
    assert!(patch.contains("Subject: [PATCH] hostile"), "{patch}");
    assert!(patch.contains("new file mode 120000"), "{patch}");
    assert!(
        !Path::new(&marker.to_string()).exists(),
        "something ran on the host"
    );

    // Only the branch asked for was taken, into the session's own refs.
    let mirrors: Vec<_> = std::fs::read_dir(dir.path().join("state/mirrors"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(mirrors.len(), 1);
    let refs = git(&mirrors[0], &["for-each-ref", "--format=%(refname)"]);
    let mut refs: Vec<_> = refs.lines().collect();
    refs.sort();
    assert_eq!(
        refs,
        [
            format!("refs/sessions/{session}/project/base"),
            format!("refs/sessions/{session}/project/heads/dev"),
            "refs/upstream/heads/dev".to_owned(),
            "refs/upstream/heads/main".to_owned(),
        ]
    );
    let main = git(&dir.path().join("work"), &["rev-parse", "main"]);
    assert_eq!(
        git(&mirrors[0], &["rev-parse", "refs/upstream/heads/main"]),
        main
    );
    server.stop().await;
}

#[tokio::test]
async fn records_why_a_repository_couldnt_be_cloned() {
    let dir = tempfile::tempdir().unwrap();
    let server = start(dir.path());
    let mut client = Client::connect(&server.socket).await;
    let session = client.create_session(1, "first").await;
    client
        .add_repository(&session, "ssh://example.invalid/a.git", None)
        .await;
    let missing = format!("file://{}/missing.git", dir.path().display());
    client.add_repository(&session, &missing, None).await;
    // The server's own state can't be cloned, even by a client.
    let state = format!("file://{}/state", dir.path().display());
    client.add_repository(&session, &state, None).await;

    // The command still runs.
    assert_eq!(shell(&mut client, &session, "ls -A").await, "(no output)");
    let errors: Vec<_> = client
        .session(&session)
        .repositories
        .into_iter()
        .map(|r| (r.name, r.base, r.error.is_some()))
        .collect();
    assert_eq!(
        errors,
        [
            ("a".to_owned(), None, true),
            ("missing".to_owned(), None, true),
            ("state".to_owned(), None, true),
        ]
    );
    let refused = client.session(&session).repositories[2]
        .error
        .clone()
        .unwrap();
    assert!(refused.contains("server's own state"), "{refused}");
    let told = notices(&client, &session);
    assert_eq!(told.len(), 6, "{told:#?}");
    assert!(
        told[3].starts_with("The repository a, from ssh://example.invalid/a.git, its default branch, couldn't be cloned into /workspace/a: only https:// and file:// repositories can be cloned"),
        "{}",
        told[3]
    );
    assert!(
        told[5].ends_with("It won't be tried again unless the user adds it again."),
        "{}",
        told[5]
    );

    // Added again once it's there, a repository that failed is tried again under its name.
    let url = upstream(dir.path());
    std::fs::rename(
        dir.path().join("project.git"),
        dir.path().join("missing.git"),
    )
    .unwrap();
    assert_eq!(url.replace("project.git", "missing.git"), missing);
    client.add_repository(&session, &missing, None).await;
    assert_eq!(shell(&mut client, &session, "ls").await, "missing");
    let repositories = client.session(&session).repositories;
    assert_eq!(repositories.len(), 3);
    assert!(repositories[1].base.is_some(), "{:?}", repositories[1]);
    // Added again, it's noticed afresh.
    let told = notices(&client, &session);
    assert_eq!(told.len(), 8, "{told:#?}");
    assert!(
        told[6].starts_with("The repository missing was added"),
        "{}",
        told[6]
    );
    assert!(
        told[7].starts_with("The repository missing, from"),
        "{}",
        told[7]
    );
    server.stop().await;
}

#[tokio::test]
async fn commits_as_the_configuration_says_with_its_trailers() {
    let dir = tempfile::tempdir().unwrap();
    let url = upstream(dir.path());
    let server = start_with(
        dir.path(),
        Commits {
            name: "{agent} (bot)".to_owned(),
            email: "bot+{agent}@example.com".to_owned(),
            trailers: vec![
                "Fools-Bar-Session: {session}".to_owned(),
                "Co-Authored-By: someone's {agent} <bot@example.com>".to_owned(),
            ],
        },
    );
    let mut client = Client::connect(&server.socket).await;
    let session = client.create_session(1, "first").await;
    client.add_repository(&session, &url, None).await;

    // The repository's own hook still runs beside the one adding the trailers, and a trailer already there isn't repeated.
    let hook = r#"'#!/bin/sh\ngit interpret-trailers --in-place --trailer "Hooked: yes" "$1"\n'"#;
    let command = format!(
        "cd project && printf {hook} > .git/hooks/commit-msg && chmod +x .git/hooks/commit-msg && \
         git commit -q --allow-empty -m one && \
         git commit -q --allow-empty -m two -m 'Fools-Bar-Session: {session}' && \
         git log --format='%an <%ae>%n%B' -2"
    );
    let trailers = format!(
        "Fools-Bar-Session: {session}\nCo-Authored-By: someone's default <bot@example.com>"
    );
    assert_eq!(
        shell(&mut client, &session, &command).await,
        format!(
            "default (bot) <bot+default@example.com>\ntwo\n\n{trailers}\nHooked: yes\n\n\
             default (bot) <bot+default@example.com>\none\n\n{trailers}\nHooked: yes"
        )
    );
    server.stop().await;
}

#[tokio::test]
async fn deleting_a_session_removes_its_sandbox_and_refs_and_nothing_else() {
    let dir = tempfile::tempdir().unwrap();
    let url = upstream(dir.path());
    let server = start(dir.path());
    let mut client = Client::connect(&server.socket).await;
    let doomed = client.create_session(1, "doomed").await;
    let kept = client.create_session(2, "kept").await;
    for session in [&doomed, &kept] {
        client.add_repository(session, &url, None).await;
        shell(
            &mut client,
            session,
            "cd project && git commit -q --allow-empty -m work",
        )
        .await;
        let (status, _) = http_get(
            &server.socket,
            &format!("/api/sessions/{session}/repositories/project.patch"),
        )
        .await;
        assert_eq!(status, 200);
    }
    // What a command can leave that a plain removal would trip over or follow: a directory it can't be removed from, and a link out of the sandbox.
    let outside = dir.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("precious"), "keep me").unwrap();
    shell(
        &mut client,
        &doomed,
        &format!(
            "mkdir -p stuck/inner && touch stuck/inner/file && chmod a-w stuck/inner stuck && ln -s {} out",
            outside.display()
        ),
    )
    .await;
    let sandboxes = dir.path().join("state/sandboxes");
    assert!(sandboxes.join(doomed.as_str()).exists());

    client
        .replica
        .change(&DocId::Index, |tx| schema::delete_session(tx, &doomed, 0));
    client.flush().await;
    let mirrors: Vec<_> = std::fs::read_dir(dir.path().join("state/mirrors"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    let session_refs = |session: &SessionId| {
        git(
            &mirrors[0],
            &[
                "for-each-ref",
                "--format=%(refname)",
                &format!("refs/sessions/{session}/"),
            ],
        )
    };
    for _ in 0..600 {
        if !sandboxes.join(doomed.as_str()).exists() && session_refs(&doomed).is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(!sandboxes.join(doomed.as_str()).exists());
    assert_eq!(session_refs(&doomed), "");
    // The other session keeps everything, and nothing outside the sandbox went with it.
    assert!(sandboxes.join(kept.as_str()).exists());
    assert_eq!(session_refs(&kept).lines().count(), 2);
    assert_eq!(
        std::fs::read_to_string(outside.join("precious")).unwrap(),
        "keep me"
    );
    assert_eq!(
        shell(&mut client, &kept, "cd project && git log -1 --format=%s").await,
        "work"
    );
    server.stop().await;
}
