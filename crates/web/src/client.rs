//! The UI's copies of the documents, as reactive state components read from.

use fools_bar_protocol::schema::{
    self, Author, Catalogue, DEFAULT_AGENT, Index, Instance, MessageStatus, Session,
};
use std::collections::BTreeMap;

use automerge::ChangeHash;
use fools_bar_protocol::wire::ServerMessage;
use fools_bar_protocol::{DocId, Replica, SessionId};
use leptos::prelude::*;

/// What the UI records itself as on the messages it sends.
pub const CLIENT: &str = concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION"));

/// Supplies what would otherwise make the UI's output differ between runs.
pub struct Sources {
    pub session_id: Box<dyn FnMut() -> SessionId>,
    pub now_ms: Box<dyn Fn() -> i64>,
    /// The browser's user agent, recorded on the messages it sends.
    pub user_agent: Option<String>,
    /// Where copies of the documents are kept between visits, so the UI can show them while it can't reach the server.
    pub storage: Option<Box<dyn Storage>>,
}

/// Keeps saved copies of documents, as the browser's local storage does.
pub trait Storage {
    fn load(&self, id: &DocId) -> Option<Vec<u8>>;
    fn store(&self, id: &DocId, saved: &[u8]);
}

impl Sources {
    #[cfg(target_arch = "wasm32")]
    pub fn browser() -> Self {
        Self {
            session_id: Box::new(SessionId::random),
            now_ms: Box::new(|| js_sys::Date::now() as i64),
            user_agent: web_sys::window().and_then(|w| w.navigator().user_agent().ok()),
            storage: crate::storage::LocalStorage::new()
                .map(|s| Box::new(s) as Box<dyn crate::Storage>),
        }
    }
}

struct Inner {
    replica: Replica,
    sources: Sources,
    /// Sends what the replica has queued, once connected.
    flush: Box<dyn Fn(&mut Replica)>,
    /// The heads of each document when it was last stored, so unchanged ones aren't stored again.
    stored: BTreeMap<DocId, Vec<ChangeHash>>,
}

impl Inner {
    /// Opens a document from its stored copy if there is one.
    fn open(&mut self, id: DocId) {
        if self.replica.is_open(&id) {
            return;
        }
        match self.sources.storage.as_ref().and_then(|s| s.load(&id)) {
            Some(saved) => {
                self.replica.open_saved(id.clone(), &saved);
                if let Some(doc) = self.replica.doc(&id) {
                    self.stored.insert(id, doc.get_heads());
                }
            }
            None => self.replica.open(id),
        }
    }

    /// Stores the open documents that changed since they were last stored.
    fn store(&mut self) {
        let Some(storage) = &self.sources.storage else {
            return;
        };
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
                storage.store(id, &doc.save());
                self.stored.insert(id.clone(), heads);
            }
        }
    }
}

/// A handle to the replica, shared through context; reading through it subscribes to changes.
#[derive(Clone, Copy)]
pub struct Client {
    inner: StoredValue<Inner, LocalStorage>,
    /// Bumped on every change to any document, so reads rerun.
    version: RwSignal<u64>,
    pub connected: RwSignal<bool>,
}

impl Client {
    pub fn new(sources: Sources) -> Self {
        let mut inner = Inner {
            replica: Replica::new(),
            sources,
            flush: Box::new(|_| {}),
            stored: BTreeMap::new(),
        };
        inner.open(DocId::Index);
        inner.open(DocId::Agents);
        Self {
            inner: StoredValue::new_local(inner),
            version: RwSignal::new(0),
            connected: RwSignal::new(false),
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

    pub fn receive(&self, message: ServerMessage) {
        self.update(|replica| {
            if let Err(e) = replica.receive(message) {
                leptos::logging::warn!("dropping a sync message: {e}");
            }
        });
    }

    pub fn index(&self) -> Index {
        self.with(|r| r.doc(&DocId::Index).and_then(|d| Index::read(d).ok()))
            .unwrap_or(Index {
                sessions: Vec::new(),
            })
    }

    /// The agent templates the server offers.
    pub fn catalogue(&self) -> Catalogue {
        self.with(|r| r.doc(&DocId::Agents).and_then(|d| Catalogue::read(d).ok()))
            .unwrap_or_default()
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

    pub fn open(&self, id: &SessionId) {
        self.update_inner(|inner| inner.open(DocId::Session(id.clone())));
    }

    /// Closes a session, storing it first so it can be read again while the server can't be reached.
    pub fn close(&self, id: &SessionId) {
        self.update_inner(|inner| {
            inner.store();
            let doc = DocId::Session(id.clone());
            inner.replica.close(&doc);
            inner.stored.remove(&doc);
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

    pub fn post(&self, id: &SessionId, text: &str) {
        let (now, user_agent) = self
            .inner
            .with_value(|inner| ((inner.sources.now_ms)(), inner.sources.user_agent.clone()));
        self.update(|r| {
            r.change(&DocId::Session(id.clone()), |tx| {
                let message = schema::new_message_id();
                schema::push_message(
                    tx,
                    &message,
                    &Author::User,
                    text,
                    MessageStatus::Complete,
                    now,
                );
                schema::set_client(tx, &message, CLIENT, user_agent.as_deref());
            });
        });
    }
}
