//! Names for documents.

use std::fmt;

use serde::{Deserialize, Serialize};

/// A session, named by 11 base58 digits encoding 64 random bits.
///
/// Clients make these up when they create a session, so they're random rather than handed out by the server.
/// Sessions created before ids were base58 keep their 32 lowercase hex digits, which still parse.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct SessionId(String);

#[derive(Debug, thiserror::Error)]
#[error("not a session id: {0:?}")]
pub struct InvalidId(String);

/// Bitcoin's base58 alphabet, which leaves out `0`, `O`, `I` and `l` so no two digits look alike.
const BASE58: &[u8; 58] = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";

/// The most base58 digits a 64-bit number takes; shorter numbers are padded with leading `1`s, base58's zero.
const BASE58_LEN: usize = 11;

impl SessionId {
    pub fn random() -> Self {
        let mut bytes = [0u8; 8];
        getrandom::fill(&mut bytes).expect("no source of randomness");
        Self::from_bytes(bytes)
    }

    /// The id with these bytes, for tests and anything else that needs ids to be the same on every run.
    pub fn from_bytes(bytes: [u8; 8]) -> Self {
        let mut n = u64::from_be_bytes(bytes);
        let mut digits = [BASE58[0]; BASE58_LEN];
        for digit in digits.iter_mut().rev() {
            *digit = BASE58[(n % 58) as usize];
            n /= 58;
        }
        Self(String::from_utf8(digits.to_vec()).expect("base58 digits are ASCII"))
    }

    /// Accepts the 11 base58 digits of a 64-bit number, or the 32 lowercase hex digits of an id made before ids were base58.
    pub fn parse(s: &str) -> Result<Self, InvalidId> {
        if is_base58_u64(s) || is_legacy_hex(s) {
            Ok(Self(s.to_owned()))
        } else {
            Err(InvalidId(s.to_owned()))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Whether `s` is exactly [`BASE58_LEN`] base58 digits whose value fits in 64 bits, so every id has one spelling.
fn is_base58_u64(s: &str) -> bool {
    s.len() == BASE58_LEN
        && s.bytes()
            .try_fold(0u64, |n, b| {
                let digit = BASE58.iter().position(|&d| d == b)?;
                n.checked_mul(58)?.checked_add(digit as u64)
            })
            .is_some()
}

fn is_legacy_hex(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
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

/// A server's state, named by 32 lowercase hex digits made up when the state is first created.
///
/// Every copy of a document merges with every other, whichever server it came from, so clients tell servers apart by this instead, and don't let copies from one reach another.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ServerId(String);

#[derive(Debug, thiserror::Error)]
#[error("not a server id: {0:?}")]
pub struct InvalidServerId(String);

impl ServerId {
    pub fn random() -> Self {
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).expect("no source of randomness");
        Self::from_bytes(bytes)
    }

    /// The id with these bytes, for tests that need ids to be the same on every run.
    pub fn from_bytes(bytes: [u8; 16]) -> Self {
        Self(bytes.iter().map(|b| format!("{b:02x}")).collect())
    }

    pub fn parse(s: &str) -> Result<Self, InvalidServerId> {
        if s.len() == 32 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            Ok(Self(s.to_owned()))
        } else {
            Err(InvalidServerId(s.to_owned()))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ServerId {
    type Error = InvalidServerId;

    fn try_from(s: String) -> Result<Self, InvalidServerId> {
        Self::parse(&s)
    }
}

impl From<ServerId> for String {
    fn from(id: ServerId) -> String {
        id.0
    }
}

impl fmt::Display for ServerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A document: the index, the catalogue of agents, the grants, the MCP servers, or one session's.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum DocId {
    Index,
    Session(SessionId),
    /// The agent templates the server offers, which only the server writes.
    Agents,
    /// What the user has granted and denied agents, and what agents are waiting to be granted.
    Grants,
    /// The MCP servers the server is configured with, and what the user asks to be done with them.
    Mcp,
}

impl DocId {
    /// A name for the document that is safe to use as a file name.
    pub fn file_stem(&self) -> String {
        match self {
            DocId::Index => "index".to_owned(),
            DocId::Agents => "agents".to_owned(),
            DocId::Grants => "grants".to_owned(),
            DocId::Mcp => "mcp".to_owned(),
            DocId::Session(id) => format!("session-{id}"),
        }
    }

    /// The inverse of [`DocId::file_stem`].
    pub fn from_file_stem(stem: &str) -> Option<Self> {
        match stem {
            "index" => return Some(DocId::Index),
            "agents" => return Some(DocId::Agents),
            "grants" => return Some(DocId::Grants),
            "mcp" => return Some(DocId::Mcp),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_ids_are_eleven_base58_digits() {
        assert_eq!(SessionId::from_bytes([0; 8]).as_str(), "11111111111");
        assert_eq!(SessionId::from_bytes([0xff; 8]).as_str(), "jpXCZedGfVQ");
        for _ in 0..100 {
            let id = SessionId::random();
            assert_eq!(id.as_str().len(), 11);
            assert_eq!(SessionId::parse(id.as_str()).unwrap(), id);
        }
    }

    #[test]
    fn parses_only_one_spelling_of_each_id() {
        assert!(SessionId::parse("jpXCZedGfVQ").is_ok());
        // One past the largest 64-bit number.
        assert!(SessionId::parse("jpXCZedGfVR").is_err());
        assert!(SessionId::parse("jpXCZedGfV").is_err());
        assert!(SessionId::parse("0pXCZedGfVQ").is_err());
        assert!(SessionId::parse("lpXCZedGfVQ").is_err());
    }

    #[test]
    fn hex_ids_from_before_base58_still_parse() {
        let old = "0123456789abcdef0123456789abcdef";
        assert_eq!(SessionId::parse(old).unwrap().as_str(), old);
        assert_eq!(
            DocId::from_file_stem(&format!("session-{old}")),
            Some(DocId::Session(SessionId::parse(old).unwrap()))
        );
        assert!(SessionId::parse("0123456789ABCDEF0123456789ABCDEF").is_err());
    }
}
