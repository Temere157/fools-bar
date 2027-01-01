//! The terminal client: a list of sessions, and a view of one where you post messages and watch the replies arrive.
//!
//! The sessions list shows the sessions an agent created under the session that created it, with any other links dim beside a session; a session's view starts with all its links, both ways.
//! Each session's line starts with a dot showing what the server is doing with it, filled while it has messages the user hasn't seen, until it's opened.
//! Opening one with messages unseen marks where they start, scrolled into view.
//!
//! A reasoning model's thinking is shown folded to one line above its reply, and tab unfolds all of it in every reply, as there is no per-message cursor to unfold just one.
//! A reply's tool calls follow its text, each with its result, rendered by the tools crate's renderers, folded to a summary and unfolded by tab with the thinking.
//! Under a reply that's no longer being written goes a dim line summing up its metadata.
//! Agents are labelled by their template's display name, if it has one, from the catalogue the server keeps.
//! A new session is given the agent picked from the catalogue below its title.
//! Archived sessions are left out of the list until `a` shows them, dim, after the rest; a session deleted, here or elsewhere, is left for the list as soon as the client hears of it.
//! A draft starting with `/` is a command, with the commands it could be, or the arguments of the one it is, listed above the input as it's typed.
//!
//! Fetches and other actions agents wait on the user for are listed under the session's messages, with the ways of answering numbered for `/allow` and `/deny`; `r` lists every request waiting, from every session, and `g` the grants held beyond single sessions, while `/grants` in a session lists its own and those it inherits.
//! `m` lists the MCP servers agents can call tools from, with their tools, and signs in to them, out of them, or lists their tools again; a reply waiting for the user to sign in to one says so under the session's messages and in the list of requests.
//!
//! Ctrl+C stops the session on screen while it's running, as `/stop` does.
//! Otherwise it quits, but only if pressed twice within [`QUIT_WINDOW`], so a press meant to stop a session that has just gone idle doesn't also quit; the first press says so in the status line.
//!
//! [`App`] holds what's on screen and the client's copies of the documents, and does no I/O, so tests drive it with keys and render it to text; [`run`] connects it to the terminal and the server.

mod grants;
mod mcp;

use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::time::Instant;

use crossterm::event::{Event, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use fools_bar_protocol::commands::{self, Action, Draft, Help};
use fools_bar_protocol::connection::{self, Connection};
use fools_bar_protocol::grants::Reach;
use fools_bar_protocol::replica::ReceiveError;
use fools_bar_protocol::schema::{
    self, Author, Catalogue, DEFAULT_AGENT, Index, IndexEntry, Instance, MessageStatus, Names,
    Session, SessionStatus, TreeEntry,
};
use fools_bar_protocol::wire::{self, ServerMessage};
use fools_bar_protocol::{DocId, Received, Replica, SessionId};
use fools_bar_tools::State;
use fools_bar_tools::styled::{self, Style as Meaning};
use futures::StreamExt;
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, List, ListItem, ListState, Paragraph, Wrap};
use ratatui::{DefaultTerminal, Frame};

/// The dot a session's line in the list starts with, showing what the server is doing with it and whether it has messages the user hasn't seen.
///
/// As in the web UI, it's filled while there's something new and hollow otherwise, and its colour says what the server is doing: blue when idle, dim while queued, yellow while running, and green and blinking while writing a reply.
/// An idle session with nothing new has none.
fn status_marker(status: SessionStatus, unseen: bool) -> Span<'static> {
    let dot = if unseen { "● " } else { "○ " };
    match status {
        SessionStatus::Idle if !unseen => Span::raw("  "),
        SessionStatus::Idle => Span::raw(dot).fg(Color::Blue),
        SessionStatus::Queued => Span::raw(dot).dim(),
        SessionStatus::Running => Span::raw(dot).fg(Color::Yellow),
        SessionStatus::Streaming => Span::raw(dot)
            .fg(Color::Green)
            .add_modifier(Modifier::SLOW_BLINK),
        SessionStatus::Waiting => Span::raw(dot).fg(Color::Magenta),
    }
}

/// The sockets to try for an instance, in order: the user's service, then the system's.
pub fn socket_candidates(instance: &str, runtime_dir: Option<&Path>) -> Vec<PathBuf> {
    let name = format!("fools-bar/{instance}.sock");
    runtime_dir
        .map(|dir| dir.join(&name))
        .into_iter()
        .chain([Path::new("/run").join(&name)])
        .collect()
}

/// What the client records itself as on the messages it sends.
pub const CLIENT: &str = concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION"));

/// What's shown in place of the text of the user stopping a session, which has none.
const STOPPED: &str = "stopped the session";

/// What's shown in place of the text of the user asking a session to continue, which has none.
const CONTINUED: &str = "asked the session to continue";

/// How soon a second Ctrl+C has to follow the first to quit.
pub const QUIT_WINDOW: Duration = Duration::from_secs(1);

/// Supplies what would otherwise make the client's output differ between runs.
pub struct Sources {
    pub session_id: Box<dyn FnMut() -> SessionId>,
    pub now_ms: Box<dyn FnMut() -> i64>,
    /// The IANA name of the system's time zone, recorded on the messages it sends so agents can tell the user's local time.
    pub time_zone: Option<String>,
}

impl Default for Sources {
    fn default() -> Self {
        Self {
            session_id: Box::new(SessionId::random),
            now_ms: Box::new(|| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_millis() as i64)
            }),
            time_zone: jiff::tz::TimeZone::try_system()
                .ok()
                .and_then(|zone| zone.iana_name().map(str::to_owned)),
        }
    }
}

enum Screen {
    Sessions {
        selected: usize,
    },
    /// Naming a new session and picking its agent, by its place in the catalogue.
    NewSession {
        agent: usize,
    },
    Session {
        id: SessionId,
    },
    /// Every request waiting on the user, those asking for the same thing together, with the group and the way of answering it picked, and how far the answer holds.
    Requests {
        selected: usize,
        choice: usize,
        reach: Reach,
    },
    /// The grants held in every session, or every session of an agent.
    Grants {
        selected: usize,
    },
    /// What the user granted a session, then the wider grants holding in it.
    SessionGrants {
        id: SessionId,
        selected: usize,
    },
    /// The MCP servers, with the one picked.
    Mcp {
        selected: usize,
    },
}

pub struct App {
    pub replica: Replica,
    screen: Screen,
    input: String,
    /// The command picked in the list of those the draft could be, by its place.
    command: usize,
    /// Whether the help for the draft's command is hidden, until the draft changes.
    help_hidden: bool,
    /// Why the draft couldn't be sent, or what sending it again would do, until it changes.
    error: Option<String>,
    /// A draft whose command has to be confirmed, sent once, so sending it again runs it.
    armed: Option<String>,
    /// Whether the sessions list shows archived sessions.
    show_archived: bool,
    /// Whether replies' reasoning and tool calls are shown in full, rather than folded.
    unfold: bool,
    connected: bool,
    /// The first message the user hadn't seen in the session on screen, when it was opened with some.
    first_new: Option<String>,
    /// Whether the session on screen has just been opened, and its new messages not yet found.
    looking: bool,
    /// Whether the view keeps the mark of where the new messages start on screen, rather than following the end, until the user types or something new arrives.
    hold_mark: bool,
    quit: bool,
    /// Until when a Ctrl+C quits, after one that didn't.
    quit_armed: Option<Instant>,
    sources: Sources,
}

impl App {
    pub fn new(sources: Sources) -> Self {
        let mut replica = Replica::new();
        replica.open(DocId::Index);
        replica.open(DocId::Agents);
        replica.open(DocId::Grants);
        replica.open(DocId::Mcp);
        Self {
            replica,
            screen: Screen::Sessions { selected: 0 },
            input: String::new(),
            command: 0,
            help_hidden: false,
            error: None,
            armed: None,
            show_archived: false,
            unfold: false,
            connected: false,
            first_new: None,
            looking: false,
            hold_mark: false,
            quit: false,
            quit_armed: None,
            sources,
        }
    }

    pub fn should_quit(&self) -> bool {
        self.quit
    }

    /// When a Ctrl+C would stop quitting, if one would quit now.
    pub fn quit_deadline(&self) -> Option<Instant> {
        self.quit_armed
    }

    /// Forgets a Ctrl+C once it's too long ago for another to quit, so the status line stops saying it would.
    pub fn expire_quit(&mut self) {
        if self.quit_armed.is_some_and(|until| Instant::now() >= until) {
            self.quit_armed = None;
        }
    }

    pub fn set_connected(&mut self, connected: bool) {
        self.connected = connected;
    }

    /// Applies a message from the server, starting afresh if a reconnect reached a different server than before, so nothing from the old one reaches it.
    pub fn receive(&mut self, message: ServerMessage) -> Result<(), ReceiveError> {
        if let Received::OtherServer { .. } = self.replica.receive(message)? {
            self.replica.open(DocId::Index);
            self.replica.open(DocId::Agents);
            self.replica.open(DocId::Grants);
            self.replica.open(DocId::Mcp);
            self.input.clear();
            self.screen = Screen::Sessions { selected: 0 };
        }
        self.leave_deleted();
        self.mark_seen();
        Ok(())
    }

    /// Goes back to the list from a session that's been deleted, which there's nothing more to see of.
    fn leave_deleted(&mut self) {
        let Screen::Session { id } = &self.screen else {
            return;
        };
        let doc = DocId::Session(id.clone());
        if self.replica.is_gone(&doc) || self.index().is_deleted(id) {
            self.replica.close(&doc);
            self.clear_input();
            self.screen = Screen::Sessions { selected: 0 };
        }
    }

    /// The sessions the list shows, in order: those not archived, then, if they're shown, those archived.
    fn listed<'a>(&self, index: &'a Index) -> Vec<TreeEntry<'a>> {
        let mut listed = index.tree();
        if self.show_archived {
            listed.extend(index.archived_tree());
        }
        listed
    }

    /// Records that the user has seen the session on screen's new messages, and where they start if it's just been opened.
    ///
    /// One just opened waits until both it and the index are as up to date as the server's, as a copy behind either could put the mark in the wrong place.
    /// Messages that arrive while the user is looking aren't marked, as they watched them come, and the first of them stops the view holding the mark in place, so it follows the end again.
    fn mark_seen(&mut self) {
        let Screen::Session { id } = &self.screen else {
            return;
        };
        let id = id.clone();
        let doc = DocId::Session(id.clone());
        if self.looking && !(self.replica.synced(&DocId::Index) && self.replica.synced(&doc)) {
            return;
        }
        let index = self.index();
        let Some(entry) = index.get(&id) else {
            return;
        };
        let Some(catch_up) = self
            .replica
            .loaded(&doc)
            .then(|| Session::read(self.replica.doc(&doc)?).ok())
            .flatten()
            .and_then(|session| session.catch_up(entry))
        else {
            return;
        };
        if catch_up.seen > entry.seen {
            self.replica.change(&DocId::Index, |tx| {
                schema::mark_seen(tx, &id, catch_up.seen);
            });
            if !self.looking {
                self.hold_mark = false;
            }
        }
        if std::mem::take(&mut self.looking) {
            self.hold_mark = catch_up.first_new.is_some();
            self.first_new = catch_up.first_new;
        }
    }

    fn index(&self) -> Index {
        self.replica
            .doc(&DocId::Index)
            .and_then(|doc| Index::read(doc).ok())
            .unwrap_or_default()
    }

    fn catalogue(&self) -> Catalogue {
        self.replica
            .doc(&DocId::Agents)
            .and_then(|doc| Catalogue::read(doc).ok())
            .unwrap_or_default()
    }

    fn open_session(&mut self, id: SessionId) {
        self.replica.open(DocId::Session(id.clone()));
        self.first_new = None;
        self.looking = true;
        self.hold_mark = false;
        self.input.clear();
        self.screen = Screen::Session { id };
        // The server can have said it's deleted before the index says so, and then it doesn't open.
        self.leave_deleted();
        self.mark_seen();
    }

    pub fn key(&mut self, key: KeyEvent) {
        if key.kind == KeyEventKind::Release {
            return;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.interrupt();
            return;
        }
        self.quit_armed = None;
        let index = self.index();
        let catalogue = self.catalogue();
        let listed: Vec<SessionId> = self
            .listed(&index)
            .iter()
            .map(|t| t.entry.id.clone())
            .collect();
        match &mut self.screen {
            Screen::Sessions { selected } => {
                let count = listed.len();
                match key.code {
                    KeyCode::Char('q') => self.quit = true,
                    KeyCode::Char('a') => {
                        // Keeps the same session selected, unless it's one being hidden.
                        let at = listed.get(*selected).cloned();
                        self.show_archived = !self.show_archived;
                        let listed = self.listed(&index);
                        let selected = at
                            .and_then(|id| listed.iter().position(|t| t.entry.id == id))
                            .unwrap_or(0);
                        self.screen = Screen::Sessions { selected };
                    }
                    KeyCode::Char('r') => {
                        self.screen = Screen::Requests {
                            selected: 0,
                            choice: 0,
                            reach: Reach::Session,
                        };
                    }
                    KeyCode::Char('g') => self.screen = Screen::Grants { selected: 0 },
                    KeyCode::Char('m') => self.screen = Screen::Mcp { selected: 0 },
                    KeyCode::Char('n') => {
                        self.input.clear();
                        let agent = catalogue
                            .agents
                            .iter()
                            .position(|a| a.name == DEFAULT_AGENT)
                            .unwrap_or(0);
                        self.screen = Screen::NewSession { agent };
                    }
                    KeyCode::Up | KeyCode::Char('k') => *selected = selected.saturating_sub(1),
                    KeyCode::Down | KeyCode::Char('j') => {
                        *selected = (*selected + 1).min(count.saturating_sub(1));
                    }
                    KeyCode::Enter => {
                        if let Some(id) = listed.get(*selected) {
                            self.open_session(id.clone());
                        }
                    }
                    _ => {}
                }
            }
            Screen::NewSession { agent } => match key.code {
                KeyCode::Esc => self.screen = Screen::Sessions { selected: 0 },
                KeyCode::Up => *agent = agent.saturating_sub(1),
                KeyCode::Down => {
                    *agent = (*agent + 1).min(catalogue.agents.len().saturating_sub(1));
                }
                KeyCode::Enter => {
                    let template = catalogue.agents.get(*agent).map(|a| a.name.clone());
                    let id = (self.sources.session_id)();
                    let now = (self.sources.now_ms)();
                    let title = std::mem::take(&mut self.input);
                    let title = if title.trim().is_empty() {
                        "untitled".to_owned()
                    } else {
                        title
                    };
                    self.replica.change(&DocId::Index, |tx| {
                        schema::add_session(tx, &id, &title, now);
                    });
                    self.open_session(id.clone());
                    // A session without a list of agents has just the default, so it needs none.
                    if let Some(template) = template.filter(|t| t != DEFAULT_AGENT) {
                        let agent = Instance {
                            id: template.clone(),
                            template,
                        };
                        self.replica.change(&DocId::Session(id), |tx| {
                            schema::set_agents(tx, &[agent]);
                        });
                    }
                }
                _ => edit(&mut self.input, key),
            },
            Screen::Session { id } => {
                let id = id.clone();
                // Typing means the user has read on from the mark, or wants to see what they write.
                self.hold_mark = false;
                let help = self.help();
                let names = match &help {
                    Some(Help::Names(names)) => names.as_slice(),
                    _ => &[],
                };
                match key.code {
                    KeyCode::Esc if help.is_some() || self.error.is_some() => {
                        self.help_hidden = true;
                        self.error = None;
                        self.armed = None;
                    }
                    KeyCode::Esc => {
                        let doc = DocId::Session(id.clone());
                        let selected = listed.iter().position(|l| *l == id).unwrap_or(0);
                        self.replica.close(&doc);
                        self.clear_input();
                        self.screen = Screen::Sessions { selected };
                    }
                    KeyCode::Up if !names.is_empty() => {
                        self.command = self.command.saturating_sub(1)
                    }
                    KeyCode::Down if !names.is_empty() => {
                        self.command = (self.command + 1).min(names.len() - 1);
                    }
                    KeyCode::Tab if is_command(&self.input) => {
                        if let Some(command) = names.get(self.command) {
                            let completed = commands::complete(command);
                            self.clear_input();
                            self.input = completed;
                        }
                    }
                    KeyCode::Tab => self.unfold = !self.unfold,
                    KeyCode::Enter if !self.input.trim().is_empty() => {
                        let completion = names.get(self.command).map(|c| commands::complete(c));
                        self.send(&id, completion);
                    }
                    _ => {
                        edit(&mut self.input, key);
                        self.command = 0;
                        self.help_hidden = false;
                        self.error = None;
                        self.armed = None;
                    }
                }
            }
            Screen::Requests { .. } | Screen::Grants { .. } | Screen::SessionGrants { .. } => {
                self.grants_key(key);
            }
            Screen::Mcp { .. } => self.mcp_key(key),
        }
    }

    /// Ctrl+C: stops the session on screen if it's running, and otherwise quits if pressed again soon after.
    fn interrupt(&mut self) {
        if let Some(id) = self.running_session() {
            self.quit_armed = None;
            self.stop(&id);
            return;
        }
        let now = Instant::now();
        if self.quit_armed.is_some_and(|until| now < until) {
            self.quit = true;
        } else {
            self.quit_armed = Some(now + QUIT_WINDOW);
        }
    }

    /// The session on screen, if the server is working on it and the user hasn't already stopped it.
    fn running_session(&self) -> Option<SessionId> {
        let Screen::Session { id } = &self.screen else {
            return None;
        };
        let running = self.index().get(id).is_some_and(|e| e.status.working());
        let stopped = self
            .replica
            .doc(&DocId::Session(id.clone()))
            .and_then(|doc| Session::read(doc).ok())
            .is_some_and(|s| s.stopped());
        (running && !stopped).then(|| id.clone())
    }

    /// Stops the session, as `/stop` does.
    fn stop(&mut self, id: &SessionId) {
        let cx = commands::Context {
            now: (self.sources.now_ms)(),
            client: CLIENT,
            user_agent: None,
            time_zone: self.sources.time_zone.as_deref(),
        };
        self.replica
            .change(&DocId::Session(id.clone()), |tx| commands::stop(tx, &cx));
    }

    fn clear_input(&mut self) {
        self.input.clear();
        self.command = 0;
        self.help_hidden = false;
        self.error = None;
        self.armed = None;
    }

    /// What to show of the commands for the draft, if it's a command and the help isn't hidden; the cursor is always at the end of the draft.
    fn help(&self) -> Option<Help> {
        if self.help_hidden {
            return None;
        }
        commands::help(&self.input, commands::Client::Terminal)
    }

    /// Posts the draft, or runs it if it's a command; one still being named is completed to `completion` instead, and one that can't be run is kept, with why.
    fn send(&mut self, id: &SessionId, completion: Option<String>) {
        let doc = DocId::Session(id.clone());
        match commands::parse(&self.input, commands::Client::Terminal) {
            Draft::Message(text) => {
                let text = text.to_owned();
                let now = (self.sources.now_ms)();
                // Writing in an archived session brings it back, to answer.
                self.replica.change(&DocId::Index, |tx| {
                    schema::unarchive_session(tx, id);
                });
                self.replica.change(&doc, |tx| {
                    let message = schema::new_message_id();
                    schema::push_message(
                        tx,
                        &message,
                        &Author::User,
                        &text,
                        MessageStatus::Complete,
                        now,
                    );
                    schema::set_client(
                        tx,
                        &message,
                        CLIENT,
                        None,
                        self.sources.time_zone.as_deref(),
                    );
                });
                self.clear_input();
            }
            Draft::Command(invocation) if matches!(invocation.command.action, Action::Quit) => {
                self.quit = true;
            }
            Draft::Command(invocation) if invocation.shows_grants() => {
                self.clear_input();
                self.screen = Screen::SessionGrants {
                    id: id.clone(),
                    selected: 0,
                };
            }
            Draft::Command(invocation) => {
                if let Some(confirm) = invocation.confirm()
                    && self.armed.as_deref() != Some(self.input.as_str())
                {
                    self.armed = Some(self.input.clone());
                    self.help_hidden = false;
                    self.error = Some(confirm.to_owned());
                    return;
                }
                let cx = commands::Context {
                    now: (self.sources.now_ms)(),
                    client: CLIENT,
                    user_agent: None,
                    time_zone: self.sources.time_zone.as_deref(),
                };
                if invocation.edits_grants() {
                    self.replica
                        .change(&DocId::Grants, |tx| invocation.run_on_grants(tx, id, &cx));
                } else if invocation.edits_index() {
                    self.replica
                        .change(&DocId::Index, |tx| invocation.run_on_index(tx, id, &cx));
                } else {
                    if invocation.wakes() {
                        self.replica.change(&DocId::Index, |tx| {
                            schema::unarchive_session(tx, id);
                        });
                    }
                    self.replica.change(&doc, |tx| invocation.run(tx, &cx));
                }
                self.clear_input();
                self.leave_deleted();
            }
            Draft::Invalid(error) => match completion {
                Some(completed) => {
                    self.clear_input();
                    self.input = completed;
                }
                None => {
                    self.help_hidden = false;
                    self.error = Some(error);
                }
            },
        }
    }

    pub fn draw(&self, frame: &mut Frame) {
        let input_title = match &self.screen {
            Screen::Sessions { .. }
            | Screen::Requests { .. }
            | Screen::Grants { .. }
            | Screen::SessionGrants { .. }
            | Screen::Mcp { .. } => None,
            Screen::NewSession { .. } => Some("title"),
            Screen::Session { .. } => Some("message"),
        };
        let help = match &self.screen {
            Screen::Session { .. } => self.help_lines(),
            _ => Vec::new(),
        };
        let help_height = if help.is_empty() {
            0
        } else {
            help.len() as u16 + 2
        };
        let [main, help_area, input, status] = Layout::vertical([
            Constraint::Fill(1),
            Constraint::Length(help_height),
            Constraint::Length(if input_title.is_some() { 3 } else { 0 }),
            Constraint::Length(1),
        ])
        .areas(frame.area());

        let hints = match &self.screen {
            _ if self.quit_armed.is_some() => "ctrl+c again to quit",
            Screen::Sessions { .. }
                if !self.index().sessions.iter().any(|e| e.archived.is_some()) =>
            {
                "enter open · n new · r requests · g grants · m mcp · q quit"
            }
            Screen::Sessions { .. } if self.show_archived => {
                "enter open · n new · r requests · g grants · m mcp · a hide archived"
            }
            Screen::Sessions { .. } => {
                "enter open · n new · r requests · g grants · m mcp · a show archived"
            }
            Screen::Requests { .. } => {
                "↑↓ request · ←→ choice · w where · y allow · n deny · enter open · esc back"
            }
            Screen::Grants { .. } => "↑↓ grant · x remove · esc back",
            Screen::Mcp { .. } => "↑↓ server · s sign in · o sign out · l list tools · esc back",
            Screen::SessionGrants { .. } => {
                "↑↓ grant · y allow · n deny · a ask · x remove · esc back"
            }
            Screen::NewSession { .. } => "enter create · ↑↓ agent · esc cancel",
            Screen::Session { .. } => match self.help() {
                _ if self.error.is_some() => "esc hide",
                Some(Help::Names(_)) => "tab complete · ↑↓ command · esc hide",
                Some(_) => "enter run · esc hide",
                None if self.running_session().is_some() => "enter send · ctrl+c stop · esc back",
                None => "enter send · tab unfold · esc back",
            },
        };
        let connection = if self.connected {
            Span::raw("connected")
        } else {
            Span::raw("disconnected").red()
        };
        frame.render_widget(
            Line::from(vec![connection, Span::raw(" · "), Span::raw(hints).dim()]),
            status,
        );

        if !help.is_empty() {
            frame.render_widget(
                Paragraph::new(help).block(Block::bordered().title("command")),
                help_area,
            );
        }

        if let Some(title) = input_title {
            frame.render_widget(
                Paragraph::new(format!("{}▏", self.input)).block(Block::bordered().title(title)),
                input,
            );
        }

        match &self.screen {
            Screen::NewSession { agent } => {
                let items: Vec<ListItem> = self
                    .catalogue()
                    .agents
                    .into_iter()
                    .map(|info| {
                        let mut line = vec![Span::raw(info.label().to_owned())];
                        if !info.description.is_empty() {
                            line.push(Span::raw(format!("  {}", info.description)).dim());
                        }
                        ListItem::new(Line::from(line))
                    })
                    .collect();
                let list = List::new(items)
                    .block(Block::bordered().title("agent"))
                    .highlight_symbol("> ")
                    .highlight_style(Style::new().add_modifier(Modifier::BOLD));
                let mut state = ListState::default().with_selected(Some(*agent));
                frame.render_stateful_widget(list, main, &mut state);
            }
            Screen::Sessions { selected } => {
                let selected = Some(*selected);
                let index = self.index();
                let items: Vec<ListItem> = self
                    .listed(&index)
                    .into_iter()
                    .map(|TreeEntry { entry, depth }| {
                        let nesting = match depth {
                            0 => String::new(),
                            depth => format!("{}└ ", "  ".repeat(depth - 1)),
                        };
                        let title = Span::raw(format!("{nesting}{}", entry.title));
                        let archived = entry.archived.is_some();
                        let mut line = vec![
                            status_marker(entry.status, entry.unseen()),
                            if archived { title.dim() } else { title },
                        ];
                        if archived {
                            line.push(Span::raw("  archived").dim().italic());
                        }
                        let others = other_links(&index, entry, depth);
                        if !others.is_empty() {
                            line.push(Span::raw(format!("  {others}")).dim());
                        }
                        ListItem::new(Line::from(line))
                    })
                    .collect();
                let archived = index
                    .sessions
                    .iter()
                    .filter(|e| e.archived.is_some())
                    .count();
                let title = match archived {
                    0 => "sessions".to_owned(),
                    _ if self.show_archived => format!("sessions · {archived} archived"),
                    n => format!("sessions · {n} archived, hidden"),
                };
                let list = List::new(items)
                    .block(Block::bordered().title(title))
                    .highlight_symbol("> ")
                    .highlight_style(Style::new().add_modifier(Modifier::BOLD));
                let mut state = ListState::default().with_selected(selected);
                frame.render_stateful_widget(list, main, &mut state);
            }
            Screen::Session { id } => {
                let title = match self.index().get(id) {
                    Some(entry) if entry.archived.is_some() => {
                        format!("{} · archived", entry.title)
                    }
                    Some(entry) => entry.title.clone(),
                    None => String::new(),
                };
                let doc = DocId::Session(id.clone());
                // With the line the new messages start on, if they're marked.
                let (text, marker) = if !self.replica.loaded(&doc) {
                    (Text::from("loading…").dim(), None)
                } else {
                    let session = self.replica.doc(&doc).and_then(|d| Session::read(d).ok());
                    let catalogue = self.catalogue();
                    let index = self.index();
                    let mut lines = Vec::new();
                    let links = index.link_labels(id);
                    if !links.is_empty() {
                        let links: Vec<String> = links.into_iter().map(|l| l.text).collect();
                        lines.push(Line::from(links.join(" · ")).dim());
                        lines.push(Line::default());
                    }
                    let (messages, marker) = message_lines(
                        session.as_ref(),
                        &catalogue,
                        &index,
                        self.unfold,
                        self.first_new.as_deref(),
                    );
                    let before = lines.len();
                    lines.extend(messages);
                    lines.extend(self.waiting_lines(id));
                    // The copy shown may be one from before it was last left, so it says when there may be more to come.
                    if self.connected && !self.replica.synced(&doc) {
                        lines.push(Line::from("loading the latest messages…").dim().italic());
                    }
                    (Text::from(lines), marker.map(|m| before + m))
                };
                let height = main.height.saturating_sub(2);
                let width = main.width.saturating_sub(2);
                let above = marker.map(|marker| {
                    Paragraph::new(Text::from(text.lines[..marker].to_vec()))
                        .wrap(Wrap { trim: false })
                        .line_count(width) as u16
                });
                let paragraph = Paragraph::new(text)
                    .wrap(Wrap { trim: false })
                    .block(Block::bordered().title(title));
                // Keep the newest messages in view, unless that would scroll past where the new ones start.
                let lines = paragraph.line_count(width) as u16;
                let mut scroll = lines.saturating_sub(height + 2);
                if let Some(above) = above.filter(|_| self.hold_mark) {
                    scroll = scroll.min(above);
                }
                let paragraph = paragraph.scroll((scroll, 0));
                frame.render_widget(paragraph, main);
            }
            Screen::Requests { .. } | Screen::Grants { .. } | Screen::SessionGrants { .. } => {
                self.draw_grants(frame, main);
            }
            Screen::Mcp { .. } => self.draw_mcp(frame, main),
        }
    }
}

/// The links of `entry` shown beside it in the sessions list: its own, but those its place in the list, `depth` sessions down, already shows.
fn other_links(index: &Index, entry: &IndexEntry, depth: usize) -> String {
    let labels: Vec<String> = index
        .link_labels(&entry.id)
        .into_iter()
        .filter(|l| l.outgoing && !(l.nests && depth > 0))
        .map(|l| l.text)
        .collect();
    labels.join(" · ")
}

/// The session's lines, with a marker before `first_new` if given, and which line that is.
fn message_lines(
    session: Option<&Session>,
    catalogue: &Catalogue,
    index: &Index,
    unfold: bool,
    first_new: Option<&str>,
) -> (Vec<Line<'static>>, Option<usize>) {
    let show_reasoning = unfold;
    let Some(session) = session else {
        return (vec![Line::from("this session can't be read").red()], None);
    };
    let mut marker = None;
    let names = Names::new(session, catalogue, index);
    let mut lines = Vec::new();
    for repository in &session.repositories {
        lines.push(Line::from(vec![
            Span::raw(format!("{} ", repository.name)).bold(),
            Span::raw(repository.state()).dim(),
        ]));
    }
    if !session.repositories.is_empty() {
        lines.push(Line::default());
    }
    // Every message's text starts in the same column, after the widest label.
    // Results are shown with the calls they answer, not as messages of their own.
    // A reply that only makes calls that aren't shown isn't shown either.
    let messages = || {
        session.messages.iter().filter(|m| {
            m.result.is_none()
                && !(m.text.is_empty()
                    && m.reasoning.is_empty()
                    && !m.calls.is_empty()
                    && !m.calls.iter().any(fools_bar_tools::shows))
        })
    };
    let width = messages()
        .map(|m| names.speaker(m).chars().count() + 1)
        .max()
        .unwrap_or(0);
    let indent = " ".repeat(width);
    for message in messages() {
        if first_new == Some(message.id.as_str()) {
            marker = Some(lines.len());
            lines.push(Line::from("── new ──").cyan());
        }
        let label = format!("{:width$}", names.speaker(message));
        let mut who = match message.author {
            Author::User => Span::raw(label).bold(),
            Author::Agent(_) => Span::raw(label).bold().cyan(),
            Author::System(_) => Span::raw(label).dim(),
        };
        if !message.reasoning.is_empty() {
            // The model is still thinking until the reply's text starts.
            let thinking = message.status == MessageStatus::Streaming && message.text.is_empty();
            let fold = if show_reasoning { "▾ " } else { "▸ " };
            let label = if thinking { "thinking…" } else { "thought" };
            lines.push(Line::from(vec![
                who,
                Span::raw(fold).dim(),
                Span::raw(label).dim(),
            ]));
            if show_reasoning {
                lines.extend(
                    message.reasoning.lines().map(|line| {
                        Line::from(Span::raw(format!("{indent}{line}")).dim().italic())
                    }),
                );
            }
            if thinking {
                continue;
            }
            who = Span::raw(indent.clone());
        }
        let body = match message.author {
            _ if message.stop => Span::raw(STOPPED).dim().italic(),
            _ if message.continues => Span::raw(CONTINUED).dim().italic(),
            Author::System(_) => Span::raw(message.text.clone()).dim().italic(),
            _ => Span::raw(message.text.clone()),
        };
        let mut text = vec![who, body];
        match message.status {
            MessageStatus::Complete => {}
            MessageStatus::Streaming if !message.calls.is_empty() => {}
            MessageStatus::Streaming => text.push(Span::raw("…").dim()),
            MessageStatus::Interrupted => text.push(Span::raw(" (interrupted)").dim()),
        }
        // A reply that only calls tools has no line of text, so its calls start beside its label.
        let calls: Vec<_> = message
            .calls
            .iter()
            .filter(|c| fools_bar_tools::shows(c))
            .collect();
        let mut who = if message.text.is_empty() && !calls.is_empty() {
            text.swap_remove(0)
        } else {
            lines.push(Line::from(text));
            Span::raw(indent.clone())
        };
        for call in calls {
            let result = session.result(&call.id);
            let state = State::of(message.status, result.map(|r| r.status));
            let rendered = fools_bar_tools::render(
                call,
                result.and_then(|r| r.result.as_ref()),
                state,
                unfold,
            );
            for (at, line) in rendered.into_iter().enumerate() {
                let lead = if at == 0 {
                    std::mem::replace(&mut who, Span::raw(indent.clone()))
                } else {
                    Span::raw(format!("{indent}  "))
                };
                let marker = if at == 0 {
                    Span::raw(if unfold { "▾ " } else { "▸ " }).dim()
                } else {
                    Span::raw("")
                };
                lines.push(Line::from(
                    [lead, marker]
                        .into_iter()
                        .chain(line.into_iter().map(styled_span))
                        .collect::<Vec<_>>(),
                ));
            }
            // How much of the context the call and its result take, where it was counted.
            if let Some(n) = result.and_then(|r| r.metadata.tokens) {
                let tokens = match n {
                    1 => "1 token".to_owned(),
                    n => format!("{} tokens", schema::short_count(n)),
                };
                lines.push(Line::from(Span::raw(format!("{indent}  {tokens}")).dim()));
            }
        }
        // Each emoji with who added it, as there's no hovering over one to find out.
        let reactions = message.reactions_by_emoji();
        if !reactions.is_empty() {
            let mut line = vec![Span::raw(indent.clone())];
            for (at, (emoji, by)) in reactions.into_iter().enumerate() {
                if at > 0 {
                    line.push(Span::raw("  "));
                }
                let by: Vec<&str> = by.iter().map(|a| a.label()).collect();
                line.push(Span::raw(format!("{emoji} ")));
                line.push(Span::raw(by.join(", ")).dim());
            }
            lines.push(Line::from(line));
        }
        let summary = message.metadata.summary();
        if message.status != MessageStatus::Streaming && !summary.is_empty() {
            lines.push(Line::from(Span::raw(format!("{indent}{summary}")).dim()));
        }
    }
    (lines, marker)
}

/// A span a renderer styled by meaning, in the terminal's colours.
fn styled_span(span: styled::Span) -> Span<'static> {
    let style = match span.style {
        Meaning::Plain => Style::new(),
        Meaning::Title => Style::new().fg(Color::Cyan),
        Meaning::Accent => Style::new().fg(Color::Magenta),
        Meaning::Muted => Style::new().fg(Color::Gray),
        Meaning::Dim => Style::new().add_modifier(Modifier::DIM),
        Meaning::Success => Style::new().fg(Color::Green),
        Meaning::Warning => Style::new().fg(Color::Yellow),
        Meaning::Error => Style::new().fg(Color::Red),
    };
    let style = if span.bold {
        style.add_modifier(Modifier::BOLD)
    } else {
        style
    };
    Span::styled(span.text, style)
}

impl App {
    /// The lines that explain the draft's command, or why it can't be sent; none for a message.
    fn help_lines(&self) -> Vec<Line<'static>> {
        let mut lines = match self.help() {
            None => Vec::new(),
            Some(Help::Error(error)) => vec![Line::from(error).red()],
            Some(Help::Names(names)) => names
                .iter()
                .enumerate()
                .map(|(i, command)| {
                    let marker = if i == self.command { "> " } else { "  " };
                    let usage = Span::raw(format!("{marker}{}", command.usage()));
                    let usage = if i == self.command {
                        usage.bold()
                    } else {
                        usage
                    };
                    Line::from(vec![
                        usage,
                        Span::raw(format!("  {}", command.summary)).dim(),
                    ])
                })
                .collect(),
            Some(Help::Usage { command, argument }) => {
                let mut usage = vec![Span::raw(format!("/{}", command.name))];
                for (i, arg) in command.arguments.iter().enumerate() {
                    usage.push(Span::raw(" "));
                    let placeholder = Span::raw(arg.placeholder());
                    usage.push(if i == argument {
                        placeholder.bold().underlined()
                    } else {
                        placeholder.dim()
                    });
                }
                let arg = &command.arguments[argument];
                vec![
                    Line::from(usage),
                    Line::from(format!("{}: {}", arg.name, arg.description)).dim(),
                ]
            }
        };
        lines.extend(self.error.clone().map(|error| Line::from(error).red()));
        lines
    }
}

/// Whether the draft is a command rather than a message, even one that can't be run.
fn is_command(input: &str) -> bool {
    let input = input.trim_start();
    input.starts_with('/') && !input.starts_with("//")
}

fn edit(input: &mut String, key: KeyEvent) {
    match key.code {
        KeyCode::Char(c) => input.push(c),
        KeyCode::Backspace => {
            input.pop();
        }
        _ => {}
    }
}

/// Runs the client in the terminal until the user quits, reconnecting whenever the connection drops.
pub async fn run(terminal: &mut DefaultTerminal, sockets: &[PathBuf]) -> anyhow::Result<()> {
    let mut app = App::new(Sources::default());
    let mut events = EventStream::new();
    let mut connection: Option<Connection> = None;
    let mut retry = tokio::time::interval(Duration::from_secs(1));

    while !app.should_quit() {
        app.set_connected(connection.is_some() && app.replica.greeted());
        terminal.draw(|frame| app.draw(frame))?;
        if let Some(conn) = &mut connection
            && conn.send(&mut app.replica).await.is_err()
        {
            connection = None;
            continue;
        }

        enum Woke {
            Event(Option<std::io::Result<Event>>),
            Message(Result<ServerMessage, connection::Error>),
            Retry,
            QuitExpired,
        }
        let disconnected = connection.is_none();
        let received = async {
            match &mut connection {
                Some(conn) => conn.next_message().await,
                None => std::future::pending().await,
            }
        };
        let woke = tokio::select! {
            event = events.next() => Woke::Event(event),
            message = received => Woke::Message(message),
            _ = retry.tick(), if disconnected => Woke::Retry,
            () = sleep_until(app.quit_deadline()) => Woke::QuitExpired,
        };
        match woke {
            Woke::Event(Some(Ok(Event::Key(key)))) => app.key(key),
            Woke::Event(Some(Ok(_))) => {}
            Woke::Event(Some(Err(e))) => return Err(e.into()),
            Woke::Event(None) => return Ok(()),
            Woke::Message(Ok(message)) => match app.receive(message) {
                Ok(()) => {}
                // Reconnecting would only reach the same server again.
                Err(ReceiveError::Incompatible(e)) => return Err(e.into()),
                Err(_) => connection = None,
            },
            Woke::Message(Err(connection::Error::Decode(wire::DecodeError::Incompatible(e)))) => {
                return Err(e.into());
            }
            Woke::Message(Err(_)) => connection = None,
            Woke::Retry => connection = connect(sockets, &mut app.replica).await,
            Woke::QuitExpired => app.expire_quit(),
        }
    }
    Ok(())
}

/// Waits until `deadline`, or forever if there's none.
async fn sleep_until(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

async fn connect(sockets: &[PathBuf], replica: &mut Replica) -> Option<Connection> {
    for socket in sockets {
        match Connection::connect(socket, replica).await {
            Ok(connection) => return Some(connection),
            Err(connection::Error::Connect(_)) => continue,
            Err(_) => return None,
        }
    }
    None
}
