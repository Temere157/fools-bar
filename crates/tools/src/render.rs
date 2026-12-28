//! Rendering a call and its result, by the tool's own renderer if there is one, and the generic one otherwise.

use fools_bar_protocol::schema::{MessageStatus, ToolCall, ToolResult};
use serde_json::Value as Json;

use crate::details::{Failure, ListSessions, Shell, strip_escapes};
use crate::styled::{Line, Span, Style, bold, span};

/// Where a call has got to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// The model is still writing the call.
    Writing,
    /// The call is written but its tool hasn't started.
    Waiting,
    Running,
    Complete,
    /// The server stopped while the tool ran, and didn't run it again.
    Interrupted,
}

impl State {
    /// Where a call has got to, given whether the reply making it is still streaming and its result's message, if it has one.
    pub fn of(reply: MessageStatus, result: Option<MessageStatus>) -> Self {
        match (reply, result) {
            (_, Some(MessageStatus::Streaming)) => State::Running,
            (_, Some(MessageStatus::Complete)) => State::Complete,
            (_, Some(MessageStatus::Interrupted)) => State::Interrupted,
            (MessageStatus::Streaming, None) => State::Writing,
            (_, None) => State::Waiting,
        }
    }
}

/// A tool's own way of showing its calls and results.
trait Renderer: Sync {
    /// The line heading a call, from its arguments, which are `None` while the model is still writing them.
    fn call(&self, arguments: Option<&Json>) -> Line;

    /// The result's lines, folded to a summary or unfolded, or `None` if the details don't read as this tool's, for the generic renderer to show instead.
    ///
    /// It's only asked about results that didn't fail and have started, and `details` may be partial while the tool runs.
    fn result(&self, details: &Json, state: State, expanded: bool) -> Option<Vec<Line>>;
}

/// The renderer for calls to `tool`, by the name the call gives.
///
/// This lists every tool there has been a renderer for, including any the server no longer offers, so old sessions still show their calls.
fn renderer(tool: &str) -> Option<&'static dyn Renderer> {
    match tool {
        "list_sessions" => Some(&ListSessionsRenderer),
        "shell" => Some(&ShellRenderer),
        _ => None,
    }
}

/// Renders a call and its result, if it has one, as lines: a heading for the call, then the result, folded to a summary or unfolded.
pub fn render(
    call: &ToolCall,
    result: Option<&ToolResult>,
    state: State,
    expanded: bool,
) -> Vec<Line> {
    let own = renderer(&call.name);
    let arguments = match state {
        State::Writing => None,
        _ => call.parsed_arguments(),
    };
    let mut lines = vec![match own {
        Some(own) => own.call(arguments.as_ref()),
        None => generic_call(call, arguments.as_ref(), expanded),
    }];
    let Some(result) = result else {
        if state == State::Waiting {
            lines.push(vec![span(Style::Warning, "⋮ waiting…")]);
        }
        return lines;
    };
    if result.failed {
        let error = serde_json::from_value::<Failure>(result.details.clone())
            .ok()
            .filter(|f| !f.error.is_empty())
            .map_or_else(|| compact(&result.details), |f| f.error);
        lines.push(vec![span(Style::Error, format!("failed: {error}"))]);
        return lines;
    }
    let body = own
        .and_then(|own| own.result(&result.details, state, expanded))
        .unwrap_or_else(|| generic_result(&result.details, state, expanded));
    lines.extend(body);
    if state == State::Interrupted {
        lines.push(vec![span(
            Style::Warning,
            "interrupted: the server stopped while it ran",
        )]);
    }
    lines
}

/// How long a value shown on one line can get before it's cut.
const ONE_LINE: usize = 80;

fn generic_call(call: &ToolCall, arguments: Option<&Json>, expanded: bool) -> Line {
    let mut line = vec![bold(Style::Title, call.name.clone())];
    let arguments = match arguments {
        Some(Json::Object(map)) if map.is_empty() => None,
        Some(arguments) if !expanded => Some(cut(&compact(arguments))),
        Some(arguments) => Some(compact(arguments)),
        None if call.arguments.is_empty() => None,
        None => Some(cut(&call.arguments)),
    };
    if let Some(arguments) = arguments {
        line.push(span(Style::Plain, " "));
        line.push(span(Style::Muted, arguments));
    }
    line
}

fn generic_result(details: &Json, state: State, expanded: bool) -> Vec<Line> {
    if state == State::Running && details.is_null() {
        return vec![vec![span(Style::Warning, "⋮ running…")]];
    }
    if details.is_null() {
        return Vec::new();
    }
    if !expanded {
        return vec![vec![span(Style::Dim, cut(&compact(details)))]];
    }
    serde_json::to_string_pretty(details)
        .unwrap_or_default()
        .lines()
        .map(|line| vec![span(Style::Plain, line.to_owned())])
        .collect()
}

fn compact(json: &Json) -> String {
    serde_json::to_string(json).unwrap_or_default()
}

fn cut(text: &str) -> String {
    match text.char_indices().nth(ONE_LINE) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_owned(),
    }
}

struct ListSessionsRenderer;

impl Renderer for ListSessionsRenderer {
    fn call(&self, _arguments: Option<&Json>) -> Line {
        vec![bold(Style::Title, "list sessions")]
    }

    fn result(&self, details: &Json, state: State, expanded: bool) -> Option<Vec<Line>> {
        if state == State::Running && details.is_null() {
            return Some(vec![vec![span(Style::Warning, "⋮ listing…")]]);
        }
        let details: ListSessions = serde_json::from_value(details.clone()).ok()?;
        let running = details
            .sessions
            .iter()
            .filter(|s| s.status == "running")
            .count();
        let mut summary = vec![span(
            Style::Muted,
            match details.sessions.len() {
                1 => "1 session".to_owned(),
                n => format!("{n} sessions"),
            },
        )];
        if running > 0 {
            summary.push(span(Style::Muted, " · "));
            summary.push(span(Style::Success, format!("{running} running")));
        }
        let mut lines = vec![summary];
        if expanded {
            lines.extend(details.sessions.iter().map(|session| {
                let mut line: Vec<Span> = vec![
                    if session.status == "running" {
                        span(Style::Success, "● ")
                    } else {
                        span(Style::Plain, "  ")
                    },
                    span(Style::Plain, session.title.clone()),
                    span(Style::Dim, format!(" {}", short_id(&session.id))),
                ];
                if session.current {
                    line.push(span(Style::Accent, " (this session)"));
                }
                line
            }));
        }
        Some(lines)
    }
}

struct ShellRenderer;

impl Renderer for ShellRenderer {
    fn call(&self, arguments: Option<&Json>) -> Line {
        let mut line = vec![bold(Style::Title, "$")];
        if let Some(command) = arguments.and_then(|a| a.get("command")?.as_str()) {
            line.push(span(Style::Plain, " "));
            line.push(span(Style::Accent, command.to_owned()));
        }
        line
    }

    fn result(&self, details: &Json, state: State, expanded: bool) -> Option<Vec<Line>> {
        if state == State::Running && details.is_null() {
            return Some(vec![vec![span(Style::Warning, "⋮ running…")]]);
        }
        let details: Shell = serde_json::from_value(details.clone()).ok()?;
        let output = strip_escapes(&details.output);
        let output: Vec<&str> = output.lines().collect();
        let mut summary = vec![match details.trouble() {
            None => span(Style::Success, "done"),
            Some(trouble) => span(Style::Error, trouble),
        }];
        summary.push(span(
            Style::Muted,
            match output.len() {
                0 => " · no output".to_owned(),
                1 => " · 1 line".to_owned(),
                n => format!(" · {n} lines"),
            },
        ));
        let mut lines = vec![summary];
        if expanded {
            lines.extend(
                output
                    .iter()
                    .map(|line| vec![span(Style::Plain, (*line).to_owned())]),
            );
        }
        Some(lines)
    }
}

/// The start of a session's id, enough to tell sessions apart at a glance.
fn short_id(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn call(name: &str, arguments: &str) -> ToolCall {
        ToolCall {
            id: "c1".to_owned(),
            name: name.to_owned(),
            arguments: arguments.to_owned(),
        }
    }

    fn text(lines: &[Line]) -> Vec<String> {
        lines
            .iter()
            .map(|line| line.iter().map(|s| s.text.as_str()).collect())
            .collect()
    }

    #[test]
    fn renders_unknown_tools_generically() {
        let result = ToolResult {
            call: "c1".to_owned(),
            tool: "gone".to_owned(),
            details: json!({ "found": 2 }),
            failed: false,
        };
        let call = call("gone", r#"{"query": "x"}"#);
        assert_eq!(
            text(&render(&call, Some(&result), State::Complete, false)),
            [r#"gone {"query":"x"}"#, r#"{"found":2}"#]
        );
        assert_eq!(
            text(&render(&call, Some(&result), State::Complete, true)),
            [r#"gone {"query":"x"}"#, "{", r#"  "found": 2"#, "}"]
        );
    }

    #[test]
    fn falls_back_when_details_dont_read() {
        let result = ToolResult {
            call: "c1".to_owned(),
            tool: "list_sessions".to_owned(),
            details: json!({ "sessions": 3 }),
            failed: false,
        };
        assert_eq!(
            text(&render(
                &call("list_sessions", ""),
                Some(&result),
                State::Complete,
                false
            )),
            ["list sessions", r#"{"sessions":3}"#]
        );
    }

    #[test]
    fn shows_failures() {
        let result = ToolResult {
            call: "c1".to_owned(),
            tool: "nope".to_owned(),
            details: json!({ "error": "there's no tool named nope" }),
            failed: true,
        };
        assert_eq!(
            text(&render(
                &call("nope", "{}"),
                Some(&result),
                State::Complete,
                false
            )),
            ["nope", "failed: there's no tool named nope"]
        );
    }

    #[test]
    fn renders_shell_commands() {
        let result = ToolResult {
            call: "c1".to_owned(),
            tool: "shell".to_owned(),
            details: json!({ "command": "ls", "output": "\u{1b}[34ma\u{1b}[0m\nb\n", "exit_code": 2 }),
            failed: false,
        };
        let call = call("shell", r#"{"command": "ls"}"#);
        assert_eq!(
            text(&render(&call, Some(&result), State::Complete, false)),
            ["$ ls", "exit status 2 · 2 lines"]
        );
        assert_eq!(
            text(&render(&call, Some(&result), State::Complete, true)),
            ["$ ls", "exit status 2 · 2 lines", "a", "b"]
        );
    }
}
