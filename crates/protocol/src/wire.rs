//! The messages sent over the WebSocket, one per binary frame.
//!
//! The server starts every connection with a [`Hello`], naming itself and its versions, and a client sends nothing until it has checked them.
//! The client then opens the documents it wants and both sides exchange Automerge sync messages for each, until it closes them or disconnects.
//! The server keeps one sync state per connection and document, so a reconnecting client starts over with a fresh one and sync works out what each side is missing.
//! A document the server has deleted, it refuses to open or keep syncing, telling the client it's gone, so a copy the client still holds never brings it back.

use serde::{Deserialize, Serialize};

use crate::{DocId, ServerId};

/// The version of these messages, which a client must match exactly to talk to a server.
pub const PROTOCOL_VERSION: u32 = 5;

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
    /// The first message on every connection, and only the first.
    ///
    /// It stays the first variant, so a client of any version can read that a message is one, and how to read the rest follows from the protocol version at its start.
    Hello(Hello),
    /// An encoded Automerge sync message.
    Sync(DocId, Vec<u8>),
    /// The document has been deleted, so the server won't sync it: the client should drop its copy, rather than open it again.
    ///
    /// Sent in answer to opening a deleted document, and to every connection that has one open when it's deleted; sync for it after that is ignored.
    Gone(DocId),
}

/// What a client checks before it sends anything: which server's state it reached, and whether it can talk to it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    /// Kept first, so every later version can read it however the fields after it change.
    pub protocol: u32,
    /// The schema version the server creates documents with.
    pub schema: u64,
    pub server: ServerId,
    /// The version of the web UI the server serves, if it serves one, so a page left open from an older one can tell it's out of date though it can still talk to the server.
    pub web: Option<String>,
}

impl Hello {
    /// The hello a server built with this crate sends.
    pub fn new(server: ServerId, web: Option<String>) -> Self {
        Self {
            protocol: PROTOCOL_VERSION,
            schema: crate::schema::VERSION,
            server,
            web,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum DecodeError {
    #[error("malformed message: {0}")]
    Malformed(#[from] postcard::Error),
    #[error(transparent)]
    Incompatible(#[from] Incompatible),
}

/// A server whose versions differ from this build's, so a client can't talk to it.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{}", self.advice())]
pub struct Incompatible {
    pub protocol: u32,
    /// The server's schema version, if its hello could be read that far.
    pub schema: Option<u64>,
}

impl Incompatible {
    /// Whether the server is the newer, so this build is the one to update.
    pub fn server_is_newer(&self) -> bool {
        (self.protocol, self.schema.unwrap_or(0)) > (PROTOCOL_VERSION, crate::schema::VERSION)
    }

    fn advice(&self) -> String {
        let versions = format!(
            "the server speaks protocol {} with schema {}, and this client protocol {PROTOCOL_VERSION} with schema {}",
            self.protocol,
            self.schema.map_or("unknown".to_owned(), |s| s.to_string()),
            crate::schema::VERSION,
        );
        if self.server_is_newer() {
            format!("this client is older than the server and needs updating: {versions}")
        } else {
            format!("the server is older than this client and needs updating: {versions}")
        }
    }
}

impl Hello {
    /// Whether a client built with this crate can talk to the server that sent it.
    pub fn check(&self) -> Result<(), Incompatible> {
        if self.protocol == PROTOCOL_VERSION && self.schema == crate::schema::VERSION {
            Ok(())
        } else {
            Err(Incompatible {
                protocol: self.protocol,
                schema: Some(self.schema),
            })
        }
    }
}

pub fn encode<T: Serialize>(message: &T) -> Vec<u8> {
    postcard::to_stdvec(message).expect("messages always serialize")
}

pub fn decode<'a, T: Deserialize<'a>>(bytes: &'a [u8]) -> Result<T, DecodeError> {
    Ok(postcard::from_bytes(bytes)?)
}

/// Decodes a message from the server, telling a hello from a server of another protocol version apart from a malformed message, since its fields may have changed beyond reading.
pub fn decode_server(bytes: &[u8]) -> Result<ServerMessage, DecodeError> {
    // Postcard writes an enum's variant, and then a `u32`, as varints, so the start of a hello reads the same in every version.
    if let Ok((0u32, rest)) = postcard::take_from_bytes::<u32>(bytes)
        && let Ok((protocol, _)) = postcard::take_from_bytes::<u32>(rest)
        && protocol != PROTOCOL_VERSION
    {
        return Err(Incompatible {
            protocol,
            schema: None,
        }
        .into());
    }
    decode(bytes)
}

/// The path everything the server serves besides the web UI is under, so it can serve the UI's page at every other path, as the UI's own pages.
pub const API_PATH: &str = "/api";

/// The path the server serves the sync WebSocket on.
pub const SYNC_PATH: &str = "/api/sync";
