//! Sessions' sandboxes, where agents' commands run, kept apart from the machine and from each other with bubblewrap.
//!
//! A session's sandbox is a workspace directory in the server's state, created the first time one of its agents runs a command, and kept across restarts.
//! Every command is a fresh process, in namespaces of its own, that sees the workspace at [`WORKSPACE`], the Nix store read-only, an empty temporary directory, and the base environment's tools on its path, and has no network.
//! Nothing runs in the sandbox between commands, so a restart stops a running command just as a crash would, with nothing left to reconnect to.
//!
//! The server never reads or writes inside a workspace itself: a command may have left symbolic links or files there meant to mislead it, so whatever leaves a sandbox does so as a command's output.
//! The one exception is deleting a session's sandbox, which removes its directory without following any link in it, and if something there can't be removed, such as a directory a command made read-only, first has a sandboxed command make everything writable.

use std::io;
use std::os::fd::OwnedFd;
use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use anyhow::Context as _;
use fools_bar_protocol::SessionId;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::unix::pipe;
use tokio::process::Command as Process;

/// Where a sandbox's workspace is, as its commands see it.
pub const WORKSPACE: &str = "/workspace";

/// What the server needs to make sandboxes.
#[derive(Clone, Debug)]
pub struct SandboxConfig {
    /// The `bwrap` program.
    pub bwrap: PathBuf,
    /// The base environment: a directory in the Nix store whose `bin` is a sandbox's path, and which provides `bin/sh` and `bin/env` for the paths scripts expect them at.
    pub environment: PathBuf,
    /// The `git` program the server itself runs, outside any sandbox, on its mirrors of sessions' repositories.
    pub git: PathBuf,
    /// Who an agent's commits are by, and the trailers they end with.
    pub commits: Commits,
}

/// Templates for the name and email address agents commit as, and for trailers their commits end with, in which `{agent}` is the agent's id and `{session}` its session's.
///
/// Each command an agent runs gets the name and address as git's author and committer, so commits in a clone the session's agents share can be told apart.
/// The trailers are added by a `commit-msg` hook defined in git's configuration, through its environment, so it runs beside any hook of the repository's own and leaves a trailer already there alone.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Commits {
    pub name: String,
    pub email: String,
    /// Each a whole trailer, such as `Co-Authored-By: {agent} <bot@example.com>`.
    pub trailers: Vec<String>,
}

impl Default for Commits {
    fn default() -> Self {
        Self {
            name: "{agent}".to_owned(),
            email: "{agent}@{session}.fools-bar.invalid".to_owned(),
            trailers: Vec::new(),
        }
    }
}

impl Commits {
    /// Refuses a template with a placeholder other than `{agent}` and `{session}`, or a brace that opens none.
    pub fn check(&self) -> anyhow::Result<()> {
        for template in [&self.name, &self.email].into_iter().chain(&self.trailers) {
            fill(template, "", "")?;
        }
        Ok(())
    }

    /// The environment variables a command `agent` of `session` runs gets, so its commits are by it and end with the trailers.
    pub fn env(&self, agent: &str, session: &SessionId) -> anyhow::Result<Vec<(String, String)>> {
        let session = session.as_str();
        let name = fill(&self.name, agent, session)?;
        let email = fill(&self.email, agent, session)?;
        let mut env = Vec::new();
        for who in ["AUTHOR", "COMMITTER"] {
            env.push((format!("GIT_{who}_NAME"), name.clone()));
            env.push((format!("GIT_{who}_EMAIL"), email.clone()));
        }
        if !self.trailers.is_empty() {
            let mut command =
                "git interpret-trailers --in-place --if-exists addIfDifferent".to_owned();
            for trailer in &self.trailers {
                command.push_str(" --trailer ");
                command.push_str(&quote(&fill(trailer, agent, session)?));
            }
            let config = [
                ("hook.fools-bar-trailers.event", "commit-msg".to_owned()),
                ("hook.fools-bar-trailers.command", command),
            ];
            env.push(("GIT_CONFIG_COUNT".to_owned(), config.len().to_string()));
            for (n, (key, value)) in config.into_iter().enumerate() {
                env.push((format!("GIT_CONFIG_KEY_{n}"), key.to_owned()));
                env.push((format!("GIT_CONFIG_VALUE_{n}"), value));
            }
        }
        Ok(env)
    }
}

/// `text` quoted for the shell git runs a hook's command with.
fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

fn fill(template: &str, agent: &str, session: &str) -> anyhow::Result<String> {
    let mut filled = String::new();
    let mut rest = template;
    while let Some(start) = rest.find(['{', '}']) {
        filled.push_str(&rest[..start]);
        rest = &rest[start..];
        let (value, len) = if rest.starts_with("{agent}") {
            (agent, "{agent}".len())
        } else if rest.starts_with("{session}") {
            (session, "{session}".len())
        } else {
            anyhow::bail!(
                "{template:?} has a brace that isn't {{agent}} or {{session}}; those are the only placeholders"
            );
        };
        filled.push_str(value);
        rest = &rest[len..];
    }
    filled.push_str(rest);
    Ok(filled)
}

impl SandboxConfig {
    /// The sandbox `FOOLS_BAR_BWRAP`, `FOOLS_BAR_SANDBOX_ENVIRONMENT` and `FOOLS_BAR_GIT` describe, as the package's wrapper and the devshell set them, if all are set.
    ///
    /// Tests make their servers' sandboxes from it.
    pub fn from_env() -> Option<Self> {
        Some(Self {
            bwrap: std::env::var_os("FOOLS_BAR_BWRAP")?.into(),
            environment: std::env::var_os("FOOLS_BAR_SANDBOX_ENVIRONMENT")?.into(),
            git: std::env::var_os("FOOLS_BAR_GIT")?.into(),
            commits: Commits::default(),
        })
    }
}

/// A command to run in a sandbox.
#[derive(Clone, Debug)]
pub struct Command {
    /// The program and its arguments; the program is looked up on the sandbox's path.
    pub args: Vec<String>,
    /// The working directory, relative to the workspace.
    pub dir: String,
    /// Environment variables set on top of the sandbox's own.
    pub env: Vec<(String, String)>,
    pub stdin: Vec<u8>,
    /// How long it may run before it's killed.
    pub timeout: Duration,
    /// Whether standard error goes to the same pipe as standard output, interleaved as a terminal would show them, or is kept apart.
    pub combine_output: bool,
    /// How many bytes of each output are kept; past it, the middle is dropped, keeping the start and end.
    pub limit: usize,
}

/// How a command ended, and what it wrote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finished {
    pub ending: Ending,
    pub stdout: Output,
    /// Empty if standard error was combined with standard output.
    pub stderr: Output,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ending {
    Exited(i32),
    Killed { signal: i32 },
    TimedOut,
}

/// What a command wrote to one pipe, cut down to the command's limit.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Output {
    /// The start of what was written.
    pub head: Vec<u8>,
    /// How many bytes were dropped between the head and the tail.
    pub dropped: u64,
    /// The end of what was written, empty if nothing was dropped.
    pub tail: Vec<u8>,
}

impl Output {
    /// The output as text, noting where bytes were dropped.
    pub fn lossy(&self) -> String {
        let mut text = String::from_utf8_lossy(&self.head).into_owned();
        if self.dropped > 0 {
            text.push_str(&format!("\n[{} bytes dropped]\n", self.dropped));
            text.push_str(&String::from_utf8_lossy(&self.tail));
        }
        text
    }
}

/// Every session's sandbox, under one directory of the server's state.
pub struct Sandboxes {
    root: PathBuf,
    config: Option<SandboxConfig>,
}

impl Sandboxes {
    /// Sandboxes kept under `root`, or none at all if there is no `config`, so that commands fail saying so.
    pub fn new(root: PathBuf, config: Option<SandboxConfig>) -> Self {
        Self { root, config }
    }

    /// Who agents' commits are by, and the trailers they end with.
    pub fn commits(&self) -> Commits {
        self.config
            .as_ref()
            .map(|c| c.commits.clone())
            .unwrap_or_default()
    }

    /// Removes the session's sandbox, if it has one, for a session that's been deleted.
    ///
    /// Nothing may be running in it, so the session's task has to have stopped first.
    pub async fn remove(&self, session: &SessionId) -> anyhow::Result<()> {
        let dir = self.root.join(session.as_str());
        match tokio::fs::symlink_metadata(&dir).await {
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e).with_context(|| format!("looking for {}", dir.display())),
        }
        // Removing doesn't follow links, so nothing a command left there leads it out of the directory.
        if tokio::fs::remove_dir_all(&dir).await.is_ok() {
            return Ok(());
        }
        // A command can leave directories it can't be removed from, such as read-only ones in a module cache, or ones it can't even look in.
        if self.config.is_some() {
            let chmod = Command {
                args: ["chmod", "-R", "u+rwX", "."].map(str::to_owned).to_vec(),
                dir: String::new(),
                env: Vec::new(),
                stdin: Vec::new(),
                timeout: Duration::from_secs(60),
                combine_output: true,
                limit: 4096,
            };
            if let Err(e) = self.run(session, chmod).await {
                tracing::warn!("couldn't make session {session}'s sandbox writable: {e:#}");
            }
        }
        tokio::fs::remove_dir_all(&dir)
            .await
            .with_context(|| format!("removing {}", dir.display()))
    }

    /// Runs `command` in the session's sandbox, creating the sandbox if it's the session's first.
    ///
    /// The command is killed if the future is dropped, as it is when the server shuts down.
    pub async fn run(&self, session: &SessionId, command: Command) -> anyhow::Result<Finished> {
        let config = self
            .config
            .as_ref()
            .context("this server has no sandbox to run commands in")?;
        let dir = relative_dir(&command.dir)?;
        let workspace = self.root.join(session.as_str()).join("workspace");
        // Only the server's user may enter, so nobody else on the host can read the agents' work or run what they left there.
        tokio::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&workspace)
            .await
            .with_context(|| format!("creating the workspace {}", workspace.display()))?;

        let environment = &config.environment;
        let mut process = Process::new(&config.bwrap);
        process
            .args([
                "--unshare-all",
                "--unshare-user",
                "--die-with-parent",
                "--new-session",
            ])
            // Commands can't make namespaces of their own, which are where most of the kernel's privilege escalations are reached from.
            .args(["--disable-userns", "--assert-userns-disabled"])
            .args(["--ro-bind", "/nix/store", "/nix/store"])
            .arg("--bind")
            .arg(&workspace)
            .arg(WORKSPACE)
            .args(["--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp"])
            .arg("--symlink")
            .arg(environment.join("bin/sh"))
            .arg("/bin/sh")
            .arg("--symlink")
            .arg(environment.join("bin/env"))
            .arg("/usr/bin/env")
            .args(["--chdir", &format!("{WORKSPACE}/{dir}")])
            .arg("--clearenv")
            .arg("--setenv")
            .arg("PATH")
            .arg(environment.join("bin"))
            .args(["--setenv", "HOME", WORKSPACE])
            .args(["--setenv", "TMPDIR", "/tmp"])
            .args(["--setenv", "LANG", "C.UTF-8"]);
        for (name, value) in &command.env {
            process.args(["--setenv", name, value]);
        }
        process
            .arg("--")
            .args(&command.args)
            .env_clear()
            .stdin(Stdio::piped())
            .kill_on_drop(true);

        let (stdout, stderr) = if command.combine_output {
            let (reader, writer) = io::pipe()?;
            process.stdout(writer.try_clone()?).stderr(writer);
            (receiver(reader)?, None)
        } else {
            let (out, out_writer) = io::pipe()?;
            let (err, err_writer) = io::pipe()?;
            process.stdout(out_writer).stderr(err_writer);
            (receiver(out)?, Some(receiver(err)?))
        };
        let mut child = process
            .spawn()
            .with_context(|| format!("starting {}", config.bwrap.display()))?;
        // The command holds the write ends; they have to close here for the reads to end with the sandbox.
        drop(process);

        let mut stdin = child.stdin.take().expect("stdin is piped");
        let input = command.stdin;
        let limit = command.limit;
        let feed = async move {
            // A command that exits without reading all its input isn't an error.
            let _ = stdin.write_all(&input).await;
        };
        let read_err = async {
            match stderr {
                Some(stderr) => read_limited(stderr, limit).await,
                None => Ok(Output::default()),
            }
        };
        let wait = async {
            tokio::select! {
                status = child.wait() => Ok::<_, io::Error>(ending(status?)),
                () = tokio::time::sleep(command.timeout) => {
                    // Killing bubblewrap kills everything in the sandbox, which it started with --die-with-parent in a process namespace of its own, so the output's pipes close too.
                    // If the kill fails, the sandbox is already gone or will be with the server; waiting on it keeps the reads from outliving it either way.
                    if child.kill().await.is_err() {
                        child.wait().await?;
                    }
                    Ok(Ending::TimedOut)
                }
            }
        };
        let ((), stdout, stderr, ending) =
            tokio::join!(feed, read_limited(stdout, limit), read_err, wait);
        Ok(Finished {
            ending: ending?,
            stdout: stdout?,
            stderr: stderr?,
        })
    }
}

/// `dir` as a path below the workspace, refused if it would lead out of it.
///
/// This only guards against a mistake: bubblewrap resolves the path inside the sandbox, where there is nothing outside the workspace to reach that the command couldn't already.
fn relative_dir(dir: &str) -> anyhow::Result<String> {
    let dir = dir.strip_prefix(WORKSPACE).unwrap_or(dir).trim_matches('/');
    if dir.split('/').any(|part| part == "..") {
        anyhow::bail!("the working directory {dir:?} leads out of the workspace");
    }
    Ok(dir.to_owned())
}

fn receiver(reader: io::PipeReader) -> io::Result<pipe::Receiver> {
    pipe::Receiver::from_owned_fd(OwnedFd::from(reader))
}

fn ending(status: ExitStatus) -> Ending {
    use std::os::unix::process::ExitStatusExt;
    match (status.code(), status.signal()) {
        (Some(code), _) => Ending::Exited(code),
        (None, Some(signal)) => Ending::Killed { signal },
        (None, None) => Ending::Exited(-1),
    }
}

/// Reads `reader` to its end, keeping the first and last halves of `limit` bytes and counting the rest.
async fn read_limited(mut reader: impl AsyncRead + Unpin, limit: usize) -> io::Result<Output> {
    let half = limit / 2;
    let mut output = Output::default();
    let mut tail = std::collections::VecDeque::new();
    let mut buffer = vec![0; 16 * 1024];
    let mut total = 0u64;
    loop {
        let n = reader.read(&mut buffer).await?;
        if n == 0 {
            break;
        }
        total += n as u64;
        let mut chunk = &buffer[..n];
        if output.head.len() < limit - half {
            let take = chunk.len().min(limit - half - output.head.len());
            output.head.extend_from_slice(&chunk[..take]);
            chunk = &chunk[take..];
        }
        tail.extend(chunk);
        if tail.len() > half {
            tail.drain(..tail.len() - half);
        }
    }
    let kept = (output.head.len() + tail.len()) as u64;
    output.dropped = total - kept;
    if output.dropped == 0 {
        output.head.extend(tail);
    } else {
        output.tail = tail.into();
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn keeps_the_start_and_end_of_long_output() {
        let output = read_limited(&b"0123456789"[..], 4).await.unwrap();
        assert_eq!(output.head, b"01");
        assert_eq!(output.dropped, 6);
        assert_eq!(output.tail, b"89");

        let output = read_limited(&b"0123"[..], 4).await.unwrap();
        assert_eq!(output.head, b"0123");
        assert_eq!(output.dropped, 0);
        assert!(output.tail.is_empty());
    }

    /// Sandboxes in a temporary directory, made the way the Nix check and the devshell set up for tests.
    fn sandboxes() -> (tempfile::TempDir, Sandboxes) {
        let config = SandboxConfig::from_env()
            .expect("FOOLS_BAR_BWRAP, FOOLS_BAR_SANDBOX_ENVIRONMENT and FOOLS_BAR_GIT are set");
        let dir = tempfile::tempdir().unwrap();
        let sandboxes = Sandboxes::new(dir.path().to_owned(), Some(config));
        (dir, sandboxes)
    }

    fn command(script: &str) -> Command {
        Command {
            args: vec!["sh".to_owned(), "-c".to_owned(), script.to_owned()],
            dir: String::new(),
            env: Vec::new(),
            stdin: Vec::new(),
            timeout: Duration::from_secs(60),
            combine_output: false,
            limit: 1024,
        }
    }

    #[tokio::test]
    async fn passes_input_environment_and_separate_output() {
        let (_dir, sandboxes) = sandboxes();
        let session = SessionId::from_bytes([1; 8]);
        let finished = sandboxes
            .run(
                &session,
                Command {
                    env: vec![("NAME".to_owned(), "agent".to_owned())],
                    stdin: b"input".to_vec(),
                    ..command("mkdir -p sub; cd sub; cat; echo \" $NAME\" >&2; exit 4")
                },
            )
            .await
            .unwrap();
        assert_eq!(finished.ending, Ending::Exited(4), "{finished:?}");
        assert_eq!(finished.stdout.head, b"input");
        assert_eq!(finished.stderr.head, b" agent\n");

        let finished = sandboxes
            .run(
                &session,
                Command {
                    dir: "/workspace/sub".to_owned(),
                    ..command("pwd")
                },
            )
            .await
            .unwrap();
        assert_eq!(finished.stdout.head, b"/workspace/sub\n");
    }

    #[tokio::test]
    async fn kills_commands_past_their_timeout_keeping_their_output() {
        let (_dir, sandboxes) = sandboxes();
        let session = SessionId::from_bytes([1; 8]);
        let finished = sandboxes
            .run(
                &session,
                Command {
                    // Long enough for bubblewrap to start the command on a loaded machine, so it has written before it's killed.
                    timeout: Duration::from_secs(5),
                    combine_output: true,
                    // The background process dies with the rest of the sandbox, or its open output would keep the run waiting.
                    ..command("echo started; sleep 600 & sleep 600")
                },
            )
            .await
            .unwrap();
        assert_eq!(finished.ending, Ending::TimedOut, "{finished:?}");
        assert_eq!(finished.stdout.head, b"started\n");
    }

    #[tokio::test]
    async fn fails_without_a_sandbox() {
        let dir = tempfile::tempdir().unwrap();
        let sandboxes = Sandboxes::new(dir.path().to_owned(), None);
        let error = sandboxes
            .run(&SessionId::from_bytes([1; 8]), command("true"))
            .await
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "this server has no sandbox to run commands in"
        );
    }

    #[test]
    fn fills_in_commit_identities() {
        let session = SessionId::from_bytes([1; 8]);
        let commits = Commits {
            name: "{agent} (fools-bar)".to_owned(),
            email: "bot+{agent}-{session}@example.com".to_owned(),
            trailers: vec![
                "Session: {session}".to_owned(),
                "Who: it's {agent}".to_owned(),
            ],
        };
        assert!(commits.check().is_ok());
        let env = commits.env("coder", &session).unwrap();
        let get = |name: &str| env.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str());
        assert_eq!(get("GIT_AUTHOR_NAME"), Some("coder (fools-bar)"));
        let email = format!("bot+coder-{session}@example.com");
        assert_eq!(get("GIT_COMMITTER_EMAIL"), Some(email.as_str()));
        assert_eq!(get("GIT_CONFIG_COUNT"), Some("2"));
        let command = format!(
            "git interpret-trailers --in-place --if-exists addIfDifferent --trailer 'Session: {session}' --trailer 'Who: it'\\''s coder'"
        );
        assert_eq!(get("GIT_CONFIG_VALUE_1"), Some(command.as_str()));
        assert_eq!(Commits::default().env("coder", &session).unwrap().len(), 4);
        for name in ["{user}", "{agent", "a}", "{{agent}}"] {
            let commits = Commits {
                trailers: vec![name.to_owned()],
                ..Commits::default()
            };
            assert!(commits.check().is_err(), "{name}");
        }
    }

    #[test]
    fn keeps_working_directories_in_the_workspace() {
        assert_eq!(relative_dir("").unwrap(), "");
        assert_eq!(relative_dir("/workspace/a/b/").unwrap(), "a/b");
        assert!(relative_dir("a/../../b").is_err());
    }
}
