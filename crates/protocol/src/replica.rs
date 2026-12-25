//! A client's copies of the documents it has open, kept in sync with the server's.
//!
//! The replica does no I/O: the client feeds it the messages it receives and sends the ones it queues, so the TUI and the web UI share it over their different transports.

use std::collections::BTreeMap;

use automerge::sync::{self, SyncDoc};
use automerge::transaction::Transaction;
use automerge::{Automerge, AutomergeError};

use crate::DocId;
use crate::schema::new_doc;
use crate::wire::{ClientMessage, ServerMessage};

#[derive(Default)]
pub struct Replica {
    docs: BTreeMap<DocId, Doc>,
    outbox: Vec<ClientMessage>,
}

struct Doc {
    doc: Automerge,
    sync: sync::State,
    /// Whether anything has come from the server for it since it was opened or the connection was last reset.
    heard_from_server: bool,
    /// Whether the copy is whole without anything from the server: restored from one saved earlier, or created here.
    whole: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum ReceiveError {
    #[error("malformed sync message: {0}")]
    Decode(#[from] sync::ReadMessageError),
    #[error("couldn't apply sync message: {0}")]
    Apply(#[from] AutomergeError),
}

impl Replica {
    pub fn new() -> Self {
        Self::default()
    }

    /// Starts syncing a document, doing nothing if it's already open.
    ///
    /// The document starts out empty, so it can be edited at once; creating a session is opening its document and listing it in the index.
    pub fn open(&mut self, id: DocId) {
        if self.docs.contains_key(&id) {
            return;
        }
        let doc = new_doc(&id);
        self.insert(id, doc, false);
    }

    /// Starts syncing a document new to the server, created by this client, doing nothing if it's already open.
    ///
    /// Unlike [`open`](Self::open), the empty copy counts as [loaded](Self::loaded) straight away, since there's nothing more for the server to send, so a client can show it while it can't reach the server.
    pub fn create(&mut self, id: DocId) {
        if self.docs.contains_key(&id) {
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
        if self.docs.contains_key(&id) {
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
                whole,
            },
        );
        self.outbox.push(ClientMessage::Open(id.clone()));
        self.queue_sync(&id);
    }

    /// Stops syncing a document and forgets the copy of it.
    pub fn close(&mut self, id: &DocId) {
        if self.docs.remove(id).is_some() {
            self.outbox.push(ClientMessage::Close(id.clone()));
        }
    }

    pub fn is_open(&self, id: &DocId) -> bool {
        self.docs.contains_key(id)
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

    /// Applies a message from the server, returning the document it was for if it's open.
    pub fn receive(&mut self, message: ServerMessage) -> Result<Option<DocId>, ReceiveError> {
        let ServerMessage::Sync(id, bytes) = message;
        let Some(doc) = self.docs.get_mut(&id) else {
            // Sent before the server saw the close.
            return Ok(None);
        };
        let message = sync::Message::decode(&bytes)?;
        doc.doc.receive_sync_message(&mut doc.sync, message)?;
        doc.heard_from_server = true;
        self.queue_sync(&id);
        Ok(Some(id))
    }

    /// Starts sync over on a new connection, reopening every open document.
    pub fn reset(&mut self) {
        self.outbox.clear();
        let ids: Vec<DocId> = self.docs.keys().cloned().collect();
        for id in ids {
            let doc = self.docs.get_mut(&id).expect("listed above");
            doc.sync = sync::State::new();
            doc.heard_from_server = false;
            self.outbox.push(ClientMessage::Open(id.clone()));
            self.queue_sync(&id);
        }
    }

    /// The messages queued for the server since this was last called.
    pub fn take_outgoing(&mut self) -> Vec<ClientMessage> {
        std::mem::take(&mut self.outbox)
    }

    fn queue_sync(&mut self, id: &DocId) {
        let doc = self.docs.get_mut(id).expect("document is open");
        if let Some(message) = doc.doc.generate_sync_message(&mut doc.sync) {
            self.outbox
                .push(ClientMessage::Sync(id.clone(), message.encode()));
        }
    }
}
