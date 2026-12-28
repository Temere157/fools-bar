//! The tools agents can call, each built into the server: its definition as models are offered it, how it runs, and how its results are handed to the model.
//!
//! No tool acts on the machine the server runs on: a tool either reads the server's own documents or runs commands in the session's [sandbox](crate::sandbox).
//! How clients show a tool's calls is kept apart, in the tools crate both clients share, so a tool removed from here keeps its renderer there.

use fools_bar_protocol::schema::{Author, Index, MessageStatus, SessionStatus, ToolResult};
use fools_bar_protocol::{DocId, SessionId};
use std::time::Duration;

use fools_bar_tools::details::{Failure, ListSessions, SessionSummary, Shell, strip_escapes};
use futures::FutureExt;
use futures::future::BoxFuture;
use serde_json::{Value as Json, json};

use crate::provider::ToolSpec;
use crate::repositories::Repositories;
use crate::sandbox::{self, Ending, Finished, Sandboxes};
use crate::store::Store;

/// What a tool can reach while it runs.
pub struct Context<'a> {
    pub store: &'a Store,
    pub sandboxes: &'a Sandboxes,
    pub repositories: &'a Repositories,
    /// The session the call was made in.
    pub session: &'a SessionId,
    /// The agent that made it.
    pub agent: &'a Author,
}

pub trait Tool: Send + Sync + 'static {
    fn name(&self) -> &'static str;

    /// Prose telling the model when and how to use it.
    fn description(&self) -> &'static str;

    /// A JSON Schema for its arguments, an object.
    fn parameters(&self) -> Json;

    /// Whether running a call twice does no more than running it once, so a call a crash cut off can be run again.
    fn idempotent(&self) -> bool;

    /// Runs a call, returning its details, or why it failed.
    fn run<'a>(&'a self, cx: Context<'a>, arguments: Json) -> BoxFuture<'a, Result<Json, String>>;

    /// What the model is handed of a result's details, or `None` if they don't read as this tool's.
    fn for_model(&self, details: &Json) -> Option<String>;
}

const TOOLS: &[&dyn Tool] = &[&ListSessionsTool, &ShellTool];

/// The tool named `name`, if the server has one.
pub fn get(name: &str) -> Option<&'static dyn Tool> {
    TOOLS.iter().copied().find(|t| t.name() == name)
}

/// `tool` as a model is offered it.
pub fn spec(tool: &dyn Tool) -> ToolSpec {
    ToolSpec {
        name: tool.name().to_owned(),
        description: tool.description().to_owned(),
        parameters: tool.parameters(),
    }
}

/// The details of a call that failed before or instead of its tool running.
pub fn failure(error: impl Into<String>) -> Json {
    serde_json::to_value(Failure {
        error: error.into(),
    })
    .expect("a failure serializes")
}

impl Context<'_> {
    /// Runs `command` in the session's sandbox, first cloning in any of the session's repositories that aren't yet.
    ///
    /// A repository that can't be cloned is recorded in the session, and doesn't stop the command.
    /// The agent's commits are its own: git's author and committer are set from the sandbox's [templates](sandbox::Commits) for it, and its commits end with their trailers.
    async fn run(&self, mut command: sandbox::Command) -> anyhow::Result<Finished> {
        if let Err(e) = self
            .repositories
            .prepare(self.store, self.sandboxes, self.session)
            .await
        {
            tracing::warn!(
                "couldn't prepare session {}'s repositories: {e:#}",
                self.session
            );
        }
        let env = self
            .sandboxes
            .commits()
            .env(self.agent.label(), self.session)?;
        command.env.extend(env);
        self.sandboxes.run(self.session, command).await
    }
}

/// How much of a result the model is handed before the middle is cut out.
const LIMIT: usize = 32 * 1024;

/// What the model is handed of a result, rendered from its details by its tool, the same way every time.
///
/// A tool the server no longer has, or details its tool can't read, are handed over as JSON.
pub fn for_model(result: &ToolResult, status: MessageStatus) -> String {
    let text = if result.failed {
        let error = serde_json::from_value::<Failure>(result.details.clone())
            .map(|f| f.error)
            .unwrap_or_else(|_| result.details.to_string());
        format!("error: {error}")
    } else {
        get(&result.tool)
            .and_then(|tool| tool.for_model(&result.details))
            .unwrap_or_else(|| result.details.to_string())
    };
    let text = cut_middle(&text, LIMIT);
    if status == MessageStatus::Interrupted {
        format!(
            "{text}\n\n(The server stopped while this tool ran, so the result may be incomplete; it wasn't run again.)"
        )
    } else {
        text
    }
}

/// `text`, keeping its start and end if it's longer than `limit` bytes, with a note of how much was cut.
fn cut_middle(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    let half = limit / 2;
    let mut start = half;
    while !text.is_char_boundary(start) {
        start -= 1;
    }
    let mut end = text.len() - half;
    while !text.is_char_boundary(end) {
        end += 1;
    }
    format!(
        "{}\n\n[{} bytes cut]\n\n{}",
        &text[..start],
        end - start,
        &text[end..]
    )
}

struct ListSessionsTool;

impl Tool for ListSessionsTool {
    fn name(&self) -> &'static str {
        "list_sessions"
    }

    fn description(&self) -> &'static str {
        "Lists every session on this server, oldest first: its id, its title, whether the server is working on it, and which one is yours."
    }

    fn parameters(&self) -> Json {
        json!({ "type": "object", "properties": {} })
    }

    fn idempotent(&self) -> bool {
        true
    }

    fn run<'a>(&'a self, cx: Context<'a>, _arguments: Json) -> BoxFuture<'a, Result<Json, String>> {
        async move {
            let index = cx
                .store
                .get(&DocId::Index)
                .and_then(|index| Ok(index.read(Index::read)?))
                .map_err(|e| format!("couldn't read the index: {e:#}"))?;
            let details = ListSessions {
                sessions: index
                    .sessions
                    .into_iter()
                    .map(|entry| SessionSummary {
                        current: &entry.id == cx.session,
                        id: entry.id.as_str().to_owned(),
                        title: entry.title,
                        status: match entry.status {
                            SessionStatus::Idle => "idle",
                            SessionStatus::Running => "running",
                        }
                        .to_owned(),
                    })
                    .collect(),
            };
            Ok(serde_json::to_value(details).expect("details serialize"))
        }
        .boxed()
    }

    fn for_model(&self, details: &Json) -> Option<String> {
        let details: ListSessions = serde_json::from_value(details.clone()).ok()?;
        if details.sessions.is_empty() {
            return Some("There are no sessions.".to_owned());
        }
        let lines: Vec<String> = details
            .sessions
            .iter()
            .map(|s| {
                let mine = if s.current { ", this session" } else { "" };
                format!("- {}: {} ({}{mine})", s.id, s.title, s.status)
            })
            .collect();
        Some(lines.join("\n"))
    }
}

/// How long `shell` lets a command run before killing it.
const SHELL_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// How much of a command's output `shell` keeps in its result, which clients show in full; the model is handed less.
const SHELL_OUTPUT: usize = 256 * 1024;

struct ShellTool;

impl Tool for ShellTool {
    fn name(&self) -> &'static str {
        "shell"
    }

    fn description(&self) -> &'static str {
        "Runs a command line with `bash -c` in your sandbox, starting in the workspace, and returns its output, standard output and standard error interleaved, and how it ended. \
        The workspace, /workspace, is yours to work in, and is kept between commands; nothing else is, so each command starts from the workspace with a fresh shell and an empty /tmp. \
        There is no network access, and commands are killed after ten minutes."
    }

    fn parameters(&self) -> Json {
        json!({
            "type": "object",
            "properties": {
                "command": { "type": "string", "description": "The command line to run." },
            },
            "required": ["command"],
        })
    }

    fn idempotent(&self) -> bool {
        false
    }

    fn run<'a>(&'a self, cx: Context<'a>, arguments: Json) -> BoxFuture<'a, Result<Json, String>> {
        async move {
            let Some(command) = arguments.get("command").and_then(Json::as_str) else {
                return Err("`command` must be a string".to_owned());
            };
            let finished = cx
                .run(sandbox::Command {
                    args: vec!["bash".to_owned(), "-c".to_owned(), command.to_owned()],
                    dir: String::new(),
                    env: Vec::new(),
                    stdin: Vec::new(),
                    timeout: SHELL_TIMEOUT,
                    combine_output: true,
                    limit: SHELL_OUTPUT,
                })
                .await
                .map_err(|e| format!("{e:#}"))?;
            let (exit_code, signal, timed_out) = match finished.ending {
                Ending::Exited(code) => (Some(code), None, false),
                Ending::Killed { signal } => (None, Some(signal), false),
                Ending::TimedOut => (None, None, true),
            };
            let details = Shell {
                command: command.to_owned(),
                output: finished.stdout.lossy(),
                exit_code,
                signal,
                timed_out,
            };
            Ok(serde_json::to_value(details).expect("details serialize"))
        }
        .boxed()
    }

    fn for_model(&self, details: &Json) -> Option<String> {
        let details: Shell = serde_json::from_value(details.clone()).ok()?;
        let mut text = strip_escapes(&details.output);
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        match details.trouble() {
            None if text.is_empty() => text.push_str("(no output)"),
            None => {}
            Some(trouble) if details.timed_out => {
                text.push_str(&format!(
                    "({trouble} after {} minutes)",
                    SHELL_TIMEOUT.as_secs() / 60
                ));
            }
            Some(trouble) => text.push_str(&format!("({trouble})")),
        }
        Some(text.trim_end().to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cuts_the_middle_of_long_results() {
        let text = format!("{}{}", "a".repeat(10), "b".repeat(10));
        assert_eq!(cut_middle(&text, 8), "aaaa\n\n[12 bytes cut]\n\nbbbb");
        assert_eq!(cut_middle("short", 8), "short");
    }

    #[test]
    fn hands_over_unknown_tools_as_json() {
        let result = ToolResult {
            call: "c".to_owned(),
            tool: "gone".to_owned(),
            details: json!({ "a": 1 }),
            failed: false,
        };
        assert_eq!(for_model(&result, MessageStatus::Complete), r#"{"a":1}"#);
    }
}
