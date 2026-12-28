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

/// What `shell` ran and how it went.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shell {
    /// The command line, as `bash -c` was given it.
    #[serde(default)]
    pub command: String,
    /// What it wrote, standard output and standard error interleaved, with any terminal escapes still in it.
    ///
    /// Past a limit, its middle is replaced with a note of how much was dropped.
    #[serde(default)]
    pub output: String,
    /// Its exit status, if it exited.
    #[serde(default)]
    pub exit_code: Option<i32>,
    /// The signal that killed it, if one did.
    #[serde(default)]
    pub signal: Option<i32>,
    /// Whether it was killed for running past its timeout.
    #[serde(default)]
    pub timed_out: bool,
}

impl Shell {
    /// A short account of how it ended, or `None` if it exited successfully.
    pub fn trouble(&self) -> Option<String> {
        if self.timed_out {
            return Some("timed out".to_owned());
        }
        match (self.exit_code, self.signal) {
            (Some(0), _) => None,
            (Some(code), _) => Some(format!("exit status {code}")),
            (None, Some(signal)) => Some(format!("killed by signal {signal}")),
            (None, None) => Some("ended without an exit status".to_owned()),
        }
    }
}

/// `text` without the escape sequences a terminal would interpret, such as colours, leaving what it would show.
pub fn strip_escapes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\x1b' {
            if c != '\r' || chars.peek() == Some(&'\n') {
                out.push(c);
            }
            continue;
        }
        match chars.next() {
            // A control sequence: parameters and intermediates, ended by a byte from @ to ~.
            Some('[') => {
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            // An operating system command, such as a window title, ended by BEL or ESC \.
            Some(']') => {
                while let Some(c) = chars.next() {
                    if c == '\x07' || (c == '\x1b' && chars.next_if_eq(&'\\').is_some()) {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_terminal_escapes() {
        assert_eq!(
            strip_escapes("\x1b[1;31merror\x1b[0m: no\r\n\x1b]0;title\x07done"),
            "error: no\r\ndone"
        );
    }
}
