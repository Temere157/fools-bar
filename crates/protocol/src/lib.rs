//! What the server and its clients share: the documents they keep in sync, and the messages they send each other to do it.
//!
//! Every piece of state a client sees is an Automerge document.
//! The index lists the sessions, and each session has a document of its own holding its conversation.
//! Clients change a document by editing their copy of it; the server sees the change through sync and acts on it, so there is no request API besides sync itself.

pub mod commands;
pub mod grants;
pub mod id;
pub mod mcp;
pub mod replica;
pub mod schema;
pub mod wire;

pub use id::{DocId, ServerId, SessionId};
pub use replica::{Received, Replica};

#[cfg(feature = "tokio")]
pub mod connection;
