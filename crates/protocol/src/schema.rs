//! The layout of the documents, and the reads and edits clients and the server make to them.
//!
//! The index is a map from session id to an entry with the session's title, creation time and status.
//! A session's document holds the list of its messages.
//! A reply from a reasoning model also holds the model's thinking, kept apart from its text so clients can show it differently and it isn't sent back to the model.
//! Every message also holds its metadata: for a user's message, which client sent it and when the server first saw it, and for a reply, which model wrote it and what the provider reported about generating it.
//!
//! Each side writes only some fields, so the CRDT's merge never has to pick between two meanings: clients create sessions and post user messages, and the server writes replies and statuses.
//! The documents still merge whatever either side writes; the split is a convention, not enforced.

use std::fmt;

use automerge::transaction::Transactable;
use automerge::{ActorId, Automerge, ObjId, ObjType, ROOT, ReadDoc, ScalarValue, Value};

use crate::{DocId, SessionId};

/// The schema version every document is created with.
pub const VERSION: u64 = 1;

/// The actor that writes the change every document starts from.
///
/// Every replica that creates a document makes the same first change with it, byte for byte, so the copies merge into one rather than each having its own conflicting root objects.
/// Nothing else is ever written as this actor.
const SKELETON_ACTOR: &[u8] = b"fools-bar-skeleton";

/// A new, empty document of the kind `id` names, ready to merge with any other copy of it.
pub fn new_doc(id: &DocId) -> Automerge {
    let mut doc = Automerge::new().with_actor(ActorId::from(SKELETON_ACTOR));
    let mut tx = doc.transaction();
    tx.put(ROOT, "version", VERSION).expect("root is a map");
    let (key, kind) = match id {
        DocId::Index => ("sessions", ObjType::Map),
        DocId::Session(_) => ("messages", ObjType::List),
    };
    tx.put_object(ROOT, key, kind).expect("root is a map");
    tx.commit();
    doc.set_actor(ActorId::random());
    doc
}

#[derive(Debug, thiserror::Error)]
pub enum SchemaError {
    #[error("document has schema version {0}, newer than this build's {VERSION}")]
    TooNew(u64),
    #[error("document is missing {0}")]
    Missing(&'static str),
}

fn check_version(doc: &impl ReadDoc) -> Result<(), SchemaError> {
    match get_scalar(doc, &ROOT, "version").and_then(|v| v.as_u64()) {
        Some(v) if v > VERSION => Err(SchemaError::TooNew(v)),
        Some(_) => Ok(()),
        None => Err(SchemaError::Missing("version")),
    }
}

fn get_scalar(doc: &impl ReadDoc, obj: &ObjId, key: &str) -> Option<ScalarValue> {
    match doc.get(obj, key).ok()?? {
        (Value::Scalar(v), _) => Some(v.into_owned()),
        _ => None,
    }
}

fn get_obj(doc: &impl ReadDoc, obj: &ObjId, key: &str) -> Option<ObjId> {
    match doc.get(obj, key).ok()?? {
        (Value::Object(_), id) => Some(id),
        _ => None,
    }
}

fn get_string(doc: &impl ReadDoc, obj: &ObjId, key: &str) -> Option<String> {
    get_scalar(doc, obj, key).and_then(|v| v.as_str().map(str::to_owned))
}

fn get_i64(doc: &impl ReadDoc, obj: &ObjId, key: &str) -> Option<i64> {
    get_scalar(doc, obj, key).and_then(|v| v.as_i64())
}

fn get_u64(doc: &impl ReadDoc, obj: &ObjId, key: &str) -> Option<u64> {
    get_scalar(doc, obj, key).and_then(|v| v.as_u64())
}

fn get_f64(doc: &impl ReadDoc, obj: &ObjId, key: &str) -> Option<f64> {
    match get_scalar(doc, obj, key)? {
        ScalarValue::F64(v) => Some(v),
        v => v.as_i64().map(|v| v as f64),
    }
}

fn get_text(doc: &impl ReadDoc, obj: &ObjId, key: &str) -> Option<String> {
    doc.text(get_obj(doc, obj, key)?).ok()
}

/// Defines an enum stored in a document as a string.
macro_rules! string_enum {
    ($(#[$meta:meta])* $name:ident { $($(#[$vmeta:meta])* $variant:ident = $s:literal,)* }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum $name { $($(#[$vmeta])* $variant,)* }

        impl $name {
            pub fn as_str(self) -> &'static str {
                match self { $($name::$variant => $s,)* }
            }

            fn parse(s: &str) -> Option<Self> {
                match s { $($s => Some($name::$variant),)* _ => None }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

string_enum! {
    /// Whether the server is working on a session.
    SessionStatus {
        Idle = "idle",
        Running = "running",
    }
}

string_enum! {
    Role {
        User = "user",
        Assistant = "assistant",
    }
}

string_enum! {
    MessageStatus {
        Complete = "complete",
        /// Still being written: a reply the server is generating.
        ///
        /// One found while no server is generating it was cut off by a shutdown or crash.
        Streaming = "streaming",
        /// A reply cut off and then started over in a new message after it, kept for what it said.
        Interrupted = "interrupted",
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Index {
    /// Oldest first.
    pub sessions: Vec<IndexEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexEntry {
    pub id: SessionId,
    pub title: String,
    /// Milliseconds since the Unix epoch.
    pub created: i64,
    pub status: SessionStatus,
}

impl Index {
    /// Reads the index, skipping any entry it can't make sense of.
    pub fn read(doc: &impl ReadDoc) -> Result<Self, SchemaError> {
        check_version(doc)?;
        let sessions = get_obj(doc, &ROOT, "sessions").ok_or(SchemaError::Missing("sessions"))?;
        let mut entries: Vec<IndexEntry> = doc
            .map_range(&sessions, ..)
            .filter_map(|item| {
                let id = SessionId::parse(&item.key).ok()?;
                let obj = item.id();
                Some(IndexEntry {
                    id,
                    title: get_string(doc, &obj, "title").unwrap_or_default(),
                    created: get_i64(doc, &obj, "created").unwrap_or_default(),
                    status: get_string(doc, &obj, "status")
                        .and_then(|s| SessionStatus::parse(&s))
                        .unwrap_or(SessionStatus::Idle),
                })
            })
            .collect();
        entries.sort_by(|a, b| (a.created, &a.id).cmp(&(b.created, &b.id)));
        Ok(Self { sessions: entries })
    }

    pub fn get(&self, id: &SessionId) -> Option<&IndexEntry> {
        self.sessions.iter().find(|e| &e.id == id)
    }
}

fn sessions_obj(tx: &impl ReadDoc) -> ObjId {
    get_obj(tx, &ROOT, "sessions").expect("index documents start with a sessions map")
}

/// Lists a new session in the index.
///
/// Its document is created separately, by opening it.
pub fn add_session(tx: &mut impl Transactable, id: &SessionId, title: &str, created: i64) {
    let sessions = sessions_obj(tx);
    let entry = tx
        .put_object(&sessions, id.as_str(), ObjType::Map)
        .expect("sessions is a map");
    tx.put(&entry, "title", title).expect("entry is a map");
    tx.put(&entry, "created", created).expect("entry is a map");
}

/// Sets a listed session's status, doing nothing if it isn't listed.
pub fn set_session_status(tx: &mut impl Transactable, id: &SessionId, status: SessionStatus) {
    let sessions = sessions_obj(tx);
    if let Some(entry) = get_obj(tx, &sessions, id.as_str())
        && get_string(tx, &entry, "status").as_deref() != Some(status.as_str())
    {
        tx.put(&entry, "status", status.as_str())
            .expect("entry is a map");
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Session {
    pub messages: Vec<Message>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub id: String,
    pub role: Role,
    pub text: String,
    /// What a reasoning model thought before writing the reply's text, or empty if it didn't.
    pub reasoning: String,
    pub status: MessageStatus,
    /// Milliseconds since the Unix epoch.
    pub created: i64,
    pub metadata: Metadata,
}

/// What is known about where a message came from.
///
/// Every field is optional: a user's message has only the fields about clients, a reply only those about models, what a provider reports varies, and a reply cut off before it finished has none of the report.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Metadata {
    /// The client that sent a user's message, as its name and version, such as `fools-bar-tui/0.1.0`.
    pub client: Option<String>,
    /// The user agent of the browser a user's message was sent from, when that client is the web UI.
    pub user_agent: Option<String>,
    /// When the server first saw a user's message, in milliseconds since the Unix epoch.
    ///
    /// The message's own creation time is by the client's clock, and it may have been written while the client was disconnected.
    pub received: Option<i64>,
    /// The name of the provider the server is configured with that the reply came from.
    pub provider: Option<String>,
    /// The model the reply was asked of, by the provider's id for it.
    pub model: Option<String>,
    /// When the reply was finished, in milliseconds since the Unix epoch.
    pub finished: Option<i64>,
    pub report: Report,
}

/// What a provider reported about generating a reply.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Report {
    /// Why the model stopped, such as `stop` when it finished or `length` when it hit a limit.
    pub finish_reason: Option<String>,
    /// The model that answered, by the name the provider gave it, which may differ from the one asked for.
    pub response_model: Option<String>,
    /// The provider's id for the completion.
    pub response_id: Option<String>,
    /// The provider's build or configuration, which changes when the same model may answer differently.
    pub fingerprint: Option<String>,
    /// How many tokens the conversation handed to the model came to.
    pub prompt_tokens: Option<u64>,
    /// How many of the prompt's tokens were reused from a cache rather than processed again.
    pub cached_tokens: Option<u64>,
    /// How many tokens the model generated, its reasoning included.
    pub completion_tokens: Option<u64>,
    /// How long processing the prompt took, in milliseconds.
    pub prompt_ms: Option<f64>,
    /// How long generating the reply took, in milliseconds.
    pub generation_ms: Option<f64>,
}

impl Report {
    /// Fills in the fields `other` has, keeping the rest.
    pub fn merge(&mut self, other: Report) {
        macro_rules! take {
            ($($field:ident),*) => { $(if other.$field.is_some() { self.$field = other.$field; })* };
        }
        take!(
            finish_reason,
            response_model,
            response_id,
            fingerprint,
            prompt_tokens,
            cached_tokens,
            completion_tokens,
            prompt_ms,
            generation_ms
        );
    }

    /// How many tokens the reply was generated at a second, if the report says.
    pub fn tokens_per_second(&self) -> Option<f64> {
        let tokens = self.completion_tokens? as f64;
        let ms = self.generation_ms.filter(|ms| *ms > 0.0)?;
        Some(tokens * 1000.0 / ms)
    }
}

impl Metadata {
    /// A line for clients to show under a finished reply: the model, how many tokens it generated and how fast, and why it stopped if not because it was done.
    ///
    /// Empty if nothing is known.
    pub fn summary(&self) -> String {
        let report = &self.report;
        let parts = [
            self.model.clone(),
            report.completion_tokens.map(|n| match n {
                1 => "1 token".to_owned(),
                n => format!("{n} tokens"),
            }),
            report.tokens_per_second().map(|r| format!("{r:.1} tok/s")),
            report
                .finish_reason
                .as_deref()
                .filter(|r| *r != "stop")
                .map(|r| match r {
                    "length" => "hit the length limit".to_owned(),
                    r => format!("stopped: {r}"),
                }),
        ];
        parts.into_iter().flatten().collect::<Vec<_>>().join(" · ")
    }

    fn read(doc: &impl ReadDoc, obj: &ObjId) -> Self {
        let Some(meta) = get_obj(doc, obj, "metadata") else {
            return Self::default();
        };
        Self {
            client: get_string(doc, &meta, "client"),
            user_agent: get_string(doc, &meta, "user_agent"),
            received: get_i64(doc, &meta, "received"),
            provider: get_string(doc, &meta, "provider"),
            model: get_string(doc, &meta, "model"),
            finished: get_i64(doc, &meta, "finished"),
            report: Report {
                finish_reason: get_string(doc, &meta, "finish_reason"),
                response_model: get_string(doc, &meta, "response_model"),
                response_id: get_string(doc, &meta, "response_id"),
                fingerprint: get_string(doc, &meta, "fingerprint"),
                prompt_tokens: get_u64(doc, &meta, "prompt_tokens"),
                cached_tokens: get_u64(doc, &meta, "cached_tokens"),
                completion_tokens: get_u64(doc, &meta, "completion_tokens"),
                prompt_ms: get_f64(doc, &meta, "prompt_ms"),
                generation_ms: get_f64(doc, &meta, "generation_ms"),
            },
        }
    }
}

impl Session {
    /// Reads a session, skipping any message it can't make sense of.
    pub fn read(doc: &impl ReadDoc) -> Result<Self, SchemaError> {
        check_version(doc)?;
        let list = get_obj(doc, &ROOT, "messages").ok_or(SchemaError::Missing("messages"))?;
        let messages = doc
            .list_range(&list, ..)
            .filter_map(|item| {
                let obj = item.id();
                Some(Message {
                    id: get_string(doc, &obj, "id")?,
                    role: Role::parse(&get_string(doc, &obj, "role")?)?,
                    text: get_text(doc, &obj, "text").unwrap_or_default(),
                    reasoning: get_text(doc, &obj, "reasoning").unwrap_or_default(),
                    status: MessageStatus::parse(&get_string(doc, &obj, "status")?)?,
                    created: get_i64(doc, &obj, "created").unwrap_or_default(),
                    metadata: Metadata::read(doc, &obj),
                })
            })
            .collect();
        Ok(Self { messages })
    }

    /// What the server has left to do in this session.
    pub fn pending(&self) -> Option<Pending> {
        let last = self.messages.last()?;
        match (last.role, last.status) {
            (Role::User, _) => Some(Pending::Reply),
            (Role::Assistant, MessageStatus::Streaming) => {
                Some(Pending::Unfinished(last.id.clone()))
            }
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pending {
    /// The last message is the user's and has no reply.
    Reply,
    /// The last message is a reply still marked as streaming.
    Unfinished(String),
}

fn messages_obj(tx: &impl ReadDoc) -> ObjId {
    get_obj(tx, &ROOT, "messages").expect("session documents start with a messages list")
}

fn find_message(tx: &impl ReadDoc, id: &str) -> Option<ObjId> {
    let list = messages_obj(tx);
    tx.list_range(&list, ..)
        .map(|item| item.id())
        .find(|obj| get_string(tx, obj, "id").as_deref() == Some(id))
}

/// A new id for a message, unique within its session.
pub fn new_message_id() -> String {
    SessionId::random().as_str()[..16].to_owned()
}

/// Appends a message to the end of the session.
pub fn push_message(
    tx: &mut impl Transactable,
    id: &str,
    role: Role,
    text: &str,
    status: MessageStatus,
    created: i64,
) {
    let list = messages_obj(tx);
    let at = tx.length(&list);
    let msg = tx
        .insert_object(&list, at, ObjType::Map)
        .expect("messages is a list");
    tx.put(&msg, "id", id).expect("message is a map");
    tx.put(&msg, "role", role.as_str())
        .expect("message is a map");
    tx.put(&msg, "status", status.as_str())
        .expect("message is a map");
    tx.put(&msg, "created", created).expect("message is a map");
    let body = tx
        .put_object(&msg, "text", ObjType::Text)
        .expect("message is a map");
    tx.splice_text(&body, 0, 0, text)
        .expect("text is a text object");
}

/// Appends text to a message, returning whether the message exists.
pub fn append_text(tx: &mut impl Transactable, id: &str, text: &str) -> bool {
    let Some(body) = find_message(tx, id).and_then(|msg| get_obj(tx, &msg, "text")) else {
        return false;
    };
    let end = tx.length(&body);
    tx.splice_text(&body, end, 0, text)
        .expect("text is a text object");
    true
}

/// Appends to a message's reasoning, starting it if the message has none, returning whether the message exists.
pub fn append_reasoning(tx: &mut impl Transactable, id: &str, text: &str) -> bool {
    let Some(msg) = find_message(tx, id) else {
        return false;
    };
    let body = match get_obj(tx, &msg, "reasoning") {
        Some(body) => body,
        None => tx
            .put_object(&msg, "reasoning", ObjType::Text)
            .expect("message is a map"),
    };
    let end = tx.length(&body);
    tx.splice_text(&body, end, 0, text)
        .expect("text is a text object");
    true
}

/// Removes a message's reasoning, returning whether the message exists.
pub fn clear_reasoning(tx: &mut impl Transactable, id: &str) -> bool {
    let Some(msg) = find_message(tx, id) else {
        return false;
    };
    if get_obj(tx, &msg, "reasoning").is_some() {
        tx.delete(&msg, "reasoning").expect("message is a map");
    }
    true
}

/// Starts a message's metadata afresh, recording the model it is being generated by, returning whether the message exists.
///
/// Anything reported about an earlier attempt at generating it is dropped.
pub fn start_metadata(tx: &mut impl Transactable, id: &str, provider: &str, model: &str) -> bool {
    let Some(msg) = find_message(tx, id) else {
        return false;
    };
    let meta = tx
        .put_object(&msg, "metadata", ObjType::Map)
        .expect("message is a map");
    tx.put(&meta, "provider", provider)
        .expect("metadata is a map");
    tx.put(&meta, "model", model).expect("metadata is a map");
    true
}

fn metadata_obj(tx: &mut impl Transactable, id: &str) -> Option<ObjId> {
    let msg = find_message(tx, id)?;
    Some(match get_obj(tx, &msg, "metadata") {
        Some(meta) => meta,
        None => tx
            .put_object(&msg, "metadata", ObjType::Map)
            .expect("message is a map"),
    })
}

/// Records the fields `report` has in a message's metadata, keeping the rest, returning whether the message exists.
pub fn record_report(tx: &mut impl Transactable, id: &str, report: &Report) -> bool {
    let Some(meta) = metadata_obj(tx, id) else {
        return false;
    };
    let strings = [
        ("finish_reason", &report.finish_reason),
        ("response_model", &report.response_model),
        ("response_id", &report.response_id),
        ("fingerprint", &report.fingerprint),
    ];
    for (key, value) in strings {
        if let Some(value) = value {
            tx.put(&meta, key, value.as_str())
                .expect("metadata is a map");
        }
    }
    let counts = [
        ("prompt_tokens", report.prompt_tokens),
        ("cached_tokens", report.cached_tokens),
        ("completion_tokens", report.completion_tokens),
    ];
    for (key, value) in counts {
        if let Some(value) = value {
            tx.put(&meta, key, value).expect("metadata is a map");
        }
    }
    let durations = [
        ("prompt_ms", report.prompt_ms),
        ("generation_ms", report.generation_ms),
    ];
    for (key, value) in durations {
        if let Some(value) = value {
            tx.put(&meta, key, value).expect("metadata is a map");
        }
    }
    true
}

/// Records when a message was finished, returning whether the message exists.
pub fn set_finished(tx: &mut impl Transactable, id: &str, finished: i64) -> bool {
    let Some(meta) = metadata_obj(tx, id) else {
        return false;
    };
    tx.put(&meta, "finished", finished)
        .expect("metadata is a map");
    true
}

/// Records the client that sent a user's message, returning whether the message exists.
pub fn set_client(
    tx: &mut impl Transactable,
    id: &str,
    client: &str,
    user_agent: Option<&str>,
) -> bool {
    let Some(meta) = metadata_obj(tx, id) else {
        return false;
    };
    tx.put(&meta, "client", client).expect("metadata is a map");
    if let Some(user_agent) = user_agent {
        tx.put(&meta, "user_agent", user_agent)
            .expect("metadata is a map");
    }
    true
}

/// The ids of the user's messages the server hasn't yet recorded seeing, oldest first.
///
/// Only those after the last reply are looked at, so the messages answered before receipt was recorded aren't given a time long after they arrived.
pub fn unreceived(doc: &impl ReadDoc) -> Vec<String> {
    let Some(list) = get_obj(doc, &ROOT, "messages") else {
        return Vec::new();
    };
    let mut ids = Vec::new();
    for at in (0..doc.length(&list)).rev() {
        let Ok(Some((Value::Object(_), obj))) = doc.get(&list, at) else {
            continue;
        };
        if get_string(doc, &obj, "role").as_deref() == Some(Role::Assistant.as_str()) {
            break;
        }
        let received =
            get_obj(doc, &obj, "metadata").and_then(|meta| get_i64(doc, &meta, "received"));
        if received.is_none()
            && let Some(id) = get_string(doc, &obj, "id")
        {
            ids.push(id);
        }
    }
    ids.reverse();
    ids
}

/// Records when the server first saw a user's message, returning whether the message exists.
pub fn set_received(tx: &mut impl Transactable, id: &str, received: i64) -> bool {
    let Some(meta) = metadata_obj(tx, id) else {
        return false;
    };
    tx.put(&meta, "received", received)
        .expect("metadata is a map");
    true
}

/// Sets a message's status, returning whether the message exists.
pub fn set_message_status(tx: &mut impl Transactable, id: &str, status: MessageStatus) -> bool {
    let Some(msg) = find_message(tx, id) else {
        return false;
    };
    tx.put(&msg, "status", status.as_str())
        .expect("message is a map");
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_docs_merge_into_one() {
        let id = DocId::Session(SessionId::from_bytes([1; 16]));
        let mut a = new_doc(&id);
        let mut b = new_doc(&id);
        let mut tx = a.transaction();
        push_message(
            &mut tx,
            "a",
            Role::User,
            "from a",
            MessageStatus::Complete,
            1,
        );
        tx.commit();
        let mut tx = b.transaction();
        push_message(
            &mut tx,
            "b",
            Role::User,
            "from b",
            MessageStatus::Complete,
            2,
        );
        tx.commit();
        a.merge(&mut b).unwrap();
        let ids: Vec<_> = Session::read(&a)
            .unwrap()
            .messages
            .into_iter()
            .map(|m| m.id)
            .collect();
        assert_eq!(ids.len(), 2, "{ids:?}");
    }
}
