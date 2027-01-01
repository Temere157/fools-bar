//! The MCP servers the server is configured with, as clients show them, and what the user asks to be done with them.
//!
//! The document is a map from each server's name to what the server last knew of it: its address, how it's authenticated, whether it's signed in and with which scopes, a link to sign in while one is under way, why it last failed, the tools it last listed, and the calls waiting for it to be signed in to.
//! The server writes all of that, and rewrites a server's entry whenever any of it changes.
//!
//! The user asks for something to be done with a server, such as signing in or out, by writing the time they asked under the action's name in the server's `wanted` map.
//! The server writes the time it last acted on each action under the same name in `done`, so an action is wanted while its `wanted` time is later than its `done` time, and the two writers never write the same field.

use automerge::transaction::Transactable;
use automerge::{ObjId, ObjType, ROOT, ReadDoc};

use crate::SessionId;
use crate::schema::{SchemaError, check_version, get_i64, get_obj, get_scalar, get_string};

/// An action the user can ask for on a server.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    /// Start signing in, so the server offers a link to sign in with.
    SignIn,
    /// Forget the server's tokens, and the client's registration if it registered itself.
    SignOut,
    /// List the server's tools again.
    Refresh,
}

impl Action {
    pub const ALL: [Action; 3] = [Action::SignIn, Action::SignOut, Action::Refresh];

    pub fn as_str(self) -> &'static str {
        match self {
            Action::SignIn => "sign-in",
            Action::SignOut => "sign-out",
            Action::Refresh => "refresh",
        }
    }
}

/// How a server is authenticated to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Auth {
    None,
    /// Headers given in the configuration, such as a bearer token.
    Headers,
    OAuth,
}

impl Auth {
    pub fn as_str(self) -> &'static str {
        match self {
            Auth::None => "none",
            Auth::Headers => "headers",
            Auth::OAuth => "oauth",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "none" => Auth::None,
            "headers" => Auth::Headers,
            "oauth" => Auth::OAuth,
            _ => return None,
        })
    }

    /// How clients describe it.
    pub fn label(self) -> &'static str {
        match self {
            Auth::None => "no authentication",
            Auth::Headers => "headers from the configuration",
            Auth::OAuth => "OAuth",
        }
    }
}

/// A tool a server listed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tool {
    /// The name models are offered it by, `server__tool`.
    pub name: String,
    /// Its name as the server gave it.
    pub original: String,
    pub description: String,
    /// What the server says of it in its annotations, which are only hints.
    pub read_only: bool,
    pub destructive: bool,
    pub idempotent: bool,
}

/// A call waiting for a server to be signed in to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Waiting {
    pub session: SessionId,
    pub call: String,
    /// The label of the agent that made the call.
    pub agent: String,
    pub since: i64,
}

/// What the server knows of one MCP server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Server {
    pub name: String,
    pub url: String,
    pub auth: Auth,
    /// Whether it has tokens, for a server using OAuth.
    pub signed_in: bool,
    /// The scopes its tokens were granted.
    pub scopes: Vec<String>,
    /// The link to sign in with, while signing in is under way.
    pub sign_in: Option<String>,
    /// Why it last failed to be reached, listed or signed in to, until it next succeeds.
    pub error: Option<String>,
    /// The tools it last listed, in its order.
    pub tools: Vec<Tool>,
    /// When it last listed them, in milliseconds since the Unix epoch.
    pub listed: Option<i64>,
    /// The calls waiting for it to be signed in to, oldest first.
    pub waiting: Vec<Waiting>,
    /// When the user last asked for each action, and when the server last acted on it.
    wanted: Vec<(Action, i64)>,
    done: Vec<(Action, i64)>,
}

impl Server {
    /// A server as the server first records it, before it's been reached.
    pub fn new(name: &str, url: &str, auth: Auth) -> Self {
        Self {
            name: name.to_owned(),
            url: url.to_owned(),
            auth,
            signed_in: false,
            scopes: Vec::new(),
            sign_in: None,
            error: None,
            tools: Vec::new(),
            listed: None,
            waiting: Vec::new(),
            wanted: Vec::new(),
            done: Vec::new(),
        }
    }

    /// When the user last asked for `action`, if they ever have.
    fn asked(&self, action: Action) -> Option<i64> {
        self.wanted
            .iter()
            .find(|(a, _)| *a == action)
            .map(|(_, at)| *at)
    }

    /// When the server last acted on `action`, if it ever has.
    fn acted(&self, action: Action) -> Option<i64> {
        self.done
            .iter()
            .find(|(a, _)| *a == action)
            .map(|(_, at)| *at)
    }

    /// The time the user asked for `action`, if they've asked since the server last acted on it.
    pub fn wanted(&self, action: Action) -> Option<i64> {
        let asked = self.asked(action)?;
        self.acted(action)
            .is_none_or(|acted| acted < asked)
            .then_some(asked)
    }

    /// Whether the user has to do anything for it: sign in, for calls waiting on it.
    pub fn needs_user(&self) -> bool {
        !self.waiting.is_empty()
    }
}

/// The MCP servers document as read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Servers {
    /// Ordered by name.
    pub servers: Vec<Server>,
}

impl Servers {
    /// Reads the servers, skipping any it can't make sense of.
    pub fn read(doc: &impl ReadDoc) -> Result<Self, SchemaError> {
        check_version(doc)?;
        let map = get_obj(doc, &ROOT, "servers").ok_or(SchemaError::Missing("servers"))?;
        let mut servers: Vec<Server> = doc
            .map_range(&map, ..)
            .filter_map(|item| read_server(doc, &item.id(), &item.key))
            .collect();
        servers.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(Self { servers })
    }

    pub fn get(&self, name: &str) -> Option<&Server> {
        self.servers.iter().find(|s| s.name == name)
    }

    /// The servers `session` has calls waiting to be signed in to.
    pub fn waiting_in(&self, session: &SessionId) -> Vec<&Server> {
        self.servers
            .iter()
            .filter(|s| s.waiting.iter().any(|w| &w.session == session))
            .collect()
    }

    /// The servers with calls waiting to be signed in to.
    pub fn needing_user(&self) -> Vec<&Server> {
        self.servers.iter().filter(|s| s.needs_user()).collect()
    }
}

fn read_server(doc: &impl ReadDoc, obj: &ObjId, name: &str) -> Option<Server> {
    let strings = |key: &str| -> Vec<String> {
        get_obj(doc, obj, key)
            .map(|list| {
                doc.list_range(&list, ..)
                    .filter_map(|item| match item.value {
                        automerge::ValueRef::Scalar(automerge::ScalarValueRef::Str(s)) => {
                            Some(s.to_string())
                        }
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let times = |key: &str| -> Vec<(Action, i64)> {
        let Some(map) = get_obj(doc, obj, key) else {
            return Vec::new();
        };
        Action::ALL
            .into_iter()
            .filter_map(|action| Some((action, get_i64(doc, &map, action.as_str())?)))
            .collect()
    };
    let flag = |obj: &ObjId, key: &str| {
        get_scalar(doc, obj, key)
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    };
    let tools = get_obj(doc, obj, "tools")
        .map(|list| {
            doc.list_range(&list, ..)
                .filter_map(|item| {
                    let tool = item.id();
                    Some(Tool {
                        name: get_string(doc, &tool, "name")?,
                        original: get_string(doc, &tool, "original")?,
                        description: get_string(doc, &tool, "description").unwrap_or_default(),
                        read_only: flag(&tool, "read_only"),
                        destructive: flag(&tool, "destructive"),
                        idempotent: flag(&tool, "idempotent"),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let mut waiting: Vec<Waiting> = get_obj(doc, obj, "waiting")
        .map(|map| {
            doc.map_range(&map, ..)
                .filter_map(|item| {
                    let wait = item.id();
                    Some(Waiting {
                        session: SessionId::parse(&get_string(doc, &wait, "session")?).ok()?,
                        call: get_string(doc, &wait, "call")?,
                        agent: get_string(doc, &wait, "agent").unwrap_or_default(),
                        since: get_i64(doc, &wait, "since").unwrap_or_default(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    waiting.sort_by(|a, b| (a.since, &a.session, &a.call).cmp(&(b.since, &b.session, &b.call)));
    Some(Server {
        name: name.to_owned(),
        url: get_string(doc, obj, "url")?,
        auth: Auth::parse(&get_string(doc, obj, "auth")?)?,
        signed_in: flag(obj, "signed_in"),
        scopes: strings("scopes"),
        sign_in: get_string(doc, obj, "sign_in"),
        error: get_string(doc, obj, "error"),
        tools,
        listed: get_i64(doc, obj, "listed"),
        waiting,
        wanted: times("wanted"),
        done: times("done"),
    })
}

fn servers_obj(tx: &impl ReadDoc) -> ObjId {
    get_obj(tx, &ROOT, "servers").expect("MCP documents start with a servers map")
}

/// The entry of server `name`, made if it isn't there.
fn server_obj(tx: &mut impl Transactable, name: &str) -> ObjId {
    let map = servers_obj(tx);
    match get_obj(tx, &map, name) {
        Some(obj) => obj,
        None => tx
            .put_object(&map, name, ObjType::Map)
            .expect("servers is a map"),
    }
}

/// Puts `value` under `key`, or removes `key` for `None`, writing nothing if it's already so.
fn put_optional(tx: &mut impl Transactable, obj: &ObjId, key: &str, value: Option<&str>) {
    match value {
        Some(value) if get_string(tx, obj, key).as_deref() != Some(value) => {
            tx.put(obj, key, value).expect("a server is a map");
        }
        None if get_scalar(tx, obj, key).is_some() => {
            tx.delete(obj, key).expect("a server is a map");
        }
        _ => {}
    }
}

/// Writes what the server knows of `server`, leaving what the user wrote and the calls waiting on it, changing only what differs.
pub fn put_server(tx: &mut impl Transactable, server: &Server) {
    let obj = server_obj(tx, &server.name);
    put_optional(tx, &obj, "url", Some(&server.url));
    put_optional(tx, &obj, "auth", Some(server.auth.as_str()));
    let read = read_server(tx, &obj, &server.name);
    if read
        .as_ref()
        .is_none_or(|r| r.signed_in != server.signed_in)
    {
        tx.put(&obj, "signed_in", server.signed_in)
            .expect("a server is a map");
    }
    if read.as_ref().is_none_or(|r| r.scopes != server.scopes) {
        let list = tx
            .put_object(&obj, "scopes", ObjType::List)
            .expect("a server is a map");
        for (i, scope) in server.scopes.iter().enumerate() {
            tx.insert(&list, i, scope.as_str())
                .expect("scopes is a list");
        }
    }
    put_optional(tx, &obj, "sign_in", server.sign_in.as_deref());
    put_optional(tx, &obj, "error", server.error.as_deref());
    if read.as_ref().is_none_or(|r| r.tools != server.tools) {
        let list = tx
            .put_object(&obj, "tools", ObjType::List)
            .expect("a server is a map");
        for (i, tool) in server.tools.iter().enumerate() {
            let entry = tx
                .insert_object(&list, i, ObjType::Map)
                .expect("tools is a list");
            tx.put(&entry, "name", tool.name.as_str())
                .expect("a tool is a map");
            tx.put(&entry, "original", tool.original.as_str())
                .expect("a tool is a map");
            tx.put(&entry, "description", tool.description.as_str())
                .expect("a tool is a map");
            for (key, value) in [
                ("read_only", tool.read_only),
                ("destructive", tool.destructive),
                ("idempotent", tool.idempotent),
            ] {
                tx.put(&entry, key, value).expect("a tool is a map");
            }
        }
    }
    if read.as_ref().and_then(|r| r.listed) != server.listed {
        match server.listed {
            Some(listed) => {
                tx.put(&obj, "listed", listed).expect("a server is a map");
            }
            None => {
                tx.delete(&obj, "listed").expect("a server is a map");
            }
        }
    }
}

/// Removes every server not named in `keep`, such as one taken out of the configuration.
pub fn retain_servers(tx: &mut impl Transactable, keep: &[&str]) {
    let map = servers_obj(tx);
    let gone: Vec<String> = tx
        .map_range(&map, ..)
        .map(|item| item.key.to_string())
        .filter(|name| !keep.contains(&name.as_str()))
        .collect();
    for name in gone {
        tx.delete(&map, name.as_str()).expect("servers is a map");
    }
}

/// The key a waiting call is kept under.
fn waiting_key(session: &SessionId, call: &str) -> String {
    format!("{session}:{call}")
}

/// Records that `waiting`'s call is waiting for `server` to be signed in to, doing nothing if it already is.
pub fn add_waiting(tx: &mut impl Transactable, server: &str, waiting: &Waiting) {
    let obj = server_obj(tx, server);
    let map = match get_obj(tx, &obj, "waiting") {
        Some(map) => map,
        None => tx
            .put_object(&obj, "waiting", ObjType::Map)
            .expect("a server is a map"),
    };
    let key = waiting_key(&waiting.session, &waiting.call);
    if get_obj(tx, &map, &key).is_some() {
        return;
    }
    let entry = tx
        .put_object(&map, key.as_str(), ObjType::Map)
        .expect("waiting is a map");
    tx.put(&entry, "session", waiting.session.as_str())
        .expect("a waiting call is a map");
    tx.put(&entry, "call", waiting.call.as_str())
        .expect("a waiting call is a map");
    tx.put(&entry, "agent", waiting.agent.as_str())
        .expect("a waiting call is a map");
    tx.put(&entry, "since", waiting.since)
        .expect("a waiting call is a map");
}

/// Removes the waiting calls of `session`, or just its call `call` if given, from every server, or just `server` if given.
pub fn remove_waiting(
    tx: &mut impl Transactable,
    server: Option<&str>,
    session: &SessionId,
    call: Option<&str>,
) {
    let map = servers_obj(tx);
    let names: Vec<String> = tx
        .map_range(&map, ..)
        .map(|item| item.key.to_string())
        .filter(|name| server.is_none_or(|s| s == name))
        .collect();
    for name in names {
        let Some(obj) = get_obj(tx, &map, &name) else {
            continue;
        };
        let Some(waiting) = get_obj(tx, &obj, "waiting") else {
            continue;
        };
        let keys: Vec<String> = tx
            .map_range(&waiting, ..)
            .filter(|item| {
                let entry = item.id();
                get_string(tx, &entry, "session").as_deref() == Some(session.as_str())
                    && call.is_none_or(|c| get_string(tx, &entry, "call").as_deref() == Some(c))
            })
            .map(|item| item.key.to_string())
            .collect();
        for key in keys {
            tx.delete(&waiting, key.as_str()).expect("waiting is a map");
        }
    }
}

/// Asks for `action` on `server`, as the user, at `now`.
pub fn want(tx: &mut impl Transactable, server: &str, action: Action, now: i64) {
    let map = servers_obj(tx);
    // A server that's gone from the configuration has nothing to act on.
    let Some(obj) = get_obj(tx, &map, server) else {
        return;
    };
    let wanted = match get_obj(tx, &obj, "wanted") {
        Some(wanted) => wanted,
        None => tx
            .put_object(&obj, "wanted", ObjType::Map)
            .expect("a server is a map"),
    };
    // A clock behind the one that asked last would otherwise ask for nothing.
    let done = get_obj(tx, &obj, "done")
        .and_then(|done| get_i64(tx, &done, action.as_str()))
        .unwrap_or(i64::MIN);
    tx.put(&wanted, action.as_str(), now.max(done.saturating_add(1)))
        .expect("wanted is a map");
}

/// Records the server acting on `action` on `server`, as asked for at `asked`.
pub fn mark_done(tx: &mut impl Transactable, server: &str, action: Action, asked: i64) {
    let obj = server_obj(tx, server);
    let done = match get_obj(tx, &obj, "done") {
        Some(done) => done,
        None => tx
            .put_object(&obj, "done", ObjType::Map)
            .expect("a server is a map"),
    };
    tx.put(&done, action.as_str(), asked)
        .expect("done is a map");
}

#[cfg(test)]
mod tests {
    use automerge::Automerge;

    use super::*;
    use crate::DocId;
    use crate::schema::new_doc;

    fn doc() -> Automerge {
        new_doc(&DocId::Mcp)
    }

    fn read(doc: &Automerge) -> Servers {
        Servers::read(doc).unwrap()
    }

    fn server() -> Server {
        let mut server = Server::new("linear", "https://mcp.linear.app/mcp", Auth::OAuth);
        server.tools = vec![Tool {
            name: "linear__create_issue".to_owned(),
            original: "create_issue".to_owned(),
            description: "Creates an issue.".to_owned(),
            ..Tool::default()
        }];
        server.scopes = vec!["read".to_owned(), "write".to_owned()];
        server
    }

    #[test]
    fn writes_and_reads_servers() {
        let mut doc = doc();
        let mut tx = doc.transaction();
        put_server(&mut tx, &server());
        tx.commit();
        assert_eq!(read(&doc).servers, vec![server()]);
    }

    #[test]
    fn rewriting_a_server_changes_only_what_differs() {
        let mut doc = doc();
        let mut tx = doc.transaction();
        put_server(&mut tx, &server());
        tx.commit();
        let heads = doc.get_heads();
        let mut tx = doc.transaction();
        put_server(&mut tx, &server());
        tx.commit();
        assert_eq!(doc.get_heads(), heads);
    }

    #[test]
    fn an_action_is_wanted_until_done() {
        let mut doc = doc();
        let mut tx = doc.transaction();
        put_server(&mut tx, &server());
        want(&mut tx, "linear", Action::SignIn, 5);
        tx.commit();
        assert_eq!(read(&doc).servers[0].wanted(Action::SignIn), Some(5));
        assert_eq!(read(&doc).servers[0].wanted(Action::SignOut), None);
        let mut tx = doc.transaction();
        mark_done(&mut tx, "linear", Action::SignIn, 5);
        tx.commit();
        assert_eq!(read(&doc).servers[0].wanted(Action::SignIn), None);
        let mut tx = doc.transaction();
        want(&mut tx, "linear", Action::SignIn, 9);
        tx.commit();
        assert_eq!(read(&doc).servers[0].wanted(Action::SignIn), Some(9));
    }

    #[test]
    fn keeps_waiting_calls_until_removed() {
        let session = SessionId::from_bytes([1; 8]);
        let mut doc = doc();
        let mut tx = doc.transaction();
        put_server(&mut tx, &server());
        let waiting = Waiting {
            session: session.clone(),
            call: "c1".to_owned(),
            agent: "default".to_owned(),
            since: 3,
        };
        add_waiting(&mut tx, "linear", &waiting);
        tx.commit();
        let servers = read(&doc);
        assert_eq!(servers.servers[0].waiting, vec![waiting]);
        assert_eq!(servers.waiting_in(&session).len(), 1);
        // Rewriting the server leaves the calls waiting on it.
        let mut tx = doc.transaction();
        put_server(&mut tx, &server());
        tx.commit();
        assert_eq!(read(&doc).needing_user().len(), 1);
        let mut tx = doc.transaction();
        remove_waiting(&mut tx, None, &session, Some("c1"));
        tx.commit();
        assert!(read(&doc).needing_user().is_empty());
    }

    #[test]
    fn forgets_servers_gone_from_the_configuration() {
        let mut doc = doc();
        let mut tx = doc.transaction();
        put_server(&mut tx, &server());
        put_server(
            &mut tx,
            &Server::new("other", "https://example.com/mcp", Auth::None),
        );
        retain_servers(&mut tx, &["other"]);
        tx.commit();
        let names: Vec<_> = read(&doc).servers.into_iter().map(|s| s.name).collect();
        assert_eq!(names, ["other"]);
    }
}
