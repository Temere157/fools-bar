//! The tools agents can call, each built into the server: its definition as models are offered it, how it runs, and how its results are handed to the model.
//!
//! No tool acts on the machine the server runs on; the first tools only read the server's own documents.
//! How clients show a tool's calls is kept apart, in the tools crate both clients share, so a tool removed from here keeps its renderer there.

use fools_bar_protocol::schema::{Index, MessageStatus, SessionStatus, ToolResult};
use fools_bar_protocol::{DocId, SessionId};
use fools_bar_tools::details::{Failure, ListSessions, SessionSummary};
use futures::FutureExt;
use futures::future::BoxFuture;
use serde_json::{Value as Json, json};

use crate::provider::ToolSpec;
use crate::store::Store;

/// What a tool can reach while it runs.
pub struct Context<'a> {
    pub store: &'a Store,
    /// The session the call was made in.
    pub session: &'a SessionId,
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

const TOOLS: &[&dyn Tool] = &[&ListSessionsTool];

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
