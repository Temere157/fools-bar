//! A client's copies of the documents it has open, kept in sync with the server's.
//!
//! The replica does no I/O: the client feeds it the messages it receives and sends the ones it queues, so the TUI and the web UI share it over their different transports.
//!
//! It queues nothing on a connection until the server's hello shows it's the server the copies came from, so copies never reach a server they don't belong to, such as one whose state was wiped.

use std::collections::BTreeMap;

use automerge::sync::{self, SyncDoc};
use automerge::transaction::Transaction;
use automerge::{Automerge, AutomergeError, ReadDoc};

use crate::schema::new_doc;
use crate::wire::{ClientMessage, Hello, Incompatible, ServerMessage};
use crate::{DocId, ServerId};

#[derive(Default)]
pub struct Replica {
    docs: BTreeMap<DocId, Doc>,
    outbox: Vec<ClientMessage>,
    /// The server the copies came from, once one has greeted a connection or the client said whose copies it restored.
    server: Option<ServerId>,
    /// Whether the server has greeted the current connection, so the replica can send it the copies.
    greeted: bool,
    /// The documents the server has said are deleted, which are never opened again.
    gone: std::collections::BTreeSet<DocId>,
}

struct Doc {
    doc: Automerge,
    sync: sync::State,
    /// Whether anything has come from the server for it since it was opened or the connection was last reset.
    heard_from_server: bool,
    /// Whether anything has come from the server for it since it was opened, on any connection.
    ever_heard_from_server: bool,
    /// Whether the copy is whole without anything from the server: restored from one saved earlier, or created here.
    whole: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum ReceiveError {
    #[error("malformed sync message: {0}")]
    Decode(#[from] sync::ReadMessageError),
    #[error("couldn't apply sync message: {0}")]
    Apply(#[from] AutomergeError),
    #[error(transparent)]
    Incompatible(#[from] Incompatible),
    #[error("the server sent sync before its hello")]
    NotGreeted,
    #[error("the server sent a second hello")]
    GreetedTwice,
}

/// What a message from the server came to.
#[derive(Debug)]
pub enum Received {
    /// Sync for a document, named if it's still open.
    Sync(Option<DocId>),
    /// The server greeted the connection, and is the one the copies came from or the first the replica has reached, so the copies are syncing with it.
    Greeted,
    /// The server greeted the connection, and isn't the one the copies came from.
    ///
    /// The replica has dropped the copies and opened nothing in their place, so the client chooses what to open from this server.
    /// The copies it had loaded are handed back, so a client keeping them, such as the web UI, can set them aside.
    OtherServer {
        previous: ServerId,
        copies: Vec<(DocId, Automerge)>,
    },
    /// The server said the document has been deleted, so the replica dropped its copy, if it had one open, and won't open it again.
    Gone(DocId),
}

impl Replica {
    pub fn new() -> Self {
        Self::default()
    }

    /// A replica whose copies will come from `server`, so ones it restores aren't sent to any other.
    pub fn for_server(server: Option<ServerId>) -> Self {
        Self {
            server,
            ..Self::default()
        }
    }

    /// The server the copies came from, if the replica knows.
    pub fn server(&self) -> Option<&ServerId> {
        self.server.as_ref()
    }

    /// Starts syncing a document, doing nothing if it's already open or [gone](Self::is_gone).
    ///
    /// The document starts out empty, so it can be edited at once; creating a session is opening its document and listing it in the index.
    pub fn open(&mut self, id: DocId) {
        if self.docs.contains_key(&id) || self.gone.contains(&id) {
            return;
        }
        let doc = new_doc(&id);
        self.insert(id, doc, false);
    }

    /// Starts syncing a document new to the server, created by this client, doing nothing if it's already open.
    ///
    /// Unlike [`open`](Self::open), the empty copy counts as [loaded](Self::loaded) straight away, since there's nothing more for the server to send, so a client can show it while it can't reach the server.
    pub fn create(&mut self, id: DocId) {
        if self.docs.contains_key(&id) || self.gone.contains(&id) {
            return;
        }
        let doc = new_doc(&id);
        self.insert(id, doc, true);
    }

    /// Starts syncing a document from a copy [saved](Self::save) earlier, doing nothing if it's already open.
    ///
    /// The copy counts as [loaded](Self::loaded) straight away, so a client can show it while it can't reach the server, and changes made to it then reach the server once it can.
    /// A copy that can't be read is dropped and the document opened empty, as it would be without one.
    pub fn open_saved(&mut self, id: DocId, saved: &[u8]) {
        if self.docs.contains_key(&id) || self.gone.contains(&id) {
            return;
        }
        // Loading gives the copy an actor of its own, so two clients restoring the same copy don't share one.
        match Automerge::load(saved) {
            Ok(doc) => self.insert(id, doc, true),
            Err(_) => self.open(id),
        }
    }

    /// The document as it stands, to be opened again with [`open_saved`](Self::open_saved).
    pub fn save(&self, id: &DocId) -> Option<Vec<u8>> {
        self.docs.get(id).map(|d| d.doc.save())
    }

    /// The documents that are open.
    pub fn open_docs(&self) -> impl Iterator<Item = &DocId> {
        self.docs.keys()
    }

    fn insert(&mut self, id: DocId, doc: Automerge, whole: bool) {
        self.docs.insert(
            id.clone(),
            Doc {
                doc,
                sync: sync::State::new(),
                heard_from_server: false,
                ever_heard_from_server: false,
                whole,
            },
        );
        if self.greeted {
            self.outbox.push(ClientMessage::Open(id.clone()));
            self.queue_sync(&id);
        }
    }

    /// Stops syncing a document and forgets the copy of it.
    pub fn close(&mut self, id: &DocId) {
        if self.docs.remove(id).is_some() && self.greeted {
            self.outbox.push(ClientMessage::Close(id.clone()));
        }
    }

    pub fn is_open(&self, id: &DocId) -> bool {
        self.docs.contains_key(id)
    }

    /// Whether the server has said the document is deleted.
    pub fn is_gone(&self, id: &DocId) -> bool {
        self.gone.contains(id)
    }

    pub fn doc(&self, id: &DocId) -> Option<&Automerge> {
        self.docs.get(id).map(|d| &d.doc)
    }

    /// Whether the document is more than an empty copy: the server has sent something for it, or it was restored from a saved one or created here.
    pub fn loaded(&self, id: &DocId) -> bool {
        self.docs
            .get(id)
            .is_some_and(|d| d.heard_from_server || d.whole)
    }

    /// Whether the copy holds everything the server last said it has of the document, on this connection, so it's as up to date as the server's.
    pub fn synced(&self, id: &DocId) -> bool {
        self.docs.get(id).is_some_and(|d| {
            d.heard_from_server
                && d.sync.their_heads.as_ref().is_some_and(|heads| {
                    heads.iter().all(|h| d.doc.get_change_by_hash(h).is_some())
                })
        })
    }

    /// Edits an open document in one transaction and queues the change for the server.
    ///
    /// # Panics
    ///
    /// If the document isn't open.
    pub fn change<R>(&mut self, id: &DocId, f: impl FnOnce(&mut Transaction<'_>) -> R) -> R {
        let doc = &mut self.docs.get_mut(id).expect("document is open").doc;
        let mut tx = doc.transaction();
        let result = f(&mut tx);
        tx.commit();
        self.queue_sync(id);
        result
    }

    /// Applies a message from the server.
    ///
    /// A server whose versions differ from this build's is refused, and the replica stays waiting for a hello, sending nothing.
    pub fn receive(&mut self, message: ServerMessage) -> Result<Received, ReceiveError> {
        match message {
            ServerMessage::Hello(hello) => self.greet(hello),
            ServerMessage::Sync(id, bytes) => {
                if !self.greeted {
                    return Err(ReceiveError::NotGreeted);
                }
                let Some(doc) = self.docs.get_mut(&id) else {
                    // Sent before the server saw the close.
                    return Ok(Received::Sync(None));
                };
                let message = sync::Message::decode(&bytes)?;
                doc.doc.receive_sync_message(&mut doc.sync, message)?;
                doc.heard_from_server = true;
                doc.ever_heard_from_server = true;
                self.queue_sync(&id);
                Ok(Received::Sync(Some(id)))
            }
            ServerMessage::Gone(id) => {
                if !self.greeted {
                    return Err(ReceiveError::NotGreeted);
                }
                // The server stops syncing it on its side, so it isn't told of the close.
                self.docs.remove(&id);
                self.gone.insert(id.clone());
                Ok(Received::Gone(id))
            }
        }
    }

    fn greet(&mut self, hello: Hello) -> Result<Received, ReceiveError> {
        if self.greeted {
            return Err(ReceiveError::GreetedTwice);
        }
        hello.check()?;
        let received = match self.server.replace(hello.server.clone()) {
            Some(previous) if previous != hello.server => {
                let copies = std::mem::take(&mut self.docs)
                    .into_iter()
                    .filter(|(_, d)| d.whole || d.ever_heard_from_server)
                    .map(|(id, d)| (id, d.doc))
                    .collect();
                // Another server's state never had the documents this one deleted.
                self.gone.clear();
                Received::OtherServer { previous, copies }
            }
            _ => Received::Greeted,
        };
        self.greeted = true;
        let ids: Vec<DocId> = self.docs.keys().cloned().collect();
        for id in ids {
            self.outbox.push(ClientMessage::Open(id.clone()));
            self.queue_sync(&id);
        }
        Ok(received)
    }

    /// Starts sync over on a new connection, waiting for the server's hello before reopening every open document.
    pub fn reset(&mut self) {
        self.outbox.clear();
        self.greeted = false;
        for doc in self.docs.values_mut() {
            doc.sync = sync::State::new();
            doc.heard_from_server = false;
        }
    }

    /// Whether the server has greeted the current connection, and is the one the copies came from.
    pub fn greeted(&self) -> bool {
        self.greeted
    }

    /// The messages queued for the server since this was last called.
    pub fn take_outgoing(&mut self) -> Vec<ClientMessage> {
        std::mem::take(&mut self.outbox)
    }

    fn queue_sync(&mut self, id: &DocId) {
        if !self.greeted {
            return;
        }
        let doc = self.docs.get_mut(id).expect("document is open");
        if let Some(message) = doc.doc.generate_sync_message(&mut doc.sync) {
            self.outbox
                .push(ClientMessage::Sync(id.clone(), message.encode()));
        }
    }
}
