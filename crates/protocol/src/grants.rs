//! What the user lets agents reach beyond their sandboxes and the server's documents, and what agents are waiting to be let reach.
//!
//! A grant names a resource, such as a domain, an action on it, such as fetching, a scope it holds in, and its effect: allow, deny, or ask the user each time.
//! The scope is one session, every agent of one template, or every agent everywhere.
//! An action on a resource is decided by the narrowest scope with a grant that matches it, and within that scope by the most specific resource, deny winning a tie over ask and ask over allow.
//! With no grant matching in any scope the user is asked, so a new server asks about everything.
//!
//! A tool that has to ask writes a request, naming the session, agent and call it's for and the exact resource, and waits.
//! The user answers it, which records the answer on the request and usually writes a grant too, so the same question isn't asked again; a grant written in a wider scope also settles other requests it decides.
//! The server removes a request once the call it's for has its answer.
//!
//! Clients write grants and answers, and the server writes requests and removes them, so the merge never picks between two meanings of a field.
//! A grant whose resource kind this build doesn't know is kept and listed, but never matches anything.

use std::fmt;

use automerge::transaction::Transactable;
use automerge::{ObjId, ObjType, ROOT, ReadDoc};

use crate::SessionId;
use crate::schema::{
    SchemaError, check_version, get_i64, get_obj, get_scalar, get_string, new_message_id,
};

/// The action of fetching from a host, which `fetch` and `download` take.
pub const FETCH: &str = "fetch";

/// The action of calling an MCP server's tool, which every tool from an MCP server takes.
pub const CALL: &str = "call";

/// What an action is taken on, which grants' resources are matched against.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target<'a> {
    /// A host, by name or address, as [`host_of`] gives it.
    Host(&'a str),
    /// An MCP server's tool, by the names the configuration gives the server and the server gives the tool.
    Tool { server: &'a str, tool: &'a str },
}

impl<'a> From<&'a str> for Target<'a> {
    fn from(host: &'a str) -> Self {
        Target::Host(host)
    }
}

impl<'a> From<&'a String> for Target<'a> {
    fn from(host: &'a String) -> Self {
        Target::Host(host)
    }
}

/// What a grant is about.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Resource {
    /// A host, by name or address, and with `subdomains` every host under it too.
    Domain { host: String, subdomains: bool },
    /// Any host on the public internet.
    PublicInternet,
    /// An MCP server's tool, or with no `tool` every tool of the server.
    McpTool {
        server: String,
        tool: Option<String>,
    },
    /// A kind this build doesn't know, by its name, which matches nothing.
    Other(String),
}

impl Resource {
    /// Just `host`.
    pub fn host(host: &str) -> Self {
        Resource::Domain {
            host: host.to_owned(),
            subdomains: false,
        }
    }

    /// The name the kind is stored under.
    pub fn kind(&self) -> &str {
        match self {
            Resource::Domain { .. } => "domain",
            Resource::PublicInternet => "public-internet",
            Resource::McpTool { .. } => "mcp-tool",
            Resource::Other(kind) => kind,
        }
    }

    /// Just `tool` of `server`.
    pub fn tool(server: &str, tool: &str) -> Self {
        Resource::McpTool {
            server: server.to_owned(),
            tool: Some(tool.to_owned()),
        }
    }

    /// Whether the resource covers `target`.
    pub fn matches<'a>(&self, target: impl Into<Target<'a>>) -> bool {
        match (self, target.into()) {
            (
                Resource::Domain {
                    host: domain,
                    subdomains,
                },
                Target::Host(host),
            ) => domain == host || (*subdomains && is_under(host, domain)),
            (Resource::PublicInternet, Target::Host(_)) => true,
            (
                Resource::McpTool {
                    server: covered,
                    tool: covered_tool,
                },
                Target::Tool { server, tool },
            ) => covered == server && covered_tool.as_deref().is_none_or(|t| t == tool),
            _ => false,
        }
    }

    /// What the resource is when it names exactly one thing an action can be taken on, as a request's does.
    pub fn target(&self) -> Option<Target<'_>> {
        match self {
            Resource::Domain {
                host,
                subdomains: false,
            } => Some(Target::Host(host)),
            Resource::McpTool {
                server,
                tool: Some(tool),
            } => Some(Target::Tool { server, tool }),
            _ => None,
        }
    }

    /// How specific the resource is, higher being more so: a domain by how many labels it has, a single host more than a domain with its subdomains of as many labels, and the public internet least.
    fn specificity(&self) -> (usize, u8) {
        match self {
            Resource::Domain { host, subdomains } => {
                (host.split('.').count(), u8::from(!subdomains) + 1)
            }
            Resource::McpTool { tool, .. } => (1, u8::from(tool.is_some()) + 1),
            Resource::PublicInternet | Resource::Other(_) => (0, 0),
        }
    }

    /// How clients name it.
    pub fn label(&self) -> String {
        match self {
            Resource::Domain {
                host,
                subdomains: false,
            } => host.clone(),
            Resource::Domain {
                host,
                subdomains: true,
            } => format!("{host} and its subdomains"),
            Resource::PublicInternet => "any public address".to_owned(),
            Resource::McpTool {
                server,
                tool: Some(tool),
            } => format!("{tool} of {server}"),
            Resource::McpTool { server, tool: None } => format!("every tool of {server}"),
            Resource::Other(kind) => {
                format!("something of a kind this client doesn't know ({kind})")
            }
        }
    }

    fn read(doc: &impl ReadDoc, obj: &ObjId) -> Option<Self> {
        Some(match get_string(doc, obj, "kind")?.as_str() {
            "domain" => Resource::Domain {
                host: get_string(doc, obj, "host")?,
                subdomains: get_scalar(doc, obj, "subdomains")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
            },
            "public-internet" => Resource::PublicInternet,
            "mcp-tool" => Resource::McpTool {
                server: get_string(doc, obj, "server")?,
                tool: get_string(doc, obj, "tool"),
            },
            other => Resource::Other(other.to_owned()),
        })
    }

    fn write(&self, tx: &mut impl Transactable, obj: &ObjId) {
        tx.put(obj, "kind", self.kind()).expect("a grant is a map");
        let keep: &[&str] = match self {
            Resource::Domain { host, subdomains } => {
                tx.put(obj, "host", host.as_str())
                    .expect("a grant is a map");
                tx.put(obj, "subdomains", *subdomains)
                    .expect("a grant is a map");
                &["host", "subdomains"]
            }
            Resource::McpTool { server, tool } => {
                tx.put(obj, "server", server.as_str())
                    .expect("a grant is a map");
                match tool {
                    Some(tool) => {
                        tx.put(obj, "tool", tool.as_str())
                            .expect("a grant is a map");
                        &["server", "tool"]
                    }
                    None => &["server"],
                }
            }
            Resource::PublicInternet | Resource::Other(_) => &[],
        };
        // A grant widened to another kind keeps none of its old kind's fields.
        for key in ["host", "subdomains", "server", "tool"] {
            if !keep.contains(&key) && get_scalar(tx, obj, key).is_some() {
                tx.delete(obj, key).expect("a grant is a map");
            }
        }
    }
}

impl fmt::Display for Resource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.label())
    }
}

/// Whether `host` is a subdomain of `domain`, and not `domain` itself.
fn is_under(host: &str, domain: &str) -> bool {
    host.len() > domain.len()
        && host.ends_with(domain)
        && host.as_bytes()[host.len() - domain.len() - 1] == b'.'
}

/// Whether `host` is an address rather than a name, which has no subdomains.
pub fn is_address(host: &str) -> bool {
    host.starts_with('[') || host.parse::<std::net::Ipv4Addr>().is_ok()
}

/// The host a URL fetches from, as grants name it: lowercase, without a trailing dot, an IPv6 address in brackets.
pub fn host_of(url: &str) -> Result<String, String> {
    let parsed = url::Url::parse(url).map_err(|e| format!("{url:?} isn't a URL: {e}"))?;
    host_of_parsed(&parsed).ok_or_else(|| format!("{url:?} has no host"))
}

/// The host `url` fetches from, as [`host_of`] gives it.
pub fn host_of_parsed(url: &url::Url) -> Option<String> {
    let host = url.host_str()?.to_ascii_lowercase();
    let host = host.trim_end_matches('.');
    (!host.is_empty()).then(|| host.to_owned())
}

/// Who a grant holds for.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Scope {
    /// One session.
    Session(SessionId),
    /// Every session of the agent template named.
    Template(String),
    /// Every session.
    Global,
}

impl Scope {
    fn key(&self) -> String {
        match self {
            Scope::Session(id) => format!("session:{id}"),
            Scope::Template(name) => format!("template:{name}"),
            Scope::Global => "global".to_owned(),
        }
    }

    fn parse(s: &str) -> Option<Self> {
        if s == "global" {
            return Some(Scope::Global);
        }
        if let Some(name) = s.strip_prefix("template:") {
            return Some(Scope::Template(name.to_owned()));
        }
        let id = s.strip_prefix("session:")?;
        SessionId::parse(id).ok().map(Scope::Session)
    }

    /// How narrow the scope is: 0 for a session, 1 for a template, 2 for every session.
    fn breadth(&self) -> u8 {
        match self {
            Scope::Session(_) => 0,
            Scope::Template(_) => 1,
            Scope::Global => 2,
        }
    }

    /// Whether a grant in this scope holds for `request`, in its session and for its agent's template.
    pub fn holds_for(&self, request: &Request) -> bool {
        match self {
            Scope::Session(id) => *id == request.session,
            Scope::Template(name) => *name == request.template,
            Scope::Global => true,
        }
    }

    /// How clients name it after what a grant does, given a label for the template.
    ///
    /// A template's grants are named for its agents rather than its sessions, since they hold for its agents wherever they are, once a session can have several.
    pub fn label(&self, template: impl Fn(&str) -> String) -> String {
        match self {
            Scope::Session(_) => "in this session".to_owned(),
            Scope::Template(name) => format!("for every {} agent", template(name)),
            Scope::Global => "everywhere".to_owned(),
        }
    }
}

/// What a grant does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Effect {
    Allow,
    /// Ask the user each time, even where a wider scope allows or denies.
    Ask,
    Deny,
}

impl Effect {
    pub fn as_str(self) -> &'static str {
        match self {
            Effect::Allow => "allow",
            Effect::Ask => "ask",
            Effect::Deny => "deny",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "allow" => Some(Effect::Allow),
            "ask" => Some(Effect::Ask),
            "deny" => Some(Effect::Deny),
            _ => None,
        }
    }

    /// Which wins a tie between grants as specific in the same scope: deny over ask, and ask over allow.
    fn priority(self) -> u8 {
        match self {
            Effect::Allow => 0,
            Effect::Ask => 1,
            Effect::Deny => 2,
        }
    }
}

impl fmt::Display for Effect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Something the user has allowed, denied, or asked to be asked about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Grant {
    pub id: String,
    pub scope: Scope,
    pub resource: Resource,
    pub action: String,
    pub effect: Effect,
    /// When it was written, by the client's clock, in milliseconds since the Unix epoch.
    pub created: i64,
}

/// An agent waiting for the user to let it act on a resource.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub id: String,
    pub session: SessionId,
    /// The agent's id in the session.
    pub agent: String,
    /// The template the agent is an instance of, for an answer holding in all its sessions.
    pub template: String,
    /// The call waiting on it.
    pub call: String,
    /// Exactly what the call would act on, such as the one host it would fetch from.
    pub resource: Resource,
    pub action: String,
    /// Why the agent says it needs it, if it said.
    pub reason: Option<String>,
    /// When it was made, by the server's clock.
    pub created: i64,
    /// The user's answer for this call, once they've given one: allow or deny.
    pub answer: Option<Effect>,
}

impl Request {
    /// The host the request is for, if it's for one.
    pub fn host(&self) -> Option<&str> {
        match &self.resource {
            Resource::Domain { host, .. } => Some(host),
            _ => None,
        }
    }

    /// What the agent asks to do, as clients say it after "wants to".
    pub fn asking(&self) -> String {
        asking(&self.action, &self.resource)
    }
}

/// Taking `action` on `resource`, said after "to", such as "fetch from docs.rs" or "call create_issue on linear".
pub fn asking(action: &str, resource: &Resource) -> String {
    match resource {
        Resource::McpTool {
            server,
            tool: Some(tool),
        } => format!("{action} {tool} on {server}"),
        Resource::McpTool { server, tool: None } => format!("{action} every tool on {server}"),
        resource => format!("{action} from {}", resource.label()),
    }
}

/// The id of the request a call makes to act on `resource`, the same each time the call is run so running it again after a crash finds its request.
pub fn request_id(session: &SessionId, call: &str, resource: &Resource) -> String {
    match resource {
        Resource::Domain { host, .. } => format!("{session}:{call}:{host}"),
        other => format!("{session}:{call}:{}", other.kind()),
    }
}

/// What decides an action on a resource.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decision {
    pub effect: Effect,
    /// The grant that decided it, or none if nothing matched, which asks.
    pub grant: Option<Grant>,
}

/// One way of answering a request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Choice {
    /// A new grant for `resource`, allowing or denying, in a scope the user picks or only for the call.
    New(Resource),
    /// Widening an existing grant to `to`, keeping its scope and effect.
    Expand { grant: Grant, to: Resource },
}

impl Choice {
    /// How clients describe it.
    pub fn label(&self, template: impl Fn(&str) -> String) -> String {
        match self {
            Choice::New(resource) => resource.label(),
            Choice::Expand { grant, to } => format!(
                "{}, widening the rule that {} {} {}",
                to.label(),
                match grant.effect {
                    Effect::Deny => "denies",
                    Effect::Ask => "asks about",
                    Effect::Allow => "allows",
                },
                grant.resource.label(),
                grant.scope.label(template)
            ),
        }
    }
}

/// Where an answer to requests holds, picked by the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    /// Just the calls asking, with no grant written.
    Once,
    /// The session of each request.
    Session,
    /// Every session of the template of each request.
    Template,
    /// Every session.
    Global,
}

impl Reach {
    pub const ALL: [Reach; 4] = [Reach::Once, Reach::Session, Reach::Template, Reach::Global];

    /// How clients name it.
    pub fn label(self) -> &'static str {
        match self {
            Reach::Once => "just this once",
            Reach::Session => "in this session",
            Reach::Template => "for this agent",
            Reach::Global => "everywhere",
        }
    }

    /// The word for it in commands.
    pub fn word(self) -> &'static str {
        match self {
            Reach::Once => "once",
            Reach::Session => "session",
            Reach::Template => "agent",
            Reach::Global => "everywhere",
        }
    }

    pub fn from_word(word: &str) -> Option<Self> {
        Reach::ALL.into_iter().find(|r| r.word() == word)
    }

    /// The scope a grant answering `request` is written in, if any.
    ///
    /// A request made ahead of a call has no call for a one-off answer to cover, so once holds for its session instead.
    fn scope(self, request: &Request) -> Option<Scope> {
        match self {
            Reach::Once if request.reason.is_some() => {
                Some(Scope::Session(request.session.clone()))
            }
            Reach::Once => None,
            Reach::Session => Some(Scope::Session(request.session.clone())),
            Reach::Template => Some(Scope::Template(request.template.clone())),
            Reach::Global => Some(Scope::Global),
        }
    }
}

/// Requests for the same action on the same resource, which one answer can settle together.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    pub resource: Resource,
    pub action: String,
    /// Oldest first.
    pub requests: Vec<Request>,
}

/// The grants document as read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Grants {
    /// Ordered by when they were written.
    pub grants: Vec<Grant>,
    /// Oldest first.
    pub requests: Vec<Request>,
}

impl Grants {
    /// Reads the grants and requests, skipping any it can't make sense of.
    pub fn read(doc: &impl ReadDoc) -> Result<Self, SchemaError> {
        check_version(doc)?;
        let map = get_obj(doc, &ROOT, "grants").ok_or(SchemaError::Missing("grants"))?;
        let mut grants: Vec<Grant> = doc
            .map_range(&map, ..)
            .filter_map(|item| {
                let obj = item.id();
                Some(Grant {
                    id: item.key.to_string(),
                    scope: Scope::parse(&get_string(doc, &obj, "scope")?)?,
                    resource: Resource::read(doc, &obj)?,
                    action: get_string(doc, &obj, "action")?,
                    effect: Effect::parse(&get_string(doc, &obj, "effect")?)?,
                    created: get_i64(doc, &obj, "created").unwrap_or_default(),
                })
            })
            .collect();
        grants.sort_by(|a, b| (a.created, &a.id).cmp(&(b.created, &b.id)));
        let mut requests: Vec<Request> = match get_obj(doc, &ROOT, "requests") {
            Some(map) => doc
                .map_range(&map, ..)
                .filter_map(|item| {
                    let obj = item.id();
                    Some(Request {
                        id: item.key.to_string(),
                        session: SessionId::parse(&get_string(doc, &obj, "session")?).ok()?,
                        agent: get_string(doc, &obj, "agent")?,
                        template: get_string(doc, &obj, "template")?,
                        call: get_string(doc, &obj, "call")?,
                        resource: Resource::read(doc, &obj)?,
                        action: get_string(doc, &obj, "action")?,
                        reason: get_string(doc, &obj, "reason"),
                        created: get_i64(doc, &obj, "created").unwrap_or_default(),
                        answer: get_string(doc, &obj, "answer").and_then(|a| Effect::parse(&a)),
                    })
                })
                .collect(),
            None => Vec::new(),
        };
        requests.sort_by(|a, b| (a.created, &a.id).cmp(&(b.created, &b.id)));
        Ok(Self { grants, requests })
    }

    pub fn get(&self, id: &str) -> Option<&Grant> {
        self.grants.iter().find(|g| g.id == id)
    }

    pub fn request(&self, id: &str) -> Option<&Request> {
        self.requests.iter().find(|r| r.id == id)
    }

    /// What decides `action` on `target` for an agent of `template` in `session`.
    pub fn decide<'a>(
        &self,
        session: &SessionId,
        template: &str,
        action: &str,
        target: impl Into<Target<'a>>,
    ) -> Decision {
        let target = target.into();
        let best = self
            .grants
            .iter()
            .filter(|g| g.action == action && g.resource.matches(target))
            .filter(|g| match &g.scope {
                Scope::Session(id) => id == session,
                Scope::Template(name) => name == template,
                Scope::Global => true,
            })
            // The narrowest scope, then the most specific resource, then the strictest effect.
            .max_by_key(|g| {
                (
                    std::cmp::Reverse(g.scope.breadth()),
                    g.resource.specificity(),
                    g.effect.priority(),
                )
            });
        match best {
            Some(grant) => Decision {
                effect: grant.effect,
                grant: Some(grant.clone()),
            },
            None => Decision {
                effect: Effect::Ask,
                grant: None,
            },
        }
    }

    /// What a request is waiting on: its own answer if the user gave one, or else what the grants decide.
    pub fn settles(&self, request: &Request) -> Effect {
        if let Some(answer) = request.answer {
            return answer;
        }
        match request.resource.target() {
            Some(target) => {
                self.decide(&request.session, &request.template, &request.action, target)
                    .effect
            }
            None => Effect::Ask,
        }
    }

    /// The requests still waiting on the user, grouped by what they ask for, the group asked longest ago first.
    pub fn groups(&self) -> Vec<Group> {
        let mut groups: Vec<Group> = Vec::new();
        for request in self
            .requests
            .iter()
            .filter(|r| self.settles(r) == Effect::Ask)
        {
            match groups
                .iter_mut()
                .find(|g| g.resource == request.resource && g.action == request.action)
            {
                Some(group) => group.requests.push(request.clone()),
                None => groups.push(Group {
                    resource: request.resource.clone(),
                    action: request.action.clone(),
                    requests: vec![request.clone()],
                }),
            }
        }
        groups
    }

    /// The requests of `session` still waiting on the user, oldest first.
    pub fn waiting_in(&self, session: &SessionId) -> Vec<&Request> {
        self.requests
            .iter()
            .filter(|r| &r.session == session && self.settles(r) == Effect::Ask)
            .collect()
    }

    /// The ways of answering `request`: the exact resource, wider ones that would cover it, and widening a grant that nearly covers it already.
    pub fn choices(&self, request: &Request) -> Vec<Choice> {
        let mut choices = vec![Choice::New(request.resource.clone())];
        if let Resource::McpTool {
            server,
            tool: Some(_),
        } = &request.resource
        {
            choices.push(Choice::New(Resource::McpTool {
                server: server.clone(),
                tool: None,
            }));
        }
        if let Some(host) = request.host() {
            if !is_address(host) {
                choices.push(Choice::New(Resource::Domain {
                    host: host.to_owned(),
                    subdomains: true,
                }));
                if let Some(domain) = psl::domain_str(host)
                    && domain != host
                {
                    choices.push(Choice::New(Resource::Domain {
                        host: domain.to_owned(),
                        subdomains: true,
                    }));
                }
            }
            for grant in &self.grants {
                // Only a grant holding where the request was made is offered, so answering never changes what another session or template may do.
                if grant.action != request.action
                    || grant.effect == Effect::Ask
                    || !grant.scope.holds_for(request)
                {
                    continue;
                }
                if let Resource::Domain {
                    host: domain,
                    subdomains: false,
                } = &grant.resource
                    && is_under(host, domain)
                {
                    choices.push(Choice::Expand {
                        grant: grant.clone(),
                        to: Resource::Domain {
                            host: domain.clone(),
                            subdomains: true,
                        },
                    });
                }
            }
            choices.push(Choice::New(Resource::PublicInternet));
        }
        choices
    }

    /// The grants scoped to `session`.
    pub fn of_session(&self, session: &SessionId) -> Vec<&Grant> {
        self.grants
            .iter()
            .filter(|g| matches!(&g.scope, Scope::Session(id) if id == session))
            .collect()
    }

    /// The grants of wider scopes that hold in `session`, for an agent of `template`: the template's, then every session's.
    pub fn inherited(&self, template: &str) -> Vec<&Grant> {
        let of_template = self
            .grants
            .iter()
            .filter(|g| matches!(&g.scope, Scope::Template(name) if name == template));
        let global = self.grants.iter().filter(|g| g.scope == Scope::Global);
        of_template.chain(global).collect()
    }

    /// The grants of wider scopes than a session, the templates' grouped by template, then every session's.
    pub fn wide(&self) -> Vec<&Grant> {
        let mut wide: Vec<&Grant> = self
            .grants
            .iter()
            .filter(|g| !matches!(g.scope, Scope::Session(_)))
            .collect();
        wide.sort_by(|a, b| {
            (std::cmp::Reverse(a.scope.breadth()), &a.scope)
                .cmp(&(std::cmp::Reverse(b.scope.breadth()), &b.scope))
        });
        wide
    }

    /// A session-scoped grant matching `grant`'s resource and action, if `session` has one.
    pub fn override_of(&self, session: &SessionId, grant: &Grant) -> Option<&Grant> {
        self.of_session(session)
            .into_iter()
            .find(|g| g.resource == grant.resource && g.action == grant.action)
    }
}

fn grants_obj(tx: &impl ReadDoc) -> ObjId {
    get_obj(tx, &ROOT, "grants").expect("grants documents start with a grants map")
}

fn requests_obj(tx: &impl ReadDoc) -> ObjId {
    get_obj(tx, &ROOT, "requests").expect("grants documents start with a requests map")
}

/// Records a request, doing nothing if there's one under its id already, so a call run again keeps any answer it had.
pub fn add_request(tx: &mut impl Transactable, request: &Request) {
    let map = requests_obj(tx);
    if get_obj(tx, &map, &request.id).is_some() {
        return;
    }
    let obj = tx
        .put_object(&map, request.id.as_str(), ObjType::Map)
        .expect("requests is a map");
    let fields = [
        ("session", request.session.as_str()),
        ("agent", request.agent.as_str()),
        ("template", request.template.as_str()),
        ("call", request.call.as_str()),
        ("action", request.action.as_str()),
    ];
    for (key, value) in fields {
        tx.put(&obj, key, value).expect("a request is a map");
    }
    if let Some(reason) = &request.reason {
        tx.put(&obj, "reason", reason.as_str())
            .expect("a request is a map");
    }
    tx.put(&obj, "created", request.created)
        .expect("a request is a map");
    request.resource.write(tx, &obj);
}

/// Removes the request `id`, if it's there.
pub fn remove_request(tx: &mut impl Transactable, id: &str) {
    let map = requests_obj(tx);
    if get_obj(tx, &map, id).is_some() {
        tx.delete(&map, id).expect("requests is a map");
    }
}

/// Removes every request of `session`, or of just its call `call` if given.
pub fn remove_requests(tx: &mut impl Transactable, session: &SessionId, call: Option<&str>) {
    let map = requests_obj(tx);
    let ids: Vec<String> = tx
        .map_range(&map, ..)
        .filter(|item| {
            let obj = item.id();
            get_string(tx, &obj, "session").as_deref() == Some(session.as_str())
                && call.is_none_or(|call| get_string(tx, &obj, "call").as_deref() == Some(call))
        })
        .map(|item| item.key.to_string())
        .collect();
    for id in ids {
        tx.delete(&map, id.as_str()).expect("requests is a map");
    }
}

/// Removes everything scoped to `session` and every request it made, once it's deleted.
pub fn remove_session(tx: &mut impl Transactable, session: &SessionId) {
    remove_requests(tx, session, None);
    let map = grants_obj(tx);
    let scope = Scope::Session(session.clone()).key();
    let ids: Vec<String> = tx
        .map_range(&map, ..)
        .filter(|item| get_string(tx, &item.id(), "scope").as_deref() == Some(scope.as_str()))
        .map(|item| item.key.to_string())
        .collect();
    for id in ids {
        tx.delete(&map, id.as_str()).expect("grants is a map");
    }
}

/// Records the user's answer to the request `id` for its call, doing nothing if it's gone.
pub fn answer(tx: &mut impl Transactable, id: &str, effect: Effect) {
    let map = requests_obj(tx);
    if let Some(obj) = get_obj(tx, &map, id) {
        tx.put(&obj, "answer", effect.as_str())
            .expect("a request is a map");
    }
}

/// Writes a grant, replacing the effect of one with the same scope, resource and action rather than adding a second, and returns its id.
pub fn put_grant(
    tx: &mut impl Transactable,
    scope: &Scope,
    resource: &Resource,
    action: &str,
    effect: Effect,
    now: i64,
) -> String {
    let map = grants_obj(tx);
    let existing = tx.map_range(&map, ..).find_map(|item| {
        let obj = item.id();
        (get_string(tx, &obj, "scope").as_deref() == Some(scope.key().as_str())
            && get_string(tx, &obj, "action").as_deref() == Some(action)
            && Resource::read(tx, &obj).as_ref() == Some(resource))
        .then(|| (item.key.to_string(), obj))
    });
    let (id, obj) = match existing {
        Some(found) => found,
        None => {
            let id = new_message_id();
            let obj = tx
                .put_object(&map, id.as_str(), ObjType::Map)
                .expect("grants is a map");
            tx.put(&obj, "scope", scope.key())
                .expect("a grant is a map");
            tx.put(&obj, "action", action).expect("a grant is a map");
            resource.write(tx, &obj);
            (id, obj)
        }
    };
    tx.put(&obj, "effect", effect.as_str())
        .expect("a grant is a map");
    tx.put(&obj, "created", now).expect("a grant is a map");
    id
}

/// Changes what the grant `id` is about, doing nothing if it's gone.
pub fn set_resource(tx: &mut impl Transactable, id: &str, resource: &Resource) {
    let map = grants_obj(tx);
    if let Some(obj) = get_obj(tx, &map, id) {
        resource.write(tx, &obj);
    }
}

/// Removes the grant `id`, if it's there.
pub fn remove_grant(tx: &mut impl Transactable, id: &str) {
    let map = grants_obj(tx);
    if get_obj(tx, &map, id).is_some() {
        tx.delete(&map, id).expect("grants is a map");
    }
}

/// Answers `requests` the way the user chose, with `effect` held as far as `reach` for a new grant, writing at most one grant per scope.
///
/// Each request is answered for its call too, so a narrower grant deciding otherwise doesn't leave it waiting.
pub fn answer_all(
    tx: &mut impl Transactable,
    requests: &[Request],
    choice: &Choice,
    effect: Effect,
    reach: Reach,
    now: i64,
) {
    match choice {
        Choice::New(resource) => {
            let mut written: Vec<Scope> = Vec::new();
            for request in requests {
                if let Some(scope) = reach.scope(request)
                    && !written.contains(&scope)
                {
                    put_grant(tx, &scope, resource, &request.action, effect, now);
                    written.push(scope);
                }
            }
        }
        Choice::Expand { grant, to } => set_resource(tx, &grant.id, to),
    }
    for request in requests {
        match choice {
            // A widened grant answers only the requests it holds for, leaving any from elsewhere waiting.
            Choice::Expand { grant, .. } if grant.scope.holds_for(request) => {
                answer(tx, &request.id, grant.effect);
            }
            Choice::Expand { .. } => {}
            Choice::New(_) => answer(tx, &request.id, effect),
        }
    }
}

#[cfg(test)]
mod tests {
    use automerge::Automerge;

    use super::*;
    use crate::DocId;
    use crate::schema::new_doc;

    fn session(n: u8) -> SessionId {
        SessionId::from_bytes([n; 8])
    }

    fn doc() -> Automerge {
        new_doc(&DocId::Grants)
    }

    fn grant(doc: &mut Automerge, scope: Scope, resource: Resource, effect: Effect) -> String {
        let mut tx = doc.transaction();
        let id = put_grant(&mut tx, &scope, &resource, FETCH, effect, 1);
        tx.commit();
        id
    }

    fn domain(host: &str, subdomains: bool) -> Resource {
        Resource::Domain {
            host: host.to_owned(),
            subdomains,
        }
    }

    fn decide(doc: &Automerge, host: &str) -> Effect {
        Grants::read(doc)
            .unwrap()
            .decide(&session(1), "coder", FETCH, host)
            .effect
    }

    #[test]
    fn asks_without_grants() {
        assert_eq!(decide(&doc(), "docs.rs"), Effect::Ask);
    }

    #[test]
    fn matches_hosts_and_subdomains() {
        let mut doc = doc();
        grant(
            &mut doc,
            Scope::Global,
            domain("docs.rs", false),
            Effect::Allow,
        );
        grant(
            &mut doc,
            Scope::Global,
            domain("rust-lang.org", true),
            Effect::Allow,
        );
        assert_eq!(decide(&doc, "docs.rs"), Effect::Allow);
        assert_eq!(decide(&doc, "api.docs.rs"), Effect::Ask);
        assert_eq!(decide(&doc, "rust-lang.org"), Effect::Allow);
        assert_eq!(decide(&doc, "doc.rust-lang.org"), Effect::Allow);
        assert_eq!(decide(&doc, "notrust-lang.org"), Effect::Ask);
    }

    #[test]
    fn the_narrowest_scope_decides() {
        let mut doc = doc();
        grant(
            &mut doc,
            Scope::Global,
            domain("example.com", true),
            Effect::Deny,
        );
        grant(
            &mut doc,
            Scope::Template("coder".into()),
            domain("example.com", true),
            Effect::Allow,
        );
        assert_eq!(decide(&doc, "a.example.com"), Effect::Allow);
        grant(
            &mut doc,
            Scope::Session(session(1)),
            domain("example.com", false),
            Effect::Ask,
        );
        assert_eq!(decide(&doc, "example.com"), Effect::Ask);
        assert_eq!(decide(&doc, "a.example.com"), Effect::Allow);
        // Another session's grants don't hold here.
        grant(
            &mut doc,
            Scope::Session(session(2)),
            domain("a.example.com", false),
            Effect::Deny,
        );
        assert_eq!(decide(&doc, "a.example.com"), Effect::Allow);
    }

    #[test]
    fn within_a_scope_the_most_specific_decides_and_deny_wins_ties() {
        let mut doc = doc();
        grant(
            &mut doc,
            Scope::Global,
            domain("example.com", true),
            Effect::Allow,
        );
        grant(
            &mut doc,
            Scope::Global,
            domain("evil.example.com", false),
            Effect::Deny,
        );
        grant(
            &mut doc,
            Scope::Global,
            Resource::PublicInternet,
            Effect::Deny,
        );
        assert_eq!(decide(&doc, "evil.example.com"), Effect::Deny);
        assert_eq!(decide(&doc, "good.example.com"), Effect::Allow);
        assert_eq!(decide(&doc, "other.org"), Effect::Deny);
        grant(
            &mut doc,
            Scope::Global,
            domain("example.com", false),
            Effect::Ask,
        );
        assert_eq!(decide(&doc, "example.com"), Effect::Ask);
    }

    #[test]
    fn writing_the_same_grant_again_changes_its_effect() {
        let mut doc = doc();
        let a = grant(
            &mut doc,
            Scope::Global,
            domain("docs.rs", false),
            Effect::Allow,
        );
        let b = grant(
            &mut doc,
            Scope::Global,
            domain("docs.rs", false),
            Effect::Deny,
        );
        assert_eq!(a, b);
        assert_eq!(Grants::read(&doc).unwrap().grants.len(), 1);
        assert_eq!(decide(&doc, "docs.rs"), Effect::Deny);
    }

    fn request(n: u8, call: &str, host: &str) -> Request {
        let resource = Resource::host(host);
        Request {
            id: request_id(&session(n), call, &resource),
            session: session(n),
            agent: "coder".into(),
            template: "coder".into(),
            call: call.into(),
            resource,
            action: FETCH.into(),
            reason: None,
            created: 1,
            answer: None,
        }
    }

    #[test]
    fn offers_wider_choices_and_widening_a_grant() {
        let mut doc = doc();
        let id = grant(
            &mut doc,
            Scope::Template("coder".into()),
            domain("github.com", false),
            Effect::Allow,
        );
        let grants = Grants::read(&doc).unwrap();
        let choices = grants.choices(&request(1, "c", "api.github.com"));
        assert_eq!(
            choices,
            vec![
                Choice::New(domain("api.github.com", false)),
                Choice::New(domain("api.github.com", true)),
                Choice::New(domain("github.com", true)),
                Choice::Expand {
                    grant: grants.get(&id).unwrap().clone(),
                    to: domain("github.com", true),
                },
                Choice::New(Resource::PublicInternet),
            ]
        );
        // An address has no subdomains, and a registrable domain is offered only when it's wider.
        let choices = grants.choices(&request(1, "c", "127.0.0.1"));
        assert_eq!(
            choices,
            vec![
                Choice::New(domain("127.0.0.1", false)),
                Choice::New(Resource::PublicInternet)
            ]
        );
        let choices = grants.choices(&request(1, "c", "example.co.uk"));
        assert_eq!(choices.len(), 3);
    }

    #[test]
    fn offers_widening_only_grants_holding_where_asked() {
        let mut doc = doc();
        grant(
            &mut doc,
            Scope::Session(session(2)),
            domain("github.com", false),
            Effect::Allow,
        );
        let mut tx = doc.transaction();
        put_grant(
            &mut tx,
            &Scope::Template("writer".into()),
            &domain("github.com", false),
            FETCH,
            Effect::Allow,
            1,
        );
        tx.commit();
        let grants = Grants::read(&doc).unwrap();
        let choices = grants.choices(&request(1, "c", "api.github.com"));
        assert!(
            !choices.iter().any(|c| matches!(c, Choice::Expand { .. })),
            "{choices:?}"
        );
    }

    #[test]
    fn once_holds_for_the_session_when_asked_ahead() {
        let mut doc = doc();
        let mut ahead = request(1, "c", "docs.rs");
        ahead.reason = Some("reading the docs".into());
        let mut tx = doc.transaction();
        add_request(&mut tx, &ahead);
        answer_all(
            &mut tx,
            &[ahead.clone()],
            &Choice::New(Resource::host("docs.rs")),
            Effect::Allow,
            Reach::Once,
            1,
        );
        tx.commit();
        let grants = Grants::read(&doc).unwrap();
        assert_eq!(
            grants.decide(&session(1), "coder", FETCH, "docs.rs").effect,
            Effect::Allow
        );
    }

    #[test]
    fn answers_coalesced_requests_with_one_grant_per_scope() {
        let mut doc = doc();
        let requests = [
            request(1, "a", "docs.rs"),
            request(2, "b", "docs.rs"),
            request(1, "c", "docs.rs"),
        ];
        let mut tx = doc.transaction();
        for r in &requests {
            add_request(&mut tx, r);
        }
        tx.commit();
        let grants = Grants::read(&doc).unwrap();
        let groups = grants.groups();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].requests.len(), 3);
        let mut tx = doc.transaction();
        answer_all(
            &mut tx,
            &groups[0].requests,
            &Choice::New(domain("docs.rs", false)),
            Effect::Allow,
            Reach::Session,
            2,
        );
        tx.commit();
        let grants = Grants::read(&doc).unwrap();
        assert_eq!(grants.grants.len(), 2);
        assert!(grants.groups().is_empty());
        assert!(
            grants
                .requests
                .iter()
                .all(|r| r.answer == Some(Effect::Allow))
        );
    }

    #[test]
    fn widening_a_grant_keeps_its_scope_and_effect() {
        let mut doc = doc();
        let id = grant(
            &mut doc,
            Scope::Global,
            domain("github.com", false),
            Effect::Deny,
        );
        let r = request(1, "a", "api.github.com");
        let mut tx = doc.transaction();
        add_request(&mut tx, &r);
        tx.commit();
        let grants = Grants::read(&doc).unwrap();
        let choice = grants
            .choices(&r)
            .into_iter()
            .find(|c| matches!(c, Choice::Expand { .. }))
            .unwrap();
        let mut tx = doc.transaction();
        answer_all(
            &mut tx,
            std::slice::from_ref(&r),
            &choice,
            Effect::Allow,
            Reach::Once,
            2,
        );
        tx.commit();
        let grants = Grants::read(&doc).unwrap();
        assert_eq!(
            grants.get(&id).unwrap().resource,
            domain("github.com", true)
        );
        assert_eq!(grants.request(&r.id).unwrap().answer, Some(Effect::Deny));
        assert_eq!(decide(&doc, "api.github.com"), Effect::Deny);
    }

    #[test]
    fn deleting_a_session_removes_its_grants_and_requests() {
        let mut doc = doc();
        grant(
            &mut doc,
            Scope::Session(session(1)),
            domain("docs.rs", false),
            Effect::Allow,
        );
        grant(
            &mut doc,
            Scope::Session(session(2)),
            domain("docs.rs", false),
            Effect::Allow,
        );
        let mut tx = doc.transaction();
        add_request(&mut tx, &request(1, "a", "x.org"));
        remove_session(&mut tx, &session(1));
        tx.commit();
        let grants = Grants::read(&doc).unwrap();
        assert_eq!(grants.grants.len(), 1);
        assert!(grants.requests.is_empty());
    }

    fn tool_request(tool: &str) -> Request {
        let resource = Resource::tool("linear", tool);
        Request {
            id: request_id(&session(1), "c", &resource),
            session: session(1),
            agent: "coder".into(),
            template: "coder".into(),
            call: "c".into(),
            resource,
            action: CALL.into(),
            reason: None,
            created: 1,
            answer: None,
        }
    }

    #[test]
    fn grants_for_a_server_cover_its_tools() {
        let mut doc = doc();
        let server = Resource::McpTool {
            server: "linear".into(),
            tool: None,
        };
        let mut tx = doc.transaction();
        put_grant(&mut tx, &Scope::Global, &server, CALL, Effect::Allow, 1);
        put_grant(
            &mut tx,
            &Scope::Global,
            &Resource::tool("linear", "delete_issue"),
            CALL,
            Effect::Deny,
            1,
        );
        tx.commit();
        let grants = Grants::read(&doc).unwrap();
        let decide = |server: &str, tool: &str| {
            grants
                .decide(&session(1), "coder", CALL, Target::Tool { server, tool })
                .effect
        };
        assert_eq!(decide("linear", "create_issue"), Effect::Allow);
        // The tool's own grant is more specific than the server's.
        assert_eq!(decide("linear", "delete_issue"), Effect::Deny);
        assert_eq!(decide("github", "create_issue"), Effect::Ask);
        // Nor does a tool's grant reach hosts, or a host's tools.
        assert_eq!(
            grants.decide(&session(1), "coder", CALL, "linear").effect,
            Effect::Ask
        );
        assert_eq!(grants.settles(&tool_request("create_issue")), Effect::Allow);
        assert_eq!(grants.settles(&tool_request("delete_issue")), Effect::Deny);
    }

    #[test]
    fn a_tool_can_be_answered_for_its_whole_server() {
        let mut doc = doc();
        let r = tool_request("create_issue");
        let mut tx = doc.transaction();
        add_request(&mut tx, &r);
        tx.commit();
        let grants = Grants::read(&doc).unwrap();
        assert_eq!(r.asking(), "call create_issue on linear");
        let choices = grants.choices(&r);
        let labels: Vec<String> = choices.iter().map(|c| c.label(|t| t.to_owned())).collect();
        assert_eq!(labels, ["create_issue of linear", "every tool of linear"]);
        let mut tx = doc.transaction();
        answer_all(
            &mut tx,
            std::slice::from_ref(&r),
            &choices[1],
            Effect::Allow,
            Reach::Global,
            2,
        );
        tx.commit();
        let grants = Grants::read(&doc).unwrap();
        assert_eq!(
            grants
                .decide(
                    &session(2),
                    "other",
                    CALL,
                    Target::Tool {
                        server: "linear",
                        tool: "list_issues"
                    }
                )
                .effect,
            Effect::Allow
        );
    }

    #[test]
    fn hosts_are_named_alike() {
        assert_eq!(host_of("https://Docs.RS./crate").unwrap(), "docs.rs");
        assert_eq!(host_of("http://[::1]:8080/").unwrap(), "[::1]");
        assert!(is_address("[::1]"));
        assert!(is_address("10.0.0.1"));
        assert!(!is_address("docs.rs"));
    }
}
