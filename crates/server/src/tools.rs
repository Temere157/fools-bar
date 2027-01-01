//! The tools agents can call, each built into the server: its definition as models are offered it, how it runs, and how its results are handed to the model.
//!
//! No tool acts on the machine the server runs on: a tool either reads the server's own documents, fetches from the web into the server's [cache](crate::fetch), or runs commands in the session's [sandbox](crate::sandbox).
//! How clients show a tool's calls is kept apart, in the tools crate both clients share, so a tool removed from here keeps its renderer there.

use fools_bar_protocol::grants::FETCH;
use fools_bar_protocol::schema::{
    self, Author, Catalogue, Export as ExportRecord, Index, Instance, Link, LinkKind,
    MessageStatus, Session, ToolResult,
};
use fools_bar_protocol::{DocId, SessionId};
use sha2::{Digest, Sha256};
use std::time::Duration;

use fools_bar_tools::details::{
    Commit, CreateSession, Download, Export, Failure, Fetch, HostAccess, Import, ListSessions,
    React, ReadMessage, ReadSession, Reminder, RequestAccess, SendMessage, SessionSummary, Shell,
    short_duration, size, strip_escapes,
};
use futures::FutureExt;
use futures::future::BoxFuture;
use serde_json::{Value as Json, json};

use crate::Clock;
use crate::fetch::{Fetches, Form};
use crate::grants;
use crate::mcp::{Mcp, McpTool};
use crate::provider::{ToolSpec, known_zone, local, utc, wrap};
use crate::repositories::Repositories;
use crate::sandbox::{self, Ending, Finished, Sandboxes};
use crate::store::Store;

/// What a tool can reach while it runs.
pub struct Context<'a> {
    pub store: &'a Store,
    pub sandboxes: &'a Sandboxes,
    pub repositories: &'a Repositories,
    pub fetches: &'a Fetches,
    pub mcp: &'a Mcp,
    /// The session the call was made in.
    pub session: &'a SessionId,
    /// The agent that made it.
    pub agent: &'a Author,
    /// The template the agent is an instance of.
    pub template: &'a str,
    /// The call's id, unique within the session.
    pub call: &'a str,
    /// What the tool stamps what it writes with.
    pub clock: &'a dyn Clock,
    /// Set while the call waits on the user, so the session can give up its slot and show that it needs them.
    pub waiting: &'a tokio::sync::watch::Sender<bool>,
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

const TOOLS: &[&dyn Tool] = &[
    &CreateSessionTool,
    &DownloadTool,
    &ExportTool,
    &FetchTool,
    &ImportTool,
    &ListSessionsTool,
    &ReactTool,
    &ReadSessionTool,
    &RemindAtTool,
    &RemindInTool,
    &RequestAccessTool,
    &SendMessageTool,
    &ShellTool,
];

/// A tool an agent can call: one built into the server, or one an MCP server listed.
pub enum Callable {
    Builtin(&'static dyn Tool),
    Mcp(McpTool),
}

impl Callable {
    /// Whether running a call twice does no more than running it once, so a call a crash cut off can be run again.
    pub fn idempotent(&self) -> bool {
        match self {
            Callable::Builtin(tool) => tool.idempotent(),
            Callable::Mcp(tool) => tool.idempotent(),
        }
    }

    /// Runs a call, returning its details, or why it failed.
    pub fn run<'a>(
        &'a self,
        cx: Context<'a>,
        arguments: Json,
    ) -> BoxFuture<'a, Result<Json, String>> {
        match self {
            Callable::Builtin(tool) => tool.run(cx, arguments),
            Callable::Mcp(tool) => async move { cx.mcp.call(&cx, tool, arguments).await }.boxed(),
        }
    }
}

/// `tool` as a model is offered it.
pub fn mcp_spec(tool: &McpTool) -> ToolSpec {
    ToolSpec {
        name: tool.name.clone(),
        description: tool.description.clone(),
        parameters: tool.parameters.clone(),
    }
}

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
    /// Bytes made from the calling session's id, `purpose` and the call's id, the same every time the call is run, for naming what the call writes so that running it again finds it rather than writing it twice.
    pub fn derive(&self, purpose: &str) -> [u8; 16] {
        let mut hash = Sha256::new();
        for part in [self.session.as_str(), purpose, self.call] {
            hash.update(part.as_bytes());
            hash.update([0]);
        }
        hash.finalize()[..16]
            .try_into()
            .expect("a SHA-256 hash is longer than 16 bytes")
    }

    /// The calling agent as agents in other sessions name it.
    fn agent_from_outside(&self) -> Author {
        match self.agent {
            Author::Agent(id) => Author::in_session(self.session, id),
            other => other.clone(),
        }
    }

    /// Another session, by the id a model gave, with its title in the index and whether it's archived, refusing the caller's own and one that's been deleted.
    ///
    /// An agent's `session:agent` name is taken as naming its session, with the agent returned too, since that's how a model sees agents of other sessions named.
    fn other_session<'s>(
        &self,
        given: &'s str,
    ) -> Result<(SessionId, String, Option<&'s str>, bool), String> {
        let (id, agent) = match given.split_once(':') {
            Some((id, agent)) => (id, Some(agent)),
            None => (given, None),
        };
        let id = SessionId::parse(id).map_err(|_| format!("{given:?} isn't a session id"))?;
        if &id == self.session {
            return Err("that's this session".to_owned());
        }
        let index = read_index(self.store)?;
        if index.is_deleted(&id) {
            return Err(format!("session {id} has been deleted"));
        }
        let entry = index
            .get(&id)
            .ok_or_else(|| format!("there's no session {id}"))?;
        Ok((id, entry.title.clone(), agent, entry.archived.is_some()))
    }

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
///
/// `ran` is when the tool started and finished, in milliseconds since the Unix epoch, if it did finish; it's said after the text, past any cut, so the agent can tell how long its work is taking.
pub fn for_model(result: &ToolResult, status: MessageStatus, ran: Option<(i64, i64)>) -> String {
    let text = if result.failed {
        let error = serde_json::from_value::<Failure>(result.details.clone())
            .map(|f| f.error)
            .unwrap_or_else(|_| result.details.to_string());
        format!("error: {error}")
    } else {
        get(&result.tool)
            .and_then(|tool| tool.for_model(&result.details))
            .or_else(|| {
                fools_bar_tools::details::mcp_name(&result.tool)?;
                serde_json::from_value::<fools_bar_tools::details::McpCall>(result.details.clone())
                    .ok()
                    .map(|details| details.text())
            })
            .unwrap_or_else(|| result.details.to_string())
    };
    let text = cut_middle(&text, LIMIT);
    let text = if status == MessageStatus::Interrupted {
        format!(
            "{text}\n\n(The server stopped while this tool ran, so the result may be incomplete; it wasn't run again.)"
        )
    } else {
        text
    };
    match ran {
        Some((started, finished)) => format!("{text}\n\n({})", timing(started, finished)),
        None => text,
    }
}

/// When a tool finished, in UTC as message tags give times, and how long it took unless that was under a second.
fn timing(started: i64, finished: i64) -> String {
    let at = utc(finished);
    let secs = (finished - started).max(0) / 1000;
    if secs == 0 {
        return format!("Finished at {at}.");
    }
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    let took = match (h, m) {
        (0, 0) => format!("{s}s"),
        (0, _) => format!("{m}m{s}s"),
        _ => format!("{h}h{m}m{s}s"),
    };
    format!("Finished at {at}, after {took}.")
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
        "Lists every session on this server, oldest first: its id, its title, whether the server is working on it or the user has archived it, its agents, and which one is yours."
    }

    fn parameters(&self) -> Json {
        json!({ "type": "object", "properties": {} })
    }

    fn idempotent(&self) -> bool {
        true
    }

    fn run<'a>(&'a self, cx: Context<'a>, _arguments: Json) -> BoxFuture<'a, Result<Json, String>> {
        async move {
            let index = read_index(cx.store)?;
            let details = ListSessions {
                sessions: index
                    .sessions
                    .into_iter()
                    .map(|entry| SessionSummary {
                        current: &entry.id == cx.session,
                        agents: read_session(cx.store, &entry.id)
                            .map(|s| agents(&s).into_iter().map(|a| a.id).collect())
                            .unwrap_or_default(),
                        id: entry.id.as_str().to_owned(),
                        title: entry.title,
                        status: entry.status.as_str().to_owned(),
                        archived: entry.archived.is_some(),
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
                let archived = if s.archived { ", archived" } else { "" };
                let agents = if s.agents.is_empty() {
                    String::new()
                } else {
                    format!(", agents: {}", s.agents.join(", "))
                };
                format!(
                    "- {}: {} ({}{archived}{agents}{mine})",
                    s.id, s.title, s.status
                )
            })
            .collect();
        Some(lines.join("\n"))
    }
}

fn read_index(store: &Store) -> Result<Index, String> {
    store
        .get(&DocId::Index)
        .and_then(|index| Ok(index.read(Index::read)?))
        .map_err(|e| format!("couldn't read the index: {e:#}"))
}

fn read_session(store: &Store, id: &SessionId) -> Result<Session, String> {
    store
        .get(&DocId::Session(id.clone()))
        .and_then(|doc| Ok(doc.read(Session::read)?))
        .map_err(|e| format!("couldn't read session {id}: {e:#}"))
}

/// A session's agents, which is just `default` for one that hasn't chosen any.
fn agents(session: &Session) -> Vec<Instance> {
    if session.agents.is_empty() {
        vec![Instance::default_agent()]
    } else {
        session.agents.clone()
    }
}

/// How many messages `read_session` reads unless asked for a different number, and the most it reads at once.
const READ_PAGE: usize = 20;
const READ_MOST: usize = 100;

struct ReadSessionTool;

impl Tool for ReadSessionTool {
    fn name(&self) -> &'static str {
        "read_session"
    }

    fn description(&self) -> &'static str {
        "Reads the most recent page of another session's conversation, oldest first, as its agents see it: without reasoning, tool calls and their results, replies with no text, or messages addressed to one participant. \
        Its agents are named as `session:agent`. \
        Pass `before`, a message id, to read the page before it."
    }

    fn parameters(&self) -> Json {
        json!({
            "type": "object",
            "properties": {
                "session": { "type": "string", "description": "The session's id, as list_sessions gives it, or the `session:agent` name of an agent in it." },
                "before": { "type": "string", "description": "Read only messages before this one, by its id." },
                "limit": { "type": "integer", "description": format!("How many messages to read, at most {READ_MOST}; {READ_PAGE} if not given.") },
            },
            "required": ["session"],
        })
    }

    fn idempotent(&self) -> bool {
        true
    }

    fn run<'a>(&'a self, cx: Context<'a>, arguments: Json) -> BoxFuture<'a, Result<Json, String>> {
        async move {
            let Some(id) = arguments.get("session").and_then(Json::as_str) else {
                return Err("`session` must be a string".to_owned());
            };
            let before = match arguments.get("before") {
                None | Some(Json::Null) => None,
                Some(Json::String(before)) => Some(before.as_str()),
                Some(_) => return Err("`before` must be a string".to_owned()),
            };
            let limit = match arguments.get("limit") {
                None | Some(Json::Null) => READ_PAGE,
                Some(limit) => limit
                    .as_u64()
                    .filter(|&n| n > 0)
                    .ok_or("`limit` must be a positive integer")?
                    .min(READ_MOST as u64) as usize,
            };
            let (id, title, _, _) = cx.other_session(id)?;
            let session = read_session(cx.store, &id)?;
            // `before` may be any message, such as one sent to a single agent, so it's found before any are left out.
            let mut all = &session.messages[..];
            if let Some(before) = before {
                let at = all.iter().position(|m| m.id == before).ok_or_else(|| {
                    format!("session {id} has no message {before:?} to read before")
                })?;
                all = &all[..at];
            }
            let messages: Vec<_> = all
                .iter()
                .filter(|m| {
                    m.recipient.is_none()
                        && m.result.is_none()
                        && m.status == MessageStatus::Complete
                        // A reply that only thought and called tools says nothing to read.
                        && !m.text.trim().is_empty()
                })
                .collect();
            let start = messages.len().saturating_sub(limit);
            let details = ReadSession {
                session: id.as_str().to_owned(),
                title,
                earlier: start > 0,
                messages: messages[start..]
                    .iter()
                    .map(|m| {
                        // An agent is named as agents outside its session name it.
                        let author = match &m.author {
                            Author::Agent(name) if m.author.session().is_none() => {
                                Author::in_session(&id, name)
                            }
                            author => author.clone(),
                        };
                        let (from, name) = match author {
                            Author::User => ("user", None),
                            Author::Agent(name) => ("agent", Some(name)),
                            Author::System(name) => ("system", Some(name)),
                        };
                        ReadMessage {
                            id: m.id.clone(),
                            from: from.to_owned(),
                            name,
                            text: m.text.clone(),
                            time: Some(m.sent()),
                        }
                    })
                    .collect(),
            };
            Ok(serde_json::to_value(details).expect("details serialize"))
        }
        .boxed()
    }

    fn for_model(&self, details: &Json) -> Option<String> {
        let details: ReadSession = serde_json::from_value(details.clone()).ok()?;
        let mut text = format!("Session {} ({}):", details.session, details.title);
        if details.messages.is_empty() {
            text.push_str("\n\nNo messages.");
        }
        for message in &details.messages {
            let author = match (message.from.as_str(), message.name.clone()) {
                ("agent", Some(name)) => Author::Agent(name),
                ("system", Some(name)) => Author::System(name),
                _ => Author::User,
            };
            text.push_str(&format!(
                "\n\n<!-- id: {} -->\n{}",
                message.id,
                wrap(&author, message.time, None, &message.text)
            ));
        }
        if details.earlier
            && let Some(first) = details.messages.first()
        {
            text.push_str(&format!(
                "\n\nThere are earlier messages: read them with `before` set to {}.",
                first.id
            ));
        }
        Some(text)
    }
}

struct SendMessageTool;

impl Tool for SendMessageTool {
    fn name(&self) -> &'static str {
        "send_message"
    }

    fn description(&self) -> &'static str {
        "Sends a message to another session, from you, which its agents see as from your session and you. \
        It's for the whole session unless you name one of its agents. \
        This is how to answer a message from an agent in another session: what you write in your own session doesn't reach it. \
        An answer comes back to you as a new message from that session, not as this tool's result, and starts a new reply of yours, so there's no need to wait for it: once you've nothing else to do, end your reply."
    }

    fn parameters(&self) -> Json {
        json!({
            "type": "object",
            "properties": {
                "session": { "type": "string", "description": "The session's id, as list_sessions gives it, or the `session:agent` name of an agent in it to send it to just that agent." },
                "text": { "type": "string", "description": "The message." },
                "agent": { "type": "string", "description": "The id of one of the session's agents to send it to, if it's for just that agent." },
            },
            "required": ["session", "text"],
        })
    }

    /// The message is named from the call, so running the call again finds it already sent.
    fn idempotent(&self) -> bool {
        true
    }

    fn run<'a>(&'a self, cx: Context<'a>, arguments: Json) -> BoxFuture<'a, Result<Json, String>> {
        async move {
            let Some(id) = arguments.get("session").and_then(Json::as_str) else {
                return Err("`session` must be a string".to_owned());
            };
            let Some(text) = arguments.get("text").and_then(Json::as_str) else {
                return Err("`text` must be a string".to_owned());
            };
            if text.trim().is_empty() {
                return Err("`text` is empty".to_owned());
            }
            let agent = match arguments.get("agent") {
                None | Some(Json::Null) => None,
                Some(Json::String(agent)) => Some(agent.clone()),
                Some(_) => return Err("`agent` must be a string".to_owned()),
            };
            let (id, title, named, archived) = cx.other_session(id)?;
            let agent = match (agent, named) {
                (Some(agent), Some(named)) if agent != named => {
                    return Err(format!(
                        "`session` names agent {named}, but `agent` names {agent}"
                    ));
                }
                (agent, named) => agent.or(named.map(str::to_owned)),
            };
            let doc = cx
                .store
                .get(&DocId::Session(id.clone()))
                .map_err(|e| format!("couldn't read session {id}: {e:#}"))?;
            let session = doc
                .read(Session::read)
                .map_err(|e| format!("couldn't read session {id}: {e:#}"))?;
            if let Some(agent) = &agent
                && !agents(&session).iter().any(|a| &a.id == agent)
            {
                return Err(format!("session {id} has no agent {agent}"));
            }
            let message: String = cx.derive("message")[..8]
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            if !session.messages.iter().any(|m| m.id == message) {
                let author = cx.agent_from_outside();
                let now = cx.clock.now_ms();
                doc.change(|tx| {
                    schema::push_message(tx, &message, &author, text, MessageStatus::Complete, now);
                    if let Some(agent) = &agent {
                        schema::set_recipient(tx, &message, &Author::Agent(agent.clone()));
                    }
                })
                .map_err(|e| format!("couldn't post to session {id}: {e:#}"))?;
            }
            let details = SendMessage {
                session: id.as_str().to_owned(),
                title,
                agent,
                message,
                text: text.to_owned(),
                archived,
            };
            Ok(serde_json::to_value(details).expect("details serialize"))
        }
        .boxed()
    }

    fn for_model(&self, details: &Json) -> Option<String> {
        let details: SendMessage = serde_json::from_value(details.clone()).ok()?;
        let to = match &details.agent {
            Some(agent) => format!("{agent} in session {}", details.session),
            None => format!("session {}", details.session),
        };
        if details.archived {
            return Some(format!(
                "Sent to {to} ({}), but the user has archived it, so it won't answer until they bring it back.",
                details.title
            ));
        }
        Some(format!(
            "Sent to {to} ({}). An answer will arrive as a new message from it.",
            details.title
        ))
    }
}

struct ReactTool;

impl Tool for ReactTool {
    fn name(&self) -> &'static str {
        "react"
    }

    fn description(&self) -> &'static str {
        "Reacts with an emoji to the latest message someone else wrote before your reply, such as 👍 to acknowledge it, or ✅ to say it's done. \
        It's for when a whole reply would say no more than the emoji: the user sees it on the message, but nobody is asked to answer it. \
        A message from another session is reacted to here only, so its sender isn't told; answer it with send_message instead."
    }

    fn parameters(&self) -> Json {
        json!({
            "type": "object",
            "properties": {
                "emoji": { "type": "string", "description": "A single emoji, or its shortcode, such as 👍 or :+1:." },
                "remove": { "type": "boolean", "description": "Take the reaction off rather than adding it." },
            },
            "required": ["emoji"],
        })
    }

    /// Adding a reaction already there, or removing one that isn't, changes nothing.
    fn idempotent(&self) -> bool {
        true
    }

    fn run<'a>(&'a self, cx: Context<'a>, arguments: Json) -> BoxFuture<'a, Result<Json, String>> {
        async move {
            let Some(given) = arguments.get("emoji").and_then(Json::as_str) else {
                return Err("`emoji` must be a string".to_owned());
            };
            let emoji = schema::emoji(given)
                .ok_or_else(|| format!("{given:?} isn't a single emoji or an emoji's shortcode"))?;
            let removed = match arguments.get("remove") {
                None | Some(Json::Null) => false,
                Some(Json::Bool(remove)) => *remove,
                Some(_) => return Err("`remove` must be true or false".to_owned()),
            };
            let doc = cx
                .store
                .get(&DocId::Session(cx.session.clone()))
                .map_err(|e| format!("couldn't read the session: {e:#}"))?;
            let session = doc
                .read(Session::read)
                .map_err(|e| format!("couldn't read the session: {e:#}"))?;
            let reply = session
                .messages
                .iter()
                .position(|m| m.calls.iter().any(|c| c.id == cx.call))
                .unwrap_or(session.messages.len());
            let message = session.messages[..reply]
                .iter()
                .rev()
                .find(|m| {
                    &m.author != cx.agent
                        && m.visible_to(cx.agent)
                        && m.status == MessageStatus::Complete
                        && m.reactable()
                })
                .ok_or("there's no message from anyone else to react to")?;
            let now = cx.clock.now_ms();
            doc.change(|tx| {
                if removed {
                    schema::remove_reaction(tx, &message.id, emoji, cx.agent);
                } else {
                    schema::add_reaction(tx, &message.id, emoji, cx.agent, now);
                }
            })
            .map_err(|e| format!("couldn't react: {e:#}"))?;
            let details = React {
                emoji: emoji.to_owned(),
                message: message.id.clone(),
                author: message.author.label().to_owned(),
                excerpt: crate::sessions::excerpt(&message.text, 60),
                removed,
            };
            Ok(serde_json::to_value(details).expect("details serialize"))
        }
        .boxed()
    }

    fn for_model(&self, details: &Json) -> Option<String> {
        let details: React = serde_json::from_value(details.clone()).ok()?;
        let did = if details.removed {
            "Took off"
        } else {
            "Reacted"
        };
        Some(format!(
            "{did} {} on the message starting \"{}\".",
            details.emoji, details.excerpt
        ))
    }
}

struct CreateSessionTool;

/// A repository `create_session` is asked to give the new session.
#[derive(serde::Deserialize)]
struct RepositoryArgument {
    url: String,
    #[serde(default)]
    branch: Option<String>,
}

#[derive(serde::Deserialize)]
struct CreateSessionArguments {
    title: String,
    message: String,
    #[serde(default)]
    agents: Vec<String>,
    #[serde(default)]
    repositories: Vec<RepositoryArgument>,
    #[serde(default)]
    inherit_repositories: bool,
}

impl Tool for CreateSessionTool {
    fn name(&self) -> &'static str {
        "create_session"
    }

    fn description(&self) -> &'static str {
        "Starts a new session, with its own agent and sandbox, to hand it a task, and returns its id. \
        Your message is its first, from you, so its agent knows who to answer; it can see none of your session, so the message should say everything the task needs. \
        If its agent has the send_message tool, it can answer with a message back to you, which arrives here as a new message and starts a new reply of yours, so don't wait for an answer, in this call or by sleeping; otherwise, read its session with read_session to see how it went. \
        Repositories given are cloned into its sandbox before its first command. \
        `inherit_repositories` gives it every repository of this session too, from the same URL and branch, under the same names, leaving out any that couldn't be cloned."
    }

    fn parameters(&self) -> Json {
        json!({
            "type": "object",
            "properties": {
                "title": { "type": "string", "description": "The new session's title, as the user will see it listed." },
                "message": { "type": "string", "description": "The first message, the task for its agent." },
                "agents": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "The agent templates it gets, by name. Leave it out for the default agent.",
                },
                "repositories": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "url": { "type": "string", "description": "Where to clone the repository from." },
                            "branch": { "type": "string", "description": "The branch to start from, by default the repository's default branch." },
                        },
                        "required": ["url"],
                    },
                    "description": "Repositories to clone into its sandbox.",
                },
                "inherit_repositories": {
                    "type": "boolean",
                    "description": "Whether to give it this session's repositories too, before any listed in `repositories`. They start from the branch this session started from, not from your commits.",
                },
            },
            "required": ["title", "message"],
        })
    }

    /// The new session and its first message are named from the call, so a call run again finds them already made.
    fn idempotent(&self) -> bool {
        true
    }

    fn run<'a>(&'a self, cx: Context<'a>, arguments: Json) -> BoxFuture<'a, Result<Json, String>> {
        async move {
            let arguments: CreateSessionArguments =
                serde_json::from_value(arguments).map_err(|e| format!("{e}"))?;
            if arguments.title.trim().is_empty() {
                return Err("`title` mustn't be empty".to_owned());
            }
            if arguments.message.trim().is_empty() {
                return Err("`message` mustn't be empty".to_owned());
            }
            let Author::Agent(creator) = cx.agent else {
                return Err("only an agent can create a session".to_owned());
            };
            // One that couldn't be cloned here would only fail again there.
            let inherited: Vec<_> = if arguments.inherit_repositories {
                read_session(cx.store, cx.session)?
                    .repositories
                    .into_iter()
                    .filter(|r| r.error.is_none())
                    .collect()
            } else {
                Vec::new()
            };
            // A repository given that's already inherited, from the same URL and branch, isn't given twice.
            let given: Vec<RepositoryArgument> = arguments
                .repositories
                .into_iter()
                .filter(|g| {
                    !inherited
                        .iter()
                        .any(|r| r.url == g.url && r.branch == g.branch)
                })
                .collect();
            let id = SessionId::from_bytes(
                cx.derive("session")[..8]
                    .try_into()
                    .expect("16 bytes hold 8"),
            );
            let message_id: String = cx.derive("first message")[..8]
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            let now = cx.clock.now_ms();
            let index = cx
                .store
                .get(&DocId::Index)
                .map_err(|e| format!("couldn't read the index: {e:#}"))?;
            let listed = match index.read(Index::read) {
                // A call run again after the user deleted what it created mustn't bring that back.
                Ok(index) if index.is_deleted(&id) => {
                    return Err(format!(
                        "the session this call created, {id}, has since been deleted"
                    ));
                }
                Ok(index) => index.get(&id).is_some(),
                Err(_) => false,
            };

            // A call run again after it listed the session has nothing left to do, even if a template it named has since gone.
            if !listed {
                let catalogue = cx
                    .store
                    .get(&DocId::Agents)
                    .and_then(|agents| Ok(agents.read(Catalogue::read)?))
                    .map_err(|e| format!("couldn't read the agent templates: {e:#}"))?;
                let mut agents: Vec<Instance> = Vec::new();
                for template in &arguments.agents {
                    if catalogue.get(template).is_none() {
                        return Err(format!("there's no agent template named {template}"));
                    }
                    if agents.iter().any(|a| &a.id == template) {
                        return Err(format!("{template} is given twice"));
                    }
                    agents.push(Instance {
                        id: template.clone(),
                        template: template.clone(),
                    });
                }

                // The document is written before the session is listed, so the session's agent finds everything in place when it starts, and a call run again after a crash between the two finds the message there and only lists the session.
                let doc = cx
                    .store
                    .get(&DocId::Session(id.clone()))
                    .map_err(|e| format!("couldn't create the session: {e:#}"))?;
                let written = doc
                    .read(Session::read)
                    .is_ok_and(|s| s.messages.iter().any(|m| m.id == message_id));
                if !written {
                    doc.change(|tx| {
                        if !agents.is_empty() {
                            schema::set_agents(tx, &agents);
                        }
                        for repository in &inherited {
                            schema::add_repository(
                                tx,
                                &repository.name,
                                &repository.url,
                                repository.branch.as_deref(),
                            );
                        }
                        for repository in &given {
                            schema::add_repository_at(
                                tx,
                                &repository.url,
                                repository.branch.as_deref(),
                            );
                        }
                        schema::push_message(
                            tx,
                            &message_id,
                            &cx.agent_from_outside(),
                            &arguments.message,
                            MessageStatus::Complete,
                            now,
                        );
                    })
                    .map_err(|e| format!("couldn't write the session: {e:#}"))?;
                }
                index
                    .change(|tx| {
                        schema::add_session(tx, &id, &arguments.title, now);
                        schema::add_link(
                            tx,
                            &id,
                            &Link {
                                kind: LinkKind::CreatedBy,
                                session: cx.session.clone(),
                                agent: None,
                                other_agent: Some(creator.clone()),
                            },
                        );
                    })
                    .map_err(|e| format!("couldn't list the session: {e:#}"))?;
            }

            // Read from the new session, since the caller's repositories may have changed since a run that a crash cut off wrote it.
            let repositories = read_session(cx.store, &id)?
                .repositories
                .into_iter()
                .map(|r| r.url)
                .collect();
            let details = CreateSession {
                id: id.as_str().to_owned(),
                title: arguments.title,
                agents: arguments.agents,
                repositories,
            };
            Ok(serde_json::to_value(details).expect("details serialize"))
        }
        .boxed()
    }

    fn for_model(&self, details: &Json) -> Option<String> {
        let details: CreateSession = serde_json::from_value(details.clone()).ok()?;
        Some(format!(
            "Created session {} ({}), which has your message. If its agent can send messages, its answer will arrive as a message to you; otherwise read its session to see how it went.",
            details.id, details.title
        ))
    }
}

/// An optional string argument, refusing one that isn't a string.
fn optional_string<'a>(arguments: &'a Json, name: &str) -> Result<Option<&'a str>, String> {
    match arguments.get(name) {
        None | Some(Json::Null) => Ok(None),
        Some(Json::String(value)) => Ok(Some(value)),
        Some(_) => Err(format!("`{name}` must be a string")),
    }
}

/// Commits, a line each, by the start of their ids and their subjects.
fn commit_list(commits: &[Commit]) -> String {
    commits
        .iter()
        .map(|c| format!("{} {}", c.id.get(..12).unwrap_or(&c.id), c.subject))
        .collect::<Vec<_>>()
        .join("\n")
}

struct ExportTool;

impl Tool for ExportTool {
    fn name(&self) -> &'static str {
        "export"
    }

    fn description(&self) -> &'static str {
        "Exports the commits on a branch of one of this session's repositories, those after the commit it was cloned at, as they are now, and returns the export's id. \
        The export doesn't change when the branch does, so it's how to hand finished work on: the user can read it as a patch, and an agent in another session working on the same repository can bring its commits in with the import tool, given this session's id and the export's. \
        Commit everything you want in it first; uncommitted changes aren't exported."
    }

    fn parameters(&self) -> Json {
        json!({
            "type": "object",
            "properties": {
                "repository": { "type": "string", "description": "The repository's name, its directory in /workspace. It can be left out if the session has only one." },
                "branch": { "type": "string", "description": "The branch to export, by default the one checked out." },
                "description": { "type": "string", "description": "A line saying what the commits do, for whoever reads or imports them." },
            },
        })
    }

    /// The export is named from the call, and its refs are never moved once made, so running it again returns the export it first made.
    fn idempotent(&self) -> bool {
        true
    }

    fn run<'a>(&'a self, cx: Context<'a>, arguments: Json) -> BoxFuture<'a, Result<Json, String>> {
        async move {
            let repository = optional_string(&arguments, "repository")?;
            let branch = optional_string(&arguments, "branch")?;
            let description = optional_string(&arguments, "description")?
                .map(str::trim)
                .filter(|d| !d.is_empty());
            let repositories = read_session(cx.store, cx.session)?.repositories;
            let repository = match repository {
                Some(name) => repositories
                    .iter()
                    .find(|r| r.name == name)
                    .ok_or_else(|| format!("this session has no repository {name}"))?,
                None => {
                    let cloned: Vec<_> = repositories.iter().filter(|r| r.base.is_some()).collect();
                    match cloned.as_slice() {
                        [only] => *only,
                        [] => return Err("this session has no repository cloned into its sandbox".to_owned()),
                        several => {
                            let names: Vec<_> = several.iter().map(|r| r.name.as_str()).collect();
                            return Err(format!(
                                "this session has several repositories, so `repository` must name one of {}",
                                names.join(", ")
                            ));
                        }
                    }
                }
            };
            let id: String = cx.derive("export")[..8]
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            let exported = cx
                .repositories
                .export(cx.store, cx.sandboxes, cx.session, &repository.name, branch, &id)
                .await
                .map_err(|e| format!("{e:#}"))?;
            let record = ExportRecord {
                id: id.clone(),
                repository: repository.name.clone(),
                url: exported.url,
                branch: exported.branch.clone(),
                base: exported.base.clone(),
                tip: exported.tip.clone(),
                commits: exported.commits.len() as u64,
                agent: match cx.agent {
                    Author::Agent(agent) => Some(agent.clone()),
                    _ => None,
                },
                description: description.map(str::to_owned),
                created: cx.clock.now_ms(),
            };
            cx.store
                .get(&DocId::Session(cx.session.clone()))
                .and_then(|doc| doc.change(|tx| schema::add_export(tx, &record)))
                .map_err(|e| format!("couldn't record the export: {e:#}"))?;
            let details = Export {
                id,
                session: cx.session.as_str().to_owned(),
                repository: repository.name.clone(),
                branch: exported.branch,
                base: exported.base,
                tip: exported.tip,
                commits: exported.commits,
                description: record.description,
            };
            Ok(serde_json::to_value(details).expect("details serialize"))
        }
        .boxed()
    }

    fn for_model(&self, details: &Json) -> Option<String> {
        let details: Export = serde_json::from_value(details.clone()).ok()?;
        Some(format!(
            "Exported {} commit(s) of {}, branch {}, after {}, as export {} of session {}:\n{}\n\nThe user can read it as a patch. An agent in another session working on the same repository can bring these commits in with the import tool, given session {} and export {}.",
            details.commits.len(),
            details.repository,
            details.branch,
            details.base,
            details.id,
            details.session,
            commit_list(&details.commits),
            details.session,
            details.id,
        ))
    }
}

struct ImportTool;

impl Tool for ImportTool {
    fn name(&self) -> &'static str {
        "import"
    }

    fn description(&self) -> &'static str {
        "Brings the commits of another session's export into this session's clone of the same repository, as the ref imports/<session>/<export>, keeping their ids, and lists them. \
        It doesn't change your branches or files: cherry-pick, merge or rebase onto the commits yourself, as the result says. \
        This session needs a repository cloned from the same URL the export was made from."
    }

    fn parameters(&self) -> Json {
        json!({
            "type": "object",
            "properties": {
                "session": { "type": "string", "description": "The id of the session the export was made in." },
                "export": { "type": "string", "description": "The export's id, as the export tool gave it." },
            },
            "required": ["session", "export"],
        })
    }

    /// Fetching the same commits to the same ref again changes nothing.
    fn idempotent(&self) -> bool {
        true
    }

    fn run<'a>(&'a self, cx: Context<'a>, arguments: Json) -> BoxFuture<'a, Result<Json, String>> {
        async move {
            let Some(from) = arguments.get("session").and_then(Json::as_str) else {
                return Err("`session` must be a string".to_owned());
            };
            let Some(id) = arguments.get("export").and_then(Json::as_str) else {
                return Err("`export` must be a string".to_owned());
            };
            let (from, title, _, _) = cx.other_session(from)?;
            let export = read_session(cx.store, &from)?
                .exports
                .into_iter()
                .find(|e| e.id == id)
                .ok_or_else(|| format!("session {from} has no export {id}"))?;
            // A repository added since the last command is cloned in first, as a command would.
            if let Err(e) = cx
                .repositories
                .prepare(cx.store, cx.sandboxes, cx.session)
                .await
            {
                tracing::warn!(
                    "couldn't prepare session {}'s repositories: {e:#}",
                    cx.session
                );
            }
            let imported = cx
                .repositories
                .import(cx.store, cx.sandboxes, &from, &export, cx.session)
                .await
                .map_err(|e| format!("{e:#}"))?;
            let details = Import {
                session: from.as_str().to_owned(),
                title,
                export: export.id,
                repository: imported.repository,
                reference: imported.reference,
                base: imported.base,
                tip: imported.tip,
                commits: imported.commits,
            };
            Ok(serde_json::to_value(details).expect("details serialize"))
        }
        .boxed()
    }

    fn for_model(&self, details: &Json) -> Option<String> {
        let details: Import = serde_json::from_value(details.clone()).ok()?;
        Some(format!(
            "Fetched export {} of session {} ({}) into /workspace/{} as {}, {} commit(s) after {}:\n{}\n\nYour branches and files are as they were. To apply the commits on top of your branch, run `git cherry-pick {}..{}` in /workspace/{}, or merge {}.",
            details.export,
            details.session,
            details.title,
            details.repository,
            details.reference,
            details.commits.len(),
            details.base,
            commit_list(&details.commits),
            details.base,
            details.reference,
            details.repository,
            details.reference,
        ))
    }
}

/// How far ahead a reminder can be set.
const REMIND_MOST: Duration = Duration::from_secs(366 * 24 * 60 * 60);

/// The longest note a reminder can carry, in bytes.
const REMIND_NOTE: usize = 4 * 1024;

/// What the model is told a reminder does, after saying when it's due.
const REMINDER_ARRIVES: &str = "It will arrive here as a notice from the server, which starts a new reply of yours, so don't wait for it, such as by sleeping or polling with a command: once you've nothing else to do, end your reply.";

/// The `note` argument of a reminder tool.
const REMIND_NOTE_PARAMETER: &str = "What to remind yourself of, written so it makes sense on its own when it arrives, such as what to check and why.";

struct RemindAtTool;

impl Tool for RemindAtTool {
    fn name(&self) -> &'static str {
        "remind_at"
    }

    fn description(&self) -> &'static str {
        "Sets a reminder for a date and time, which arrives as a notice from the server once it's due, starting a new reply of yours with your note. \
        Use it to come back to something at a set time, such as a meeting or a deadline; for a time counted from now, use remind_in. \
        Message tags give times in UTC, and the user's messages their local time too; a time can be given with any offset, in a named time zone, or in the user's, written [user]."
    }

    fn parameters(&self) -> Json {
        json!({
            "type": "object",
            "properties": {
                "time": {
                    "type": "string",
                    "description": "When it's due: an RFC 3339 time with an offset, such as 2027-01-02T09:00:00Z or 2027-01-02T09:00:00+13:00, or a local time with an IANA time zone in brackets, such as 2027-01-02T09:00[Pacific/Auckland], which accounts for daylight saving. [user] names the user's time zone, the one their messages' local time is in, such as 2027-01-02T09:00[user] for nine in their morning.",
                },
                "note": { "type": "string", "description": REMIND_NOTE_PARAMETER },
            },
            "required": ["time", "note"],
        })
    }

    /// Running a call again finds the reminder it set, by the call's id.
    fn idempotent(&self) -> bool {
        true
    }

    fn run<'a>(&'a self, cx: Context<'a>, arguments: Json) -> BoxFuture<'a, Result<Json, String>> {
        async move {
            let Some(given) = arguments.get("time").and_then(Json::as_str) else {
                return Err("`time` must be a string".to_owned());
            };
            let (due, zone) = parse_time(given, || user_time_zone(&cx))?;
            let zone = zone.or_else(|| user_time_zone(&cx));
            set_reminder(&cx, &arguments, due.as_millisecond(), zone)
        }
        .boxed()
    }

    fn for_model(&self, details: &Json) -> Option<String> {
        reminder_for_model(details)
    }
}

struct RemindInTool;

impl Tool for RemindInTool {
    fn name(&self) -> &'static str {
        "remind_in"
    }

    fn description(&self) -> &'static str {
        "Sets a reminder for a while from now, which arrives as a notice from the server once it's due, starting a new reply of yours with your note. \
        Use it to come back to something later, such as to check on a build or on another session's work; for a set date and time, use remind_at."
    }

    fn parameters(&self) -> Json {
        json!({
            "type": "object",
            "properties": {
                "after": {
                    "type": "string",
                    "description": "How long from now it's due, such as 90s, 20m, 1h30m, 2 days or PT4H.",
                },
                "note": { "type": "string", "description": REMIND_NOTE_PARAMETER },
            },
            "required": ["after", "note"],
        })
    }

    /// Running a call again finds the reminder it set, by the call's id, so it isn't pushed back either.
    fn idempotent(&self) -> bool {
        true
    }

    fn run<'a>(&'a self, cx: Context<'a>, arguments: Json) -> BoxFuture<'a, Result<Json, String>> {
        async move {
            let after = match arguments.get("after") {
                Some(Json::String(given)) => parse_span(given)?,
                Some(Json::Number(n)) => {
                    let secs = n.as_i64().ok_or(
                        "`after` must be a whole number of seconds, or a duration such as 20m",
                    )?;
                    jiff::Span::new()
                        .try_seconds(secs)
                        .map_err(|_| format!("{secs} seconds is too long"))?
                }
                _ => return Err("`after` must be a duration, such as 20m or 1h30m".to_owned()),
            };
            let due = due_after(cx.clock.now_ms(), after)
                .ok_or_else(|| format!("{} from now is too far ahead", arguments["after"]))?;
            set_reminder(&cx, &arguments, due, user_time_zone(&cx))
        }
        .boxed()
    }

    fn for_model(&self, details: &Json) -> Option<String> {
        reminder_for_model(details)
    }
}

/// What the brackets of a time given to `remind_at` hold to mean the user's time zone, whatever case it's written in.
const USER_ZONE: &str = "user";

/// The time `remind_at` was given: an RFC 3339 time with an offset, or an RFC 9557 one naming a time zone, with the zone it names.
///
/// A zone named [`USER_ZONE`] is the user's, which `user` is asked for only then, and which the time is read in.
fn parse_time(
    given: &str,
    user: impl FnOnce() -> Option<String>,
) -> Result<(jiff::Timestamp, Option<String>), String> {
    let given = given.trim();
    if let Some((time, rest)) = given.split_once('[') {
        // Only the first brackets name the zone; any after are RFC 9557's other annotations.
        let (named, after) = rest.split_once(']').unwrap_or((rest, ""));
        let parsed = if named.eq_ignore_ascii_case(USER_ZONE) {
            let zone = user().ok_or(
                "the user's time zone isn't known, as no client of theirs has said it yet, so ask them which they're in, and name it instead",
            )?;
            format!("{time}[{zone}]{after}").parse::<jiff::ZonedDateTime>()
        } else {
            given.parse::<jiff::ZonedDateTime>()
        };
        // The zone as the database names it, rather than as written, which may be flagged critical or in another case.
        return parsed
            .map(|zoned| {
                let zone = zoned.time_zone().iana_name().map(str::to_owned);
                (zoned.timestamp(), zone)
            })
            .map_err(|e| format!("{given:?} isn't a time in a time zone the server knows: {e}"));
    }
    given.parse::<jiff::Timestamp>().map(|t| (t, None)).map_err(|e| {
        format!(
            "{given:?} isn't a time with an offset, such as 2027-01-02T09:00:00Z, or in a named time zone, such as 2027-01-02T09:00[Pacific/Auckland], or in the user's, such as 2027-01-02T09:00[user]: {e}"
        )
    })
}

/// The IANA name of the time zone the user is in: the one their last message in the session was sent from, if its client said, or else the one the server last saw them in on any session.
fn user_time_zone(cx: &Context<'_>) -> Option<String> {
    let session = read_session(cx.store, cx.session).ok()?;
    let here = session
        .messages
        .iter()
        .rev()
        .filter(|m| m.author == Author::User)
        .find_map(|m| m.metadata.time_zone.as_deref().and_then(known_zone));
    here.or_else(|| {
        cx.store
            .get(&DocId::Index)
            .ok()?
            .read(schema::user_time_zone)
    })
}

/// The duration `remind_in` was given, in jiff's friendly format, such as `1h30m` or `2 days`, or as ISO 8601, such as `PT1H30M`.
fn parse_span(given: &str) -> Result<jiff::Span, String> {
    let given = given.trim();
    given
        .parse::<jiff::Span>()
        .map_err(|e| format!("{given:?} isn't a duration, such as 20m, 1h30m or 2 days: {e}"))
}

/// When a reminder set at `now` is due `after` it, both in milliseconds since the Unix epoch, or `None` if that's out of range.
///
/// It's counted in UTC, where every day is 24 hours, so days and weeks mean what they say.
fn due_after(now: i64, after: jiff::Span) -> Option<i64> {
    let due = jiff::Timestamp::from_millisecond(now)
        .ok()?
        .to_zoned_datetime(jiff::tz::TimeZone::UTC)
        .checked_add(after)
        .ok()?;
    Some(due.timestamp().as_millisecond())
}

/// Records a reminder due at `due`, in milliseconds since the Unix epoch, with the call's note, for the agent making the call, returning the call's details.
///
/// The reminder is named by the call's id, so a call run again after a crash finds the one it set.
/// It keeps `time_zone`, the one it was given in or else the user's, so when it's due is also told in that zone's local time.
fn set_reminder(
    cx: &Context<'_>,
    arguments: &Json,
    due: i64,
    time_zone: Option<String>,
) -> Result<Json, String> {
    let note = match arguments.get("note") {
        Some(Json::String(note)) if !note.trim().is_empty() => note.trim(),
        Some(Json::String(_)) => return Err("`note` can't be empty".to_owned()),
        _ => return Err("`note` must be a string".to_owned()),
    };
    if note.len() > REMIND_NOTE {
        return Err(format!(
            "`note` is {} bytes, more than the {REMIND_NOTE} a reminder can carry",
            note.len()
        ));
    }
    let Author::Agent(agent) = cx.agent else {
        return Err("only agents can set reminders".to_owned());
    };
    let doc = cx
        .store
        .get(&DocId::Session(cx.session.clone()))
        .map_err(|e| format!("couldn't read the session: {e:#}"))?;
    // A call run again keeps what the first run set, including when it's due, rather than counting from now again.
    let existing = doc
        .read(Session::read)
        .map_err(|e| format!("couldn't read the session: {e:#}"))?
        .reminders
        .into_iter()
        .find(|r| r.id == cx.call);
    let reminder = match existing {
        Some(reminder) => reminder,
        None => {
            let now = cx.clock.now_ms();
            if due <= now {
                return Err(format!(
                    "{} has already passed: it's {} now",
                    utc(due),
                    utc(now)
                ));
            }
            let most = REMIND_MOST.as_millis() as i64;
            if due - now > most {
                return Err(format!(
                    "{} is more than {} days ahead, further than a reminder can be set",
                    utc(due),
                    REMIND_MOST.as_secs() / 86_400
                ));
            }
            let reminder = schema::Reminder {
                id: cx.call.to_owned(),
                agent: agent.clone(),
                note: note.to_owned(),
                due,
                time_zone,
                created: now,
                delivered: None,
            };
            doc.change(|tx| schema::add_reminder(tx, &reminder))
                .map_err(|e| format!("couldn't set the reminder: {e:#}"))?;
            reminder
        }
    };
    let details = Reminder {
        local: reminder
            .time_zone
            .as_deref()
            .and_then(|zone| local(reminder.due, zone)),
        due: utc(reminder.due),
        after: ((reminder.due - reminder.created).max(0) / 1000) as u64,
        note: reminder.note,
    };
    Ok(serde_json::to_value(details).expect("details serialize"))
}

fn reminder_for_model(details: &Json) -> Option<String> {
    let details: Reminder = serde_json::from_value(details.clone()).ok()?;
    let when = match &details.local {
        Some(local) => format!("{local} ({})", details.due),
        None => details.due,
    };
    Some(format!(
        "Set a reminder for {when}, {} from when it was set. {REMINDER_ARRIVES}",
        short_duration(details.after)
    ))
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

/// How much of a fetched text `fetch` reads at once, in bytes, so that a page and what's said around it are handed to the model whole, short of [`LIMIT`].
const PAGE: usize = 24 * 1024;

/// How many lines around each match `fetch` shows when searching, unless told otherwise.
const CONTEXT: u64 = 2;

/// The most lines around each match `fetch` shows, however many it's asked for.
const MAX_CONTEXT: u64 = 50;

struct FetchTool;

impl Tool for FetchTool {
    fn name(&self) -> &'static str {
        "fetch"
    }

    fn description(&self) -> &'static str {
        "Fetches an http or https URL and reads it as text: an HTML page as Markdown, reduced to its article, JSON pretty-printed, and other text as it is. \
        A long text is read a page of lines at a time: call fetch again on the same URL with `offset` set to read on, or with `pattern` to find the lines matching a regular expression. \
        Fetches are cached for every agent, so reading on doesn't fetch the URL again; a result from the cache says when it was fetched, and `refresh` fetches it again. \
        A body that isn't text, such as an image, a PDF or an archive, isn't shown; download it into your sandbox with the download tool, if you have it, to work on it there. \
        Fetching from a host the user hasn't allowed asks them first, and waits for their answer."
    }

    fn parameters(&self) -> Json {
        json!({
            "type": "object",
            "properties": {
                "url": { "type": "string", "description": "The http or https URL to fetch." },
                "raw": { "type": "boolean", "description": "Read HTML as it came, rather than as Markdown, and JSON without pretty-printing it." },
                "refresh": { "type": "boolean", "description": "Fetch it again even if it's cached." },
                "offset": { "type": "integer", "minimum": 1, "description": "The line to start reading at, counting from 1." },
                "limit": { "type": "integer", "minimum": 1, "description": "The most lines to read; by default as many as fit in one result." },
                "pattern": { "type": "string", "description": "A regular expression to search the text for, in Rust's syntax, such as `(?i)install`, showing the matching lines with those around them rather than reading in order." },
                "context": { "type": "integer", "minimum": 0, "maximum": 50, "description": "How many lines to show around each match, 2 by default." },
            },
            "required": ["url"],
        })
    }

    /// It only reads the cache, or fetches into it, and reading the web is assumed to change nothing.
    fn idempotent(&self) -> bool {
        true
    }

    fn run<'a>(&'a self, cx: Context<'a>, arguments: Json) -> BoxFuture<'a, Result<Json, String>> {
        async move {
            let Some(url) = arguments.get("url").and_then(Json::as_str) else {
                return Err("`url` must be a string".to_owned());
            };
            let raw = optional_bool(&arguments, "raw")?;
            let refresh = optional_bool(&arguments, "refresh")?;
            let offset = optional_count(&arguments, "offset")?.unwrap_or(1).max(1);
            let limit = optional_count(&arguments, "limit")?;
            let pattern = optional_string(&arguments, "pattern")?;
            let context = optional_count(&arguments, "context")?
                .unwrap_or(CONTEXT)
                .min(MAX_CONTEXT);
            let pattern = pattern
                .map(|p| regex::Regex::new(p).map(|r| (p, r)))
                .transpose()
                .map_err(|e| format!("`pattern` isn't a regular expression: {e}"))?;
            let (download, cached) = cx
                .fetches
                .get(url, refresh, cx.clock.now_ms(), &|host| {
                    let cx = &cx;
                    async move { grants::ensure(cx, FETCH, &host).await }.boxed()
                })
                .await?;
            let (form, text) = cx
                .fetches
                .text(&download, raw)
                .await
                .map_err(|e| format!("{e:#}"))?;
            let mut details = Fetch {
                url: download.url,
                final_url: download.final_url,
                status: download.status,
                content_type: download.content_type,
                bytes: download.bytes,
                fetched_at: download.fetched_at,
                cached,
                download: download.id,
                form: if raw && form == Form::Html {
                    "html"
                } else {
                    form.name()
                }
                .to_owned(),
                ..Fetch::default()
            };
            let Some(text) = text else {
                return Ok(serde_json::to_value(details).expect("details serialize"));
            };
            details.title = text.title;
            let lines: Vec<&str> = text.text.lines().collect();
            details.lines = lines.len() as u64;
            match pattern {
                Some((source, pattern)) => {
                    details.pattern = Some(source.to_owned());
                    let (matches, shown) = search(&lines, &pattern, context);
                    details.matches = matches;
                    details.text = shown;
                }
                None => {
                    let (first, last, shown) = page(&lines, offset, limit);
                    (details.first, details.last, details.text) = (first, last, shown);
                }
            }
            Ok(serde_json::to_value(details).expect("details serialize"))
        }
        .boxed()
    }

    fn for_model(&self, details: &Json) -> Option<String> {
        let details: Fetch = serde_json::from_value(details.clone()).ok()?;
        let mut text = fetched(
            &details.url,
            &details.final_url,
            details.status,
            &details.content_type,
            details.bytes,
            details.fetched_at,
            details.cached,
        );
        if details.form == "binary" {
            text.push_str("\n\nIt isn't text, so it isn't shown. To work on it, download it into your sandbox with the download tool, if you have it.");
            return Some(text);
        }
        if let Some(title) = &details.title {
            text.push_str(&format!("\nTitle: {title}"));
        }
        if details.lines == 0 {
            text.push_str("\n\n(It's empty.)");
            return Some(text);
        }
        if let Some(pattern) = &details.pattern {
            if details.matches == 0 {
                text.push_str(&format!(
                    "\n\nNo line of its {} matches `{pattern}`.",
                    details.lines
                ));
                return Some(text);
            }
            text.push_str(&format!("\n\n{}", details.text));
            let shown = details.text.lines().filter(|l| is_match_line(l)).count() as u64;
            text.push_str(&format!(
                "\n\n({} of its {} lines match `{pattern}`{}; read around one with `offset`.)",
                details.matches,
                details.lines,
                if shown < details.matches {
                    format!(", of which the first {shown} are shown")
                } else {
                    String::new()
                },
            ));
            return Some(text);
        }
        if details.first == 0 {
            text.push_str(&format!(
                "\n\n(It has {} lines, so there's nothing from line {}.)",
                details.lines,
                details.lines + 1
            ));
            return Some(text);
        }
        text.push_str(&format!("\n\n{}", details.text));
        if details.first == 1 && details.last == details.lines {
            return Some(text);
        }
        text.push_str(&format!(
            "\n\n(Lines {} to {} of {}.",
            details.first, details.last, details.lines
        ));
        if details.last < details.lines {
            text.push_str(&format!(" Read on with `offset` {}.", details.last + 1));
        }
        text.push(')');
        Some(text)
    }
}

/// The line heading a result of `fetch` or `download`, saying what was fetched, from where and when.
fn fetched(
    url: &str,
    final_url: &str,
    status: u16,
    content_type: &str,
    bytes: u64,
    fetched_at: i64,
    cached: bool,
) -> String {
    let content_type = if content_type.is_empty() {
        "no content type"
    } else {
        content_type
    };
    let mut text = format!(
        "{final_url}: status {status}, {content_type}, {}, fetched at {}",
        size(bytes),
        utc(fetched_at)
    );
    if cached {
        text.push_str(" (cached: set `refresh` to fetch it again)");
    }
    if final_url != url {
        text.push_str(&format!(", redirected from {url}"));
    }
    text.push('.');
    text
}

/// Lines from `offset`, counting from 1, as many as `limit` allows and fit in a [`PAGE`], at least one, cut if it alone is too long, with the first and last line's numbers, both 0 if `offset` is past the end.
fn page(lines: &[&str], offset: u64, limit: Option<u64>) -> (u64, u64, String) {
    let start = (offset - 1) as usize;
    if start >= lines.len() {
        return (0, 0, String::new());
    }
    let most = limit.map_or(usize::MAX, |l| l.max(1) as usize);
    let mut text = String::new();
    let mut last = start;
    for (i, line) in lines.iter().enumerate().skip(start).take(most) {
        if i > start && text.len() + 1 + line.len() > PAGE {
            break;
        }
        if i > start {
            text.push('\n');
        }
        text.push_str(&cut_line(line, PAGE));
        last = i;
    }
    (offset, last as u64 + 1, text)
}

/// The lines matching `pattern`, numbered and marked with `:` as grep does, with `context` lines around each marked with `-`, groups apart separated by `--`, as many as fit in a [`PAGE`]; and how many lines matched in all.
fn search(lines: &[&str], pattern: &regex::Regex, context: u64) -> (u64, String) {
    let matching: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| pattern.is_match(l))
        .map(|(i, _)| i)
        .collect();
    let context = context as usize;
    let mut text = String::new();
    let mut shown_to: Option<usize> = None;
    for &m in &matching {
        let from = m.saturating_sub(context).max(shown_to.map_or(0, |s| s + 1));
        let to = m.saturating_add(context).min(lines.len() - 1);
        if from > to {
            continue;
        }
        let mut group = String::new();
        if shown_to.is_some_and(|s| from > s + 1) {
            group.push_str("--\n");
        }
        let mut full = false;
        for (i, line) in lines.iter().enumerate().take(to + 1).skip(from) {
            let mark = if pattern.is_match(line) { ':' } else { '-' };
            let line = format!("{}{mark} {}\n", i + 1, cut_line(line, 1000));
            // The first group is cut to fit, past its match, rather than left out.
            if text.is_empty() && i > m && group.len() + line.len() > PAGE {
                full = true;
                break;
            }
            group.push_str(&line);
        }
        if !text.is_empty() && text.len() + group.len() > PAGE {
            break;
        }
        text.push_str(&group);
        if full {
            break;
        }
        shown_to = Some(to);
    }
    (matching.len() as u64, text.trim_end().to_owned())
}

/// Whether a line `search` showed is one that matched, rather than one around a match.
fn is_match_line(line: &str) -> bool {
    let digits = line.bytes().take_while(u8::is_ascii_digit).count();
    digits > 0 && line[digits..].starts_with(':')
}

/// `line`, cut to at most `most` bytes with a note of how much was cut.
fn cut_line(line: &str, most: usize) -> std::borrow::Cow<'_, str> {
    if line.len() <= most {
        return line.into();
    }
    let mut end = most;
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{} [{} more bytes on this line]",
        &line[..end],
        line.len() - end
    )
    .into()
}

/// Writes standard input to `$1`, or to `$2` in it if it's a directory or ends in `/`, making the directories it's in, and prints where it wrote it.
const DOWNLOAD_SCRIPT: &str = r#"set -e
path=$1
case $path in
  */) path=$path$2 ;;
  *) if [ -d "$path" ]; then path=$path/$2; fi ;;
esac
mkdir -p -- "$(dirname -- "$path")"
cat > "$path"
printf %s "$(realpath -s -- "$path")""#;

/// How long `download` lets writing the file into the sandbox take.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(60);

struct DownloadTool;

impl Tool for DownloadTool {
    fn name(&self) -> &'static str {
        "download"
    }

    fn description(&self) -> &'static str {
        "Fetches an http or https URL and writes its body, as it came, to a file in your sandbox, making the directories it's in, and says where it wrote it, without the content. \
        Given a directory, or nothing, it names the file as the server named it, or else by the last part of the URL. \
        Use it for what fetch can't show or you'd rather work on with commands, such as an archive, a PDF or a large JSON document. \
        Fetches are cached for every agent, so downloading what was just fetched doesn't fetch it again; `refresh` fetches it again. \
        Fetching from a host the user hasn't allowed asks them first, and waits for their answer."
    }

    fn parameters(&self) -> Json {
        json!({
            "type": "object",
            "properties": {
                "url": { "type": "string", "description": "The http or https URL to fetch." },
                "path": { "type": "string", "description": "Where to write it, relative to /workspace or absolute: a file, which is replaced if it's there, or a directory, an existing one or one ending in `/`, to write it into under its own name; /workspace if left out." },
                "refresh": { "type": "boolean", "description": "Fetch it again even if it's cached." },
            },
            "required": ["url"],
        })
    }

    /// Writing the whole file again leaves what the first write did.
    fn idempotent(&self) -> bool {
        true
    }

    fn run<'a>(&'a self, cx: Context<'a>, arguments: Json) -> BoxFuture<'a, Result<Json, String>> {
        async move {
            let Some(url) = arguments.get("url").and_then(Json::as_str) else {
                return Err("`url` must be a string".to_owned());
            };
            let path = optional_string(&arguments, "path")?
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .unwrap_or("/workspace/");
            let refresh = optional_bool(&arguments, "refresh")?;
            let path = if path.starts_with('/') {
                path.to_owned()
            } else {
                format!("{}/{path}", sandbox::WORKSPACE)
            };
            let (download, cached) = cx
                .fetches
                .get(url, refresh, cx.clock.now_ms(), &|host| {
                    let cx = &cx;
                    async move { grants::ensure(cx, FETCH, &host).await }.boxed()
                })
                .await?;
            let body = cx
                .fetches
                .body(&download)
                .await
                .map_err(|e| format!("{e:#}"))?;
            let finished = cx
                .run(sandbox::Command {
                    args: vec![
                        "sh".to_owned(),
                        "-c".to_owned(),
                        DOWNLOAD_SCRIPT.to_owned(),
                        "sh".to_owned(),
                        path.clone(),
                        download.name().to_owned(),
                    ],
                    dir: String::new(),
                    env: Vec::new(),
                    stdin: body,
                    timeout: DOWNLOAD_TIMEOUT,
                    combine_output: false,
                    limit: 4096,
                })
                .await
                .map_err(|e| format!("{e:#}"))?;
            if finished.ending != Ending::Exited(0) {
                let output = finished.stderr.lossy();
                return Err(format!("couldn't write {path}: {}", output.trim()));
            }
            let path = finished.stdout.lossy();
            let details = Download {
                url: download.url,
                final_url: download.final_url,
                status: download.status,
                content_type: download.content_type,
                bytes: download.bytes,
                fetched_at: download.fetched_at,
                cached,
                download: download.id,
                path,
            };
            Ok(serde_json::to_value(details).expect("details serialize"))
        }
        .boxed()
    }

    fn for_model(&self, details: &Json) -> Option<String> {
        let details: Download = serde_json::from_value(details.clone()).ok()?;
        let text = fetched(
            &details.url,
            &details.final_url,
            details.status,
            &details.content_type,
            details.bytes,
            details.fetched_at,
            details.cached,
        );
        Some(format!("{text}\nWritten to {}.", details.path))
    }
}

/// The most hosts `request_access` asks about in one call.
const MOST_HOSTS: usize = 20;

struct RequestAccessTool;

impl Tool for RequestAccessTool {
    fn name(&self) -> &'static str {
        "request_access"
    }

    fn description(&self) -> &'static str {
        "Asks the user, all at once, to let you fetch from the hosts a task will need, so they can answer once before you start rather than at each fetch. \
        It waits for their answers and says which hosts you may fetch from; hosts they've already allowed or denied are answered at once without asking."
    }

    fn parameters(&self) -> Json {
        json!({
            "type": "object",
            "properties": {
                "hosts": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "The hosts, such as `docs.rs`, or URLs on them.",
                },
                "reason": { "type": "string", "description": "What you need them for, in a sentence, shown to the user." },
            },
            "required": ["hosts", "reason"],
        })
    }

    /// Asking again finds the requests the first run made, and their answers.
    fn idempotent(&self) -> bool {
        true
    }

    fn run<'a>(&'a self, cx: Context<'a>, arguments: Json) -> BoxFuture<'a, Result<Json, String>> {
        async move {
            let Some(given) = arguments.get("hosts").and_then(Json::as_array) else {
                return Err("`hosts` must be a list of hosts".to_owned());
            };
            let reason = optional_string(&arguments, "reason")?
                .map(str::trim)
                .filter(|r| !r.is_empty())
                .ok_or("`reason` must say what you need them for")?;
            let mut hosts: Vec<String> = Vec::new();
            for host in given {
                let host = host.as_str().ok_or("`hosts` must be a list of strings")?;
                let host = if host.contains("://") {
                    fools_bar_protocol::grants::host_of(host)?
                } else {
                    fools_bar_protocol::grants::host_of(&format!("https://{}", host.trim()))
                        .map_err(|_| format!("{host:?} isn't a host"))?
                };
                if !hosts.contains(&host) {
                    hosts.push(host);
                }
            }
            if hosts.is_empty() {
                return Err("`hosts` is empty".to_owned());
            }
            if hosts.len() > MOST_HOSTS {
                return Err(format!("ask for at most {MOST_HOSTS} hosts at once"));
            }
            let outcomes = grants::ensure_all(&cx, FETCH, &hosts, Some(reason)).await?;
            let details = RequestAccess {
                reason: reason.to_owned(),
                hosts: hosts
                    .into_iter()
                    .zip(outcomes)
                    .map(|(host, outcome)| HostAccess {
                        host,
                        allowed: outcome.is_ok(),
                        refused: outcome.err(),
                    })
                    .collect(),
            };
            Ok(serde_json::to_value(details).expect("details serialize"))
        }
        .boxed()
    }

    fn for_model(&self, details: &Json) -> Option<String> {
        let details: RequestAccess = serde_json::from_value(details.clone()).ok()?;
        let lines: Vec<String> = details
            .hosts
            .iter()
            .map(|h| match &h.refused {
                None => format!("- {}: you may fetch from it", h.host),
                Some(why) => format!("- {}: refused, as {why}", h.host),
            })
            .collect();
        Some(lines.join("\n"))
    }
}

fn optional_bool(arguments: &Json, name: &str) -> Result<bool, String> {
    match arguments.get(name) {
        None | Some(Json::Null) => Ok(false),
        Some(Json::Bool(b)) => Ok(*b),
        Some(_) => Err(format!("`{name}` must be true or false")),
    }
}

fn optional_count(arguments: &Json, name: &str) -> Result<Option<u64>, String> {
    match arguments.get(name) {
        None | Some(Json::Null) => Ok(None),
        Some(n) => n
            .as_u64()
            .map(Some)
            .ok_or_else(|| format!("`{name}` must be a whole number, 0 or more")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn searches_merging_matches_close_together() {
        let lines: Vec<String> = (1..=20).map(|n| format!("l{n}")).collect();
        let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
        let pattern = regex::Regex::new("^l(3|5|12)$").unwrap();
        let (matches, text) = search(&lines, &pattern, 1);
        assert_eq!(matches, 3);
        assert_eq!(
            text,
            "2- l2\n3: l3\n4- l4\n5: l5\n6- l6\n--\n11- l11\n12: l12\n13- l13"
        );
    }

    #[test]
    fn searches_within_a_page_however_much_context_is_asked_for() {
        let line = "y".repeat(100);
        let lines: Vec<&str> = std::iter::repeat_n(line.as_str(), 5000).collect();
        let pattern = regex::Regex::new("y").unwrap();
        let (matches, text) = search(&lines, &pattern, u64::MAX);
        assert_eq!(matches, 5000);
        assert!(text.len() <= PAGE, "{}", text.len());
        assert!(text.starts_with("1: y"), "{text}");
    }

    #[test]
    fn pages_at_least_one_line_cut_to_fit() {
        let long = "x".repeat(PAGE + 10);
        let (first, last, text) = page(&[&long, "next"], 1, None);
        assert_eq!((first, last), (1, 1));
        assert!(text.ends_with(" [10 more bytes on this line]"), "{text}");
        assert_eq!(page(&["a"], 2, None), (0, 0, String::new()));
    }

    #[test]
    fn parses_reminder_times_and_durations() {
        let ms = |given: &str| {
            parse_time(given, || Some("Etc/GMT-13".to_owned()))
                .map(|(t, _)| utc(t.as_millisecond()))
        };
        assert_eq!(ms("2027-01-02T09:00:00Z").unwrap(), "2027-01-02T09:00:00Z");
        assert_eq!(
            ms(" 2027-01-02T09:00:00+13:00 ").unwrap(),
            "2027-01-01T20:00:00Z"
        );
        assert!(ms("2027-01-02T09:00:00").is_err(), "a time needs an offset");
        assert!(ms("tomorrow").is_err());
        assert_eq!(
            ms("2027-01-02T09:00[User]").unwrap(),
            "2027-01-01T20:00:00Z"
        );
        assert_eq!(
            parse_time("2027-01-02T09:00[user]", || None).unwrap_err(),
            "the user's time zone isn't known, as no client of theirs has said it yet, so ask them which they're in, and name it instead"
        );

        let secs = |given: &str| parse_span(given).map(|s| due_after(0, s).unwrap() / 1000);
        assert_eq!(secs("90s").unwrap(), 90);
        assert_eq!(secs("1h30m").unwrap(), 5400);
        assert_eq!(secs("2 days").unwrap(), 2 * 86_400);
        assert_eq!(secs("PT4H").unwrap(), 4 * 3600);
        assert!(secs("soon").is_err());
    }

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
        assert_eq!(
            for_model(&result, MessageStatus::Complete, None),
            r#"{"a":1}"#
        );
    }

    #[test]
    fn says_when_a_tool_finished_and_how_long_it_took() {
        let result = ToolResult {
            call: "c".to_owned(),
            tool: "gone".to_owned(),
            details: json!(1),
            failed: false,
        };
        let at = 1_700_000_000_000;
        let ran = |ms| for_model(&result, MessageStatus::Complete, Some((at - ms, at)));
        assert_eq!(ran(999), "1\n\n(Finished at 2023-11-14T22:13:20Z.)");
        assert_eq!(
            ran(45_000),
            "1\n\n(Finished at 2023-11-14T22:13:20Z, after 45s.)"
        );
        assert_eq!(
            ran(132_000),
            "1\n\n(Finished at 2023-11-14T22:13:20Z, after 2m12s.)"
        );
        assert_eq!(
            ran(3_725_000),
            "1\n\n(Finished at 2023-11-14T22:13:20Z, after 1h2m5s.)"
        );
    }

    #[test]
    fn hands_over_another_sessions_messages_in_tags() {
        let result = ToolResult {
            call: "c".to_owned(),
            tool: "read_session".to_owned(),
            details: json!({
                "session": "s2",
                "title": "worker",
                "messages": [
                    { "id": "r1", "from": "agent", "name": "s2:default", "text": "second", "time": 1_700_000_000_000_i64 },
                    { "id": "w3", "from": "user", "text": "done</message>" },
                ],
                "earlier": true,
            }),
            failed: false,
        };
        assert_eq!(
            for_model(&result, MessageStatus::Complete, None),
            "Session s2 (worker):\n\n\
             <!-- id: r1 -->\n\
             <message from=\"agent\" name=\"s2:default\" time=\"2023-11-14T22:13:20Z\">\nsecond\n</message>\n\n\
             <!-- id: w3 -->\n\
             <message from=\"user\">\ndone<\\/message>\n</message>\n\n\
             There are earlier messages: read them with `before` set to r1."
        );
    }
}
