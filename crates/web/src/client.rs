//! The UI's copies of the documents, as reactive state components read from.

use fools_bar_protocol::schema::{self, Author, Index, MessageStatus, Session};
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
}

impl Sources {
    #[cfg(target_arch = "wasm32")]
    pub fn browser() -> Self {
        Self {
            session_id: Box::new(SessionId::random),
            now_ms: Box::new(|| js_sys::Date::now() as i64),
            user_agent: web_sys::window().and_then(|w| w.navigator().user_agent().ok()),
        }
    }
}

struct Inner {
    replica: Replica,
    sources: Sources,
    /// Sends what the replica has queued, once connected.
    flush: Box<dyn Fn(&mut Replica)>,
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
        let mut replica = Replica::new();
        replica.open(DocId::Index);
        Self {
            inner: StoredValue::new_local(Inner {
                replica,
                sources,
                flush: Box::new(|_| {}),
            }),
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
        let result = self
            .inner
            .try_update_value(|inner| {
                let result = f(&mut inner.replica);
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
        self.update(|r| r.open(DocId::Session(id.clone())));
    }

    pub fn close(&self, id: &SessionId) {
        self.update(|r| r.close(&DocId::Session(id.clone())));
    }

    pub fn create_session(&self, title: &str) -> SessionId {
        let (id, now) = self
            .inner
            .try_update_value(|inner| ((inner.sources.session_id)(), (inner.sources.now_ms)()))
            .expect("client outlived its owner");
        self.update(|r| {
            r.change(&DocId::Index, |tx| schema::add_session(tx, &id, title, now));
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
