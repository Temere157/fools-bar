//! The layout of the documents, and the reads and edits clients and the server make to them.
//!
//! The index is a map from session id to an entry with the session's title, creation time and status, how many of its messages the user is shown as new and how many of those they've seen, and its links to other sessions, keyed by their kind and the other session.
//! An entry also records when the user archived the session, while it's archived, and when they deleted it, once they have: a deleted session's entry stays as its tombstone, so its title still labels what it wrote elsewhere and the server and every client know not to bring its document back.
//! The catalogue is a map from the name of each agent template the server offers to what clients show of it.
//! The grants document holds what the user has allowed, denied or asked to be asked about, and the requests waiting on them, as the [grants](crate::grants) module describes.
//! The MCP document holds the MCP servers the server is configured with, as the [mcp](crate::mcp) module describes.
//! A session's document holds the list of its messages, and once it has chosen them, its agents and its repositories.
//! Each repository is a map under the name of its directory in the sandbox, holding the URL it's cloned from and the branch to start on, written by the client that adds it, and the commit it was cloned at or why it couldn't be, and what the session's agents have been told of it, written by the server.
//! Each export of a branch's commits is a map under its id, written by the server, naming the repository and branch it was taken from and the commits it holds.
//! A reply from a reasoning model also holds the model's thinking, kept apart from its text so clients can show it differently and it isn't sent back to the model.
//! Every message records its author, the user, an agent or the system, and may be addressed to one participant, so only that participant is handed it.
//! A reply may make tool calls, each with the id the model gave it, the tool's name and its arguments as the JSON text the model wrote.
//! Each call's result is a message of its own, by the system and addressed to the agent that made the call, holding the tool's details: a JSON value of the tool's own shape, from which both what the model is handed and what clients show are rendered.
//! The user stopping the session is a message of theirs with no text, marked by its kind, which holds the session while it's the user's last.
//! The user asking the session to continue is one too, marked by another kind, which asks for a reply without saying anything.
//! A notice that only informs is marked by its kind too, and asks nobody for a reply.
//! Every message also holds its metadata: for a user's message, which client sent it and when the server first saw it, and for a reply, which model wrote it and what the provider reported about generating it.
//!
//! Each side writes only some fields, so the CRDT's merge never has to pick between two meanings: clients create, rename, archive and delete sessions, choose their agents, add repositories, post user messages and record what the user has seen, and the server writes the catalogue, replies, statuses, what became of each repository, its exports and its agents' reminders.
//! The documents still merge whatever either side writes; the split is a convention, not enforced.

use std::fmt;

use automerge::transaction::Transactable;
use automerge::{ActorId, Automerge, ObjId, ObjType, ROOT, ReadDoc, ScalarValue, Value};
use serde_json::Value as Json;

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
        DocId::Agents => ("agents", ObjType::Map),
        DocId::Grants => ("grants", ObjType::Map),
        DocId::Mcp => ("servers", ObjType::Map),
    };
    tx.put_object(ROOT, key, kind).expect("root is a map");
    // Requests are kept beside the grants that answer them.
    if *id == DocId::Grants {
        tx.put_object(ROOT, "requests", ObjType::Map)
            .expect("root is a map");
    }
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

pub(crate) fn check_version(doc: &impl ReadDoc) -> Result<(), SchemaError> {
    match get_scalar(doc, &ROOT, "version").and_then(|v| v.as_u64()) {
        Some(v) if v > VERSION => Err(SchemaError::TooNew(v)),
        Some(_) => Ok(()),
        None => Err(SchemaError::Missing("version")),
    }
}

pub(crate) fn get_scalar(doc: &impl ReadDoc, obj: &ObjId, key: &str) -> Option<ScalarValue> {
    match doc.get(obj, key).ok()?? {
        (Value::Scalar(v), _) => Some(v.into_owned()),
        _ => None,
    }
}

pub(crate) fn get_obj(doc: &impl ReadDoc, obj: &ObjId, key: &str) -> Option<ObjId> {
    match doc.get(obj, key).ok()?? {
        (Value::Object(_), id) => Some(id),
        _ => None,
    }
}

pub(crate) fn get_string(doc: &impl ReadDoc, obj: &ObjId, key: &str) -> Option<String> {
    get_scalar(doc, obj, key).and_then(|v| v.as_str().map(str::to_owned))
}

pub(crate) fn get_i64(doc: &impl ReadDoc, obj: &ObjId, key: &str) -> Option<i64> {
    get_scalar(doc, obj, key).and_then(|v| v.as_i64())
}

pub(crate) fn get_u64(doc: &impl ReadDoc, obj: &ObjId, key: &str) -> Option<u64> {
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
    /// What the server is doing with a session.
    SessionStatus {
        /// Nothing: no one is owed a reply, or the session is held, such as by a stop.
        Idle = "idle",
        /// Waiting for one of its provider's slots before replying.
        Queued = "queued",
        /// Working on it other than by generating a reply, such as running tools, or waiting to retry a failed reply.
        Running = "running",
        /// Generating a reply.
        Streaming = "streaming",
        /// A tool call is waiting for the user to answer whether it may go on, such as by fetching from a host they haven't allowed.
        Waiting = "waiting",
    }
}

impl SessionStatus {
    /// Whether the server is working on the session in any way, so there's something for the user to stop.
    pub fn working(self) -> bool {
        self != SessionStatus::Idle
    }
}

string_enum! {
    /// How a message is handed to a model: the assistant's if an agent wrote it, and the user's otherwise.
    ///
    /// It follows from the author, and is still recorded so builds from before authors can read newer documents.
    Role {
        User = "user",
        Assistant = "assistant",
    }
}

impl Role {
    /// Who wrote a message recorded with just this role, from before authors were recorded.
    fn author(self) -> Author {
        match self {
            Role::User => Author::User,
            Role::Assistant => Author::default_agent(),
        }
    }
}

/// The agent a session has when it hasn't chosen its agents, and the template it's an instance of.
///
/// Replies written before authors were recorded are read as its.
pub const DEFAULT_AGENT: &str = "default";

/// Who wrote a message, or who it's addressed to.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Author {
    /// The one person the server serves.
    User,
    /// An agent, by its id within the session, or as `session:agent` for one in another session.
    Agent(String),
    /// The server itself, by the part of it that wrote the message.
    System(String),
}

impl Author {
    /// The default agent.
    pub fn default_agent() -> Self {
        Author::Agent(DEFAULT_AGENT.to_owned())
    }

    /// The agent `agent` of the session `session`, as it's named from outside that session.
    pub fn in_session(session: &SessionId, agent: &str) -> Self {
        Author::Agent(format!("{session}:{agent}"))
    }

    /// The session and agent of an agent in another session, or `None` for any other author.
    pub fn session(&self) -> Option<(SessionId, &str)> {
        let Author::Agent(name) = self else {
            return None;
        };
        let (session, agent) = name.split_once(':')?;
        Some((SessionId::parse(session).ok()?, agent))
    }

    /// How a message by this author is recorded for builds from before authors.
    pub fn role(&self) -> Role {
        match self {
            Author::Agent(_) => Role::Assistant,
            Author::User | Author::System(_) => Role::User,
        }
    }

    fn kind(&self) -> &'static str {
        match self {
            Author::User => "user",
            Author::Agent(_) => "agent",
            Author::System(_) => "system",
        }
    }

    fn name(&self) -> Option<&str> {
        match self {
            Author::User => None,
            Author::Agent(name) | Author::System(name) => Some(name),
        }
    }

    fn read(doc: &impl ReadDoc, obj: &ObjId, key: &str) -> Option<Self> {
        let obj = get_obj(doc, obj, key)?;
        let name = get_string(doc, &obj, "name");
        match get_string(doc, &obj, "kind")?.as_str() {
            "user" => Some(Author::User),
            "agent" => Some(Author::Agent(name?)),
            "system" => Some(Author::System(name?)),
            _ => None,
        }
    }

    fn write(&self, tx: &mut impl Transactable, obj: &ObjId, key: &str) {
        let map = tx.put_object(obj, key, ObjType::Map).expect("obj is a map");
        tx.put(&map, "kind", self.kind()).expect("author is a map");
        if let Some(name) = self.name() {
            tx.put(&map, "name", name).expect("author is a map");
        }
    }
}

impl Author {
    /// The author as a reaction's key names it: `user`, `agent:` and the agent's name, or `system:` and the part of the server.
    fn key(&self) -> String {
        match self.name() {
            None => self.kind().to_owned(),
            Some(name) => format!("{}:{name}", self.kind()),
        }
    }

    fn from_key(key: &str) -> Option<Self> {
        match key.split_once(':') {
            None if key == "user" => Some(Author::User),
            Some(("agent", name)) => Some(Author::Agent(name.to_owned())),
            Some(("system", name)) => Some(Author::System(name.to_owned())),
            _ => None,
        }
    }
}

impl Author {
    /// The author's name as clients show it: "you" for the user, an agent's id, or "system".
    pub fn label(&self) -> &str {
        match self {
            Author::User => "you",
            Author::Agent(name) => name,
            Author::System(_) => "system",
        }
    }
}

impl fmt::Display for Author {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Author::User => f.write_str("user"),
            Author::Agent(name) => write!(f, "agent {name}"),
            Author::System(name) => write!(f, "system {name}"),
        }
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

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Index {
    /// The sessions that haven't been deleted, archived or not, oldest first.
    pub sessions: Vec<IndexEntry>,
    /// The sessions that have been deleted, oldest first.
    pub deleted: Vec<Deleted>,
}

/// What the index keeps of a deleted session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Deleted {
    pub id: SessionId,
    /// The title it had, so what it wrote in other sessions is still labelled.
    pub title: String,
    /// When the user deleted it, in milliseconds since the Unix epoch.
    pub deleted: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexEntry {
    pub id: SessionId,
    pub title: String,
    /// Milliseconds since the Unix epoch.
    pub created: i64,
    pub status: SessionStatus,
    /// How many messages the session has that the user is [shown as new](Message::counts_as_new), written by the server.
    pub posted: u64,
    /// How many of them the user has seen, written by clients as the user looks at the session.
    pub seen: u64,
    /// The session's links to other sessions, ordered by kind and then session.
    pub links: Vec<Link>,
    /// When the user archived the session, in milliseconds since the Unix epoch, while it's archived.
    pub archived: Option<i64>,
}

impl IndexEntry {
    /// Whether the session has messages the user hasn't seen.
    pub fn unseen(&self) -> bool {
        self.posted > self.seen
    }
}

/// A relation between two sessions, recorded on the one it starts from.
///
/// It's stored one way only: the other direction is found by looking through the index, so the two ends can't disagree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub kind: LinkKind,
    /// The session it points to.
    pub session: SessionId,
    /// The agent in the session it starts from that it's about, if any.
    pub agent: Option<String>,
    /// The agent in the session it points to that it's about, if any, such as the one that did the creating.
    pub other_agent: Option<String>,
}

/// What a link means.
///
/// Kinds this build doesn't know are kept by name, so clients can still show them generically.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum LinkKind {
    /// The session was created by an agent in the one it points to.
    CreatedBy,
    Other(String),
}

impl LinkKind {
    pub fn as_str(&self) -> &str {
        match self {
            LinkKind::CreatedBy => "created-by",
            LinkKind::Other(kind) => kind,
        }
    }

    fn parse(s: &str) -> Self {
        match s {
            "created-by" => LinkKind::CreatedBy,
            s => LinkKind::Other(s.to_owned()),
        }
    }
}

impl fmt::Display for LinkKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Link {
    /// The key a link is stored under in its session's map of links, so writing the same link again replaces it.
    fn key(&self) -> String {
        format!("{}/{}", self.kind, self.session)
    }

    fn read(doc: &impl ReadDoc, obj: &ObjId) -> Option<Self> {
        Some(Link {
            kind: LinkKind::parse(&get_string(doc, obj, "kind")?),
            session: SessionId::parse(&get_string(doc, obj, "session")?).ok()?,
            agent: get_string(doc, obj, "agent"),
            other_agent: get_string(doc, obj, "other_agent"),
        })
    }
}

/// A session listed in the [tree](Index::tree) of sessions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeEntry<'a> {
    pub entry: &'a IndexEntry,
    /// How many sessions up the session that created it is, or 0 for one no listed session created.
    pub depth: usize,
}

impl Index {
    /// Reads the index, skipping any entry it can't make sense of.
    pub fn read(doc: &impl ReadDoc) -> Result<Self, SchemaError> {
        check_version(doc)?;
        let sessions = get_obj(doc, &ROOT, "sessions").ok_or(SchemaError::Missing("sessions"))?;
        let mut entries = Vec::new();
        let mut deleted = Vec::new();
        for item in doc.map_range(&sessions, ..) {
            let Ok(id) = SessionId::parse(&item.key) else {
                continue;
            };
            let obj = item.id();
            let title = get_string(doc, &obj, "title").unwrap_or_default();
            if let Some(time) = get_i64(doc, &obj, "deleted") {
                deleted.push(Deleted {
                    id,
                    title,
                    deleted: time,
                });
                continue;
            }
            entries.push(IndexEntry {
                id,
                title,
                created: get_i64(doc, &obj, "created").unwrap_or_default(),
                status: get_string(doc, &obj, "status")
                    .and_then(|s| SessionStatus::parse(&s))
                    .unwrap_or(SessionStatus::Idle),
                posted: get_u64(doc, &obj, "posted").unwrap_or_default(),
                seen: get_u64(doc, &obj, "seen").unwrap_or_default(),
                links: read_links(doc, &obj),
                archived: get_i64(doc, &obj, "archived"),
            });
        }
        entries.sort_by(|a, b| (a.created, &a.id).cmp(&(b.created, &b.id)));
        deleted.sort_by(|a, b| (a.deleted, &a.id).cmp(&(b.deleted, &b.id)));
        Ok(Self {
            sessions: entries,
            deleted,
        })
    }

    pub fn get(&self, id: &SessionId) -> Option<&IndexEntry> {
        self.sessions.iter().find(|e| &e.id == id)
    }

    /// The session that created `id`, if it's listed.
    pub fn creator(&self, id: &SessionId) -> Option<&IndexEntry> {
        let link = self
            .get(id)?
            .links
            .iter()
            .find(|l| l.kind == LinkKind::CreatedBy)?;
        self.get(&link.session)
    }

    /// The links other sessions have to `id`, each with the session it starts from, oldest session first: the other direction of each link.
    pub fn links_to<'a>(
        &'a self,
        id: &'a SessionId,
    ) -> impl Iterator<Item = (&'a IndexEntry, &'a Link)> + 'a {
        self.sessions.iter().flat_map(move |entry| {
            entry
                .links
                .iter()
                .filter(move |l| &l.session == id)
                .map(move |l| (entry, l))
        })
    }

    /// Whether the session has been deleted.
    pub fn is_deleted(&self, id: &SessionId) -> bool {
        self.deleted.iter().any(|d| &d.id == id)
    }

    /// Every session that isn't archived, each followed by those created from it, oldest first at every level.
    ///
    /// A session whose creator isn't listed, or is archived, or that is caught in a loop of creators, which no server writes, is listed at the top level.
    pub fn tree(&self) -> Vec<TreeEntry<'_>> {
        self.tree_of(|e| e.archived.is_none())
    }

    /// Every archived session, in the shape of [`tree`](Self::tree), so one archived with those it created keeps them under it.
    pub fn archived_tree(&self) -> Vec<TreeEntry<'_>> {
        self.tree_of(|e| e.archived.is_some())
    }

    /// The sessions `keep` picks, each followed by those created from it that it picks too.
    fn tree_of(&self, keep: impl Fn(&IndexEntry) -> bool) -> Vec<TreeEntry<'_>> {
        let kept: Vec<&IndexEntry> = self.sessions.iter().filter(|e| keep(e)).collect();
        let kept_creator = |id: &SessionId| self.creator(id).filter(|c| keep(c));
        let parent = |entry: &IndexEntry| {
            let creator = kept_creator(&entry.id)?;
            // Walk up to check the creators don't loop back to this session.
            let mut seen = vec![&entry.id];
            let mut at = creator;
            loop {
                if seen.contains(&&at.id) {
                    return None;
                }
                seen.push(&at.id);
                match kept_creator(&at.id) {
                    Some(next) => at = next,
                    None => return Some(&creator.id),
                }
            }
        };
        let parents: Vec<Option<&SessionId>> = kept.iter().map(|e| parent(e)).collect();
        let mut tree = Vec::with_capacity(kept.len());
        fn visit<'a>(
            kept: &[&'a IndexEntry],
            parents: &[Option<&SessionId>],
            parent: Option<&SessionId>,
            depth: usize,
            tree: &mut Vec<TreeEntry<'a>>,
        ) {
            for (entry, p) in kept.iter().zip(parents) {
                if *p == parent {
                    tree.push(TreeEntry { entry, depth });
                    visit(kept, parents, Some(&entry.id), depth + 1, tree);
                }
            }
        }
        visit(&kept, &parents, None, 0, &mut tree);
        tree
    }

    /// The sessions created from `id`, and from those, and so on, archived or not, oldest first at every level.
    pub fn descendants(&self, id: &SessionId) -> Vec<SessionId> {
        let mut found: Vec<SessionId> = Vec::new();
        let mut at = 0;
        let mut parents = vec![id.clone()];
        while at < parents.len() {
            let parent = parents[at].clone();
            at += 1;
            for entry in &self.sessions {
                let created = entry
                    .links
                    .iter()
                    .any(|l| l.kind == LinkKind::CreatedBy && l.session == parent);
                if created && &entry.id != id && !found.contains(&entry.id) {
                    found.push(entry.id.clone());
                    parents.push(entry.id.clone());
                }
            }
        }
        found
    }
}

/// A link as clients show it beside a session, in either direction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkLabel {
    /// What the link says, naming the other session by its title.
    pub text: String,
    /// What the link says of the other session, without naming it, so links saying the same can be listed together under it.
    pub relation: String,
    /// The other session's title.
    pub title: String,
    /// The agent in the other session the link names, if it names one.
    pub agent: Option<String>,
    /// The other session, to go to.
    pub session: SessionId,
    /// Whether the link is recorded on the session it's shown beside, rather than on the other.
    pub outgoing: bool,
    /// Whether the link is of a kind clients show in the shape of the sessions list instead, so it needn't be shown beside a session in it.
    pub nests: bool,
}

impl Index {
    /// A session's title, saying so if it's been deleted, or its id if it isn't listed.
    pub fn title(&self, id: &SessionId) -> String {
        if let Some(entry) = self.get(id) {
            return entry.title.clone();
        }
        match self.deleted.iter().find(|d| &d.id == id) {
            Some(deleted) => format!("{} (deleted)", deleted.title),
            None => format!("session {id}"),
        }
    }

    /// What clients show of `id`'s links, its own first and then those of other sessions to it.
    ///
    /// Kinds this build doesn't know are shown generically, by their name and the other session.
    pub fn link_labels(&self, id: &SessionId) -> Vec<LinkLabel> {
        let own = self.get(id).map(|e| e.links.as_slice()).unwrap_or_default();
        let outgoing = own.iter().map(|link| {
            let title = self.title(&link.session);
            let text = match (&link.kind, &link.other_agent) {
                (LinkKind::CreatedBy, Some(agent)) => format!("created by {agent} in {title}"),
                (LinkKind::CreatedBy, None) => format!("created by {title}"),
                (LinkKind::Other(kind), _) => format!("{kind} {title}"),
            };
            let relation = match &link.kind {
                LinkKind::CreatedBy => "created by".to_owned(),
                LinkKind::Other(kind) => kind.clone(),
            };
            LinkLabel {
                text,
                relation,
                title,
                // Only a creation's text names the agent, so only it shows one.
                agent: (link.kind == LinkKind::CreatedBy)
                    .then(|| link.other_agent.clone())
                    .flatten(),
                session: link.session.clone(),
                outgoing: true,
                nests: link.kind == LinkKind::CreatedBy,
            }
        });
        let incoming = self.links_to(id).map(|(entry, link)| {
            let text = match &link.kind {
                LinkKind::CreatedBy => format!("created {}", entry.title),
                LinkKind::Other(kind) => format!("{} {kind} this", entry.title),
            };
            let relation = match &link.kind {
                LinkKind::CreatedBy => "created".to_owned(),
                LinkKind::Other(kind) => format!("{kind} this"),
            };
            LinkLabel {
                text,
                relation,
                title: entry.title.clone(),
                agent: None,
                session: entry.id.clone(),
                outgoing: false,
                nests: link.kind == LinkKind::CreatedBy,
            }
        });
        outgoing.chain(incoming).collect()
    }
}

fn read_links(doc: &impl ReadDoc, entry: &ObjId) -> Vec<Link> {
    let Some(links) = get_obj(doc, entry, "links") else {
        return Vec::new();
    };
    let mut links: Vec<Link> = doc
        .map_range(&links, ..)
        .filter_map(|item| Link::read(doc, &item.id()))
        .collect();
    links.sort_by(|a, b| (&a.kind, &a.session).cmp(&(&b.kind, &b.session)));
    links
}

fn sessions_obj(tx: &impl ReadDoc) -> ObjId {
    get_obj(tx, &ROOT, "sessions").expect("index documents start with a sessions map")
}

/// The entry of a session that's listed and not deleted.
fn live_entry(tx: &impl ReadDoc, id: &SessionId) -> Option<ObjId> {
    let entry = get_obj(tx, &sessions_obj(tx), id.as_str())?;
    get_i64(tx, &entry, "deleted").is_none().then_some(entry)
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
    // Made with the entry, so links later written by different replicas land in the same map.
    tx.put_object(&entry, "links", ObjType::Map)
        .expect("entry is a map");
}

/// Records a link from the listed session `from`, doing nothing if it isn't listed or has been deleted.
///
/// A link of the same kind to the same session replaces it, so writing one twice leaves one.
pub fn add_link(tx: &mut impl Transactable, from: &SessionId, link: &Link) {
    let Some(entry) = live_entry(tx, from) else {
        return;
    };
    // Entries listed before links were recorded have no map of them.
    let links = match get_obj(tx, &entry, "links") {
        Some(links) => links,
        None => tx
            .put_object(&entry, "links", ObjType::Map)
            .expect("entry is a map"),
    };
    let obj = tx
        .put_object(&links, link.key(), ObjType::Map)
        .expect("links is a map");
    tx.put(&obj, "kind", link.kind.as_str())
        .expect("link is a map");
    tx.put(&obj, "session", link.session.as_str())
        .expect("link is a map");
    if let Some(agent) = &link.agent {
        tx.put(&obj, "agent", agent.as_str())
            .expect("link is a map");
    }
    if let Some(agent) = &link.other_agent {
        tx.put(&obj, "other_agent", agent.as_str())
            .expect("link is a map");
    }
}

/// Sets a listed session's status, doing nothing if it isn't listed or has been deleted.
pub fn set_session_status(tx: &mut impl Transactable, id: &SessionId, status: SessionStatus) {
    if let Some(entry) = live_entry(tx, id)
        && get_string(tx, &entry, "status").as_deref() != Some(status.as_str())
    {
        tx.put(&entry, "status", status.as_str())
            .expect("entry is a map");
    }
}

/// Sets how many messages a listed session has that the user is shown as new, doing nothing if it isn't listed or the count hasn't changed.
pub fn set_session_posted(tx: &mut impl Transactable, id: &SessionId, posted: u64) {
    if let Some(entry) = live_entry(tx, id)
        && get_u64(tx, &entry, "posted") != Some(posted)
    {
        tx.put(&entry, "posted", posted).expect("entry is a map");
    }
}

/// Records that the user has seen a listed session's first `seen` new messages, doing nothing if it isn't listed or that's no more than already recorded.
pub fn mark_seen(tx: &mut impl Transactable, id: &SessionId, seen: u64) {
    if let Some(entry) = live_entry(tx, id)
        && get_u64(tx, &entry, "seen").unwrap_or_default() < seen
    {
        tx.put(&entry, "seen", seen).expect("entry is a map");
    }
}

/// Whether a listed session is archived, read from its entry alone, so it's cheap to ask often.
pub fn is_archived(doc: &impl ReadDoc, id: &SessionId) -> bool {
    live_entry(doc, id).is_some_and(|entry| get_i64(doc, &entry, "archived").is_some())
}

/// Renames a listed session, doing nothing if it isn't listed, has been deleted or already has that title.
pub fn rename_session(tx: &mut impl Transactable, id: &SessionId, title: &str) {
    if let Some(entry) = live_entry(tx, id)
        && get_string(tx, &entry, "title").as_deref() != Some(title)
    {
        tx.put(&entry, "title", title).expect("entry is a map");
    }
}

/// Archives a listed session at `now`, doing nothing if it isn't listed, has been deleted or is already archived.
pub fn archive_session(tx: &mut impl Transactable, id: &SessionId, now: i64) {
    if let Some(entry) = live_entry(tx, id)
        && get_i64(tx, &entry, "archived").is_none()
    {
        tx.put(&entry, "archived", now).expect("entry is a map");
    }
}

/// Takes a listed session out of the archive, doing nothing if it isn't archived.
pub fn unarchive_session(tx: &mut impl Transactable, id: &SessionId) {
    if let Some(entry) = live_entry(tx, id)
        && get_i64(tx, &entry, "archived").is_some()
    {
        tx.delete(&entry, "archived").expect("entry is a map");
    }
}

/// Deletes a listed session at `now`, leaving its entry as a tombstone, doing nothing if it isn't listed or is already deleted.
///
/// Only the title is kept, to label what the session wrote elsewhere; the server removes everything else it had once it sees the tombstone.
pub fn delete_session(tx: &mut impl Transactable, id: &SessionId, now: i64) {
    let Some(entry) = live_entry(tx, id) else {
        return;
    };
    tx.put(&entry, "deleted", now).expect("entry is a map");
    // What a tombstone needn't keep, so it stays small; links are left, as a later link written elsewhere would land in the same map anyway.
    for key in ["status", "posted", "seen", "archived"] {
        if tx.get(&entry, key).ok().flatten().is_some() {
            tx.delete(&entry, key).expect("entry is a map");
        }
    }
}

/// What a client records when the user sees a session's new messages, and where it shows they start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatchUp {
    /// The count to record as [seen](IndexEntry::seen), which is no change if they'd seen everything.
    pub seen: u64,
    /// The first message the user hadn't seen, if there was one, which a client marks while the session stays on screen.
    pub first_new: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Session {
    pub messages: Vec<Message>,
    /// The session's agents, ordered by id.
    ///
    /// A session that hasn't chosen any has just the `default` agent.
    pub agents: Vec<Instance>,
    /// The repositories cloned into the session's sandbox, or to be once it has one, ordered by name.
    pub repositories: Vec<Repository>,
    /// The commits exported from its repositories, oldest first.
    pub exports: Vec<Export>,
    /// The reminders its agents have set, soonest due first.
    pub reminders: Vec<Reminder>,
}

/// A reminder an agent set, which the server posts as a notice to it once it's due, asking it for a reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reminder {
    /// The id of the call that set it, unique within the session, so running the call again finds it rather than setting another.
    pub id: String,
    /// The id of the agent that set it, within the session, which its notice is for.
    pub agent: String,
    /// What the agent asked to be reminded of.
    pub note: String,
    /// When it's due, in milliseconds since the Unix epoch.
    pub due: i64,
    /// The IANA name of the time zone it was set in, the one it was given in or else the user's, if either was known, which its notice tells the local time in.
    pub time_zone: Option<String>,
    /// When it was set, in milliseconds since the Unix epoch.
    pub created: i64,
    /// The id of the notice that delivered it, once it has been.
    pub delivered: Option<String>,
}

/// Records a reminder in the session, unless one with its id is there already, returning whether it was added.
pub fn add_reminder(tx: &mut impl Transactable, reminder: &Reminder) -> bool {
    let map = match get_obj(tx, &ROOT, "reminders") {
        Some(map) => map,
        None => tx
            .put_object(ROOT, "reminders", ObjType::Map)
            .expect("root is a map"),
    };
    if get_obj(tx, &map, &reminder.id).is_some() {
        return false;
    }
    let entry = tx
        .put_object(&map, reminder.id.as_str(), ObjType::Map)
        .expect("reminders is a map");
    tx.put(&entry, "agent", reminder.agent.as_str())
        .expect("reminder is a map");
    tx.put(&entry, "note", reminder.note.as_str())
        .expect("reminder is a map");
    tx.put(&entry, "due", reminder.due)
        .expect("reminder is a map");
    if let Some(time_zone) = &reminder.time_zone {
        tx.put(&entry, "time_zone", time_zone.as_str())
            .expect("reminder is a map");
    }
    tx.put(&entry, "created", reminder.created)
        .expect("reminder is a map");
    if let Some(delivered) = &reminder.delivered {
        tx.put(&entry, "delivered", delivered.as_str())
            .expect("reminder is a map");
    }
    true
}

/// Records that the reminder `id` was delivered by the notice `notice`, returning whether the session has the reminder.
pub fn set_reminder_delivered(tx: &mut impl Transactable, id: &str, notice: &str) -> bool {
    let Some(entry) = get_obj(tx, &ROOT, "reminders").and_then(|map| get_obj(tx, &map, id)) else {
        return false;
    };
    tx.put(&entry, "delivered", notice)
        .expect("reminder is a map");
    true
}

/// A branch's commits as they were when an agent exported them, kept by the server so that they can be read as a patch, or brought into another session, however the branch changes after.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Export {
    /// Its id, unique within the session.
    pub id: String,
    /// The name of the session's repository it was exported from.
    pub repository: String,
    /// The URL that repository was cloned from, whose mirror keeps the commits.
    pub url: String,
    /// The branch it was exported from.
    pub branch: String,
    /// The commit its commits follow, the session's base when it was exported.
    pub base: String,
    /// The last of its commits.
    pub tip: String,
    /// How many commits it holds.
    pub commits: u64,
    /// The id of the agent that exported it, within the session.
    pub agent: Option<String>,
    /// What the agent said it holds.
    pub description: Option<String>,
    /// When it was exported, in milliseconds since the Unix epoch.
    pub created: i64,
}

impl Export {
    /// Where the server serves it as a patch, relative to the server's root.
    pub fn patch_path(&self, session: &SessionId) -> String {
        export_patch_path(session, &self.id)
    }
}

/// Where the server serves the export `id` of `session` as a patch, relative to the server's root.
pub fn export_patch_path(session: &SessionId, id: &str) -> String {
    format!("api/sessions/{session}/exports/{id}.patch")
}

/// Records an export in the session, replacing any with the same id.
pub fn add_export(tx: &mut impl Transactable, export: &Export) {
    let map = match get_obj(tx, &ROOT, "exports") {
        Some(map) => map,
        None => tx
            .put_object(ROOT, "exports", ObjType::Map)
            .expect("root is a map"),
    };
    let entry = tx
        .put_object(&map, export.id.as_str(), ObjType::Map)
        .expect("exports is a map");
    for (key, value) in [
        ("repository", Some(&export.repository)),
        ("url", Some(&export.url)),
        ("branch", Some(&export.branch)),
        ("base", Some(&export.base)),
        ("tip", Some(&export.tip)),
        ("agent", export.agent.as_ref()),
        ("description", export.description.as_ref()),
    ] {
        if let Some(value) = value {
            tx.put(&entry, key, value.as_str())
                .expect("export is a map");
        }
    }
    tx.put(&entry, "commits", export.commits)
        .expect("export is a map");
    tx.put(&entry, "created", export.created)
        .expect("export is a map");
}

/// A repository of a session, cloned into its sandbox in a directory of the same name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Repository {
    pub name: String,
    pub url: String,
    /// The branch to start from, or `None` for the repository's default branch.
    pub branch: Option<String>,
    /// The commit it was cloned at, once it has been.
    pub base: Option<String>,
    /// Why it couldn't be cloned, if it couldn't.
    pub error: Option<String>,
    /// What the session's agents were last told of it, as a [`RepositoryState`]'s name, or `None` if nothing yet.
    pub noticed: Option<String>,
}

/// How a session's repository stands, as far as its agents are told.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RepositoryState {
    /// Added, and waiting for the next command to clone it in.
    Added,
    /// Cloned into the sandbox, at the commit the repository records.
    Cloned,
    /// It couldn't be cloned, and won't be tried again until it's added again.
    Failed,
}

impl RepositoryState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Cloned => "cloned",
            Self::Failed => "failed",
        }
    }
}

impl Repository {
    /// The name a repository cloned from `url` gets in a session whose repositories are `taken`: the last part of its path, without `.git`, with a suffix if another has it.
    ///
    /// Only letters, digits, `-`, `_` and `.` are kept, so it's a plain directory name, and it never starts with `.`.
    pub fn name_for(url: &str, taken: &[Repository]) -> String {
        let last = url
            .trim_end_matches('/')
            .rsplit(['/', ':'])
            .next()
            .unwrap_or_default();
        let last = last.strip_suffix(".git").unwrap_or(last);
        let base: String = last
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            .collect();
        let base = base.trim_start_matches('.');
        let base = if base.is_empty() { "repository" } else { base };
        let free = |name: &str| !taken.iter().any(|r| r.name == name);
        if free(base) {
            return base.to_owned();
        }
        (2..)
            .map(|n| format!("{base}-{n}"))
            .find(|name| free(name))
            .expect("some suffix is free")
    }
}

/// An agent of a session: an instance of a template, under an id unique within the session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Instance {
    pub id: String,
    /// The name of the template it was made from, which may since have changed or gone.
    pub template: String,
}

impl Instance {
    /// The `default` agent, an instance of the template of the same name, which a session has when it hasn't chosen its agents.
    pub fn default_agent() -> Self {
        Self {
            id: DEFAULT_AGENT.to_owned(),
            template: DEFAULT_AGENT.to_owned(),
        }
    }

    pub fn author(&self) -> Author {
        Author::Agent(self.id.clone())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub id: String,
    pub author: Author,
    /// The one participant the message is for, or `None` if it's for everyone in the session.
    ///
    /// Only that participant is handed it, though the user sees every message.
    pub recipient: Option<Author>,
    pub role: Role,
    pub text: String,
    /// What a reasoning model thought before writing the reply's text, or empty if it didn't.
    pub reasoning: String,
    pub status: MessageStatus,
    /// Milliseconds since the Unix epoch.
    pub created: i64,
    pub metadata: Metadata,
    /// The tools a reply asked to call, in the order the model made the calls.
    pub calls: Vec<ToolCall>,
    /// What a tool call came to, if this message is a call's result.
    pub result: Option<ToolResult>,
    /// Whether this is the user stopping the session rather than a message: it has no text, and holds the session until the user writes again.
    pub stop: bool,
    /// Whether this is the user asking the session to continue rather than a message: it has no text, and asks for a reply as any of the user's messages does.
    pub continues: bool,
    /// Whether this is a notice from the server that only informs, so it asks nobody for a reply: agents are handed it with the rest of the conversation, but it doesn't start one replying.
    pub informs: bool,
    /// The reactions to it, in the order they were added.
    pub reactions: Vec<Reaction>,
}

/// An emoji someone put on a message, as a reply too small to be a message of its own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reaction {
    pub emoji: String,
    pub by: Author,
    /// When it was added, in milliseconds since the Unix epoch, by the clock of whoever added it.
    pub created: i64,
    /// When the server first saw it, for the user's; the server adds its agents' itself.
    pub received: Option<i64>,
}

impl Reaction {
    /// When it was added, by the server's clock where it has one, as [`Message::sent`] is.
    pub fn sent(&self) -> i64 {
        self.received.unwrap_or(self.created)
    }
}

/// A tool call a reply makes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolCall {
    /// The id the model gave the call, unique within the session, which its result names.
    pub id: String,
    /// The tool's name.
    pub name: String,
    /// The arguments as the JSON text the model wrote, which is partial while the reply streams.
    pub arguments: String,
}

impl ToolCall {
    /// The arguments, if they're complete and valid JSON.
    pub fn parsed_arguments(&self) -> Option<Json> {
        let arguments = self.arguments.trim();
        if arguments.is_empty() {
            return Some(Json::Object(Default::default()));
        }
        serde_json::from_str(arguments).ok()
    }
}

/// The result of a tool call: the message holding it is by the system and addressed to the agent that made the call.
///
/// While the tool runs, the message is marked streaming, and its details may already hold progress; a crash leaves it so, and the server then runs the call again if its tool is idempotent, or marks it interrupted.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolResult {
    /// The id of the call it answers.
    pub call: String,
    /// The tool's name, as the call gave it.
    pub tool: String,
    /// Everything the tool has to say, in its own shape, or null if it has said nothing yet.
    pub details: Json,
    /// Whether the tool failed, in which case the details say why.
    pub failed: bool,
}

/// The author the server writes tool results as.
pub fn tools_author() -> Author {
    Author::System(TOOLS_SOURCE.to_owned())
}

/// The part of the server that writes tool results, as their author names it.
pub const TOOLS_SOURCE: &str = "tools";

/// What is known about where a message came from.
///
/// Every field is optional: a user's message has only the fields about clients, a reply only those about models, what a provider reports varies, and a reply cut off before it finished has none of the report.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Metadata {
    /// The client that sent a user's message, as its name and version, such as `fools-bar-tui/0.1.0`.
    pub client: Option<String>,
    /// The user agent of the browser a user's message was sent from, when that client is the web UI.
    pub user_agent: Option<String>,
    /// The IANA name of the time zone the client that sent a user's message was in, such as `Pacific/Auckland`, if it could tell.
    pub time_zone: Option<String>,
    /// When the server first saw a user's message, in milliseconds since the Unix epoch.
    ///
    /// The message's own creation time is by the client's clock, and it may have been written while the client was disconnected.
    pub received: Option<i64>,
    /// The name of the provider the server is configured with that the reply came from.
    pub provider: Option<String>,
    /// The model the reply was asked of, by the provider's id for it.
    pub model: Option<String>,
    /// The name of the agent template the reply was generated from, as it was defined when the reply started.
    pub template: Option<String>,
    /// When the reply was finished, in milliseconds since the Unix epoch.
    pub finished: Option<i64>,
    pub report: Report,
    pub context: Context,
    /// How many tokens a tool call and its result took in the prompts of the replies after it, recorded on the result where a provider counted it exactly.
    pub tokens: Option<u64>,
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

string_enum! {
    /// What a part of the prompt a reply was generated from is, for telling what the model's context is spent on.
    ContextKind {
        /// The agent's system prompt: the server's preamble and its template's instructions.
        Instructions = "instructions",
        /// The tools the agent is offered, by their names, descriptions and schemas.
        Tools = "tools",
        /// The user's messages.
        User = "user",
        /// Other agents' messages, from this session or others.
        Agents = "agents",
        /// The server's notices, and its notes on other messages.
        Server = "server",
        /// The text of the agent's own replies.
        Replies = "replies",
        /// The agent's own tool calls, by their names and arguments.
        Calls = "calls",
        /// The results of the agent's tool calls.
        Results = "results",
        /// What the model's chat template adds around the rest, which only exact counts tell apart.
        Template = "template",
    }
}

impl ContextKind {
    /// Every kind, in the order clients list them.
    pub const ALL: [ContextKind; 9] = [
        ContextKind::Instructions,
        ContextKind::Tools,
        ContextKind::User,
        ContextKind::Agents,
        ContextKind::Server,
        ContextKind::Replies,
        ContextKind::Calls,
        ContextKind::Results,
        ContextKind::Template,
    ];

    /// What clients call the kind.
    pub fn label(self) -> &'static str {
        match self {
            ContextKind::Instructions => "Instructions",
            ContextKind::Tools => "Tools",
            ContextKind::User => "User",
            ContextKind::Agents => "Other agents",
            ContextKind::Server => "Server notices",
            ContextKind::Replies => "Replies",
            ContextKind::Calls => "Tool calls",
            ContextKind::Results => "Tool results",
            ContextKind::Template => "Chat template",
        }
    }
}

/// What the prompt a reply was generated from was made of, recorded by the server as it hands the prompt over.
///
/// Most providers only count the prompt's tokens as a whole, so the server measures each kind of message in characters, which clients share the count out by.
/// A provider that can count each kind's tokens exactly does so once the reply is finished.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Context {
    /// How many tokens the model's context holds, if its provider is configured with it or says.
    pub window: Option<u64>,
    /// How many characters of the prompt were of each kind, leaving out kinds it had none of.
    pub chars: Vec<(ContextKind, u64)>,
    /// How many tokens of the prompt were of each kind, if the provider counted them, leaving out kinds it had none of.
    pub tokens: Vec<(ContextKind, u64)>,
}

/// How much of a model's context a reply filled, and with what.
#[derive(Clone, Debug, PartialEq)]
pub struct ContextUsage {
    /// How many tokens the context held once the reply was done: its prompt and the reply.
    pub used: u64,
    /// How many tokens the context holds, if known.
    pub window: Option<u64>,
    /// About how many of the prompt's tokens were of each kind, in the order of [`ContextKind::ALL`], adding up to the prompt's count.
    pub kinds: Vec<(ContextKind, u64)>,
    /// How many tokens the reply itself generated, its reasoning included.
    pub reply: u64,
    /// Whether the kinds were counted exactly, rather than estimated by their characters.
    pub exact: bool,
}

impl ContextUsage {
    /// How much of the context was used, from 0 to 1 or above if it overflowed, if its size is known.
    pub fn fraction(&self) -> Option<f64> {
        let window = self.window.filter(|w| *w > 0)?;
        Some(self.used as f64 / window as f64)
    }
}

/// Exact counts brought in line with the prompt's count as the provider reported it, any difference, such as a token the server adds at the start, going to or coming from the chat template's.
fn reconciled(tokens: &[(ContextKind, u64)], prompt: u64) -> Vec<(ContextKind, u64)> {
    let mut kinds: Vec<(ContextKind, u64)> = ContextKind::ALL
        .iter()
        .map(|kind| {
            let n = tokens
                .iter()
                .find(|(k, _)| k == kind)
                .map_or(0, |(_, n)| *n);
            (*kind, n)
        })
        .collect();
    let counted: u64 = kinds.iter().map(|(_, n)| n).sum();
    let template = &mut kinds
        .iter_mut()
        .find(|(k, _)| *k == ContextKind::Template)
        .expect("every kind is listed")
        .1;
    if prompt >= counted {
        *template += prompt - counted;
    } else {
        *template = template.saturating_sub(counted - prompt);
    }
    kinds.retain(|(_, n)| *n > 0);
    kinds
}

/// A count of tokens written short, such as `950` or `12.3k`.
pub fn short_count(n: u64) -> String {
    match n {
        0..1000 => n.to_string(),
        1000..999_950 => format!("{:.1}k", n as f64 / 1000.0),
        _ => format!("{:.1}M", n as f64 / 1_000_000.0),
    }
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
    /// How much of its model's context the reply filled, and roughly with what, if the provider counted the prompt's tokens.
    ///
    /// The prompt's tokens are shared out between its kinds by their characters, so each kind's count is an estimate, though together they add up to the prompt's.
    pub fn context_usage(&self) -> Option<ContextUsage> {
        let prompt = self.report.prompt_tokens?;
        let reply = self.report.completion_tokens.unwrap_or(0);
        if !self.context.tokens.is_empty() {
            return Some(ContextUsage {
                used: prompt + reply,
                window: self.context.window,
                kinds: reconciled(&self.context.tokens, prompt),
                reply,
                exact: true,
            });
        }
        let total_chars: u64 = self.context.chars.iter().map(|(_, n)| n).sum();
        let mut kinds: Vec<(ContextKind, u64)> = Vec::new();
        if total_chars > 0 {
            // Largest remainders, so the shares add up to the prompt's count exactly.
            let mut shares: Vec<(ContextKind, u64, u128)> = ContextKind::ALL
                .iter()
                .filter_map(|kind| {
                    let (_, chars) = self.context.chars.iter().find(|(k, _)| k == kind)?;
                    let scaled = u128::from(*chars) * u128::from(prompt);
                    let total = u128::from(total_chars);
                    Some((*kind, (scaled / total) as u64, scaled % total))
                })
                .collect();
            let given: u64 = shares.iter().map(|(_, n, _)| n).sum();
            let mut order: Vec<usize> = (0..shares.len()).collect();
            order.sort_by(|a, b| shares[*b].2.cmp(&shares[*a].2));
            for &i in order.iter().take((prompt - given) as usize) {
                shares[i].1 += 1;
            }
            kinds = shares.into_iter().map(|(kind, n, _)| (kind, n)).collect();
        }
        Some(ContextUsage {
            used: prompt + reply,
            window: self.context.window,
            kinds,
            reply,
            exact: false,
        })
    }

    /// A line for clients to show under a finished reply: the model, how many tokens it generated and how fast, how much of its context it filled, and why it stopped if not because it was done or called tools.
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
            self.context_usage().and_then(|usage| {
                let window = usage.window?;
                Some(format!(
                    "{}/{} context",
                    short_count(usage.used),
                    short_count(window)
                ))
            }),
            report
                .finish_reason
                .as_deref()
                // A reply that calls tools has stopped to wait for them, as it should.
                .filter(|r| !matches!(*r, "stop" | "tool_calls"))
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
            time_zone: get_string(doc, &meta, "time_zone"),
            received: get_i64(doc, &meta, "received"),
            provider: get_string(doc, &meta, "provider"),
            model: get_string(doc, &meta, "model"),
            template: get_string(doc, &meta, "template"),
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
            context: Context {
                window: get_u64(doc, &meta, "context_window"),
                chars: read_kinds(doc, &meta, "context"),
                tokens: read_kinds(doc, &meta, "context_tokens"),
            },
            tokens: get_u64(doc, &meta, "tokens"),
        }
    }
}

/// A count for each kind of context, from the map under `key`, in the order of [`ContextKind::ALL`].
fn read_kinds(doc: &impl ReadDoc, meta: &ObjId, key: &str) -> Vec<(ContextKind, u64)> {
    let Some(map) = get_obj(doc, meta, key) else {
        return Vec::new();
    };
    let mut counts: Vec<(ContextKind, u64)> = doc
        .map_range(&map, ..)
        .filter_map(|item| {
            let kind = ContextKind::parse(&item.key)?;
            Some((kind, get_u64(doc, &map, &item.key)?))
        })
        .collect();
    counts.sort_by_key(|(kind, _)| ContextKind::ALL.iter().position(|k| k == kind));
    counts
}

impl Session {
    /// How many of the session's messages [count as new](Message::counts_as_new), as the index records.
    pub fn posted(&self) -> u64 {
        self.messages.iter().filter(|m| m.counts_as_new()).count() as u64
    }

    /// What a client showing this copy of the session should record of the user seeing it, given its entry in the index.
    ///
    /// It's nothing until the copy holds every message the index counts, as one stored while offline, or synced just behind the index, would otherwise have the user seeing messages they haven't been shown.
    pub fn catch_up(&self, entry: &IndexEntry) -> Option<CatchUp> {
        if self.posted() < entry.posted {
            return None;
        }
        let first_new = self
            .messages
            .iter()
            .filter(|m| m.counts_as_new())
            .nth(entry.seen as usize)
            .map(|m| m.id.clone());
        Some(CatchUp {
            seen: entry.posted,
            first_new,
        })
    }

    /// Reads a session, skipping any message it can't make sense of.
    pub fn read(doc: &impl ReadDoc) -> Result<Self, SchemaError> {
        check_version(doc)?;
        let list = get_obj(doc, &ROOT, "messages").ok_or(SchemaError::Missing("messages"))?;
        let messages = doc
            .list_range(&list, ..)
            .filter_map(|item| {
                let obj = item.id();
                let role = get_string(doc, &obj, "role").and_then(|r| Role::parse(&r));
                // Messages written before authors were recorded have just a role.
                let author = Author::read(doc, &obj, "author").or(role.map(Role::author))?;
                let kind = get_string(doc, &obj, "kind");
                Some(Message {
                    id: get_string(doc, &obj, "id")?,
                    role: role.unwrap_or_else(|| author.role()),
                    author,
                    recipient: Author::read(doc, &obj, "recipient"),
                    text: get_text(doc, &obj, "text").unwrap_or_default(),
                    reasoning: get_text(doc, &obj, "reasoning").unwrap_or_default(),
                    status: MessageStatus::parse(&get_string(doc, &obj, "status")?)?,
                    created: get_i64(doc, &obj, "created").unwrap_or_default(),
                    metadata: Metadata::read(doc, &obj),
                    calls: read_calls(doc, &obj),
                    result: read_result(doc, &obj),
                    stop: kind.as_deref() == Some(STOP_KIND),
                    continues: kind.as_deref() == Some(CONTINUE_KIND),
                    informs: kind.as_deref() == Some(INFORMS_KIND),
                    reactions: read_reactions(doc, &obj),
                })
            })
            .collect();
        let mut agents: Vec<Instance> = get_obj(doc, &ROOT, "agents")
            .map(|agents| {
                doc.map_range(&agents, ..)
                    .filter_map(|item| {
                        Some(Instance {
                            id: item.key.to_string(),
                            template: get_string(doc, &item.id(), "template")?,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        if agents.is_empty() {
            agents.push(Instance::default_agent());
        }
        let repositories = get_obj(doc, &ROOT, "repositories")
            .map(|repositories| {
                doc.map_range(&repositories, ..)
                    .filter_map(|item| {
                        let obj = item.id();
                        Some(Repository {
                            name: item.key.to_string(),
                            url: get_string(doc, &obj, "url")?,
                            branch: get_string(doc, &obj, "branch"),
                            base: get_string(doc, &obj, "base"),
                            error: get_string(doc, &obj, "error"),
                            noticed: get_string(doc, &obj, "noticed"),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let mut exports: Vec<Export> = get_obj(doc, &ROOT, "exports")
            .map(|exports| {
                doc.map_range(&exports, ..)
                    .filter_map(|item| {
                        let obj = item.id();
                        Some(Export {
                            id: item.key.to_string(),
                            repository: get_string(doc, &obj, "repository")?,
                            url: get_string(doc, &obj, "url")?,
                            branch: get_string(doc, &obj, "branch")?,
                            base: get_string(doc, &obj, "base")?,
                            tip: get_string(doc, &obj, "tip")?,
                            commits: get_u64(doc, &obj, "commits").unwrap_or_default(),
                            agent: get_string(doc, &obj, "agent"),
                            description: get_string(doc, &obj, "description"),
                            created: get_i64(doc, &obj, "created").unwrap_or_default(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        exports.sort_by(|a, b| (a.created, &a.id).cmp(&(b.created, &b.id)));
        let mut reminders: Vec<Reminder> = get_obj(doc, &ROOT, "reminders")
            .map(|reminders| {
                doc.map_range(&reminders, ..)
                    .filter_map(|item| {
                        let obj = item.id();
                        Some(Reminder {
                            id: item.key.to_string(),
                            agent: get_string(doc, &obj, "agent")?,
                            note: get_string(doc, &obj, "note").unwrap_or_default(),
                            due: get_i64(doc, &obj, "due")?,
                            time_zone: get_string(doc, &obj, "time_zone"),
                            created: get_i64(doc, &obj, "created").unwrap_or_default(),
                            delivered: get_string(doc, &obj, "delivered"),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        reminders.sort_by(|a, b| (a.due, &a.id).cmp(&(b.due, &b.id)));
        Ok(Self {
            messages,
            agents,
            repositories,
            exports,
            reminders,
        })
    }

    /// What `agent` has left to do in this session.
    ///
    /// It needs to reply when any message it can see, by anyone else, follows its own last one, except that a reply's tool calls are all answered first.
    /// A [stopped](Self::stopped) session has nothing pending, until the user writes again.
    pub fn pending(&self, agent: &Author) -> Option<Pending> {
        if self.stopped() {
            return None;
        }
        // A notice that only informs is handed over with the rest, but doesn't ask for a reply itself.
        let last = self
            .messages
            .iter()
            .rev()
            .find(|m| m.visible_to(agent) && !m.informs)?;
        if &last.author == agent && last.status == MessageStatus::Streaming {
            return Some(Pending::Unfinished(last.id.clone()));
        }
        let reply = self
            .messages
            .iter()
            .rev()
            .find(|m| &m.author == agent && m.status != MessageStatus::Interrupted);
        if let Some(reply) = reply
            && reply.status == MessageStatus::Complete
            && reply.calls.iter().any(|call| {
                self.result(&call.id)
                    .is_none_or(|r| r.status == MessageStatus::Streaming)
            })
        {
            return Some(Pending::Calls(reply.id.clone()));
        }
        (&last.author != agent).then_some(Pending::Reply)
    }

    /// Whether the user's last message is a stop, so the session is held: nothing it was doing is carried on, and nobody is replied to, until the user writes again.
    pub fn stopped(&self) -> bool {
        self.messages
            .iter()
            .rev()
            .find(|m| m.author == Author::User)
            .is_some_and(|m| m.stop)
    }

    /// The message holding the result of the call `call`, if there is one yet.
    pub fn result(&self, call: &str) -> Option<&Message> {
        self.messages
            .iter()
            .find(|m| m.result.as_ref().is_some_and(|r| r.call == call))
    }
}

impl Message {
    /// Whether the user is shown the message as new until they've seen it: it's finished, has text, and isn't theirs or a tool's result.
    ///
    /// A reply that only makes calls, with no text, doesn't count, so a session working through calls doesn't show as new with each one.
    pub fn counts_as_new(&self) -> bool {
        self.author != Author::User
            && self.status == MessageStatus::Complete
            && self.result.is_none()
            && !self.text.is_empty()
    }

    /// Whether it can be reacted to: anything with text but tools' results, which show with the calls they answer.
    pub fn reactable(&self) -> bool {
        self.result.is_none() && !self.text.trim().is_empty()
    }

    /// Its reactions by emoji, each with who added it, in the order each emoji was first added.
    pub fn reactions_by_emoji(&self) -> Vec<(&str, Vec<&Author>)> {
        let mut grouped: Vec<(&str, Vec<&Author>)> = Vec::new();
        for reaction in &self.reactions {
            match grouped
                .iter_mut()
                .find(|(emoji, _)| *emoji == reaction.emoji)
            {
                Some((_, by)) => by.push(&reaction.by),
                None => grouped.push((&reaction.emoji, vec![&reaction.by])),
            }
        }
        grouped
    }

    /// When the message was sent, in milliseconds since the Unix epoch, by the server's clock where it has one.
    ///
    /// That is when the server first saw a user's message, falling back to when the client wrote it, and when the server wrote anyone else's.
    pub fn sent(&self) -> i64 {
        self.metadata.received.unwrap_or(self.created)
    }

    /// Whether `participant` is handed this message: one it wrote, or one for everyone or for it.
    ///
    /// The user sees every message regardless; this is for what a participant acts on.
    pub fn visible_to(&self, participant: &Author) -> bool {
        &self.author == participant
            || self
                .recipient
                .as_ref()
                .is_none_or(|recipient| recipient == participant)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pending {
    /// Someone else has written since the agent's last message.
    Reply,
    /// The agent's last message is a reply still marked as streaming.
    Unfinished(String),
    /// The agent's last reply made tool calls that haven't all finished.
    Calls(String),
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
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).expect("no source of randomness");
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Appends a message by `author` to the end of the session.
pub fn push_message(
    tx: &mut impl Transactable,
    id: &str,
    author: &Author,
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
    author.write(tx, &msg, "author");
    tx.put(&msg, "role", author.role().as_str())
        .expect("message is a map");
    tx.put(&msg, "status", status.as_str())
        .expect("message is a map");
    tx.put(&msg, "created", created).expect("message is a map");
    let body = tx
        .put_object(&msg, "text", ObjType::Text)
        .expect("message is a map");
    tx.splice_text(&body, 0, 0, text)
        .expect("text is a text object");
    // Made with the message, so two replicas reacting to it first at once don't each make one and keep only one's.
    tx.put_object(&msg, "reactions", ObjType::Map)
        .expect("message is a map");
}

/// The emoji `text` names, as an emoji or a shortcode such as `:+1:` or `thumbsup`, written as the emoji itself, or `None` if it names none.
///
/// Reactions are only ever single emoji, so clients can lay them out alike and a model can't use one to say more than a reaction should.
pub fn emoji(text: &str) -> Option<&'static str> {
    let text = text.trim();
    if let Some(emoji) = emojis::get(text) {
        return Some(emoji.as_str());
    }
    let name = text.strip_prefix(':').unwrap_or(text);
    let name = name.strip_suffix(':').unwrap_or(name);
    emojis::get_by_shortcode(name).map(|e| e.as_str())
}

/// The key of `by`'s reaction `emoji` in a message's reactions.
///
/// The reactions are one flat map, rather than a map of maps by emoji, so two replicas adding the first of an emoji at once can't each make its map and keep only one's.
fn reaction_key(emoji: &str, by: &Author) -> String {
    format!("{emoji} {}", by.key())
}

fn read_reactions(doc: &impl ReadDoc, msg: &ObjId) -> Vec<Reaction> {
    let Some(map) = get_obj(doc, msg, "reactions") else {
        return Vec::new();
    };
    let mut reactions: Vec<Reaction> = doc
        .map_range(&map, ..)
        .filter_map(|item| {
            let (emoji, by) = item.key.split_once(' ')?;
            let obj = item.id();
            Some(Reaction {
                emoji: emoji.to_owned(),
                by: Author::from_key(by)?,
                created: get_i64(doc, &obj, "created")?,
                received: get_i64(doc, &obj, "received"),
            })
        })
        .collect();
    reactions
        .sort_by(|a, b| (a.created, &a.emoji, a.by.key()).cmp(&(b.created, &b.emoji, b.by.key())));
    reactions
}

/// Adds `by`'s reaction `emoji` to the message `id`, returning whether the message exists.
///
/// One already there is left as it is, keeping when it was first added.
pub fn add_reaction(
    tx: &mut impl Transactable,
    id: &str,
    emoji: &str,
    by: &Author,
    created: i64,
) -> bool {
    let Some(msg) = find_message(tx, id) else {
        return false;
    };
    let map = match get_obj(tx, &msg, "reactions") {
        Some(map) => map,
        None => tx
            .put_object(&msg, "reactions", ObjType::Map)
            .expect("message is a map"),
    };
    let key = reaction_key(emoji, by);
    if get_obj(tx, &map, &key).is_none() {
        let reaction = tx
            .put_object(&map, key.as_str(), ObjType::Map)
            .expect("reactions is a map");
        tx.put(&reaction, "created", created)
            .expect("reaction is a map");
    }
    true
}

/// Removes `by`'s reaction `emoji` from the message `id`, returning whether it had one.
pub fn remove_reaction(tx: &mut impl Transactable, id: &str, emoji: &str, by: &Author) -> bool {
    let Some(map) = find_message(tx, id).and_then(|msg| get_obj(tx, &msg, "reactions")) else {
        return false;
    };
    let key = reaction_key(emoji, by);
    if get_obj(tx, &map, &key).is_none() {
        return false;
    }
    tx.delete(&map, key.as_str()).expect("reactions is a map");
    true
}

/// Adds `by`'s reaction `emoji` to the message `id` if it hasn't one, and removes it if it has, as clicking a reaction does.
pub fn toggle_reaction(
    tx: &mut impl Transactable,
    id: &str,
    emoji: &str,
    by: &Author,
    created: i64,
) {
    if !remove_reaction(tx, id, emoji, by) {
        add_reaction(tx, id, emoji, by, created);
    }
}

/// The user's reactions the server hasn't yet recorded seeing.
fn unstamped(doc: &impl ReadDoc) -> Vec<ObjId> {
    let Some(list) = get_obj(doc, &ROOT, "messages") else {
        return Vec::new();
    };
    let user = Author::User.key();
    doc.list_range(&list, ..)
        .filter_map(|item| get_obj(doc, &item.id(), "reactions"))
        .flat_map(|map| {
            doc.map_range(&map, ..)
                .filter(|item| item.key.split_once(' ').is_some_and(|(_, by)| by == user))
                .map(|item| item.id())
                .collect::<Vec<_>>()
        })
        .filter(|obj| get_i64(doc, obj, "received").is_none())
        .collect()
}

/// Whether the session has reactions of the user's the server hasn't yet recorded seeing, reading only what it needs, as it's asked on every change while a reply is written.
pub fn has_unstamped_reactions(doc: &impl ReadDoc) -> bool {
    !unstamped(doc).is_empty()
}

/// Records when the server first saw the user's reactions it hasn't yet.
pub fn stamp_reactions(tx: &mut impl Transactable, received: i64) {
    for obj in unstamped(tx) {
        tx.put(&obj, "received", received)
            .expect("reaction is a map");
    }
}

/// What a message's `kind` holds when it's the user stopping the session; an ordinary message has none.
const STOP_KIND: &str = "stop";

/// Appends the user stopping the session, which holds it until the user writes again.
///
/// It's a message with no text, so it has a place in the conversation, after what it stopped, and records which client sent it and when the server saw it as any of the user's messages does.
pub fn push_stop(tx: &mut impl Transactable, id: &str, created: i64) {
    push_message(tx, id, &Author::User, "", MessageStatus::Complete, created);
    let msg = find_message(tx, id).expect("it was just pushed");
    tx.put(&msg, "kind", STOP_KIND).expect("message is a map");
}

/// What a message's `kind` holds when it's the user asking the session to continue.
const CONTINUE_KIND: &str = "continue";

/// Appends the user asking the session to continue, which ends any hold as any of the user's messages does, and asks for a reply without saying anything.
///
/// It's a message with no text, like a stop, so it has a place in the conversation and the agent can be told what it was asked.
pub fn push_continue(tx: &mut impl Transactable, id: &str, created: i64) {
    push_message(tx, id, &Author::User, "", MessageStatus::Complete, created);
    let msg = find_message(tx, id).expect("it was just pushed");
    tx.put(&msg, "kind", CONTINUE_KIND)
        .expect("message is a map");
}

/// What a message's `kind` holds when it's a notice that only informs.
const INFORMS_KIND: &str = "informs";

/// Appends a notice from the part of the server named `source` that only informs, so it asks nobody for a reply.
pub fn push_informing_notice(
    tx: &mut impl Transactable,
    id: &str,
    source: &str,
    text: &str,
    created: i64,
) {
    push_message(
        tx,
        id,
        &Author::System(source.to_owned()),
        text,
        MessageStatus::Complete,
        created,
    );
    let msg = find_message(tx, id).expect("it was just pushed");
    tx.put(&msg, "kind", INFORMS_KIND)
        .expect("message is a map");
}

/// Addresses a message to just `recipient`, returning whether the message exists.
pub fn set_recipient(tx: &mut impl Transactable, id: &str, recipient: &Author) -> bool {
    let Some(msg) = find_message(tx, id) else {
        return false;
    };
    recipient.write(tx, &msg, "recipient");
    true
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

/// Starts a message's metadata afresh, recording the agent template and model it is being generated by, returning whether the message exists.
///
/// Anything reported about an earlier attempt at generating it is dropped.
pub fn start_metadata(
    tx: &mut impl Transactable,
    id: &str,
    template: &str,
    provider: &str,
    model: &str,
) -> bool {
    let Some(msg) = find_message(tx, id) else {
        return false;
    };
    let meta = tx
        .put_object(&msg, "metadata", ObjType::Map)
        .expect("message is a map");
    tx.put(&meta, "template", template)
        .expect("metadata is a map");
    tx.put(&meta, "provider", provider)
        .expect("metadata is a map");
    tx.put(&meta, "model", model).expect("metadata is a map");
    true
}

/// Chooses a session's agents, each an instance of a template under its own id.
///
/// The list is written by the client that creates the session, in the change after its document's first, since the first has to be the same from every replica.
/// A session that keeps just the `default` agent needs no list.
pub fn set_agents(tx: &mut impl Transactable, agents: &[Instance]) {
    let map = match get_obj(tx, &ROOT, "agents") {
        Some(map) => map,
        None => tx
            .put_object(ROOT, "agents", ObjType::Map)
            .expect("root is a map"),
    };
    for agent in agents {
        let entry = tx
            .put_object(&map, agent.id.as_str(), ObjType::Map)
            .expect("agents is a map");
        tx.put(&entry, "template", agent.template.as_str())
            .expect("agent is a map");
    }
}

/// Adds a repository to a session, to be cloned from `url` into a directory named `name`, starting from `branch` or the repository's default branch.
///
/// The name should come from [`Repository::name_for`], so it doesn't replace one the session has.
pub fn add_repository(tx: &mut impl Transactable, name: &str, url: &str, branch: Option<&str>) {
    let map = match get_obj(tx, &ROOT, "repositories") {
        Some(map) => map,
        None => tx
            .put_object(ROOT, "repositories", ObjType::Map)
            .expect("root is a map"),
    };
    let entry = tx
        .put_object(&map, name, ObjType::Map)
        .expect("repositories is a map");
    tx.put(&entry, "url", url).expect("repository is a map");
    if let Some(branch) = branch {
        tx.put(&entry, "branch", branch)
            .expect("repository is a map");
    }
}

/// Adds the repository at `url` to the session, under the name [`Repository::name_for`] gives it.
///
/// Adding a URL again that couldn't be cloned replaces it, under the same name, so it's tried again.
pub fn add_repository_at(
    tx: &mut automerge::transaction::Transaction<'_>,
    url: &str,
    branch: Option<&str>,
) {
    let taken = Session::read(&*tx)
        .map(|s| s.repositories)
        .unwrap_or_default();
    let failed = taken
        .iter()
        .find(|r| r.url == url && r.base.is_none() && r.error.is_some());
    let name = match failed {
        Some(failed) => failed.name.clone(),
        None => Repository::name_for(url, &taken),
    };
    add_repository(tx, &name, url, branch);
}

impl Repository {
    /// How the repository stands: cloned, couldn't be, or waiting to be.
    pub fn current_state(&self) -> RepositoryState {
        match (&self.base, &self.error) {
            (Some(_), _) => RepositoryState::Cloned,
            (None, Some(_)) => RepositoryState::Failed,
            (None, None) => RepositoryState::Added,
        }
    }

    /// Whether the session's agents have yet to be told how it stands now.
    pub fn needs_notice(&self) -> bool {
        self.noticed.as_deref() != Some(self.current_state().as_str())
    }

    /// What clients show of how the repository stands: the branch and commit it was cloned at, why it couldn't be, or that it will be.
    pub fn state(&self) -> String {
        match (&self.base, &self.error) {
            (Some(base), _) => {
                let short: String = base.chars().take(12).collect();
                match &self.branch {
                    Some(branch) => format!("{branch} at {short}"),
                    None => format!("at {short}"),
                }
            }
            (None, Some(error)) => format!("couldn't be cloned: {error}"),
            (None, None) => "cloned in by the next command".to_owned(),
        }
    }

    /// Where the server serves the patch of the branch checked out in the session's clone, relative to the server's root.
    pub fn patch_path(&self, session: &SessionId) -> String {
        format!("api/sessions/{session}/repositories/{}.patch", self.name)
    }
}

/// Records that the session's agents have been told the repository named `name` is in `state`; returns whether the session has the repository.
pub fn set_repository_noticed(
    tx: &mut impl Transactable,
    name: &str,
    state: RepositoryState,
) -> bool {
    let Some(entry) = get_obj(tx, &ROOT, "repositories").and_then(|map| get_obj(tx, &map, name))
    else {
        return false;
    };
    tx.put(&entry, "noticed", state.as_str())
        .expect("repository is a map");
    true
}

/// Records what became of cloning a session's repository: the commit it was cloned at, or why it couldn't be; returns whether the session has the repository.
pub fn set_repository_cloned(
    tx: &mut impl Transactable,
    name: &str,
    outcome: Result<&str, &str>,
) -> bool {
    let Some(entry) = get_obj(tx, &ROOT, "repositories").and_then(|map| get_obj(tx, &map, name))
    else {
        return false;
    };
    let (key, value, other) = match outcome {
        Ok(base) => ("base", base, "error"),
        Err(error) => ("error", error, "base"),
    };
    tx.put(&entry, key, value).expect("repository is a map");
    if get_scalar(tx, &entry, other).is_some() {
        tx.delete(&entry, other).expect("repository is a map");
    }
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

/// Records what the prompt a reply is being generated from is made of, returning whether the message exists.
///
/// It belongs with the metadata of the attempt [started](start_metadata) just before.
pub fn record_context(tx: &mut impl Transactable, id: &str, context: &Context) -> bool {
    let Some(meta) = metadata_obj(tx, id) else {
        return false;
    };
    if let Some(window) = context.window {
        tx.put(&meta, "context_window", window)
            .expect("metadata is a map");
    }
    let map = tx
        .put_object(&meta, "context", ObjType::Map)
        .expect("metadata is a map");
    for (kind, chars) in &context.chars {
        tx.put(&map, kind.as_str(), *chars)
            .expect("context is a map");
    }
    true
}

/// Records what a provider counted of the prompt a reply was generated from once it was finished: how many tokens of each kind it held, and how many the model's context holds if that wasn't known before.
pub fn record_counts(
    tx: &mut impl Transactable,
    id: &str,
    window: Option<u64>,
    tokens: &[(ContextKind, u64)],
) -> bool {
    let Some(meta) = metadata_obj(tx, id) else {
        return false;
    };
    if let Some(window) = window
        && get_u64(tx, &meta, "context_window").is_none()
    {
        tx.put(&meta, "context_window", window)
            .expect("metadata is a map");
    }
    if !tokens.is_empty() {
        let map = tx
            .put_object(&meta, "context_tokens", ObjType::Map)
            .expect("metadata is a map");
        for (kind, n) in tokens {
            tx.put(&map, kind.as_str(), *n).expect("context is a map");
        }
    }
    true
}

/// Records how many tokens a tool call and its result take in the prompt, on the result's message, returning whether the message exists.
pub fn set_tokens(tx: &mut impl Transactable, id: &str, tokens: u64) -> bool {
    let Some(meta) = metadata_obj(tx, id) else {
        return false;
    };
    tx.put(&meta, "tokens", tokens).expect("metadata is a map");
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
    time_zone: Option<&str>,
) -> bool {
    let Some(meta) = metadata_obj(tx, id) else {
        return false;
    };
    tx.put(&meta, "client", client).expect("metadata is a map");
    if let Some(user_agent) = user_agent {
        tx.put(&meta, "user_agent", user_agent)
            .expect("metadata is a map");
    }
    if let Some(time_zone) = time_zone {
        tx.put(&meta, "time_zone", time_zone)
            .expect("metadata is a map");
    }
    true
}

/// The IANA name of the time zone the user was last seen in, on any session, as the server records it in the index.
pub fn user_time_zone(doc: &impl ReadDoc) -> Option<String> {
    get_string(doc, &ROOT, "user_time_zone")
}

/// Records in the index that the user was last seen in the time zone `name`, returning whether that changed it.
pub fn set_user_time_zone(tx: &mut impl Transactable, name: &str) -> bool {
    if user_time_zone(tx).as_deref() == Some(name) {
        return false;
    }
    tx.put(ROOT, "user_time_zone", name).expect("root is a map");
    true
}

/// Whether the session holds a stop the server hasn't yet acted on, which it marks by recording seeing it.
///
/// It's whether the latest stop is unseen, as the server acts on all of them at once, and it reads only what it needs, as it's asked on every change while a reply is written.
/// A stop counts whether or not anything follows it, since the user may have written again before the server saw the stop, and what it cut off still has to be finished off.
pub fn unhandled_stop(doc: &impl ReadDoc) -> bool {
    let Some(list) = get_obj(doc, &ROOT, "messages") else {
        return false;
    };
    for at in (0..doc.length(&list)).rev() {
        let Ok(Some((Value::Object(_), obj))) = doc.get(&list, at) else {
            continue;
        };
        if get_string(doc, &obj, "kind").as_deref() == Some(STOP_KIND) {
            let meta = get_obj(doc, &obj, "metadata");
            return meta
                .and_then(|meta| get_i64(doc, &meta, "received"))
                .is_none();
        }
    }
    false
}

/// The ids of the user's messages the server hasn't yet recorded seeing, oldest first.
///
/// Only those after `agent`'s last message are looked at, so the messages answered before receipt was recorded aren't given a time long after they arrived.
pub fn unreceived(doc: &impl ReadDoc, agent: &Author) -> Vec<String> {
    let Some(list) = get_obj(doc, &ROOT, "messages") else {
        return Vec::new();
    };
    let mut ids = Vec::new();
    for at in (0..doc.length(&list)).rev() {
        let Ok(Some((Value::Object(_), obj))) = doc.get(&list, at) else {
            continue;
        };
        let author = Author::read(doc, &obj, "author").or_else(|| {
            get_string(doc, &obj, "role")
                .and_then(|r| Role::parse(&r))
                .map(Role::author)
        });
        if author.as_ref() == Some(agent) {
            break;
        }
        if author != Some(Author::User) {
            continue;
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

fn read_calls(doc: &impl ReadDoc, msg: &ObjId) -> Vec<ToolCall> {
    let Some(list) = get_obj(doc, msg, "calls") else {
        return Vec::new();
    };
    doc.list_range(&list, ..)
        .filter_map(|item| {
            let obj = item.id();
            Some(ToolCall {
                id: get_string(doc, &obj, "id")?,
                name: get_string(doc, &obj, "name")?,
                arguments: get_text(doc, &obj, "arguments").unwrap_or_default(),
            })
        })
        .collect()
}

fn read_result(doc: &impl ReadDoc, msg: &ObjId) -> Option<ToolResult> {
    let obj = get_obj(doc, msg, "result")?;
    Some(ToolResult {
        call: get_string(doc, &obj, "call")?,
        tool: get_string(doc, &obj, "tool")?,
        details: read_json(doc, &obj, "details"),
        failed: get_scalar(doc, &obj, "failed")
            .and_then(|v| match v {
                ScalarValue::Boolean(b) => Some(b),
                _ => None,
            })
            .unwrap_or(false),
    })
}

/// Reads the JSON value at `prop` of `obj`, or null if there's none.
fn read_json(doc: &impl ReadDoc, obj: &ObjId, prop: impl Into<automerge::Prop>) -> Json {
    let Some((value, id)) = doc.get(obj, prop).ok().flatten() else {
        return Json::Null;
    };
    match value {
        Value::Object(ObjType::Map | ObjType::Table) => Json::Object(
            doc.keys(&id)
                .map(|key| {
                    let value = read_json(doc, &id, key.as_str());
                    (key, value)
                })
                .collect(),
        ),
        Value::Object(ObjType::List) => Json::Array(
            (0..doc.length(&id))
                .map(|at| read_json(doc, &id, at))
                .collect(),
        ),
        Value::Object(ObjType::Text) => Json::String(doc.text(&id).unwrap_or_default()),
        Value::Scalar(scalar) => match scalar.as_ref() {
            ScalarValue::Str(s) => Json::String(s.to_string()),
            ScalarValue::Int(n) | ScalarValue::Timestamp(n) => Json::from(*n),
            ScalarValue::Uint(n) => Json::from(*n),
            ScalarValue::F64(n) => {
                serde_json::Number::from_f64(*n).map_or(Json::Null, Json::Number)
            }
            ScalarValue::Boolean(b) => Json::Bool(*b),
            _ => Json::Null,
        },
    }
}

/// Puts `json` into `obj` at `key` as the document's own maps, lists and scalars.
fn put_json(tx: &mut impl Transactable, obj: &ObjId, key: &str, json: &Json) {
    match json {
        Json::Object(map) => {
            let child = tx.put_object(obj, key, ObjType::Map).expect("obj is a map");
            for (key, value) in map {
                put_json(tx, &child, key, value);
            }
        }
        Json::Array(items) => {
            let child = tx
                .put_object(obj, key, ObjType::List)
                .expect("obj is a map");
            for (at, value) in items.iter().enumerate() {
                insert_json(tx, &child, at, value);
            }
        }
        scalar => {
            tx.put(obj, key, json_scalar(scalar)).expect("obj is a map");
        }
    }
}

fn insert_json(tx: &mut impl Transactable, list: &ObjId, at: usize, json: &Json) {
    match json {
        Json::Object(map) => {
            let child = tx
                .insert_object(list, at, ObjType::Map)
                .expect("list is a list");
            for (key, value) in map {
                put_json(tx, &child, key, value);
            }
        }
        Json::Array(items) => {
            let child = tx
                .insert_object(list, at, ObjType::List)
                .expect("list is a list");
            for (at, value) in items.iter().enumerate() {
                insert_json(tx, &child, at, value);
            }
        }
        scalar => {
            tx.insert(list, at, json_scalar(scalar))
                .expect("list is a list");
        }
    }
}

fn json_scalar(json: &Json) -> ScalarValue {
    match json {
        Json::Bool(b) => ScalarValue::Boolean(*b),
        Json::Number(n) => n
            .as_i64()
            .map(ScalarValue::Int)
            .or_else(|| n.as_u64().map(ScalarValue::Uint))
            .unwrap_or_else(|| ScalarValue::F64(n.as_f64().unwrap_or(0.0))),
        Json::String(s) => ScalarValue::Str(s.as_str().into()),
        Json::Null | Json::Object(_) | Json::Array(_) => ScalarValue::Null,
    }
}

/// Adds a tool call to a reply, with no arguments yet, returning whether the message exists.
pub fn push_call(tx: &mut impl Transactable, message: &str, id: &str, name: &str) -> bool {
    let Some(msg) = find_message(tx, message) else {
        return false;
    };
    let list = match get_obj(tx, &msg, "calls") {
        Some(list) => list,
        None => tx
            .put_object(&msg, "calls", ObjType::List)
            .expect("message is a map"),
    };
    let at = tx.length(&list);
    let call = tx
        .insert_object(&list, at, ObjType::Map)
        .expect("calls is a list");
    tx.put(&call, "id", id).expect("call is a map");
    tx.put(&call, "name", name).expect("call is a map");
    tx.put_object(&call, "arguments", ObjType::Text)
        .expect("call is a map");
    true
}

/// Appends to the arguments of a reply's last call, returning whether there is one.
pub fn append_call_arguments(tx: &mut impl Transactable, message: &str, text: &str) -> bool {
    let Some(list) = find_message(tx, message).and_then(|msg| get_obj(tx, &msg, "calls")) else {
        return false;
    };
    let Some(at) = tx.length(&list).checked_sub(1) else {
        return false;
    };
    let Some(arguments) = (match tx.get(&list, at).ok().flatten() {
        Some((Value::Object(_), call)) => get_obj(tx, &call, "arguments"),
        _ => None,
    }) else {
        return false;
    };
    let end = tx.length(&arguments);
    tx.splice_text(&arguments, end, 0, text)
        .expect("arguments is a text object");
    true
}

/// Removes a reply's tool calls, returning whether the message exists.
pub fn clear_calls(tx: &mut impl Transactable, message: &str) -> bool {
    let Some(msg) = find_message(tx, message) else {
        return false;
    };
    if get_obj(tx, &msg, "calls").is_some() {
        tx.delete(&msg, "calls").expect("message is a map");
    }
    true
}

/// Starts the result of the call `call` to `tool`, addressed to `agent`, marked streaming until the tool finishes.
pub fn push_result(
    tx: &mut impl Transactable,
    id: &str,
    agent: &Author,
    call: &str,
    tool: &str,
    created: i64,
) {
    push_message(
        tx,
        id,
        &tools_author(),
        "",
        MessageStatus::Streaming,
        created,
    );
    set_recipient(tx, id, agent);
    let msg = find_message(tx, id).expect("it was just pushed");
    let result = tx
        .put_object(&msg, "result", ObjType::Map)
        .expect("message is a map");
    tx.put(&result, "call", call).expect("result is a map");
    tx.put(&result, "tool", tool).expect("result is a map");
}

/// Replaces a result's details, and whether the tool failed, returning whether the message holds a result.
pub fn set_result(tx: &mut impl Transactable, id: &str, details: &Json, failed: bool) -> bool {
    let Some(result) = find_message(tx, id).and_then(|msg| get_obj(tx, &msg, "result")) else {
        return false;
    };
    put_json(tx, &result, "details", details);
    tx.put(&result, "failed", failed).expect("result is a map");
    true
}

/// The agent templates the server offers, as clients show them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Catalogue {
    /// Ordered by name.
    pub agents: Vec<AgentInfo>,
}

/// What clients are told of an agent template: everything but its instructions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentInfo {
    /// The template's name, which its instances take as their id.
    pub name: String,
    /// The name clients show in place of an instance's id, if the template sets one.
    pub display_name: Option<String>,
    pub description: String,
    /// The provider and model it replies with.
    pub provider: String,
    pub model: String,
}

impl AgentInfo {
    /// The name clients show for the template.
    pub fn label(&self) -> &str {
        self.display_name.as_deref().unwrap_or(&self.name)
    }
}

impl Catalogue {
    /// Reads the catalogue, skipping any entry it can't make sense of.
    pub fn read(doc: &impl ReadDoc) -> Result<Self, SchemaError> {
        check_version(doc)?;
        let map = get_obj(doc, &ROOT, "agents").ok_or(SchemaError::Missing("agents"))?;
        let agents = doc
            .map_range(&map, ..)
            .filter_map(|item| {
                let obj = item.id();
                Some(AgentInfo {
                    name: item.key.to_string(),
                    display_name: get_string(doc, &obj, "display_name"),
                    description: get_string(doc, &obj, "description").unwrap_or_default(),
                    provider: get_string(doc, &obj, "provider")?,
                    model: get_string(doc, &obj, "model")?,
                })
            })
            .collect();
        Ok(Self { agents })
    }

    pub fn get(&self, name: &str) -> Option<&AgentInfo> {
        self.agents.iter().find(|a| a.name == name)
    }
}

/// Makes the catalogue list exactly `agents`, changing only what differs so an unchanged template makes no change.
pub fn set_catalogue(tx: &mut impl Transactable, agents: &[AgentInfo]) {
    let map = get_obj(tx, &ROOT, "agents").expect("catalogue documents start with an agents map");
    let gone: Vec<String> = tx
        .map_range(&map, ..)
        .map(|item| item.key.to_string())
        .filter(|name| !agents.iter().any(|a| &a.name == name))
        .collect();
    for name in gone {
        tx.delete(&map, name.as_str()).expect("agents is a map");
    }
    for agent in agents {
        let entry = match get_obj(tx, &map, &agent.name) {
            Some(entry) => entry,
            None => tx
                .put_object(&map, agent.name.as_str(), ObjType::Map)
                .expect("agents is a map"),
        };
        let fields = [
            ("display_name", agent.display_name.as_deref()),
            ("description", Some(agent.description.as_str())),
            ("provider", Some(agent.provider.as_str())),
            ("model", Some(agent.model.as_str())),
        ];
        for (key, value) in fields {
            match value {
                Some(value) if get_string(tx, &entry, key).as_deref() != Some(value) => {
                    tx.put(&entry, key, value).expect("agent is a map");
                }
                None if get_scalar(tx, &entry, key).is_some() => {
                    tx.delete(&entry, key).expect("agent is a map");
                }
                _ => {}
            }
        }
    }
}

/// How clients name a session's participants: an agent by its template's display name if it has one, one in another session by its id and that session's title, and otherwise as [`Author::label`] does.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Names {
    display: Vec<(String, String)>,
    /// The titles of the sessions that agents in other sessions are in, by the agent's full name.
    origins: Vec<(String, String)>,
    /// The session's agent, when it has only one, which needn't be named as a message's recipient.
    only_agent: Option<String>,
}

impl Names {
    pub fn new(session: &Session, catalogue: &Catalogue, index: &Index) -> Self {
        let mut display: Vec<(String, String)> = session
            .agents
            .iter()
            .filter_map(|agent| {
                let name = catalogue.get(&agent.template)?.display_name.clone()?;
                Some((agent.id.clone(), name))
            })
            .collect();
        let mut origins: Vec<(String, String)> = Vec::new();
        let others = session
            .messages
            .iter()
            .flat_map(|m| [Some(&m.author), m.recipient.as_ref()])
            .flatten();
        for author in others {
            let (Author::Agent(name), Some((id, agent))) = (author, author.session()) else {
                continue;
            };
            if display.iter().any(|(known, _)| known == name) {
                continue;
            }
            let title = index
                .get(&id)
                .map(|e| e.title.as_str())
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| id.as_str());
            display.push((name.clone(), format!("{agent} in {title}")));
            origins.push((name.clone(), title.to_owned()));
        }
        let only_agent = match session.agents.as_slice() {
            [agent] => Some(agent.id.clone()),
            _ => None,
        };
        Self {
            display,
            origins,
            only_agent,
        }
    }

    pub fn label<'a>(&'a self, author: &'a Author) -> &'a str {
        match author {
            Author::Agent(id) => self
                .display
                .iter()
                .find(|(agent, _)| agent == id)
                .map_or(id, |(_, name)| name),
            _ => author.label(),
        }
    }

    /// The title of the session an agent in another session is in, or `None` for any other author.
    pub fn origin(&self, author: &Author) -> Option<&str> {
        let Author::Agent(id) = author else {
            return None;
        };
        self.origins
            .iter()
            .find(|(agent, _)| agent == id)
            .map(|(_, title)| title.as_str())
    }

    /// An author's name without the session it's in, such as `reviewer` for `reviewer in builds`.
    pub fn short_label<'a>(&'a self, author: &'a Author) -> &'a str {
        match author.session() {
            Some((_, agent)) if self.origin(author).is_some() => agent,
            _ => self.label(author),
        }
    }

    /// Who the message is for, if it's addressed to one participant other than the session's only agent, who it plainly goes to.
    pub fn recipient<'a>(&'a self, message: &'a Message) -> Option<&'a str> {
        let recipient = message.recipient.as_ref()?;
        let obvious =
            matches!(recipient, Author::Agent(id) if self.only_agent.as_ref() == Some(id));
        (!obvious).then(|| self.label(recipient))
    }

    /// Who wrote the message, and who it's for if [`Names::recipient`] names them, such as `system → Reviewer`.
    pub fn speaker(&self, message: &Message) -> String {
        match self.recipient(message) {
            Some(recipient) => format!("{} → {recipient}", self.label(&message.author)),
            None => self.label(&message.author).to_owned(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_authors_from_roles_written_before_them() {
        let id = DocId::Session(SessionId::from_bytes([1; 8]));
        let mut doc = new_doc(&id);
        let mut tx = doc.transaction();
        let list = messages_obj(&tx);
        for (at, role) in ["user", "assistant"].into_iter().enumerate() {
            let msg = tx.insert_object(&list, at, ObjType::Map).unwrap();
            tx.put(&msg, "id", role).unwrap();
            tx.put(&msg, "role", role).unwrap();
            tx.put(&msg, "status", "complete").unwrap();
        }
        tx.commit();
        let authors: Vec<_> = Session::read(&doc)
            .unwrap()
            .messages
            .into_iter()
            .map(|m| m.author)
            .collect();
        assert_eq!(authors, [Author::User, Author::default_agent()]);
    }

    fn created_by(session: &SessionId) -> Link {
        Link {
            kind: LinkKind::CreatedBy,
            session: session.clone(),
            agent: None,
            other_agent: Some("lead".to_owned()),
        }
    }

    #[test]
    fn lists_created_sessions_under_their_creators() {
        let ids: Vec<SessionId> = (0..5).map(|n| SessionId::from_bytes([n; 8])).collect();
        let mut doc = new_doc(&DocId::Index);
        let mut tx = doc.transaction();
        for (n, id) in ids.iter().enumerate() {
            add_session(&mut tx, id, &format!("s{n}"), n as i64);
        }
        // s2 and s4 come from s0, s3 from s2, and s1 points nowhere listed.
        add_link(&mut tx, &ids[2], &created_by(&ids[0]));
        add_link(&mut tx, &ids[4], &created_by(&ids[0]));
        add_link(&mut tx, &ids[3], &created_by(&ids[2]));
        add_link(
            &mut tx,
            &ids[1],
            &created_by(&SessionId::from_bytes([9; 8])),
        );
        tx.commit();
        let index = Index::read(&doc).unwrap();
        let tree: Vec<(&str, usize)> = index
            .tree()
            .iter()
            .map(|t| (t.entry.title.as_str(), t.depth))
            .collect();
        assert_eq!(
            tree,
            [("s0", 0), ("s2", 1), ("s3", 2), ("s4", 1), ("s1", 0)]
        );
        let created: Vec<&str> = index
            .links_to(&ids[0])
            .map(|(entry, _)| entry.title.as_str())
            .collect();
        assert_eq!(created, ["s2", "s4"]);
        assert_eq!(index.creator(&ids[3]).unwrap().title, "s2");
    }

    #[test]
    fn lists_sessions_whose_creators_loop_at_the_top() {
        let a = SessionId::from_bytes([1; 8]);
        let b = SessionId::from_bytes([2; 8]);
        let mut doc = new_doc(&DocId::Index);
        let mut tx = doc.transaction();
        add_session(&mut tx, &a, "a", 0);
        add_session(&mut tx, &b, "b", 1);
        add_link(&mut tx, &a, &created_by(&b));
        add_link(&mut tx, &b, &created_by(&a));
        tx.commit();
        let index = Index::read(&doc).unwrap();
        let depths: Vec<usize> = index.tree().iter().map(|t| t.depth).collect();
        assert_eq!(depths, [0, 0]);
    }

    #[test]
    fn merges_links_written_by_different_replicas() {
        let id = SessionId::from_bytes([1; 8]);
        let other = SessionId::from_bytes([2; 8]);
        let mut a = new_doc(&DocId::Index);
        let mut tx = a.transaction();
        add_session(&mut tx, &id, "s", 0);
        tx.commit();
        let mut b = a.fork();
        let mut tx = a.transaction();
        add_link(&mut tx, &id, &created_by(&other));
        tx.commit();
        let mut tx = b.transaction();
        add_link(&mut tx, &id, &created_by(&other));
        let mut forked = created_by(&other);
        forked.kind = LinkKind::Other("forked-from".to_owned());
        add_link(&mut tx, &id, &forked);
        tx.commit();
        a.merge(&mut b).unwrap();
        let index = Index::read(&a).unwrap();
        let kinds: Vec<&str> = index.sessions[0]
            .links
            .iter()
            .map(|l| l.kind.as_str())
            .collect();
        assert_eq!(kinds, ["created-by", "forked-from"]);
    }

    #[test]
    fn new_docs_merge_into_one() {
        let id = DocId::Session(SessionId::from_bytes([1; 8]));
        let mut a = new_doc(&id);
        let mut b = new_doc(&id);
        let mut tx = a.transaction();
        push_message(
            &mut tx,
            "a",
            &Author::User,
            "from a",
            MessageStatus::Complete,
            1,
        );
        tx.commit();
        let mut tx = b.transaction();
        push_message(
            &mut tx,
            "b",
            &Author::User,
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

    #[test]
    fn names_repositories_for_their_urls() {
        let repository = |name: &str| Repository {
            name: name.to_owned(),
            url: String::new(),
            branch: None,
            base: None,
            error: None,
            noticed: None,
        };
        assert_eq!(
            Repository::name_for("https://github.com/a/fools-bar.git", &[]),
            "fools-bar"
        );
        assert_eq!(Repository::name_for("git@host:a/b/", &[]), "b");
        assert_eq!(Repository::name_for("https://h/../.x y", &[]), "xy");
        assert_eq!(Repository::name_for("https://h/", &[]), "h");
        assert_eq!(Repository::name_for("", &[]), "repository");
        let taken = [repository("b"), repository("b-2")];
        assert_eq!(Repository::name_for("https://h/b", &taken), "b-3");
    }

    #[test]
    fn records_what_became_of_a_repository() {
        let id = DocId::Session(SessionId::from_bytes([1; 8]));
        let mut doc = new_doc(&id);
        let mut tx = doc.transaction();
        add_repository(&mut tx, "b", "https://h/b", Some("dev"));
        assert!(set_repository_cloned(&mut tx, "b", Err("unreachable")));
        assert!(set_repository_cloned(&mut tx, "b", Ok("abc")));
        assert!(!set_repository_cloned(&mut tx, "c", Ok("abc")));
        tx.commit();
        assert_eq!(
            Session::read(&doc).unwrap().repositories,
            [Repository {
                name: "b".to_owned(),
                url: "https://h/b".to_owned(),
                branch: Some("dev".to_owned()),
                base: Some("abc".to_owned()),
                error: None,
                noticed: None,
            }]
        );
    }

    #[test]
    fn records_exports_oldest_first() {
        let session = SessionId::from_bytes([1; 8]);
        let mut doc = new_doc(&DocId::Session(session.clone()));
        let export = |id: &str, created| Export {
            id: id.to_owned(),
            repository: "b".to_owned(),
            url: "https://h/b".to_owned(),
            branch: "dev".to_owned(),
            base: "abc".to_owned(),
            tip: "def".to_owned(),
            commits: 2,
            agent: Some("default".to_owned()),
            description: None,
            created,
        };
        let mut tx = doc.transaction();
        add_export(&mut tx, &export("a", 2));
        add_export(&mut tx, &export("b", 1));
        // Recorded again, as a call run again after a crash would, it's still one export.
        add_export(&mut tx, &export("a", 2));
        tx.commit();
        let exports = Session::read(&doc).unwrap().exports;
        assert_eq!(exports, [export("b", 1), export("a", 2)]);
        assert_eq!(
            exports[1].patch_path(&session),
            format!("api/sessions/{session}/exports/a.patch")
        );
    }

    #[test]
    fn forgets_what_was_noticed_of_a_repository_added_again() {
        let id = DocId::Session(SessionId::from_bytes([1; 8]));
        let mut doc = new_doc(&id);
        let mut tx = doc.transaction();
        add_repository(&mut tx, "b", "https://h/b", None);
        assert!(set_repository_noticed(&mut tx, "b", RepositoryState::Added));
        tx.commit();
        let repository = Session::read(&doc).unwrap().repositories.remove(0);
        assert!(!repository.needs_notice());

        let mut tx = doc.transaction();
        set_repository_cloned(&mut tx, "b", Err("unreachable"));
        tx.commit();
        let repository = Session::read(&doc).unwrap().repositories.remove(0);
        assert_eq!(repository.current_state(), RepositoryState::Failed);
        assert!(repository.needs_notice());

        let mut tx = doc.transaction();
        add_repository(&mut tx, "b", "https://h/b", None);
        tx.commit();
        let repository = Session::read(&doc).unwrap().repositories.remove(0);
        assert_eq!(repository.noticed, None);
        assert_eq!(repository.current_state(), RepositoryState::Added);
    }

    #[test]
    fn asks_no_reply_for_notices_that_only_inform() {
        let id = DocId::Session(SessionId::from_bytes([1; 8]));
        let mut doc = new_doc(&id);
        let agent = Author::Agent("default".to_owned());
        let mut tx = doc.transaction();
        push_informing_notice(&mut tx, "n1", "repositories", "added", 1);
        tx.commit();
        let session = Session::read(&doc).unwrap();
        assert!(session.messages[0].informs);
        assert_eq!(session.pending(&agent), None);

        let mut tx = doc.transaction();
        push_message(
            &mut tx,
            "m1",
            &Author::User,
            "hi",
            MessageStatus::Complete,
            2,
        );
        push_informing_notice(&mut tx, "n2", "repositories", "cloned", 3);
        tx.commit();
        let session = Session::read(&doc).unwrap();
        assert_eq!(session.pending(&agent), Some(Pending::Reply));

        let mut tx = doc.transaction();
        push_message(&mut tx, "r1", &agent, "hello", MessageStatus::Complete, 4);
        push_informing_notice(&mut tx, "n3", "repositories", "cloned", 5);
        tx.commit();
        assert_eq!(Session::read(&doc).unwrap().pending(&agent), None);
    }

    #[test]
    fn continuing_ends_a_stop_and_asks_for_a_reply() {
        let id = DocId::Session(SessionId::from_bytes([1; 8]));
        let mut doc = new_doc(&id);
        let agent = Author::Agent("default".to_owned());
        let mut tx = doc.transaction();
        push_message(
            &mut tx,
            "m1",
            &Author::User,
            "hi",
            MessageStatus::Complete,
            1,
        );
        push_message(&mut tx, "r1", &agent, "hello", MessageStatus::Complete, 2);
        push_stop(&mut tx, "s1", 3);
        tx.commit();
        let session = Session::read(&doc).unwrap();
        assert!(session.stopped());
        assert_eq!(session.pending(&agent), None);

        let mut tx = doc.transaction();
        push_continue(&mut tx, "c1", 4);
        tx.commit();
        let session = Session::read(&doc).unwrap();
        let last = session.messages.last().unwrap();
        assert!(last.continues && !last.stop && last.text.is_empty());
        assert!(!session.stopped());
        assert_eq!(session.pending(&agent), Some(Pending::Reply));
    }
}
