//! The details each tool records in its results, written by the server's tool and read by its renderer.
//!
//! Every field is optional or defaulted, so details written by an older version of a tool still read.

use serde::{Deserialize, Serialize};

/// What `list_sessions` found: every session in the index, in its order.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListSessions {
    #[serde(default)]
    pub sessions: Vec<SessionSummary>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSummary {
    pub id: String,
    #[serde(default)]
    pub title: String,
    /// Whether the server was working on it, as `idle` or `running`.
    #[serde(default)]
    pub status: String,
    /// Whether it's the session the call was made in.
    #[serde(default)]
    pub current: bool,
    /// The ids of its agents.
    #[serde(default)]
    pub agents: Vec<String>,
    /// Whether the user had archived it, holding it until they bring it back.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
}

/// A page of another session's conversation, as `read_session` found it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadSession {
    /// The session's id.
    pub session: String,
    #[serde(default)]
    pub title: String,
    /// Oldest first.
    #[serde(default)]
    pub messages: Vec<ReadMessage>,
    /// Whether the session has messages before these.
    #[serde(default)]
    pub earlier: bool,
}

/// One message `read_session` read.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadMessage {
    pub id: String,
    /// What kind of author wrote it: `user`, `agent` or `system`.
    #[serde(default)]
    pub from: String,
    /// An agent's id, as `session:agent`, or the part of the server that wrote a notice.
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub text: String,
    /// When it was sent, in milliseconds since the Unix epoch, as [`Message::sent`](fools_bar_protocol::schema::Message::sent) gives it, or `None` in details from before it was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time: Option<i64>,
}

/// What the user decided when `request_access` asked them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestAccess {
    /// What the agent said it needs them for.
    #[serde(default)]
    pub reason: String,
    /// In the order asked for.
    #[serde(default)]
    pub hosts: Vec<HostAccess>,
}

/// Whether the user let an agent fetch from one host.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostAccess {
    pub host: String,
    #[serde(default)]
    pub allowed: bool,
    /// Why not, if it isn't allowed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused: Option<String>,
}

/// Where `send_message` posted its message.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendMessage {
    /// The session's id.
    pub session: String,
    #[serde(default)]
    pub title: String,
    /// The agent it was addressed to, or `None` if it was for the whole session.
    #[serde(default)]
    pub agent: Option<String>,
    /// The message's id in that session.
    #[serde(default)]
    pub message: String,
    /// What it said.
    #[serde(default)]
    pub text: String,
    /// Whether the user had archived the session, so it won't answer until they bring it back.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
}

/// The reaction `react` added or removed.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct React {
    /// The emoji, written as itself.
    pub emoji: String,
    /// The id of the message it's on.
    pub message: String,
    /// The label of who wrote that message, as clients show it.
    #[serde(default)]
    pub author: String,
    /// The start of that message's text.
    #[serde(default)]
    pub excerpt: String,
    /// Whether the call took the reaction off rather than adding it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub removed: bool,
}

/// The reminder `remind_at` or `remind_in` set.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reminder {
    /// When it's due, in UTC, as RFC 3339 to the second.
    pub due: String,
    /// When it's due in the time zone it was given in, or else the user's, as RFC 9557 writes it, if either was known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local: Option<String>,
    /// How long after it was set it's due, in seconds.
    #[serde(default)]
    pub after: u64,
    /// What the agent asked to be reminded of.
    #[serde(default)]
    pub note: String,
}

/// `secs` written short, in the largest units that fit, such as `1d2h`, `2h30m` or `45s`, leaving out units that are zero.
pub fn short_duration(secs: u64) -> String {
    let parts = [
        (secs / 86_400, "d"),
        (secs / 3600 % 24, "h"),
        (secs / 60 % 60, "m"),
        (secs % 60, "s"),
    ];
    let text: String = parts
        .iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, unit)| format!("{n}{unit}"))
        .collect();
    if text.is_empty() {
        "0s".to_owned()
    } else {
        text
    }
}

/// The session `create_session` made.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateSession {
    /// The new session's id.
    pub id: String,
    #[serde(default)]
    pub title: String,
    /// The templates of its agents, or empty if it has just the default.
    #[serde(default)]
    pub agents: Vec<String>,
    /// The URLs of the repositories it was given.
    #[serde(default)]
    pub repositories: Vec<String>,
}

/// The commits `export` took from a branch of the session's repository.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Export {
    /// The export's id within its session.
    pub id: String,
    /// The session it was made in.
    #[serde(default)]
    pub session: String,
    /// The name of the repository it was taken from.
    #[serde(default)]
    pub repository: String,
    #[serde(default)]
    pub branch: String,
    /// The commit its commits follow.
    #[serde(default)]
    pub base: String,
    /// The last of its commits.
    #[serde(default)]
    pub tip: String,
    /// Its commits, oldest first.
    #[serde(default)]
    pub commits: Vec<Commit>,
    /// What the agent said it holds.
    #[serde(default)]
    pub description: Option<String>,
}

/// The commits `import` brought into a repository of the session from another session's export.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Import {
    /// The session the export was made in.
    pub session: String,
    #[serde(default)]
    pub title: String,
    /// The export's id in that session.
    #[serde(default)]
    pub export: String,
    /// The name of this session's repository it was brought into.
    #[serde(default)]
    pub repository: String,
    /// The ref it was fetched to in that repository, short of `refs/`.
    #[serde(default)]
    pub reference: String,
    /// The commit its commits follow.
    #[serde(default)]
    pub base: String,
    /// The last of its commits.
    #[serde(default)]
    pub tip: String,
    /// Its commits, oldest first.
    #[serde(default)]
    pub commits: Vec<Commit>,
}

/// A commit, as a list of them shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Commit {
    pub id: String,
    /// The first line of its message.
    #[serde(default)]
    pub subject: String,
}

/// What `fetch` read of a URL: what was fetched, and the part of it read.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fetch {
    /// The URL asked for.
    pub url: String,
    /// Where it was fetched from, after redirects.
    #[serde(default)]
    pub final_url: String,
    #[serde(default)]
    pub status: u16,
    /// The `Content-Type` it was served with, or empty if it had none.
    #[serde(default)]
    pub content_type: String,
    /// The size of the body, as fetched.
    #[serde(default)]
    pub bytes: u64,
    /// When it was fetched, in milliseconds since the Unix epoch.
    #[serde(default)]
    pub fetched_at: i64,
    /// Whether it came from the cache rather than being fetched for this call.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cached: bool,
    /// The id of the download in the server's cache.
    #[serde(default)]
    pub download: String,
    /// What it was read as: `markdown` for HTML converted, `json`, `text`, or `binary` if it isn't text and so wasn't shown.
    #[serde(default)]
    pub form: String,
    /// The page's title, if it's HTML with one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// How many lines the whole text has.
    #[serde(default)]
    pub lines: u64,
    /// The first line read, counting from 1, or 0 if none were.
    #[serde(default)]
    pub first: u64,
    /// The last line read, or 0 if none were.
    #[serde(default)]
    pub last: u64,
    /// The pattern searched for, if the text was searched rather than read in order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
    /// How many lines matched the pattern, of which those shown may be fewer.
    #[serde(default)]
    pub matches: u64,
    /// What was read: the lines from `first` to `last`, or the matching lines with those around them, each numbered, groups apart separated by `--`.
    #[serde(default)]
    pub text: String,
}

/// What `download` wrote to the sandbox.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Download {
    /// The URL asked for.
    pub url: String,
    /// Where it was fetched from, after redirects.
    #[serde(default)]
    pub final_url: String,
    #[serde(default)]
    pub status: u16,
    #[serde(default)]
    pub content_type: String,
    #[serde(default)]
    pub bytes: u64,
    /// When it was fetched, in milliseconds since the Unix epoch.
    #[serde(default)]
    pub fetched_at: i64,
    /// Whether it came from the cache rather than being fetched for this call.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cached: bool,
    /// The id of the download in the server's cache.
    #[serde(default)]
    pub download: String,
    /// The absolute path in the sandbox it was written to.
    #[serde(default)]
    pub path: String,
}

/// The details of a call that failed before or instead of its tool saying anything of its own.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failure {
    #[serde(default)]
    pub error: String,
}

/// What `shell` ran and how it went.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shell {
    /// The command line, as `bash -c` was given it.
    #[serde(default)]
    pub command: String,
    /// What it wrote, standard output and standard error interleaved, with any terminal escapes still in it.
    ///
    /// Past a limit, its middle is replaced with a note of how much was dropped.
    #[serde(default)]
    pub output: String,
    /// Its exit status, if it exited.
    #[serde(default)]
    pub exit_code: Option<i32>,
    /// The signal that killed it, if one did.
    #[serde(default)]
    pub signal: Option<i32>,
    /// Whether it was killed for running past its timeout.
    #[serde(default)]
    pub timed_out: bool,
}

impl Shell {
    /// A short account of how it ended, or `None` if it exited successfully.
    pub fn trouble(&self) -> Option<String> {
        if self.timed_out {
            return Some("timed out".to_owned());
        }
        match (self.exit_code, self.signal) {
            (Some(0), _) => None,
            (Some(code), _) => Some(format!("exit status {code}")),
            (None, Some(signal)) => Some(format!("killed by signal {signal}")),
            (None, None) => Some("ended without an exit status".to_owned()),
        }
    }
}

/// What an MCP server's tool returned, for every tool from an MCP server, whose names have `__` between the server's and the tool's.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct McpCall {
    /// The server, by the name the configuration gives it.
    pub server: String,
    /// The tool, by the name the server gives it.
    pub tool: String,
    /// The blocks of content it returned, in order.
    #[serde(default)]
    pub content: Vec<McpContent>,
    /// The structured content it returned, if it gave any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structured: Option<serde_json::Value>,
}

/// A block of content from an MCP server, keeping what can be shown as text: an image or audio is kept as its type and size, not its data.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum McpContent {
    Text {
        text: String,
    },
    Image {
        #[serde(default)]
        mime_type: String,
        #[serde(default)]
        bytes: u64,
    },
    Audio {
        #[serde(default)]
        mime_type: String,
        #[serde(default)]
        bytes: u64,
    },
    /// A link to a resource the server has, which the agent can't read without a tool for it.
    ResourceLink {
        uri: String,
        #[serde(default)]
        name: String,
    },
    /// A resource embedded in the result, with its text if it's text.
    Resource {
        uri: String,
        #[serde(default)]
        mime_type: Option<String>,
        #[serde(default)]
        text: Option<String>,
    },
    /// A kind of block this version doesn't know.
    #[serde(other)]
    Other,
}

impl McpContent {
    /// The block as text, as a model is handed it and clients show it unfolded: text as it is, and anything else described.
    pub fn text(&self) -> String {
        match self {
            McpContent::Text { text } => text.clone(),
            McpContent::Image { mime_type, bytes } => {
                format!("[image, {mime_type}, {}]", size(*bytes))
            }
            McpContent::Audio { mime_type, bytes } => {
                format!("[audio, {mime_type}, {}]", size(*bytes))
            }
            McpContent::ResourceLink { uri, name } if name.is_empty() => {
                format!("[resource {uri}]")
            }
            McpContent::ResourceLink { uri, name } => format!("[resource {name}: {uri}]"),
            McpContent::Resource {
                uri,
                text: Some(text),
                ..
            } => format!("[resource {uri}]\n{text}"),
            McpContent::Resource { uri, mime_type, .. } => match mime_type {
                Some(mime_type) => format!("[resource {uri}, {mime_type}]"),
                None => format!("[resource {uri}]"),
            },
            McpContent::Other => "[content of a kind this version doesn't know]".to_owned(),
        }
    }
}

impl McpCall {
    /// What it returned as text: its blocks one after another, or its structured content laid out as JSON if it gave no blocks.
    pub fn text(&self) -> String {
        if self.content.is_empty() {
            return match &self.structured {
                Some(structured) => serde_json::to_string_pretty(structured).unwrap_or_default(),
                None => String::new(),
            };
        }
        self.content
            .iter()
            .map(McpContent::text)
            .collect::<Vec<_>>()
            .join("\n\n")
    }
}

/// The server's and tool's names in an MCP tool's name as models are offered it, `server__tool`, if it is one.
pub fn mcp_name(name: &str) -> Option<(&str, &str)> {
    name.split_once("__")
}

/// A number of bytes, as a person reads it.
pub fn size(bytes: u64) -> String {
    const KIB: u64 = 1024;
    match bytes {
        b if b < KIB => format!("{b} B"),
        b if b < KIB * KIB => format!("{:.1} KiB", b as f64 / KIB as f64),
        b => format!("{:.1} MiB", b as f64 / (KIB * KIB) as f64),
    }
}

/// `text` without the escape sequences a terminal would interpret, such as colours, leaving what it would show.
pub fn strip_escapes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\x1b' {
            if c != '\r' || chars.peek() == Some(&'\n') {
                out.push(c);
            }
            continue;
        }
        match chars.next() {
            // A control sequence: parameters and intermediates, ended by a byte from @ to ~.
            Some('[') => {
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            // An operating system command, such as a window title, ended by BEL or ESC \.
            Some(']') => {
                while let Some(c) = chars.next() {
                    if c == '\x07' || (c == '\x1b' && chars.next_if_eq(&'\\').is_some()) {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_terminal_escapes() {
        assert_eq!(
            strip_escapes("\x1b[1;31merror\x1b[0m: no\r\n\x1b]0;title\x07done"),
            "error: no\r\ndone"
        );
    }
}
