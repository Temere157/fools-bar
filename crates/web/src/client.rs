//! The UI's copies of the documents, as reactive state components read from.

use fools_bar_protocol::schema::{
    self, Author, Catalogue, DEFAULT_AGENT, Index, Instance, MessageStatus, Session,
};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use automerge::ChangeHash;
use automerge::transaction::Transaction;
use fools_bar_protocol::commands::{self, Context, Invocation};
use fools_bar_protocol::grants::Grants;
use fools_bar_protocol::mcp::{self, Servers};
use fools_bar_protocol::replica::ReceiveError;
use fools_bar_protocol::wire::{Incompatible, ServerMessage};
use fools_bar_protocol::{DocId, Received, Replica, SessionId};
use leptos::prelude::*;

use crate::copies::{Copies, Storage};

/// What the UI records itself as on the messages it sends.
pub const CLIENT: &str = concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION"));

/// Supplies what would otherwise make the UI's output differ between runs.
pub struct Sources {
    pub session_id: Box<dyn FnMut() -> SessionId>,
    pub now_ms: Box<dyn Fn() -> i64>,
    /// The browser's user agent, recorded on the messages it sends.
    pub user_agent: Option<String>,
    /// The IANA name of the browser's time zone, recorded on the messages it sends so agents can tell the user's local time.
    pub time_zone: Option<String>,
    /// Where copies of the documents are kept between visits, so the UI can show them while it can't reach the server.
    pub storage: Option<Box<dyn Storage>>,
    /// Reloads the page, to fetch the server's bundle when this one can't talk to it.
    ///
    /// Returns false, without reloading, if it already reloaded for the same server versions, since the bundle that brought is no better.
    pub reload: Box<dyn FnMut(&Incompatible) -> bool>,
    /// The version of the web UI this page is, if it knows, to compare with the one the server serves.
    pub web_version: Option<String>,
    /// Reloads the page for the server's newer web UI, named by its version, which it can still talk to.
    ///
    /// Returns false, without reloading, if the page holds text the user hasn't sent, which reloading would lose, or if it already reloaded for that version.
    pub reload_for_web: Box<dyn FnMut(&str) -> bool>,
    /// Reloads the page when the user asks, once they've seen a newer web UI is available.
    pub reload_now: Box<dyn Fn()>,
}

/// The IANA name of the browser's time zone, as `Intl` resolves it.
#[cfg(target_arch = "wasm32")]
fn browser_time_zone() -> Option<String> {
    let format = js_sys::Intl::DateTimeFormat::new(&js_sys::Array::new(), &js_sys::Object::new());
    js_sys::Reflect::get(&format.resolved_options(), &"timeZone".into())
        .ok()?
        .as_string()
        // What a browser reports when it can't tell.
        .filter(|zone| !zone.is_empty() && zone != "Etc/Unknown")
}

impl Sources {
    #[cfg(target_arch = "wasm32")]
    pub fn browser() -> Self {
        Self {
            session_id: Box::new(SessionId::random),
            now_ms: Box::new(|| js_sys::Date::now() as i64),
            user_agent: web_sys::window().and_then(|w| w.navigator().user_agent().ok()),
            time_zone: browser_time_zone(),
            storage: crate::storage::LocalStorage::new()
                .map(|s| Box::new(s) as Box<dyn crate::Storage>),
            reload: Box::new(crate::storage::reload),
            web_version: crate::storage::web_version(),
            reload_for_web: Box::new(crate::storage::reload_for_web),
            reload_now: Box::new(crate::storage::reload_now),
        }
    }
}

struct Inner {
    replica: Replica,
    sources: Sources,
    copies: Option<Copies>,
    /// Sends what the replica has queued, once connected.
    flush: Box<dyn Fn(&mut Replica)>,
    /// Tries to connect straight away, rather than waiting out the time left before the next try.
    retry: Rc<dyn Fn()>,
    /// The heads of each document when it was last stored, so unchanged ones aren't stored again.
    stored: BTreeMap<DocId, Vec<ChangeHash>>,
    /// Whether the page is shown, so what's on it is being seen.
    visible: bool,
    /// The first message the user hadn't seen in each open session, when it was opened, or the page shown again, with some.
    first_new: BTreeMap<SessionId, String>,
    /// The open sessions the user has just started looking at, by opening them or the page being shown again, whose new messages haven't yet been found.
    looking: BTreeSet<SessionId>,
    /// The sessions in `looking` because they were just opened, rather than the page shown again.
    opened: BTreeSet<SessionId>,
    /// The open sessions to be scrolled to their end once: on opening, to the end of the copy there is, and again once found to have nothing new.
    to_end: BTreeSet<SessionId>,
    /// The archived and deleted sessions whose stored copies have been removed since the page loaded, so each is only removed once.
    dropped: BTreeSet<SessionId>,
}

impl Inner {
    /// Opens a document from its stored copy if there is one.
    fn open(&mut self, id: DocId) {
        if self.replica.is_open(&id) {
            return;
        }
        let server = self.replica.server();
        match self.copies.as_ref().and_then(|c| c.load(server, &id)) {
            Some(saved) => {
                self.replica.open_saved(id.clone(), &saved);
                if let Some(doc) = self.replica.doc(&id) {
                    self.stored.insert(id, doc.get_heads());
                }
            }
            None => self.replica.open(id),
        }
    }

    /// Records that the user has seen the new messages of the sessions open on the page, if it's shown, and where they start in each just opened or shown again.
    ///
    /// Only a session on screen is open, so an open one is one the user is looking at.
    /// One just looked at waits until both it and the index are as up to date as the server's, as a stored copy of either could otherwise put the mark in the wrong place, or record messages seen before they're found.
    /// Messages that arrive while the user is looking aren't marked, as they watched them come.
    fn mark_seen(&mut self) {
        if !self.visible {
            return;
        }
        let Some(index) = self
            .replica
            .doc(&DocId::Index)
            .and_then(|d| Index::read(d).ok())
        else {
            return;
        };
        let index_synced = self.replica.synced(&DocId::Index);
        let mut caught_up = Vec::new();
        for doc in self.replica.open_docs() {
            let DocId::Session(id) = doc else {
                continue;
            };
            let looking = self.looking.contains(id);
            if looking && !(index_synced && self.replica.synced(doc)) {
                continue;
            }
            let Some(session) = self
                .replica
                .loaded(doc)
                .then(|| Session::read(self.replica.doc(doc)?).ok())
                .flatten()
            else {
                continue;
            };
            let Some(entry) = index.get(id) else {
                continue;
            };
            if let Some(catch_up) = session.catch_up(entry) {
                caught_up.push((id.clone(), entry.seen, looking, catch_up));
            }
        }
        let unseen: Vec<_> = caught_up
            .iter()
            .filter(|(_, seen, _, catch_up)| catch_up.seen > *seen)
            .collect();
        if !unseen.is_empty() {
            self.replica.change(&DocId::Index, |tx| {
                for (id, _, _, catch_up) in &unseen {
                    schema::mark_seen(tx, id, catch_up.seen);
                }
            });
        }
        for (id, _, looking, catch_up) in caught_up {
            if !looking {
                continue;
            }
            self.looking.remove(&id);
            let opened = self.opened.remove(&id);
            match catch_up.first_new {
                Some(first) => {
                    self.first_new.insert(id, first);
                }
                // Only on opening, as a page shown again with nothing new stays where the user left it.
                None if opened => {
                    self.to_end.insert(id);
                }
                None => {}
            }
        }
    }

    /// Removes the stored copies of sessions that have been archived or deleted, unless they're open, so they don't take up room the sessions in use could have.
    ///
    /// An archived one opened again is stored again when it's left, and removed on the next visit.
    fn drop_copies(&mut self) {
        let Some(copies) = &self.copies else {
            return;
        };
        let Some(index) = self
            .replica
            .doc(&DocId::Index)
            .and_then(|d| Index::read(d).ok())
        else {
            return;
        };
        let server = self.replica.server().cloned();
        let archived = index
            .sessions
            .iter()
            .filter(|e| e.archived.is_some())
            .map(|e| &e.id);
        for id in archived.chain(index.deleted.iter().map(|d| &d.id)) {
            let doc = DocId::Session(id.clone());
            if self.replica.is_open(&doc) || self.dropped.contains(id) {
                continue;
            }
            copies.remove(server.as_ref(), &doc);
            self.stored.remove(&doc);
            self.dropped.insert(id.clone());
        }
    }

    /// Stores the open documents that changed since they were last stored.
    fn store(&mut self) {
        let Some(copies) = &self.copies else {
            return;
        };
        let server = self.replica.server();
        for id in self.replica.open_docs() {
            // An empty copy waiting on the server, kept, would be taken for a whole one on the next visit.
            if !self.replica.loaded(id) {
                continue;
            }
            let Some(doc) = self.replica.doc(id) else {
                continue;
            };
            let heads = doc.get_heads();
            if self.stored.get(id) != Some(&heads) {
                copies.store(server, id, &doc.save());
                self.stored.insert(id.clone(), heads);
            }
        }
    }
}

/// How far the page has got with reaching the server, while it isn't connected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reconnect {
    /// A socket is opening, or open and waiting on the server's greeting.
    Connecting,
    /// The last try failed, and the next is this many seconds away.
    Waiting { seconds: u32 },
}

/// A handle to the replica, shared through context; reading through it subscribes to changes.
#[derive(Clone, Copy)]
pub struct Client {
    inner: StoredValue<Inner, LocalStorage>,
    /// Bumped on every change to any document, so reads rerun.
    version: RwSignal<u64>,
    /// Connected, and greeted by the server the copies came from.
    pub connected: RwSignal<bool>,
    /// What the page is doing to reconnect, which only means something while it isn't connected.
    pub reconnect: RwSignal<Reconnect>,
    /// Bumped when a reconnect reaches a different server than before, so the UI lets go of the sessions it showed.
    pub server_changes: RwSignal<u64>,
    /// Why the page can't talk to the server, if it can't and reloading didn't help.
    pub incompatible: RwSignal<Option<Incompatible>>,
    /// The server serves a newer web UI than this page, which didn't reload for it.
    pub outdated: RwSignal<bool>,
}

impl Client {
    pub fn new(mut sources: Sources) -> Self {
        let copies = sources.storage.take().map(Copies::new);
        let mut inner = Inner {
            // Copies are stored under the server they came from, so the replica starts out as that server's.
            replica: Replica::for_server(copies.as_ref().and_then(Copies::server)),
            sources,
            copies,
            flush: Box::new(|_| {}),
            retry: Rc::new(|| {}),
            stored: BTreeMap::new(),
            visible: true,
            first_new: BTreeMap::new(),
            looking: BTreeSet::new(),
            to_end: BTreeSet::new(),
            opened: BTreeSet::new(),
            dropped: BTreeSet::new(),
        };
        inner.open(DocId::Index);
        inner.open(DocId::Agents);
        inner.open(DocId::Grants);
        inner.open(DocId::Mcp);
        Self {
            inner: StoredValue::new_local(inner),
            version: RwSignal::new(0),
            connected: RwSignal::new(false),
            reconnect: RwSignal::new(Reconnect::Connecting),
            server_changes: RwSignal::new(0),
            incompatible: RwSignal::new(None),
            outdated: RwSignal::new(false),
        }
    }

    /// Reads the replica, subscribing to every change.
    pub fn with<R>(&self, f: impl FnOnce(&Replica) -> R) -> R {
        self.version.track();
        self.inner.with_value(|inner| f(&inner.replica))
    }

    /// Changes the replica and sends what that queued.
    pub fn update<R>(&self, f: impl FnOnce(&mut Replica) -> R) -> R {
        self.update_inner(|inner| f(&mut inner.replica))
    }

    fn update_inner<R>(&self, f: impl FnOnce(&mut Inner) -> R) -> R {
        let result = self
            .inner
            .try_update_value(|inner| {
                let result = f(inner);
                (inner.flush)(&mut inner.replica);
                result
            })
            .expect("client outlived its owner");
        self.version.update(|v| *v += 1);
        result
    }

    pub fn set_flush(&self, flush: impl Fn(&mut Replica) + 'static) {
        self.inner
            .update_value(|inner| inner.flush = Box::new(flush));
    }

    pub fn set_retry(&self, retry: impl Fn() + 'static) {
        self.inner
            .update_value(|inner| inner.retry = Rc::new(retry));
    }

    /// Tries to reach the server now, if the page is waiting to try again.
    pub fn retry(&self) {
        // Taken out first, as trying again changes the client.
        let retry = self.inner.with_value(|inner| inner.retry.clone());
        retry();
    }

    /// Applies a message from the server.
    ///
    /// On reaching a different server than the copies came from, it sets the copies aside under the server they came from, and shows that server's copies instead, if it has any.
    pub fn receive(&self, message: ServerMessage) {
        let web = match &message {
            ServerMessage::Hello(hello) => Some(hello.web.clone()),
            _ => None,
        };
        let result = self.update_inner(|inner| {
            let received = inner.replica.receive(message)?;
            match &received {
                Received::Sync(Some(DocId::Index)) => inner.drop_copies(),
                Received::Sync(_) => {}
                Received::Gone(doc) => {
                    if let Some(copies) = &inner.copies {
                        copies.remove(inner.replica.server(), doc);
                    }
                    inner.stored.remove(doc);
                    if let DocId::Session(id) = doc {
                        inner.first_new.remove(id);
                        inner.looking.remove(id);
                        inner.to_end.remove(id);
                        inner.opened.remove(id);
                    }
                }
                Received::Greeted => {
                    if let (Some(copies), Some(server)) = (&inner.copies, inner.replica.server()) {
                        copies.reached(server);
                    }
                }
                Received::OtherServer {
                    previous,
                    copies: left,
                } => {
                    if let Some(copies) = &inner.copies {
                        // Reached first, so making room for the old copies never removes the new server's.
                        copies.reached(inner.replica.server().expect("greeted"));
                        for (id, doc) in left {
                            if inner.stored.get(id) != Some(&doc.get_heads()) {
                                copies.store(Some(previous), id, &doc.save());
                            }
                        }
                    }
                    inner.stored.clear();
                    inner.first_new.clear();
                    inner.looking.clear();
                    inner.to_end.clear();
                    inner.opened.clear();
                    inner.dropped.clear();
                    inner.open(DocId::Index);
                    inner.open(DocId::Agents);
                    inner.open(DocId::Grants);
                    inner.open(DocId::Mcp);
                }
            }
            inner.mark_seen();
            Ok::<_, ReceiveError>(received)
        });
        match result {
            Ok(Received::Greeted) => {
                self.connected.set(true);
                self.check_web(web.flatten());
            }
            Ok(Received::OtherServer { .. }) => {
                self.connected.set(true);
                self.server_changes.update(|n| *n += 1);
                self.check_web(web.flatten());
            }
            Ok(Received::Sync(_) | Received::Gone(_)) => {}
            Err(ReceiveError::Incompatible(e)) => self.refuse(e),
            Err(e) => leptos::logging::warn!("dropping a message from the server: {e}"),
        }
    }

    /// Reloads for the web UI the server serves, if it's another than this page's, or else says one is available.
    ///
    /// A page that doesn't know its own version, or a server that serves none, leaves the page as it is.
    fn check_web(&self, served: Option<String>) {
        let Some(served) = served else {
            self.outdated.set(false);
            return;
        };
        let outdated = self.inner.with_value(|inner| {
            inner
                .sources
                .web_version
                .as_deref()
                .is_some_and(|own| own != served)
        });
        if !outdated {
            self.outdated.set(false);
            return;
        }
        self.store();
        let reloaded = self
            .inner
            .try_update_value(|inner| (inner.sources.reload_for_web)(&served))
            .expect("client outlived its owner");
        self.outdated.set(!reloaded);
    }

    /// Reloads the page, storing its copies first, as the user asked once told a newer web UI is available.
    pub fn reload_now(&self) {
        self.store();
        self.inner.with_value(|inner| (inner.sources.reload_now)());
    }

    /// Gives up on a server this page can't talk to, reloading for its bundle unless that was already tried.
    pub fn refuse(&self, incompatible: Incompatible) {
        self.store();
        let reloaded = self
            .inner
            .try_update_value(|inner| (inner.sources.reload)(&incompatible))
            .expect("client outlived its owner");
        if !reloaded {
            leptos::logging::error!("{incompatible}");
            self.incompatible.set(Some(incompatible));
        }
    }

    pub fn index(&self) -> Index {
        self.with(|r| r.doc(&DocId::Index).and_then(|d| Index::read(d).ok()))
            .unwrap_or_default()
    }

    /// The agent templates the server offers.
    pub fn catalogue(&self) -> Catalogue {
        self.with(|r| r.doc(&DocId::Agents).and_then(|d| Catalogue::read(d).ok()))
            .unwrap_or_default()
    }

    /// What the user has granted, and the requests waiting on them.
    pub fn grants(&self) -> Grants {
        self.with(|r| r.doc(&DocId::Grants).and_then(|d| Grants::read(d).ok()))
            .unwrap_or_default()
    }

    /// Makes a change to the grants the user asked for, given the time by this client's clock.
    pub fn edit_grants(&self, f: impl FnOnce(&mut Transaction<'_>, i64)) {
        let now = self.inner.with_value(|inner| (inner.sources.now_ms)());
        self.update(|r| {
            if r.is_open(&DocId::Grants) {
                r.change(&DocId::Grants, |tx| f(tx, now));
            }
        });
    }

    /// The MCP servers the server is configured with, as it last showed them.
    pub fn mcp(&self) -> Servers {
        self.with(|r| r.doc(&DocId::Mcp).and_then(|d| Servers::read(d).ok()))
            .unwrap_or_default()
    }

    /// Asks for `action` on the MCP server `server`, at the time by this client's clock.
    pub fn want_mcp(&self, server: &str, action: mcp::Action) {
        let now = self.inner.with_value(|inner| (inner.sources.now_ms)());
        self.update(|r| {
            if r.is_open(&DocId::Mcp) {
                r.change(&DocId::Mcp, |tx| mcp::want(tx, server, action, now));
            }
        });
    }

    /// The session, once the server has sent it.
    pub fn session(&self, id: &SessionId) -> Option<Session> {
        let doc = DocId::Session(id.clone());
        self.with(|r| {
            r.loaded(&doc)
                .then(|| Session::read(r.doc(&doc)?).ok())
                .flatten()
        })
    }

    /// The first message the user hadn't seen when they opened the session, if it had any, for as long as it stays open.
    pub fn first_new(&self, id: &SessionId) -> Option<String> {
        self.version.track();
        self.inner
            .with_value(|inner| inner.first_new.get(id).cloned())
    }

    /// Whether the session was just opened, or just found to have nothing new, so should be scrolled to its end, which is only answered yes once.
    ///
    /// It rereads on every change, until the session has been looked at.
    pub fn take_to_end(&self, id: &SessionId) -> bool {
        self.version.track();
        self.inner
            .try_update_value(|inner| inner.to_end.remove(id))
            .unwrap_or(false)
    }

    /// Whether the session has been deleted, as the index says or the server did when asked for it.
    pub fn deleted(&self, id: &SessionId) -> bool {
        self.with(|r| {
            r.is_gone(&DocId::Session(id.clone()))
                || r.doc(&DocId::Index)
                    .and_then(|d| Index::read(d).ok())
                    .is_some_and(|i| i.is_deleted(id))
        })
    }

    /// Whether the copy of the session is as up to date as the server's, which it can't be while disconnected.
    pub fn synced(&self, id: &SessionId) -> bool {
        self.with(|r| r.synced(&DocId::Session(id.clone())))
    }

    pub fn open(&self, id: &SessionId) {
        self.update_inner(|inner| {
            inner.open(DocId::Session(id.clone()));
            inner.looking.insert(id.clone());
            inner.opened.insert(id.clone());
            // Shown from the end of what's there while the latest comes from the server.
            inner.to_end.insert(id.clone());
            inner.mark_seen();
        });
    }

    /// Sets whether the page is shown, marking the sessions on it seen when it comes back.
    pub fn set_visible(&self, visible: bool) {
        self.update_inner(|inner| {
            if visible && !inner.visible {
                let open = inner.replica.open_docs().filter_map(|doc| match doc {
                    DocId::Session(id) => Some(id.clone()),
                    _ => None,
                });
                inner.looking = open.collect();
            }
            inner.visible = visible;
            inner.mark_seen();
        });
    }

    /// Closes a session, storing it first so it can be read again while the server can't be reached.
    pub fn close(&self, id: &SessionId) {
        self.update_inner(|inner| {
            inner.store();
            let doc = DocId::Session(id.clone());
            inner.replica.close(&doc);
            inner.stored.remove(&doc);
            inner.first_new.remove(id);
            inner.looking.remove(id);
            inner.to_end.remove(id);
            inner.opened.remove(id);
        });
    }

    /// Stores the open documents that changed since they were last stored.
    pub fn store(&self) {
        self.inner.update_value(Inner::store);
    }

    /// Creates a session whose agent is an instance of `template`.
    pub fn create_session(&self, title: &str, template: &str) -> SessionId {
        let (id, now) = self
            .inner
            .try_update_value(|inner| ((inner.sources.session_id)(), (inner.sources.now_ms)()))
            .expect("client outlived its owner");
        self.update(|r| {
            r.change(&DocId::Index, |tx| schema::add_session(tx, &id, title, now));
            let doc = DocId::Session(id.clone());
            r.create(doc.clone());
            // A session without a list of agents has just the default, so it needs none.
            if template != DEFAULT_AGENT {
                let agent = Instance {
                    id: template.to_owned(),
                    template: template.to_owned(),
                };
                r.change(&doc, |tx| schema::set_agents(tx, &[agent]));
            }
        });
        id
    }

    /// Runs a command the user typed in the session.
    pub fn run(&self, id: &SessionId, invocation: &Invocation<'_>) {
        if invocation.edits_grants() {
            let (now, user_agent, time_zone) = self.inner.with_value(|inner| {
                (
                    (inner.sources.now_ms)(),
                    inner.sources.user_agent.clone(),
                    inner.sources.time_zone.clone(),
                )
            });
            let cx = Context {
                now,
                client: CLIENT,
                user_agent: user_agent.as_deref(),
                time_zone: time_zone.as_deref(),
            };
            self.update(|r| r.change(&DocId::Grants, |tx| invocation.run_on_grants(tx, id, &cx)));
            return;
        }
        if invocation.edits_index() {
            self.edit_index(|tx, cx| invocation.run_on_index(tx, id, cx));
            return;
        }
        if invocation.wakes() {
            self.edit_index(|tx, _| schema::unarchive_session(tx, id));
        }
        self.edit(id, |tx, cx| invocation.run(tx, cx));
    }

    /// Renames the session.
    pub fn rename(&self, id: &SessionId, title: &str) {
        self.edit_index(|tx, _| schema::rename_session(tx, id, title));
    }

    /// Archives the sessions, or brings them back.
    pub fn set_archived(&self, ids: &[SessionId], archived: bool) {
        self.edit_index(|tx, cx| {
            for id in ids {
                if archived {
                    schema::archive_session(tx, id, cx.now);
                } else {
                    schema::unarchive_session(tx, id);
                }
            }
        });
    }

    /// Deletes the sessions for good.
    pub fn delete(&self, ids: &[SessionId]) {
        self.edit_index(|tx, cx| {
            for id in ids {
                schema::delete_session(tx, id, cx.now);
            }
        });
    }

    /// Makes a change to the index the user asked for, given what it needs to know of this client.
    fn edit_index(&self, f: impl FnOnce(&mut Transaction<'_>, &Context<'_>)) {
        let (now, user_agent, time_zone) = self.inner.with_value(|inner| {
            (
                (inner.sources.now_ms)(),
                inner.sources.user_agent.clone(),
                inner.sources.time_zone.clone(),
            )
        });
        let cx = Context {
            now,
            client: CLIENT,
            user_agent: user_agent.as_deref(),
            time_zone: time_zone.as_deref(),
        };
        self.update(|r| r.change(&DocId::Index, |tx| f(tx, &cx)));
    }

    /// Stops the session, as `/stop` does.
    pub fn stop(&self, id: &SessionId) {
        self.edit(id, commands::stop);
    }

    /// Adds the user's reaction `emoji` to the message `message`, or takes it off if they have it.
    pub fn react(&self, id: &SessionId, message: &str, emoji: &str) {
        self.edit(id, |tx, cx| {
            schema::toggle_reaction(tx, message, emoji, &Author::User, cx.now)
        });
    }

    /// Makes a change to a session the user asked for, given what it needs to know of this client.
    fn edit(&self, id: &SessionId, f: impl FnOnce(&mut Transaction<'_>, &Context<'_>)) {
        let (now, user_agent, time_zone) = self.inner.with_value(|inner| {
            (
                (inner.sources.now_ms)(),
                inner.sources.user_agent.clone(),
                inner.sources.time_zone.clone(),
            )
        });
        let cx = Context {
            now,
            client: CLIENT,
            user_agent: user_agent.as_deref(),
            time_zone: time_zone.as_deref(),
        };
        self.update(|r| {
            let doc = DocId::Session(id.clone());
            // Closed if a reconnect reached another server, before the UI let go of the session.
            if r.is_open(&doc) {
                r.change(&doc, |tx| f(tx, &cx));
            }
        });
    }

    pub fn post(&self, id: &SessionId, text: &str) {
        let (now, user_agent, time_zone) = self.inner.with_value(|inner| {
            (
                (inner.sources.now_ms)(),
                inner.sources.user_agent.clone(),
                inner.sources.time_zone.clone(),
            )
        });
        self.update(|r| {
            let doc = DocId::Session(id.clone());
            // Closed if a reconnect reached another server, before the UI let go of the session.
            if !r.is_open(&doc) {
                return;
            }
            // Writing in an archived session brings it back, to answer.
            r.change(&DocId::Index, |tx| schema::unarchive_session(tx, id));
            r.change(&doc, |tx| {
                let message = schema::new_message_id();
                schema::push_message(
                    tx,
                    &message,
                    &Author::User,
                    text,
                    MessageStatus::Complete,
                    now,
                );
                schema::set_client(
                    tx,
                    &message,
                    CLIENT,
                    user_agent.as_deref(),
                    time_zone.as_deref(),
                );
            });
        });
    }
}
