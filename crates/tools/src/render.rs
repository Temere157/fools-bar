//! Rendering a call and its result, by the tool's own renderer if there is one, and the generic one otherwise.

use fools_bar_protocol::SessionId;
use fools_bar_protocol::schema::{MessageStatus, ToolCall, ToolResult, export_patch_path};
use serde_json::Value as Json;

use crate::details::{
    Commit, CreateSession, Download, Export, Failure, Fetch, Import, ListSessions, McpCall, React,
    ReadMessage, ReadSession, Reminder, RequestAccess, SendMessage, Shell, mcp_name,
    short_duration, size, strip_escapes,
};
use crate::styled::{Line, Span, Style, bold, link, page, span};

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
    /// The lines heading a call, from its arguments, which are `None` while the model is still writing them, folded to one line or unfolded.
    fn call(&self, arguments: Option<&Json>, expanded: bool) -> Vec<Line>;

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
        "create_session" => Some(&CreateSessionRenderer),
        "download" => Some(&DownloadRenderer),
        "export" => Some(&ExportRenderer),
        "fetch" => Some(&FetchRenderer),
        "import" => Some(&ImportRenderer),
        "list_sessions" => Some(&ListSessionsRenderer),
        "react" => Some(&ReactRenderer),
        "read_session" => Some(&ReadSessionRenderer),
        "remind_at" => Some(&ReminderRenderer {
            argument: "time",
            prefix: " at ",
        }),
        "remind_in" => Some(&ReminderRenderer {
            argument: "after",
            prefix: " in ",
        }),
        "request_access" => Some(&RequestAccessRenderer),
        "send_message" => Some(&SendMessageRenderer),
        "shell" => Some(&ShellRenderer),
        _ => None,
    }
}

/// The tools whose calls clients don't show, as what they do shows elsewhere: `react`'s reaction shows on the message it's on.
const HIDDEN: &[&str] = &["react"];

/// Whether clients show `call` with the reply that made it.
///
/// A reply with nothing else to show, no text, reasoning or shown calls, isn't shown at all.
pub fn shows(call: &ToolCall) -> bool {
    !HIDDEN.contains(&call.name.as_str())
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
    // Every MCP server's tools share one renderer, which needs the tool's name, as no other renderer does.
    let mcp = own.is_none().then(|| mcp_name(&call.name)).flatten();
    let mut lines = match (own, mcp) {
        (Some(own), _) => own.call(arguments.as_ref(), expanded),
        (None, Some((server, tool))) => {
            vec![mcp_call(server, tool, call, arguments.as_ref(), expanded)]
        }
        (None, None) => vec![generic_call(call, arguments.as_ref(), expanded)],
    };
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
    let body = match (own, mcp) {
        (Some(own), _) => own.result(&result.details, state, expanded),
        (None, Some(_)) => mcp_result(&result.details, state, expanded),
        (None, None) => None,
    }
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
    push_arguments(&mut line, call, arguments, expanded);
    line
}

/// A call's arguments after its heading, on one line, cut to fit when folded.
fn push_arguments(line: &mut Line, call: &ToolCall, arguments: Option<&Json>, expanded: bool) {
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
}

/// An MCP server's tool, named with its server, and its arguments as the generic renderer shows them.
fn mcp_call(
    server: &str,
    tool: &str,
    call: &ToolCall,
    arguments: Option<&Json>,
    expanded: bool,
) -> Line {
    let mut line = vec![
        bold(Style::Title, tool.to_owned()),
        span(Style::Dim, format!(" · {server}")),
    ];
    push_arguments(&mut line, call, arguments, expanded);
    line
}

/// What an MCP server's tool returned: folded, its first line and how many it has, and unfolded, all of it.
fn mcp_result(details: &Json, state: State, expanded: bool) -> Option<Vec<Line>> {
    if state == State::Running && details.is_null() {
        return Some(vec![vec![span(Style::Warning, "⋮ calling…")]]);
    }
    let details: McpCall = serde_json::from_value(details.clone()).ok()?;
    let text = details.text();
    let text = text.trim();
    let count = text.lines().count();
    let mut summary = vec![span(Style::Success, "done")];
    summary.push(span(
        Style::Muted,
        match count {
            0 => " · nothing returned".to_owned(),
            1 => " · 1 line".to_owned(),
            n => format!(" · {n} lines"),
        },
    ));
    if !expanded && count > 0 {
        summary.push(span(Style::Plain, " "));
        summary.push(span(Style::Dim, first_line(text)));
    }
    let mut lines = vec![summary];
    if expanded {
        lines.extend(
            text.lines()
                .map(|line| vec![span(Style::Plain, line.to_owned())]),
        );
    }
    Some(lines)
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
    fn call(&self, _arguments: Option<&Json>, _expanded: bool) -> Vec<Line> {
        vec![vec![bold(Style::Title, "list sessions")]]
    }

    fn result(&self, details: &Json, state: State, expanded: bool) -> Option<Vec<Line>> {
        if state == State::Running && details.is_null() {
            return Some(vec![vec![span(Style::Warning, "⋮ listing…")]]);
        }
        let details: ListSessions = serde_json::from_value(details.clone()).ok()?;
        let running = details
            .sessions
            .iter()
            // Anything but idle is the server working on it: queued, running tools or writing a reply.
            .filter(|s| s.status != "idle")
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
                    if session.status != "idle" {
                        span(Style::Success, "● ")
                    } else {
                        span(Style::Plain, "  ")
                    },
                    span(Style::Plain, session.title.clone()),
                    span(Style::Dim, format!(" {}", short_id(&session.id))),
                ];
                if session.archived {
                    line.push(span(Style::Muted, " · archived"));
                }
                if !session.agents.is_empty() {
                    line.push(span(
                        Style::Muted,
                        format!(" · {}", session.agents.join(", ")),
                    ));
                }
                if session.current {
                    line.push(span(Style::Accent, " (this session)"));
                }
                line
            }));
        }
        Some(lines)
    }
}

/// The start of a session's id named in a call's arguments, if there is one.
fn session_argument(arguments: Option<&Json>) -> Option<String> {
    arguments
        .and_then(|a| a.get("session")?.as_str())
        .map(|session| short_id(session).to_owned())
}

/// A session as a result names it, by its title linking to it and the start of its id.
fn session_spans(title: &str, id: &str) -> Vec<Span> {
    // The title links to the session, or the id does if there's no title.
    let mut spans = Vec::new();
    if !title.is_empty() {
        spans.push(link(Style::Accent, title.to_owned(), id.to_owned()));
        spans.push(span(Style::Plain, " "));
        spans.push(span(Style::Dim, short_id(id).to_owned()));
    } else {
        spans.push(link(Style::Dim, short_id(id).to_owned(), id.to_owned()));
    }
    spans
}

/// `text`'s first line, cut to fit on one, marked as cut if anything follows it.
fn first_line(text: &str) -> String {
    let mut lines = text.trim().lines();
    let first = lines.next().unwrap_or_default();
    if lines.next().is_some() && first.chars().count() < ONE_LINE {
        format!("{first}…")
    } else {
        cut(first)
    }
}

struct ReadSessionRenderer;

impl ReadSessionRenderer {
    /// Who wrote a message read from `session`: its own agents by their ids, and others by theirs and the start of their session's.
    fn who(session: &str, message: &ReadMessage) -> String {
        match (message.from.as_str(), &message.name) {
            ("agent", Some(name)) => match name.split_once(':') {
                Some((from, agent)) if from == session => agent.to_owned(),
                Some((from, agent)) => format!("{agent} in {}", short_id(from)),
                None => name.clone(),
            },
            ("user", _) => "user".to_owned(),
            ("system", _) => "system".to_owned(),
            (from, _) => from.to_owned(),
        }
    }
}

impl Renderer for ReadSessionRenderer {
    fn call(&self, arguments: Option<&Json>, _expanded: bool) -> Vec<Line> {
        let mut line = vec![bold(Style::Title, "read")];
        if let Some(session) = session_argument(arguments) {
            line.push(span(Style::Plain, " "));
            line.push(span(Style::Accent, session));
        }
        if let Some(before) = arguments.and_then(|a| a.get("before")?.as_str()) {
            line.push(span(Style::Muted, format!(" before {before}")));
        }
        vec![line]
    }

    fn result(&self, details: &Json, state: State, expanded: bool) -> Option<Vec<Line>> {
        if state == State::Running && details.is_null() {
            return Some(vec![vec![span(Style::Warning, "⋮ reading…")]]);
        }
        let details: ReadSession = serde_json::from_value(details.clone()).ok()?;
        let mut summary = session_spans(&details.title, &details.session);
        summary.push(span(
            Style::Muted,
            match details.messages.len() {
                0 => " · no messages".to_owned(),
                1 => " · 1 message".to_owned(),
                n => format!(" · {n} messages"),
            },
        ));
        if details.earlier {
            summary.push(span(Style::Muted, ", more before"));
        }
        let mut lines = vec![summary];
        if !expanded {
            if let Some(last) = details.messages.last() {
                lines.push(vec![
                    bold(
                        Style::Plain,
                        format!("{} ", Self::who(&details.session, last)),
                    ),
                    span(Style::Dim, first_line(&last.text)),
                ]);
            }
            return Some(lines);
        }
        for message in &details.messages {
            let who = bold(Style::Plain, Self::who(&details.session, message));
            lines.push(vec![who]);
            lines.extend(
                message
                    .text
                    .lines()
                    .map(|line| vec![span(Style::Plain, format!("  {line}"))]),
            );
        }
        Some(lines)
    }
}

struct SendMessageRenderer;

impl Renderer for SendMessageRenderer {
    fn call(&self, arguments: Option<&Json>, _expanded: bool) -> Vec<Line> {
        let mut line = vec![bold(Style::Title, "message")];
        let agent = arguments.and_then(|a| a.get("agent")?.as_str());
        if let Some(session) = session_argument(arguments) {
            line.push(span(Style::Muted, " → "));
            if let Some(agent) = agent {
                line.push(span(Style::Plain, format!("{agent} in ")));
            }
            line.push(span(Style::Accent, session));
        }
        vec![line]
    }

    fn result(&self, details: &Json, state: State, expanded: bool) -> Option<Vec<Line>> {
        if state == State::Running && details.is_null() {
            return Some(vec![vec![span(Style::Warning, "⋮ sending…")]]);
        }
        let details: SendMessage = serde_json::from_value(details.clone()).ok()?;
        let mut summary = vec![span(Style::Success, "sent"), span(Style::Muted, " to ")];
        if let Some(agent) = &details.agent {
            summary.push(span(Style::Plain, format!("{agent} in ")));
        }
        summary.extend(session_spans(&details.title, &details.session));
        if details.archived {
            summary.push(span(Style::Warning, " · archived"));
        }
        let mut lines = vec![summary];
        if expanded {
            lines.extend(
                strip_escapes(&details.text)
                    .lines()
                    .map(|line| vec![span(Style::Plain, line.to_owned())]),
            );
        } else if !details.text.is_empty() {
            lines.push(vec![span(Style::Dim, first_line(&details.text))]);
        }
        Some(lines)
    }
}

struct ReactRenderer;

impl Renderer for ReactRenderer {
    fn call(&self, arguments: Option<&Json>, _expanded: bool) -> Vec<Line> {
        let mut line = vec![bold(Style::Title, "react")];
        let removing = arguments.and_then(|a| a.get("remove")?.as_bool()) == Some(true);
        if let Some(emoji) = arguments.and_then(|a| a.get("emoji")?.as_str()) {
            let shown = fools_bar_protocol::schema::emoji(emoji).unwrap_or(emoji);
            line.push(span(Style::Plain, format!(" {shown}")));
        }
        if removing {
            line.push(span(Style::Muted, " (remove)"));
        }
        vec![line]
    }

    fn result(&self, details: &Json, _state: State, _expanded: bool) -> Option<Vec<Line>> {
        let details: React = serde_json::from_value(details.clone()).ok()?;
        let did = if details.removed {
            "took off"
        } else {
            "reacted"
        };
        let mut line = vec![
            span(Style::Success, did),
            span(Style::Plain, format!(" {}", details.emoji)),
            span(Style::Muted, " on "),
            span(Style::Accent, details.author),
        ];
        if !details.excerpt.is_empty() {
            line.push(span(Style::Dim, format!(": {}", details.excerpt)));
        }
        Some(vec![line])
    }
}

/// `remind_at` and `remind_in`, which differ only in the argument saying when the reminder is due.
struct ReminderRenderer {
    argument: &'static str,
    /// What goes between the tool's heading and that argument.
    prefix: &'static str,
}

impl Renderer for ReminderRenderer {
    fn call(&self, arguments: Option<&Json>, _expanded: bool) -> Vec<Line> {
        let mut line = vec![bold(Style::Title, "remind")];
        if let Some(when) = arguments.and_then(|a| a.get(self.argument)) {
            let when = when
                .as_str()
                .map_or_else(|| when.to_string(), str::to_owned);
            line.push(span(Style::Muted, self.prefix));
            line.push(span(Style::Accent, when));
        }
        vec![line]
    }

    fn result(&self, details: &Json, state: State, expanded: bool) -> Option<Vec<Line>> {
        if state == State::Running && details.is_null() {
            return Some(vec![vec![span(Style::Warning, "⋮ setting…")]]);
        }
        let details: Reminder = serde_json::from_value(details.clone()).ok()?;
        let mut lines = vec![vec![
            span(Style::Success, "set"),
            span(Style::Muted, " for "),
            span(Style::Plain, details.local.unwrap_or(details.due)),
            span(
                Style::Muted,
                format!(" (set {} ahead)", short_duration(details.after)),
            ),
        ]];
        if expanded {
            lines.extend(
                details
                    .note
                    .lines()
                    .map(|line| vec![span(Style::Plain, line.to_owned())]),
            );
        } else if !details.note.is_empty() {
            lines.push(vec![span(Style::Dim, first_line(&details.note))]);
        }
        Some(lines)
    }
}

struct CreateSessionRenderer;

impl Renderer for CreateSessionRenderer {
    fn call(&self, arguments: Option<&Json>, _expanded: bool) -> Vec<Line> {
        let mut line = vec![bold(Style::Title, "create session")];
        if let Some(title) = arguments.and_then(|a| a.get("title")?.as_str()) {
            line.push(span(Style::Plain, " "));
            line.push(span(Style::Accent, title.to_owned()));
        }
        vec![line]
    }

    fn result(&self, details: &Json, state: State, expanded: bool) -> Option<Vec<Line>> {
        if state == State::Running && details.is_null() {
            return Some(vec![vec![span(Style::Warning, "⋮ creating…")]]);
        }
        let details: CreateSession = serde_json::from_value(details.clone()).ok()?;
        let mut summary = vec![span(Style::Success, "created ")];
        summary.extend(session_spans(&details.title, &details.id));
        if !details.agents.is_empty() {
            summary.push(span(
                Style::Muted,
                format!(" · {}", details.agents.join(", ")),
            ));
        }
        match details.repositories.len() {
            0 => {}
            1 => summary.push(span(Style::Muted, " · 1 repository")),
            n => summary.push(span(Style::Muted, format!(" · {n} repositories"))),
        }
        let mut lines = vec![summary];
        if expanded {
            lines.extend(
                details
                    .repositories
                    .iter()
                    .map(|url| vec![span(Style::Plain, url.clone())]),
            );
        }
        Some(lines)
    }
}

struct ShellRenderer;

impl Renderer for ShellRenderer {
    /// The command, only its first line folded, cut to fit, since a long one such as a heredoc would otherwise push the conversation out of view.
    fn call(&self, arguments: Option<&Json>, expanded: bool) -> Vec<Line> {
        let mut line = vec![bold(Style::Title, "$")];
        let Some(command) = arguments.and_then(|a| a.get("command")?.as_str()) else {
            return vec![line];
        };
        // Blank lines around the command would only show as empty rows unfolded, which the folded count leaves out.
        let command = command.trim();
        let mut lines = command.lines();
        line.push(span(Style::Plain, " "));
        if expanded {
            line.push(span(
                Style::Accent,
                lines.next().unwrap_or_default().to_owned(),
            ));
            let mut all = vec![line];
            all.extend(
                lines.map(|l| vec![span(Style::Plain, "  "), span(Style::Accent, l.to_owned())]),
            );
            return all;
        }
        line.push(span(Style::Accent, first_line(command)));
        match command.lines().count() {
            0 | 1 => {}
            2 => line.push(span(Style::Muted, " (+1 line)")),
            n => line.push(span(Style::Muted, format!(" (+{} lines)", n - 1))),
        }
        vec![line]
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

struct FetchRenderer;

impl Renderer for FetchRenderer {
    /// The URL, followed by what the call asks of it beyond reading it from the start.
    fn call(&self, arguments: Option<&Json>, _expanded: bool) -> Vec<Line> {
        let mut line = vec![bold(Style::Title, "fetch")];
        let Some(arguments) = arguments else {
            return vec![line];
        };
        if let Some(url) = arguments.get("url").and_then(Json::as_str) {
            line.push(span(Style::Plain, " "));
            line.push(span(Style::Accent, url.to_owned()));
        }
        let mut flags = Vec::new();
        if let Some(pattern) = arguments.get("pattern").and_then(Json::as_str) {
            flags.push(format!("/{pattern}/"));
        }
        match (
            arguments.get("offset").and_then(Json::as_u64),
            arguments.get("limit").and_then(Json::as_u64),
        ) {
            (Some(offset), Some(limit)) => flags.push(format!("lines {offset}+{limit}")),
            (Some(offset), None) => flags.push(format!("from line {offset}")),
            (None, Some(limit)) => flags.push(format!("{limit} lines")),
            (None, None) => {}
        }
        for flag in ["raw", "refresh"] {
            if arguments.get(flag).and_then(Json::as_bool) == Some(true) {
                flags.push(flag.to_owned());
            }
        }
        if !flags.is_empty() {
            line.push(span(Style::Muted, format!(" ({})", flags.join(", "))));
        }
        vec![line]
    }

    fn result(&self, details: &Json, state: State, expanded: bool) -> Option<Vec<Line>> {
        if state == State::Running && details.is_null() {
            return Some(vec![vec![span(Style::Warning, "⋮ fetching…")]]);
        }
        let details: Fetch = serde_json::from_value(details.clone()).ok()?;
        let mut summary = fetched_spans(
            details.status,
            &details.content_type,
            details.bytes,
            details.cached,
        );
        let read = if details.form == "binary" {
            "not text".to_owned()
        } else if details.pattern.is_some() {
            match details.matches {
                1 => "1 match".to_owned(),
                n => format!("{n} matches"),
            }
        } else if details.first == 0 {
            format!("nothing past line {}", details.lines)
        } else if details.first == 1 && details.last == details.lines {
            match details.lines {
                1 => "1 line".to_owned(),
                n => format!("{n} lines"),
            }
        } else {
            format!(
                "lines {} to {} of {}",
                details.first, details.last, details.lines
            )
        };
        summary.insert(1, span(Style::Muted, format!(" · {read}")));
        let mut lines = vec![summary];
        if let Some(title) = &details.title {
            lines.push(vec![span(Style::Plain, strip_escapes(title))]);
        }
        if expanded {
            if !details.final_url.is_empty() && details.final_url != details.url {
                lines.push(vec![
                    span(Style::Muted, "redirected to "),
                    span(Style::Accent, details.final_url.clone()),
                ]);
            }
            lines.extend(
                details
                    .text
                    .lines()
                    .map(|line| vec![span(Style::Plain, line.to_owned())]),
            );
        }
        Some(lines)
    }
}

/// The spans summing up a fetch: its status, coloured by what it says, then what was fetched and whether it came from the cache.
fn fetched_spans(status: u16, content_type: &str, bytes: u64, cached: bool) -> Vec<Span> {
    let style = match status {
        200..=299 => Style::Success,
        300..=399 => Style::Warning,
        _ => Style::Error,
    };
    let mut what = String::new();
    let essence = content_type.split(';').next().unwrap_or_default().trim();
    if !essence.is_empty() {
        what.push_str(&format!(" · {essence}"));
    }
    what.push_str(&format!(" · {}", size(bytes)));
    if cached {
        what.push_str(" · cached");
    }
    vec![span(style, status.to_string()), span(Style::Muted, what)]
}

struct DownloadRenderer;

impl Renderer for DownloadRenderer {
    fn call(&self, arguments: Option<&Json>, _expanded: bool) -> Vec<Line> {
        let mut line = vec![bold(Style::Title, "download")];
        let Some(arguments) = arguments else {
            return vec![line];
        };
        if let Some(url) = arguments.get("url").and_then(Json::as_str) {
            line.push(span(Style::Plain, " "));
            line.push(span(Style::Accent, url.to_owned()));
        }
        if let Some(path) = arguments.get("path").and_then(Json::as_str) {
            line.push(span(Style::Muted, " to "));
            line.push(span(Style::Accent, path.to_owned()));
        }
        if arguments.get("refresh").and_then(Json::as_bool) == Some(true) {
            line.push(span(Style::Muted, " (refresh)"));
        }
        vec![line]
    }

    fn result(&self, details: &Json, state: State, expanded: bool) -> Option<Vec<Line>> {
        if state == State::Running && details.is_null() {
            return Some(vec![vec![span(Style::Warning, "⋮ downloading…")]]);
        }
        let details: Download = serde_json::from_value(details.clone()).ok()?;
        let mut summary = fetched_spans(
            details.status,
            &details.content_type,
            details.bytes,
            details.cached,
        );
        summary.push(span(Style::Muted, " · written to "));
        summary.push(span(Style::Plain, details.path.clone()));
        let mut lines = vec![summary];
        if expanded && !details.final_url.is_empty() && details.final_url != details.url {
            lines.push(vec![
                span(Style::Muted, "redirected to "),
                span(Style::Accent, details.final_url.clone()),
            ]);
        }
        Some(lines)
    }
}

struct RequestAccessRenderer;

impl Renderer for RequestAccessRenderer {
    /// The hosts asked for, then why, unfolded.
    fn call(&self, arguments: Option<&Json>, expanded: bool) -> Vec<Line> {
        let mut line = vec![bold(Style::Title, "request access")];
        let Some(arguments) = arguments else {
            return vec![line];
        };
        let hosts: Vec<&str> = arguments
            .get("hosts")
            .and_then(Json::as_array)
            .map(|hosts| hosts.iter().filter_map(Json::as_str).collect())
            .unwrap_or_default();
        if !hosts.is_empty() {
            line.push(span(Style::Muted, " to fetch from "));
            line.push(span(Style::Accent, cut(&hosts.join(", "))));
        }
        let mut lines = vec![line];
        if expanded && let Some(reason) = arguments.get("reason").and_then(Json::as_str) {
            lines.push(vec![span(Style::Plain, strip_escapes(reason))]);
        }
        lines
    }

    fn result(&self, details: &Json, state: State, expanded: bool) -> Option<Vec<Line>> {
        if state == State::Running && details.is_null() {
            return Some(vec![vec![span(
                Style::Warning,
                "⋮ waiting for your answer…",
            )]]);
        }
        let details: RequestAccess = serde_json::from_value(details.clone()).ok()?;
        let allowed = details.hosts.iter().filter(|h| h.allowed).count();
        let refused = details.hosts.len() - allowed;
        let mut summary = vec![span(Style::Success, format!("{allowed} allowed"))];
        if refused > 0 {
            summary.push(span(Style::Muted, " · "));
            summary.push(span(Style::Error, format!("{refused} refused")));
        }
        let mut lines = vec![summary];
        if expanded {
            for host in &details.hosts {
                let (style, mark) = if host.allowed {
                    (Style::Success, "✓ ")
                } else {
                    (Style::Error, "✗ ")
                };
                lines.push(vec![
                    span(style, mark),
                    span(Style::Plain, host.host.clone()),
                ]);
            }
        }
        Some(lines)
    }
}

/// How many commits there are, as a summary says it.
fn commit_count(commits: &[Commit]) -> String {
    match commits.len() {
        1 => "1 commit".to_owned(),
        n => format!("{n} commits"),
    }
}

/// Each commit on a line of its own, by the start of its id and its subject.
fn commit_lines(commits: &[Commit]) -> impl Iterator<Item = Line> + '_ {
    commits.iter().map(|commit| {
        vec![
            span(Style::Dim, format!("{} ", short_commit(&commit.id))),
            span(Style::Plain, commit.subject.clone()),
        ]
    })
}

/// The start of a commit's id, as git abbreviates them.
fn short_commit(id: &str) -> &str {
    id.get(..12).unwrap_or(id)
}

struct ExportRenderer;

impl Renderer for ExportRenderer {
    fn call(&self, arguments: Option<&Json>, _expanded: bool) -> Vec<Line> {
        let mut line = vec![bold(Style::Title, "export")];
        let repository = arguments.and_then(|a| a.get("repository")?.as_str());
        let branch = arguments.and_then(|a| a.get("branch")?.as_str());
        let what = match (repository, branch) {
            (Some(repository), Some(branch)) => Some(format!("{repository} {branch}")),
            (repository, branch) => repository.or(branch).map(str::to_owned),
        };
        if let Some(what) = what {
            line.push(span(Style::Plain, " "));
            line.push(span(Style::Accent, what));
        }
        vec![line]
    }

    fn result(&self, details: &Json, state: State, expanded: bool) -> Option<Vec<Line>> {
        if state == State::Running && details.is_null() {
            return Some(vec![vec![span(Style::Warning, "⋮ exporting…")]]);
        }
        let details: Export = serde_json::from_value(details.clone()).ok()?;
        let mut summary = vec![
            span(Style::Success, "exported "),
            span(Style::Plain, commit_count(&details.commits)),
            span(
                Style::Muted,
                format!(" of {} {} as ", details.repository, details.branch),
            ),
            span(Style::Accent, details.id.clone()),
        ];
        summary.extend(patch_link(&details.session, &details.id));
        let mut lines = vec![summary];
        if let Some(description) = &details.description {
            lines.push(vec![span(Style::Dim, first_line(description))]);
        }
        if expanded {
            lines.extend(commit_lines(&details.commits));
        }
        Some(lines)
    }
}

struct ImportRenderer;

impl Renderer for ImportRenderer {
    fn call(&self, arguments: Option<&Json>, _expanded: bool) -> Vec<Line> {
        let mut line = vec![bold(Style::Title, "import")];
        if let Some(export) = arguments.and_then(|a| a.get("export")?.as_str()) {
            line.push(span(Style::Plain, " "));
            line.push(span(Style::Accent, export.to_owned()));
        }
        if let Some(session) = session_argument(arguments) {
            line.push(span(Style::Muted, " from "));
            line.push(span(Style::Accent, session));
        }
        vec![line]
    }

    fn result(&self, details: &Json, state: State, expanded: bool) -> Option<Vec<Line>> {
        if state == State::Running && details.is_null() {
            return Some(vec![vec![span(Style::Warning, "⋮ importing…")]]);
        }
        let details: Import = serde_json::from_value(details.clone()).ok()?;
        let mut summary = vec![
            span(Style::Success, "imported "),
            span(Style::Plain, commit_count(&details.commits)),
            span(Style::Muted, " from "),
        ];
        summary.extend(session_spans(&details.title, &details.session));
        summary.push(span(
            Style::Muted,
            format!(" into {} as {}", details.repository, details.reference),
        ));
        summary.extend(patch_link(&details.session, &details.export));
        let mut lines = vec![summary];
        if expanded {
            lines.extend(commit_lines(&details.commits));
        }
        Some(lines)
    }
}

/// A link to the patch of the export `id` of `session`, after a separator, worked out from them rather than recorded so the server's paths can move.
fn patch_link(session: &str, id: &str) -> Vec<Span> {
    match SessionId::parse(session) {
        Ok(session) if !id.is_empty() => vec![
            span(Style::Muted, " · "),
            page(Style::Accent, "patch", export_patch_path(&session, id)),
        ],
        _ => Vec::new(),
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
    fn renders_messages_sent() {
        let result = ToolResult {
            call: "c1".to_owned(),
            tool: "send_message".to_owned(),
            details: json!({
                "session": "0123456789abcdef0123456789abcdef",
                "title": "builds",
                "agent": "default",
                "message": "m",
                "text": "build it\nthen test it",
            }),
            failed: false,
        };
        let call = call(
            "send_message",
            r#"{"session": "0123456789abcdef0123456789abcdef", "text": "build it\nthen test it", "agent": "default"}"#,
        );
        assert_eq!(
            text(&render(&call, Some(&result), State::Complete, false)),
            [
                "message → default in 01234567",
                "sent to default in builds 01234567",
                "build it…",
            ]
        );
        assert_eq!(
            text(&render(&call, Some(&result), State::Complete, true)),
            [
                "message → default in 01234567",
                "sent to default in builds 01234567",
                "build it",
                "then test it",
            ]
        );
    }

    #[test]
    fn renders_sessions_read() {
        let result = ToolResult {
            call: "c1".to_owned(),
            tool: "read_session".to_owned(),
            details: json!({
                "session": "0123456789abcdef0123456789abcdef",
                "title": "builds",
                "messages": [
                    { "id": "a", "from": "user", "text": "build it\nplease" },
                    { "id": "b", "from": "agent", "name": "fedcba9876543210fedcba9876543210:lead", "text": "and test it" },
                    { "id": "c", "from": "agent", "name": "0123456789abcdef0123456789abcdef:default", "text": "built" },
                ],
                "earlier": true,
            }),
            failed: false,
        };
        let call = call(
            "read_session",
            r#"{"session": "0123456789abcdef0123456789abcdef", "before": "z"}"#,
        );
        assert_eq!(
            text(&render(&call, Some(&result), State::Complete, false)),
            [
                "read 01234567 before z",
                "builds 01234567 · 3 messages, more before",
                "default built",
            ]
        );
        assert_eq!(
            text(&render(&call, Some(&result), State::Complete, true)),
            [
                "read 01234567 before z",
                "builds 01234567 · 3 messages, more before",
                "user",
                "  build it",
                "  please",
                "lead in fedcba98",
                "  and test it",
                "default",
                "  built",
            ]
        );
    }

    #[test]
    fn renders_reminders() {
        let result = |tool: &str| ToolResult {
            call: "c1".to_owned(),
            tool: tool.to_owned(),
            details: json!({
                "due": "2027-01-01T08:30:00Z",
                "local": "2027-01-01T21:30:00+13:00[Pacific/Auckland]",
                "after": 8100,
                "note": "check the build\nthen merge",
            }),
            failed: false,
        };
        let at = call(
            "remind_at",
            r#"{"time": "2027-01-01T21:30[Pacific/Auckland]", "note": "check the build\nthen merge"}"#,
        );
        assert_eq!(
            text(&render(
                &at,
                Some(&result("remind_at")),
                State::Complete,
                false
            )),
            [
                "remind at 2027-01-01T21:30[Pacific/Auckland]",
                "set for 2027-01-01T21:30:00+13:00[Pacific/Auckland] (set 2h15m ahead)",
                "check the build…",
            ]
        );
        let within = call(
            "remind_in",
            r#"{"after": "2h15m", "note": "check the build\nthen merge"}"#,
        );
        assert_eq!(
            text(&render(
                &within,
                Some(&result("remind_in")),
                State::Complete,
                true
            )),
            [
                "remind in 2h15m",
                "set for 2027-01-01T21:30:00+13:00[Pacific/Auckland] (set 2h15m ahead)",
                "check the build",
                "then merge",
            ]
        );
    }

    #[test]
    fn renders_created_sessions() {
        let result = ToolResult {
            call: "c1".to_owned(),
            tool: "create_session".to_owned(),
            details: json!({
                "id": "0123456789abcdef0123456789abcdef",
                "title": "review",
                "agents": ["reviewer"],
                "repositories": ["https://example.com/a.git"],
            }),
            failed: false,
        };
        let call = call(
            "create_session",
            r#"{"title": "review", "message": "look at a"}"#,
        );
        assert_eq!(
            text(&render(&call, Some(&result), State::Complete, false)),
            [
                "create session review",
                "created review 01234567 · reviewer · 1 repository"
            ]
        );
        assert_eq!(
            text(&render(&call, Some(&result), State::Complete, true))[2],
            "https://example.com/a.git"
        );
    }

    #[test]
    fn renders_exports_linking_their_patch() {
        let result = ToolResult {
            call: "c1".to_owned(),
            tool: "export".to_owned(),
            details: json!({
                "id": "0123abcd",
                "session": "1Ajszg3RAw2",
                "repository": "project",
                "branch": "dev",
                "base": "aaaa",
                "tip": "bbbb",
                "commits": [{ "id": "0123456789abcdef", "subject": "second" }],
                "description": "the fix",
            }),
            failed: false,
        };
        let call = call("export", r#"{"repository": "project"}"#);
        let lines = render(&call, Some(&result), State::Complete, false);
        assert_eq!(
            text(&lines),
            [
                "export project",
                "exported 1 commit of project dev as 0123abcd · patch",
                "the fix",
            ]
        );
        let patch = lines[1].last().unwrap();
        assert_eq!(
            patch.href.as_deref(),
            Some("api/sessions/1Ajszg3RAw2/exports/0123abcd.patch")
        );
        assert_eq!(
            text(&render(&call, Some(&result), State::Complete, true))[3],
            "0123456789ab second"
        );
    }

    #[test]
    fn renders_imports() {
        let result = ToolResult {
            call: "c1".to_owned(),
            tool: "import".to_owned(),
            details: json!({
                "session": "1Ajszg3RAw2",
                "title": "fixing",
                "export": "0123abcd",
                "repository": "project",
                "reference": "imports/0123abcd",
                "commits": [
                    { "id": "0123456789abcdef", "subject": "one" },
                    { "id": "fedcba9876543210", "subject": "two" },
                ],
            }),
            failed: false,
        };
        let call = call(
            "import",
            r#"{"session": "1Ajszg3RAw2", "export": "0123abcd"}"#,
        );
        assert_eq!(
            text(&render(&call, Some(&result), State::Complete, true)),
            [
                "import 0123abcd from 1Ajszg3R",
                "imported 2 commits from fixing 1Ajszg3R into project as imports/0123abcd · patch",
                "0123456789ab one",
                "fedcba987654 two",
            ]
        );
    }

    #[test]
    fn renders_fetches() {
        let result = ToolResult {
            call: "c1".to_owned(),
            tool: "fetch".to_owned(),
            details: json!({
                "url": "http://example.com/a",
                "final_url": "https://example.com/a",
                "status": 200,
                "content_type": "text/html; charset=utf-8",
                "bytes": 2048,
                "cached": true,
                "form": "markdown",
                "title": "A page",
                "lines": 300,
                "first": 1,
                "last": 2,
                "text": "# A page\nSome text.",
            }),
            failed: false,
        };
        let call = call(
            "fetch",
            r#"{"url": "http://example.com/a", "limit": 2, "refresh": true}"#,
        );
        assert_eq!(
            text(&render(&call, Some(&result), State::Complete, false)),
            [
                "fetch http://example.com/a (2 lines, refresh)",
                "200 · lines 1 to 2 of 300 · text/html · 2.0 KiB · cached",
                "A page",
            ]
        );
        assert_eq!(
            text(&render(&call, Some(&result), State::Complete, true))[3..],
            [
                "redirected to https://example.com/a",
                "# A page",
                "Some text."
            ]
        );
    }

    #[test]
    fn renders_fetches_searched_and_of_binaries() {
        let searched = ToolResult {
            call: "c1".to_owned(),
            tool: "fetch".to_owned(),
            details: json!({ "url": "https://example.com/", "status": 404, "content_type": "text/plain", "bytes": 10, "form": "text", "lines": 3, "pattern": "x", "matches": 2, "text": "1: x\n2: x" }),
            failed: false,
        };
        let call = call(
            "fetch",
            r#"{"url": "https://example.com/", "pattern": "x"}"#,
        );
        assert_eq!(
            text(&render(&call, Some(&searched), State::Complete, false)),
            [
                "fetch https://example.com/ (/x/)",
                "404 · 2 matches · text/plain · 10 B"
            ]
        );
        let binary = ToolResult {
            details: json!({ "url": "https://example.com/", "status": 200, "content_type": "image/png", "bytes": 3_145_728, "form": "binary" }),
            ..searched
        };
        assert_eq!(
            text(&render(&call, Some(&binary), State::Complete, true))[1..],
            ["200 · not text · image/png · 3.0 MiB"]
        );
    }

    #[test]
    fn renders_downloads() {
        let result = ToolResult {
            call: "c1".to_owned(),
            tool: "download".to_owned(),
            details: json!({ "url": "https://example.com/a.tar.gz", "final_url": "https://example.com/a.tar.gz", "status": 200, "content_type": "application/gzip", "bytes": 512, "path": "/workspace/a.tar.gz" }),
            failed: false,
        };
        let call = call(
            "download",
            r#"{"url": "https://example.com/a.tar.gz", "path": "a.tar.gz"}"#,
        );
        assert_eq!(
            text(&render(&call, Some(&result), State::Complete, true)),
            [
                "download https://example.com/a.tar.gz to a.tar.gz",
                "200 · application/gzip · 512 B · written to /workspace/a.tar.gz",
            ]
        );
        assert_eq!(
            text(&render(&call, None, State::Running, false)),
            ["download https://example.com/a.tar.gz to a.tar.gz"]
        );
    }

    #[test]
    fn renders_requests_for_access() {
        let result = ToolResult {
            call: "c1".to_owned(),
            tool: "request_access".to_owned(),
            details: json!({ "reason": "docs", "hosts": [{ "host": "docs.rs", "allowed": true }, { "host": "crates.io", "refused": "no" }] }),
            failed: false,
        };
        let call = call(
            "request_access",
            r#"{"hosts": ["docs.rs", "crates.io"], "reason": "to read the docs"}"#,
        );
        assert_eq!(
            text(&render(&call, Some(&result), State::Complete, true)),
            [
                "request access to fetch from docs.rs, crates.io",
                "to read the docs",
                "1 allowed · 1 refused",
                "✓ docs.rs",
                "✗ crates.io",
            ]
        );
        let running = ToolResult {
            details: Json::Null,
            ..result
        };
        assert_eq!(
            text(&render(&call, Some(&running), State::Running, false)),
            [
                "request access to fetch from docs.rs, crates.io",
                "⋮ waiting for your answer…",
            ]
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

    #[test]
    fn renders_mcp_tools() {
        let result = ToolResult {
            call: "c1".to_owned(),
            tool: "linear__create_issue".to_owned(),
            details: json!({
                "server": "linear",
                "tool": "create_issue",
                "content": [
                    { "type": "text", "text": "Created ENG-12.\nAssigned to you." },
                    { "type": "image", "mime_type": "image/png", "bytes": 2048 },
                    { "type": "resource_link", "uri": "linear://issue/ENG-12", "name": "ENG-12" },
                    { "type": "something_new" },
                ],
            }),
            failed: false,
        };
        let call = call("linear__create_issue", r#"{"title": "Fix it"}"#);
        assert_eq!(
            text(&render(&call, None, State::Running, false)),
            ["create_issue · linear {\"title\":\"Fix it\"}"]
        );
        assert_eq!(
            text(&render(&call, Some(&result), State::Complete, false)),
            [
                "create_issue · linear {\"title\":\"Fix it\"}",
                "done · 8 lines Created ENG-12.…"
            ]
        );
        assert_eq!(
            text(&render(&call, Some(&result), State::Complete, true)),
            [
                "create_issue · linear {\"title\":\"Fix it\"}",
                "done · 8 lines",
                "Created ENG-12.",
                "Assigned to you.",
                "",
                "[image, image/png, 2.0 KiB]",
                "",
                "[resource ENG-12: linear://issue/ENG-12]",
                "",
                "[content of a kind this version doesn't know]",
            ]
        );
        // Structured content alone is laid out as JSON.
        let result = ToolResult {
            details: json!({ "server": "linear", "tool": "create_issue", "structured": { "id": 12 } }),
            ..result
        };
        assert_eq!(
            text(&render(&call, Some(&result), State::Complete, true))[1..],
            ["done · 3 lines", "{", "  \"id\": 12", "}"]
        );
    }

    #[test]
    fn folds_long_shell_commands() {
        let command = format!("cat <<'EOF' > notes.txt\n{}EOF\n", "a line\n".repeat(200));
        let call = call("shell", &json!({ "command": command }).to_string());
        assert_eq!(
            text(&render(&call, None, State::Running, false)),
            ["$ cat <<'EOF' > notes.txt… (+201 lines)"]
        );
        let unfolded = text(&render(&call, None, State::Running, true));
        assert_eq!(unfolded.len(), 202);
        assert_eq!(unfolded[0], "$ cat <<'EOF' > notes.txt");
        assert_eq!(unfolded[1], "  a line");
        assert_eq!(unfolded[201], "  EOF");

        let call = self::call("shell", r#"{"command": "\nls\n\n"}"#);
        assert_eq!(text(&render(&call, None, State::Running, false)), ["$ ls"]);
        assert_eq!(text(&render(&call, None, State::Running, true)), ["$ ls"]);

        let long = "x".repeat(200);
        let call = self::call("shell", &json!({ "command": long }).to_string());
        assert_eq!(
            text(&render(&call, None, State::Running, false)),
            [format!("$ {}…", "x".repeat(80))]
        );
        assert_eq!(
            text(&render(&call, None, State::Running, true)),
            [format!("$ {long}")]
        );
    }
}
