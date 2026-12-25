//! The details each tool records in its results, written by the server's tool and read by its renderer.
//!
//! Every field is optional or defaulted, so details written by an older version of a tool still read.

use serde::{Deserialize, Serialize};

/// What `list_sessions` found: every session in the index, in its order.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListSessions {
    #[serde(default)]
    pub sessions: Vec<SessionSummary>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSummary {
    pub id: String,
    #[serde(default)]
    pub title: String,
    /// Whether the server was working on it, as `idle` or `running`.
    #[serde(default)]
    pub status: String,
    /// Whether it's the session the call was made in.
    #[serde(default)]
    pub current: bool,
}

/// The details of a call that failed before or instead of its tool saying anything of its own.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failure {
    #[serde(default)]
    pub error: String,
}
