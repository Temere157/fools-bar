//! Names for documents.

use std::fmt;

use serde::{Deserialize, Serialize};

/// A session, named by 32 lowercase hex digits.
///
/// Clients make these up when they create a session, so they're random rather than handed out by the server.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct SessionId(String);

#[derive(Debug, thiserror::Error)]
#[error("not a session id: {0:?}")]
pub struct InvalidId(String);

impl SessionId {
    pub fn random() -> Self {
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).expect("no source of randomness");
        Self::from_bytes(bytes)
    }

    /// The id with these bytes, for tests and anything else that needs ids to be the same on every run.
    pub fn from_bytes(bytes: [u8; 16]) -> Self {
        Self(bytes.iter().map(|b| format!("{b:02x}")).collect())
    }

    pub fn parse(s: &str) -> Result<Self, InvalidId> {
        if s.len() == 32 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            Ok(Self(s.to_owned()))
        } else {
            Err(InvalidId(s.to_owned()))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for SessionId {
    type Error = InvalidId;

    fn try_from(s: String) -> Result<Self, InvalidId> {
        Self::parse(&s)
    }
}

impl From<SessionId> for String {
    fn from(id: SessionId) -> String {
        id.0
    }
}

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A document: the index, the catalogue of agents, or one session's.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum DocId {
    Index,
    Session(SessionId),
    /// The agent templates the server offers, which only the server writes.
    Agents,
}

impl DocId {
    /// A name for the document that is safe to use as a file name.
    pub fn file_stem(&self) -> String {
        match self {
            DocId::Index => "index".to_owned(),
            DocId::Agents => "agents".to_owned(),
            DocId::Session(id) => format!("session-{id}"),
        }
    }

    /// The inverse of [`DocId::file_stem`].
    pub fn from_file_stem(stem: &str) -> Option<Self> {
        match stem {
            "index" => return Some(DocId::Index),
            "agents" => return Some(DocId::Agents),
            _ => {}
        }
        SessionId::parse(stem.strip_prefix("session-")?)
            .ok()
            .map(DocId::Session)
    }
}

impl fmt::Display for DocId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.file_stem())
    }
}
