//! The messages sent over the WebSocket, one per binary frame.
//!
//! A client opens the documents it wants and then both sides exchange Automerge sync messages for each, until it closes them or disconnects.
//! The server keeps one sync state per connection and document, so a reconnecting client starts over with a fresh one and sync works out what each side is missing.

use serde::{Deserialize, Serialize};

use crate::DocId;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClientMessage {
    /// Start syncing a document.
    ///
    /// A document the server doesn't have yet is created empty, which is how a client creates a session's document.
    Open(DocId),
    /// Stop syncing a document.
    Close(DocId),
    /// An encoded Automerge sync message.
    Sync(DocId, Vec<u8>),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ServerMessage {
    /// An encoded Automerge sync message.
    Sync(DocId, Vec<u8>),
}

#[derive(Debug, thiserror::Error)]
#[error("malformed message: {0}")]
pub struct DecodeError(#[from] postcard::Error);

pub fn encode<T: Serialize>(message: &T) -> Vec<u8> {
    postcard::to_stdvec(message).expect("messages always serialize")
}

pub fn decode<'a, T: Deserialize<'a>>(bytes: &'a [u8]) -> Result<T, DecodeError> {
    Ok(postcard::from_bytes(bytes)?)
}

/// The path the server serves the sync WebSocket on.
pub const SYNC_PATH: &str = "/sync";
