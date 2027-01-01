//! Running sessions: one task per session in the index, its agent replying to each new message in turn.
//!
//! Each reply reads the agent's template afresh, so its model and instructions are whatever its file says when the reply starts.
//!
//! The documents are the only record of what's left to do: a session where someone has written since its agent last did needs a reply, and one whose agent's last message is a reply still marked streaming was cut off.
//! So starting up after a shutdown or crash needs no queue of its own: every session's task looks at its document and carries on from there.
//! A reply whose generation fails is left the same way, and picked up again after a delay.
//! Once the model's server has refused it with the same status several times in a row, the reply is given up on and the session held until the user writes, since another try would only be refused again.
//!
//! A reply that makes tool calls is followed by their results, each run in turn once the reply is finished, and the agent replies again once they all are.
//! A result's message is written, marked streaming, before its tool runs, so a crash partway through leaves a sign: the call is run again if its tool is idempotent, and its result marked interrupted otherwise.
//!
//! The user stopping the session is a message too, and while it's the user's last, the session is held.
//! The task drops whatever reply or tool it's running as soon as it sees the stop, and then finishes off what was cut off, so nothing is left to carry on once the user writes again.
//! Recording seeing the stop, in the same change as finishing off, marks it acted on, so a stop that arrived just before a crash is acted on at startup, and one the user has already written after is still acted on.
//! The user archiving the session holds it too, while it stays archived: what it was doing is cut off and finished off as a stop's would be, and it answers nothing, but it carries on with whatever is owed once it's brought back.
//! Deleting it ends its task, and then removes everything it had: its document, its sandbox and its refs in the mirrors.
//! The index's tombstones are the record of what's to be removed, so a removal a crash cut off is finished at the next start.
//!
//! A reminder an agent set is delivered once it's due as a notice from the server addressed to that agent, asking it for a reply, posted in the same change that records it was delivered, so none is delivered twice.
//! The reminders are kept in the document, so one that fell due while the server was down is delivered as soon as it starts.
//! An archived session's reminders wait for it to be brought back.
//!
//! The user asking the session to continue is a message with no text as well, which asks for a reply; the agent is handed a notice for it only where nothing else would follow the agent's own message, so the conversation never ends with that message.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use fools_bar_protocol::grants;
use fools_bar_protocol::schema::{
    self, Author, Index, Instance, Message, MessageStatus, Pending, Reaction, Reminder, Role,
    Session, SessionStatus, ToolCall,
};
use fools_bar_protocol::{DocId, SessionId};
use futures::StreamExt;
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::agents::{self, Template, Templates};
use crate::fetch::Fetches;
use crate::mcp::{self, Mcp, McpTool};
use crate::provider::{Part, Piece, Provider, Resume, Slot, Slots, ToolSpec, Turn, Unframe};
use crate::provider::{known_zone, local, utc};
use crate::repositories::{self, Repositories};
use crate::sandbox::Sandboxes;
use crate::store::{Entry, Store};
use crate::tools::{self, Callable};
use crate::{Clock, Config};

/// What sessions' tasks share, beyond the store and the configuration.
pub struct Services {
    pub templates: Arc<Templates>,
    pub sandboxes: Arc<Sandboxes>,
    pub repositories: Arc<Repositories>,
    pub fetches: Arc<Fetches>,
    pub mcp: Arc<Mcp>,
}

/// Watches the index, starting a task for each session listed in it, until `shutdown`.
///
/// A session archived or brought back has its document's subscribers woken, so its task sees it at once, and one deleted has its task stopped and then everything it had removed.
pub async fn supervise(
    store: Arc<Store>,
    services: Services,
    config: Arc<Config>,
    shutdown: CancellationToken,
) {
    let Services {
        templates,
        sandboxes,
        repositories,
        fetches,
        mcp,
    } = services;
    let index = match store.get(&DocId::Index) {
        Ok(index) => index,
        Err(e) => {
            tracing::error!("couldn't load the index: {e:#}");
            return;
        }
    };
    let mut changed = index.subscribe();
    let mut running: HashMap<SessionId, Running> = HashMap::new();
    let mut archived: HashSet<SessionId> = HashSet::new();
    // Every deleted session whose removal has been started since the server started, so each is started once.
    let mut removed: HashSet<SessionId> = HashSet::new();
    let mut removals = JoinSet::new();
    loop {
        let listed = match index.read(Index::read) {
            Ok(listed) => listed,
            Err(e) => {
                tracing::error!("couldn't read the index: {e:#}");
                break;
            }
        };
        let deleted: Vec<SessionId> = listed
            .deleted
            .into_iter()
            .map(|d| d.id)
            .filter(|id| removed.insert(id.clone()))
            .collect();
        if !deleted.is_empty() {
            let mut stopping = Vec::new();
            for id in &deleted {
                if let Some(task) = running.remove(id) {
                    tracing::info!("session {id}: deleted");
                    task.cancel.cancel();
                    stopping.push(task.handle);
                }
                archived.remove(id);
                // Removed at once, so clients holding it are told it's gone and nothing brings it back meanwhile.
                if let Err(e) = store.remove(&DocId::Session(id.clone())) {
                    tracing::error!("couldn't remove session {id}'s document: {e:#}");
                }
                let removed = store
                    .get(&DocId::Grants)
                    .and_then(|g| g.change(|tx| grants::remove_session(tx, id)));
                if let Err(e) = removed {
                    tracing::error!("couldn't remove session {id}'s grants: {e:#}");
                }
                let removed = store.get(&DocId::Mcp).and_then(|d| {
                    d.change(|tx| fools_bar_protocol::mcp::remove_waiting(tx, None, id, None))
                });
                if let Err(e) = removed {
                    tracing::error!("couldn't remove session {id}'s waits on MCP servers: {e:#}");
                }
            }
            removals.spawn(remove(
                deleted,
                stopping,
                sandboxes.clone(),
                repositories.clone(),
            ));
        }
        for entry in listed.sessions {
            let is_archived = entry.archived.is_some();
            let was_archived = if is_archived {
                !archived.insert(entry.id.clone())
            } else {
                archived.remove(&entry.id)
            };
            if is_archived != was_archived
                && let Ok(doc) = store.get(&DocId::Session(entry.id.clone()))
            {
                doc.poke();
            }
            if running.contains_key(&entry.id) {
                continue;
            }
            let cancel = shutdown.child_token();
            let task = SessionTask {
                id: entry.id.clone(),
                index: index.clone(),
                store: store.clone(),
                templates: templates.clone(),
                sandboxes: sandboxes.clone(),
                repositories: repositories.clone(),
                fetches: fetches.clone(),
                mcp: mcp.clone(),
                config: config.clone(),
                shutdown: cancel.clone(),
            };
            let handle = tokio::spawn(async move {
                let id = task.id.clone();
                let gone = DocId::Session(id.clone());
                let store = task.store.clone();
                if let Err(e) = task.run().await {
                    // Deleting a session can cut off a change its task was making.
                    if store.is_gone(&gone) {
                        tracing::debug!("session {id} stopped as it was deleted: {e:#}");
                    } else {
                        tracing::error!("session {id} stopped: {e:#}");
                    }
                }
            });
            running.insert(entry.id, Running { cancel, handle });
        }
        tokio::select! {
            () = shutdown.cancelled() => break,
            result = changed.changed() => if result.is_err() { break },
        }
    }
    for task in running.into_values() {
        let _ = task.handle.await;
    }
    while removals.join_next().await.is_some() {}
}

/// A session's task, and what stops it on its own, for when the session is deleted.
struct Running {
    cancel: CancellationToken,
    handle: tokio::task::JoinHandle<()>,
}

/// Removes what the deleted `sessions` had besides their documents, once the tasks `stopping` have stopped, so nothing runs in a sandbox as it's removed.
///
/// Everything it removes it looks for afresh, so running it again for sessions already removed, as every start of the server does, finds nothing to do.
async fn remove(
    sessions: Vec<SessionId>,
    stopping: Vec<tokio::task::JoinHandle<()>>,
    sandboxes: Arc<Sandboxes>,
    repositories: Arc<Repositories>,
) {
    for task in stopping {
        let _ = task.await;
    }
    // Their documents are gone, so once these are held nothing can pull out of their sandboxes or clone into them again.
    let _held = repositories.hold(&sessions).await;
    for id in &sessions {
        if let Err(e) = sandboxes.remove(id).await {
            tracing::error!("couldn't remove session {id}'s sandbox: {e:#}");
        }
    }
    if let Err(e) = repositories.remove_sessions(&sessions).await {
        tracing::error!("couldn't remove deleted sessions' refs from the mirrors: {e:#}");
    }
}

struct SessionTask {
    id: SessionId,
    index: Arc<Entry>,
    store: Arc<Store>,
    templates: Arc<Templates>,
    sandboxes: Arc<Sandboxes>,
    repositories: Arc<Repositories>,
    fetches: Arc<Fetches>,
    mcp: Arc<Mcp>,
    config: Arc<Config>,
    shutdown: CancellationToken,
}

/// The agent replying, with what it replies with.
struct Agent<'a> {
    author: Author,
    template: Template,
    system: String,
    tools: Vec<ToolSpec>,
    /// The tools its template names from MCP servers, as the servers last listed them.
    mcp: Vec<McpTool>,
    provider: &'a dyn Provider,
    /// The slots its provider's replies take turns in, if it has few.
    slots: Option<&'a Slots>,
    /// How many tokens its model's context holds, if its provider says.
    context: Option<u64>,
}

/// Why an agent can't reply yet.
enum Unready {
    Failed(anyhow::Error),
    /// MCP servers its template names need signing in to, by name.
    SignIn(Vec<String>),
}

/// A slot the session holds, of the provider named.
struct Held<'a> {
    provider: String,
    slot: Slot<'a>,
    /// Whether a reply has been started in it, before which it isn't given up, so sessions waiting for each other's slot can't keep handing it back and forth without replying.
    used: bool,
}

/// Whether a session can go on to reply, having made sure it holds a slot.
enum Holding {
    Ready,
    /// It waited, or was stopped while waiting, so the session is looked at again.
    Again,
    Shutdown,
}

/// The model's server refusing a reply outright.
struct Refusal {
    status: u16,
    error: String,
}

/// How a reply ended.
enum Ended {
    Complete,
    Shutdown,
    /// The provider failed; the reply is left streaming, to be resumed like one a crash cut off.
    Failed {
        reply: String,
        /// What the model's server said, if it [refused](crate::provider::refused) the request outright.
        refusal: Option<Refusal>,
    },
    /// The user stopped the session; what was cut off is left streaming, for [`SessionTask::finish_stopped`] to finish off.
    Stopped,
}

/// How long to wait before resuming a reply after `failures` failures in a row.
fn backoff(failures: u32) -> Duration {
    const FIRST: Duration = Duration::from_secs(1);
    const MAX: Duration = Duration::from_secs(60);
    FIRST
        .saturating_mul(1 << failures.saturating_sub(1).min(16))
        .min(MAX)
}

impl SessionTask {
    async fn run(self) -> anyhow::Result<()> {
        let doc = self.store.get(&DocId::Session(self.id.clone()))?;
        let mut changed = doc.subscribe();
        // A template that couldn't be read may be fixed, which shows in the catalogue.
        let mut catalogue = self.store.get(&DocId::Agents)?.subscribe();
        // A reply waiting for an MCP server to be signed in to is woken by it.
        let mut signed = self.mcp.signed();
        let mut failures = 0;
        // The status of the last refusal and the user's last message when it came, and how many times in a row the model's server has refused that way.
        let mut refusals: Option<((u16, Option<String>), usize)> = None;
        // Kept from reply to reply while the session runs, so its prompt stays cached in the provider's slot.
        let mut slot: Option<Held<'_>> = None;
        loop {
            changed.borrow_and_update();
            catalogue.borrow_and_update();
            signed.borrow_and_update();
            let mut session = doc.read(Session::read)?;
            let instance = self.instance(&session);
            let author = instance.author();
            let archived = self.archived();
            // Before stamping, which would mark the stop seen.
            if doc.read(schema::unhandled_stop) || (archived && unfinished(&session)) {
                self.finish_stopped(&doc)?;
                session = doc.read(Session::read)?;
            }
            // Read again once stamped, so the reply is handed the times the messages will keep.
            if self.stamp_received(&doc, &author)? {
                session = doc.read(Session::read)?;
            }
            // Before replying, so the reply knows of every repository the session has.
            if self.notice_repositories(&doc)? {
                session = doc.read(Session::read)?;
            }
            if !archived && self.deliver_reminders(&doc, &session)? {
                session = doc.read(Session::read)?;
            }
            // Archived, nothing is delivered, so nothing is waited for.
            let next_reminder = if archived { None } else { next_due(&session) };
            self.index
                .change(|tx| schema::set_session_posted(tx, &self.id, session.posted()))?;
            let mut pending = session.pending(&author);
            if pending == Some(Pending::Reply) && gave_up(&session) {
                pending = None;
            }
            // Whatever it's owed waits for it to be brought back.
            if archived {
                pending = None;
            }
            if pending == Some(Pending::Reply) && over_limit(&session, &author) {
                if !limit_noticed(&session) {
                    tracing::info!(
                        "session {}: not answering more messages from other sessions",
                        self.id
                    );
                    let now = self.config.clock.now_ms();
                    doc.change(|tx| {
                        schema::push_message(
                            tx,
                            &schema::new_message_id(),
                            &Author::System(LIMIT_SOURCE.to_owned()),
                            &format!(
                                "More than {LIMIT} messages have come from other sessions since the user last wrote here, so this session has stopped answering them until the user writes."
                            ),
                            MessageStatus::Complete,
                            now,
                        );
                    })?;
                }
                pending = None;
            }
            let mut signing_in = false;
            let agent = match pending {
                Some(_) => match self.agent(&instance).await {
                    Ok(agent) => {
                        self.forget_reply_waiting()?;
                        Some(agent)
                    }
                    Err(Unready::Failed(e)) => {
                        tracing::warn!(
                            "session {}: can't reply as {}: {e:#}",
                            self.id,
                            instance.id
                        );
                        self.forget_reply_waiting()?;
                        None
                    }
                    Err(Unready::SignIn(servers)) => {
                        tracing::info!(
                            "session {}: waiting to sign in to {} before replying",
                            self.id,
                            servers.join(", ")
                        );
                        for server in &servers {
                            self.mcp.reply_waiting(&self.id, &author, server).await;
                        }
                        signing_in = true;
                        None
                    }
                },
                // Nothing to reply to, such as once the session is archived, waits on no server.
                None => {
                    self.forget_reply_waiting()?;
                    None
                }
            };
            if let (Some(Pending::Reply | Pending::Unfinished(_)), Some(agent)) = (&pending, &agent)
            {
                match self.hold_slot(&doc, agent, &mut slot).await? {
                    Holding::Ready => {}
                    Holding::Again => continue,
                    Holding::Shutdown => return Ok(()),
                }
            }
            let ended = match (pending, agent) {
                (None, _) | (_, None) => {
                    slot = None;
                    self.set_status(if signing_in {
                        SessionStatus::Waiting
                    } else {
                        SessionStatus::Idle
                    })?;
                    tokio::select! {
                        () = self.shutdown.cancelled() => return Ok(()),
                        result = changed.changed() => if result.is_err() { return Ok(()) },
                        result = catalogue.changed() => if result.is_err() { return Ok(()) },
                        result = signed.changed() => if result.is_err() { return Ok(()) },
                        () = until_due(&*self.config.clock, next_reminder) => {}
                    }
                    continue;
                }
                (Some(Pending::Calls(reply)), Some(agent)) => {
                    self.set_status(SessionStatus::Running)?;
                    self.run_calls(&doc, &agent, &reply, &mut slot).await?
                }
                (Some(Pending::Reply), Some(agent)) => {
                    self.set_status(SessionStatus::Streaming)?;
                    let conversation = conversation(&session, &agent, None, &Cache::default());
                    self.reply(&doc, &agent, &conversation).await?
                }
                // Every reply this task starts is finished before it looks again, so one still streaming was left by an earlier run of the server.
                (Some(Pending::Unfinished(reply)), Some(agent)) => {
                    self.set_status(SessionStatus::Streaming)?;
                    let conversation =
                        conversation(&session, &agent, Some(&reply), &Cache::default());
                    let message = session.messages.iter().find(|m| m.id == reply);
                    let partial = message.map(|m| m.text.clone()).unwrap_or_default();
                    // Calls can't be continued in place, as a call cut off partway may have had more arguments to come.
                    let calling = message.is_some_and(|m| !m.calls.is_empty());
                    let model = &agent.template.model.model;
                    let resume = if calling {
                        Resume::Restart
                    } else {
                        agent.provider.resume(model, &conversation, &partial)
                    };
                    match resume {
                        // There's nothing to keep but perhaps some reasoning and calls, which the retry will redo, so it's started over in place.
                        _ if partial.is_empty() => {
                            tracing::info!("session {}: retrying reply {reply}", self.id);
                            doc.change(|tx| {
                                schema::clear_reasoning(tx, &reply);
                                schema::clear_calls(tx, &reply)
                            })?;
                            self.stream(&doc, &agent, &conversation, &reply, "").await?
                        }
                        Resume::Continue => {
                            tracing::info!("session {}: continuing reply {reply}", self.id);
                            self.stream(&doc, &agent, &conversation, &reply, &partial)
                                .await?
                        }
                        Resume::Restart => {
                            tracing::info!("session {}: restarting reply {reply}", self.id);
                            doc.change(|tx| {
                                schema::set_message_status(tx, &reply, MessageStatus::Interrupted)
                            })?;
                            self.reply(&doc, &agent, &conversation).await?
                        }
                    }
                }
            };
            match ended {
                Ended::Complete | Ended::Stopped => {
                    failures = 0;
                    refusals = None;
                }
                Ended::Shutdown => return Ok(()),
                Ended::Failed { reply, refusal } => {
                    // Refusals count by status alone, as the body may differ each time, such as by naming the request, and start again once the user writes, since the conversation they refused has changed.
                    let key = refusal
                        .as_ref()
                        .map(|r| (r.status, last_from_user(&session)));
                    refusals = match (key, refusals.take()) {
                        (Some(key), Some((last, n))) if key == last => Some((key, n + 1)),
                        (Some(key), _) => Some((key, 1)),
                        (None, _) => None,
                    };
                    if let (Some(refusal), Some((_, n))) = (&refusal, &refusals)
                        && *n >= REFUSALS
                    {
                        self.give_up(&doc, &reply, &refusal.error)?;
                        failures = 0;
                        refusals = None;
                        continue;
                    }
                    // Another session may as well use the slot while this one waits.
                    slot = None;
                    self.set_status(SessionStatus::Running)?;
                    failures += 1;
                    let delay = backoff(failures);
                    tracing::info!("session {}: resuming in {delay:?}", self.id);
                    let sleep = tokio::time::sleep(delay);
                    tokio::pin!(sleep);
                    // A stop needn't wait for the retry, including one that came with the failure.
                    let mut changed = doc.subscribe();
                    while !self.held(&doc) {
                        tokio::select! {
                            () = self.shutdown.cancelled() => return Ok(()),
                            () = &mut sleep => break,
                            result = changed.changed() => {
                                if result.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    /// The agent that replies in the session.
    ///
    /// Sessions only have one until the rule for which agent replies to what lets several take turns, so if a session lists more, the first by id replies.
    fn instance(&self, session: &Session) -> Instance {
        if session.agents.len() > 1 {
            tracing::warn!(
                "session {}: has several agents, but only the first, {}, replies",
                self.id,
                session.agents[0].id
            );
        }
        session
            .agents
            .first()
            .cloned()
            .unwrap_or_else(Instance::default_agent)
    }

    /// Reads `instance`'s template, for a reply about to start, and lists the tools it names from MCP servers.
    async fn agent(&self, instance: &Instance) -> Result<Agent<'_>, Unready> {
        let providers = &self.config.providers;
        let template = self
            .templates
            .load(&instance.template, providers)
            .map_err(Unready::Failed)?;
        let provider = providers
            .get(&template.model.provider)
            .expect("templates are checked against the providers");
        let mut tools: Vec<ToolSpec> = template
            .tools
            .iter()
            .filter_map(|name| tools::get(name))
            .map(tools::spec)
            .collect();
        let (mcp, signing_in) = self.mcp.tools_for(&template.tools).await;
        if !signing_in.is_empty() {
            return Err(Unready::SignIn(signing_in));
        }
        tools.extend(mcp.iter().map(tools::mcp_spec));
        Ok(Agent {
            mcp,
            slots: providers.slots(&template.model.provider),
            context: providers.context(&template.model.provider),
            author: instance.author(),
            system: agents::system_prompt(&instance.id, &template),
            tools,
            template,
            provider,
        })
    }

    /// Makes sure the session holds one of the slots of `agent`'s provider, if it has any, before a reply.
    ///
    /// A slot it already holds is kept, unless it's been held long enough that another session waiting should have it, when it's given up and waited for again behind that session.
    /// Once it's had to wait, the session is looked at again, since it may have changed meanwhile; a stop ends the wait.
    async fn hold_slot<'a>(
        &'a self,
        doc: &Entry,
        agent: &Agent<'a>,
        slot: &mut Option<Held<'a>>,
    ) -> anyhow::Result<Holding> {
        let provider = &agent.template.model.provider;
        let Some(slots) = agent.slots else {
            *slot = None;
            return Ok(Holding::Ready);
        };
        let mut requeued = false;
        if let Some(held) = slot.as_mut() {
            if &held.provider == provider && !(held.used && held.slot.wanted()) {
                held.used = true;
                return Ok(Holding::Ready);
            }
            if &held.provider == provider {
                tracing::info!(
                    "session {}: giving up its slot of provider {provider} to a session waiting",
                    self.id
                );
                requeued = true;
            }
            *slot = None;
        }
        let mut changed = doc.subscribe();
        // A stop written since the session was last looked at, before subscribing, wouldn't show as a change.
        if self.held(doc) {
            return Ok(Holding::Again);
        }
        let acquire = slots.acquire(&self.id, requeued);
        tokio::pin!(acquire);
        // Shown as queued only if it has to wait, which polling once tells.
        if let std::task::Poll::Ready(held) = futures::poll!(acquire.as_mut()) {
            *slot = Some(Held {
                provider: provider.clone(),
                slot: held,
                used: false,
            });
            return Ok(Holding::Again);
        }
        self.set_status(SessionStatus::Queued)?;
        tracing::info!(
            "session {}: waiting for a slot of provider {provider}",
            self.id
        );
        // Kept up to date while it waits, as messages from other sessions can arrive meanwhile.
        let owed = |doc: &Entry| {
            let session = doc.read(Session::read).ok();
            session.map_or_else(Vec::new, |s| answering(&s, &agent.author))
        };
        let mut _owing = slots.owe(owed(doc));
        loop {
            tokio::select! {
                () = self.shutdown.cancelled() => return Ok(Holding::Shutdown),
                held = &mut acquire => {
                    *slot = Some(Held { provider: provider.clone(), slot: held, used: false });
                    return Ok(Holding::Again);
                }
                result = changed.changed() => {
                    if result.is_err() || self.held(doc) {
                        return Ok(Holding::Again);
                    }
                    _owing = slots.owe(owed(doc));
                }
            }
        }
    }

    /// Starts a new reply and generates it.
    async fn reply(
        &self,
        doc: &Entry,
        agent: &Agent<'_>,
        conversation: &[Turn],
    ) -> anyhow::Result<Ended> {
        let reply = schema::new_message_id();
        let now = self.config.clock.now_ms();
        doc.change(|tx| {
            schema::push_message(tx, &reply, &agent.author, "", MessageStatus::Streaming, now);
        })?;
        self.stream(doc, agent, conversation, &reply, "").await
    }

    /// Generates the rest of a reply that already holds `prefill`, appending as it goes.
    ///
    /// Its text goes through an [`Unframe`], and once that sees the model writing as someone else the reply is finished, dropping the request for the rest.
    ///
    /// On shutdown the reply is left marked streaming, for the next run of the server to pick up, on failure for this one to, and on the user stopping the session for it to finish off.
    async fn stream(
        &self,
        doc: &Entry,
        agent: &Agent<'_>,
        conversation: &[Turn],
        reply: &str,
        prefill: &str,
    ) -> anyhow::Result<Ended> {
        let template = &agent.template;
        let model = &template.model;
        let context = schema::Context {
            window: agent.context,
            chars: crate::provider::measure(&agent.system, &agent.tools, conversation, prefill),
            tokens: Vec::new(),
        };
        doc.change(|tx| {
            schema::start_metadata(tx, reply, &template.name, &model.provider, &model.model);
            schema::record_context(tx, reply, &context)
        })?;
        let mut pieces = agent.provider.generate(
            &model.model,
            &agent.system,
            &agent.tools,
            conversation,
            prefill,
        );
        let mut unframe = Unframe::new(prefill);
        // Messages the user posts while the reply is written are seen as they arrive.
        let mut changed = doc.subscribe();
        loop {
            let piece = tokio::select! {
                () = self.shutdown.cancelled() => {
                    self.interrupt(doc, reply, &mut unframe)?;
                    return Ok(Ended::Shutdown);
                }
                result = changed.changed() => {
                    if result.is_ok() {
                        if self.held(doc) {
                            self.interrupt(doc, reply, &mut unframe)?;
                            return Ok(Ended::Stopped);
                        }
                        self.stamp_received(doc, &agent.author)?;
                    }
                    continue;
                }
                piece = pieces.next() => piece,
            };
            match piece {
                Some(Ok(Piece::Text(text))) => {
                    let text = unframe.push(&text);
                    if !text.is_empty() {
                        doc.change(|tx| schema::append_text(tx, reply, &text))?;
                    }
                    if unframe.cancelled() {
                        tracing::info!(
                            "session {}: ending reply {reply} where its model wrote as someone else",
                            self.id
                        );
                        drop(pieces);
                        self.count(doc, agent, conversation, reply, prefill).await?;
                        return self.finish(doc, reply);
                    }
                }
                Some(Ok(Piece::Reasoning(text))) => {
                    doc.change(|tx| schema::append_reasoning(tx, reply, &text))?;
                }
                Some(Ok(Piece::Call { id, name })) => {
                    let id = self.call_id(doc, reply, id)?;
                    doc.change(|tx| schema::push_call(tx, reply, &id, &name))?;
                }
                Some(Ok(Piece::CallArguments(text))) => {
                    doc.change(|tx| schema::append_call_arguments(tx, reply, &text))?;
                }
                Some(Ok(Piece::Report(report))) => {
                    doc.change(|tx| schema::record_report(tx, reply, &report))?;
                }
                Some(Err(e)) => {
                    tracing::warn!(
                        "session {}: generating reply {reply} failed: {e:#}",
                        self.id
                    );
                    self.interrupt(doc, reply, &mut unframe)?;
                    return Ok(Ended::Failed {
                        reply: reply.to_owned(),
                        refusal: crate::provider::refused(&e).map(|status| Refusal {
                            status,
                            error: format!("{e:#}"),
                        }),
                    });
                }
                None => {
                    let text = unframe.finish();
                    if !text.is_empty() {
                        doc.change(|tx| schema::append_text(tx, reply, &text))?;
                    }
                    self.count(doc, agent, conversation, reply, prefill).await?;
                    return self.finish(doc, reply);
                }
            }
        }
    }

    /// Appends what `unframe` still holds that's worth keeping of `reply`, which was cut off.
    fn interrupt(&self, doc: &Entry, reply: &str, unframe: &mut Unframe) -> anyhow::Result<()> {
        let text = unframe.interrupt();
        if !text.is_empty() {
            doc.change(|tx| schema::append_text(tx, reply, &text))?;
        }
        Ok(())
    }

    /// Stops retrying `reply`, which the model's server has refused [`REFUSALS`] times in a row, lastly with `refusal`, and posts a notice saying why, which holds the session until the user writes.
    ///
    /// Like a reply the user stopped, it's kept as far as it got, without its calls, and one with no text yet is marked interrupted, leaving it out of the conversation.
    fn give_up(&self, doc: &Entry, reply: &str, refusal: &str) -> anyhow::Result<()> {
        let session = doc.read(Session::read)?;
        let blank = session
            .messages
            .iter()
            .find(|m| m.id == reply)
            .is_none_or(|m| m.text.trim().is_empty());
        tracing::warn!(
            "session {}: giving up on reply {reply} after the model's server refused it {REFUSALS} times in a row",
            self.id
        );
        let now = self.config.clock.now_ms();
        doc.change(|tx| {
            if blank {
                schema::set_message_status(tx, reply, MessageStatus::Interrupted);
            } else {
                schema::clear_calls(tx, reply);
                schema::set_finished(tx, reply, now);
                schema::set_message_status(tx, reply, MessageStatus::Complete);
            }
            schema::push_message(
                tx,
                &schema::new_message_id(),
                &Author::System(FAILURE_SOURCE.to_owned()),
                &format!(
                    "The model's server refused to reply {REFUSALS} times in a row, so this session has stopped trying until the user writes. It last said: {}",
                    shorten(refusal)
                ),
                MessageStatus::Complete,
                now,
            );
        })?;
        Ok(())
    }

    /// Has the provider count what it can of the prompt of a reply just finished, while its model is still loaded, and records it.
    ///
    /// Counting is only for showing the user, so it's given up on, with the reply kept as it is, if it fails, takes too long, the user stops the session or the server shuts down.
    async fn count(
        &self,
        doc: &Entry,
        agent: &Agent<'_>,
        conversation: &[Turn],
        reply: &str,
        prefill: &str,
    ) -> anyhow::Result<()> {
        const PATIENCE: std::time::Duration = std::time::Duration::from_secs(10);
        let counting = agent.provider.count(
            &agent.template.model.model,
            &agent.system,
            &agent.tools,
            conversation,
            prefill,
        );
        let counting = tokio::time::timeout(PATIENCE, counting);
        tokio::pin!(counting);
        let mut changed = doc.subscribe();
        let counted = loop {
            tokio::select! {
                () = self.shutdown.cancelled() => return Ok(()),
                result = changed.changed() => {
                    if result.is_err() || doc.read(schema::unhandled_stop) {
                        return Ok(());
                    }
                }
                counted = &mut counting => break counted,
            }
        };
        match counted {
            Ok(Ok(counted)) => {
                // Each call's count goes on its result, where clients show it.
                let session = doc.read(Session::read)?;
                let results: Vec<(String, u64)> = counted
                    .calls
                    .iter()
                    .filter_map(|(call, n)| Some((session.result(call)?.id.clone(), *n)))
                    .collect();
                doc.change(|tx| {
                    schema::record_counts(tx, reply, counted.window, &counted.tokens);
                    for (result, n) in &results {
                        schema::set_tokens(tx, result, *n);
                    }
                })?;
            }
            Ok(Err(e)) => tracing::warn!(
                "session {}: counting the prompt of reply {reply} failed: {e:#}",
                self.id
            ),
            Err(_) => tracing::warn!(
                "session {}: counting the prompt of reply {reply} took too long",
                self.id
            ),
        }
        Ok(())
    }

    /// Marks `reply` complete.
    fn finish(&self, doc: &Entry, reply: &str) -> anyhow::Result<Ended> {
        let now = self.config.clock.now_ms();
        doc.change(|tx| {
            schema::set_finished(tx, reply, now);
            schema::set_message_status(tx, reply, MessageStatus::Complete)
        })?;
        Ok(Ended::Complete)
    }

    /// The id to record a new call of `reply` under: the one the model gave it, unless that's missing or already taken in the session, and otherwise one made from the reply's.
    fn call_id(&self, doc: &Entry, reply: &str, given: Option<String>) -> anyhow::Result<String> {
        let session = doc.read(Session::read)?;
        let taken = |id: &str| {
            session
                .messages
                .iter()
                .flat_map(|m| &m.calls)
                .any(|c| c.id == id)
        };
        if let Some(id) = given.filter(|id| !id.is_empty() && !taken(id)) {
            return Ok(id);
        }
        let made = session
            .messages
            .iter()
            .find(|m| m.id == reply)
            .map_or(0, |m| m.calls.len());
        Ok(format!("{reply}-{made}"))
    }

    /// Runs the calls of `reply` that haven't finished, in the order they were made, recording each result.
    ///
    /// The session keeps its `slot` while they run, for the reply after them, unless a tool runs past the time it's been held long enough that another session waiting should have it, or runs a while when a session waiting is to answer this one, as the tool may be waiting for that answer.
    async fn run_calls(
        &self,
        doc: &Entry,
        agent: &Agent<'_>,
        reply: &str,
        slot: &mut Option<Held<'_>>,
    ) -> anyhow::Result<Ended> {
        let session = doc.read(Session::read)?;
        let calls = session
            .messages
            .iter()
            .find(|m| m.id == reply)
            .map(|m| m.calls.clone())
            .unwrap_or_default();
        let mut changed = doc.subscribe();
        for call in &calls {
            let session = doc.read(Session::read)?;
            if self.held(doc) {
                return Ok(Ended::Stopped);
            }
            let tool = self.tool(agent, call);
            let result = match session.result(&call.id) {
                Some(result) if result.status != MessageStatus::Streaming => continue,
                // A crash cut it off while its tool ran.
                Some(result) => {
                    let id = result.id.clone();
                    if tool.as_ref().is_ok_and(|tool| tool.idempotent()) {
                        tracing::info!("session {}: running call {} again", self.id, call.id);
                        doc.change(|tx| {
                            schema::set_result(tx, &id, &serde_json::Value::Null, false)
                        })?;
                        id
                    } else {
                        tracing::info!("session {}: call {} was interrupted", self.id, call.id);
                        doc.change(|tx| {
                            schema::set_message_status(tx, &id, MessageStatus::Interrupted)
                        })?;
                        continue;
                    }
                }
                None => {
                    let id = schema::new_message_id();
                    let now = self.config.clock.now_ms();
                    doc.change(|tx| {
                        schema::push_result(tx, &id, &agent.author, &call.id, &call.name, now);
                    })?;
                    id
                }
            };
            let (waiting, mut waits) = watch::channel(false);
            // Whether the index shows the session waiting on the user, which the call can finish without the select seeing it stop.
            let mut shown_waiting = false;
            let outcome = match (tool, call.parsed_arguments()) {
                (Err(error), _) => Err(error),
                (Ok(_), None) => Err(invalid_arguments(&session, reply)),
                (Ok(tool), Some(arguments)) => {
                    let cx = tools::Context {
                        store: &self.store,
                        sandboxes: &self.sandboxes,
                        repositories: &self.repositories,
                        fetches: &self.fetches,
                        mcp: &self.mcp,
                        session: &self.id,
                        agent: &agent.author,
                        template: &agent.template.name,
                        call: &call.id,
                        clock: &*self.config.clock,
                        waiting: &waiting,
                    };
                    // Dropping the tool's future stops it, killing any command it runs.
                    let run = tool.run(cx, arguments);
                    tokio::pin!(run);
                    let running = tokio::time::Instant::now();
                    loop {
                        tokio::select! {
                            // A tool that's done gives its result rather than the slot.
                            biased;
                            outcome = &mut run => break outcome,
                            () = self.shutdown.cancelled() => return Ok(Ended::Shutdown),
                            () = until_wanted(slot, running) => {
                                tracing::info!(
                                    "session {}: giving up its slot to a session waiting while call {} runs",
                                    self.id,
                                    call.id
                                );
                                *slot = None;
                            }
                            // Waiting on the user could take any time, so the slot is better used by another session meanwhile.
                            result = waits.changed() => {
                                if result.is_ok() {
                                    shown_waiting = *waits.borrow_and_update();
                                    if shown_waiting {
                                        tracing::info!("session {}: call {} is waiting on the user", self.id, call.id);
                                        *slot = None;
                                        self.set_status(SessionStatus::Waiting)?;
                                    } else {
                                        self.set_status(SessionStatus::Running)?;
                                    }
                                }
                            }
                            result = changed.changed() => {
                                if result.is_ok() && self.held(doc) {
                                    return Ok(Ended::Stopped);
                                }
                            }
                        }
                    }
                }
            };
            drop(waiting);
            if shown_waiting {
                self.set_status(SessionStatus::Running)?;
            }
            let (details, failed) = match outcome {
                Ok(details) => (details, false),
                Err(error) => (tools::failure(error), true),
            };
            let now = self.config.clock.now_ms();
            doc.change(|tx| {
                schema::set_result(tx, &result, &details, failed);
                schema::set_finished(tx, &result, now);
                schema::set_message_status(tx, &result, MessageStatus::Complete)
            })?;
            self.forget_requests(Some(&call.id))?;
        }
        Ok(Ended::Complete)
    }

    /// Finishes off what the user stopped, so nothing is left streaming and every call is answered, and records seeing the stop, which marks it acted on, in the same change.
    ///
    /// It's run for a stop the server hasn't seen, even if the user has written since, as both may arrive together, such as from a client that was offline.
    ///
    /// A reply cut off is kept as far as it got, since the user saw it, but with its calls dropped, as none had run and their arguments may be unfinished; one with no text yet is marked interrupted, leaving it out of the conversation.
    /// A tool cut off, and every call of a finished reply that hadn't run, is answered with a failure saying the user stopped it, so the agent is told why when the user writes again.
    ///
    /// It looks at the whole session rather than just what comes before the stop, since a reply or result the server wrote as the stop arrived may have been merged after it.
    fn finish_stopped(&self, doc: &Entry) -> anyhow::Result<()> {
        let session = doc.read(Session::read)?;
        let streaming: Vec<&Message> = session
            .messages
            .iter()
            .filter(|m| m.author != Author::User && m.status == MessageStatus::Streaming)
            .collect();
        let unanswered: Vec<(&Message, &ToolCall)> = session
            .messages
            .iter()
            .filter(|m| m.status == MessageStatus::Complete && m.result.is_none())
            .flat_map(|m| m.calls.iter().map(move |call| (m, call)))
            .filter(|(_, call)| session.result(&call.id).is_none())
            .collect();
        let unreceived: Vec<&Message> = session
            .messages
            .iter()
            .filter(|m| m.stop && m.metadata.received.is_none())
            .collect();
        tracing::info!("session {}: stopped by the user", self.id);
        let now = self.config.clock.now_ms();
        doc.change(|tx| {
            for m in &streaming {
                if m.result.is_some() {
                    let details = tools::failure(STOPPED_RUNNING);
                    schema::set_result(tx, &m.id, &details, true);
                    schema::set_finished(tx, &m.id, now);
                    schema::set_message_status(tx, &m.id, MessageStatus::Complete);
                } else if m.text.trim().is_empty() {
                    schema::set_message_status(tx, &m.id, MessageStatus::Interrupted);
                } else {
                    schema::clear_calls(tx, &m.id);
                    schema::set_finished(tx, &m.id, now);
                    schema::set_message_status(tx, &m.id, MessageStatus::Complete);
                }
            }
            for (reply, call) in &unanswered {
                let id = schema::new_message_id();
                schema::push_result(tx, &id, &reply.author, &call.id, &call.name, now);
                schema::set_result(tx, &id, &tools::failure(STOPPED_BEFORE), true);
                schema::set_finished(tx, &id, now);
                schema::set_message_status(tx, &id, MessageStatus::Complete);
            }
            for m in &unreceived {
                schema::set_received(tx, &m.id, now);
            }
        })?;
        // Nothing waits on them any more.
        self.forget_requests(None)?;
        Ok(())
    }

    /// Removes the record of a reply waiting for MCP servers to be signed in to, once it's no longer waiting.
    fn forget_reply_waiting(&self) -> anyhow::Result<()> {
        self.forget_waiting(Some(mcp::REPLY))
    }

    /// Removes the record of the session's call `call`, or every call of it, waiting for MCP servers to be signed in to.
    fn forget_waiting(&self, call: Option<&str>) -> anyhow::Result<()> {
        let doc = self.store.get(&DocId::Mcp)?;
        let id = &self.id;
        let waiting = doc.read(|d| {
            fools_bar_protocol::mcp::Servers::read(d).is_ok_and(|s| {
                s.servers.iter().any(|server| {
                    server
                        .waiting
                        .iter()
                        .any(|w| &w.session == id && call.is_none_or(|c| w.call == c))
                })
            })
        });
        if waiting {
            doc.change(|tx| fools_bar_protocol::mcp::remove_waiting(tx, None, id, call))?;
        }
        Ok(())
    }

    /// Removes what the session's call `call`, or every call of it, asked the user, so a call that's done or stopped isn't left asking.
    fn forget_requests(&self, call: Option<&str>) -> anyhow::Result<()> {
        self.forget_waiting(call)?;
        let doc = self.store.get(&DocId::Grants)?;
        let id = &self.id;
        let asked = doc.read(|d| {
            grants::Grants::read(d).is_ok_and(|g| {
                g.requests
                    .iter()
                    .any(|r| &r.session == id && call.is_none_or(|c| r.call == c))
            })
        });
        if asked {
            doc.change(|tx| grants::remove_requests(tx, id, call))?;
        }
        Ok(())
    }

    /// The tool `call` asks for, if it's one of the agent's, or why the call can't be run.
    fn tool(&self, agent: &Agent<'_>, call: &ToolCall) -> Result<Callable, String> {
        if let Some(tool) = agent.mcp.iter().find(|t| t.name == call.name) {
            return Ok(Callable::Mcp(tool.clone()));
        }
        match tools::get(&call.name) {
            Some(tool) if agent.template.tools.contains(&call.name) => Ok(Callable::Builtin(tool)),
            Some(_) => Err(format!("{} isn't one of your tools", call.name)),
            None if fools_bar_tools::details::mcp_name(&call.name).is_some() => {
                Err(format!("{} isn't one of your tools", call.name))
            }
            None => Err(format!("there's no tool named {}", call.name)),
        }
    }

    /// Records the server seeing the user's messages it hasn't yet, returning whether there were any.
    ///
    /// The time zone the last of them was sent from, if its client said, is recorded in the index as the one the user was last seen in.
    ///
    /// The user's reactions are stamped too, as agents are told when each was added, though they don't count, as a reaction asks for no reply.
    fn stamp_received(&self, doc: &Entry, agent: &Author) -> anyhow::Result<bool> {
        let unreceived = doc.read(|doc| schema::unreceived(doc, agent));
        let reacted = doc.read(schema::has_unstamped_reactions);
        // The last zone a client said among them is where the user is now, as far as any session knows.
        let time_zone = if unreceived.is_empty() {
            None
        } else {
            doc.read(Session::read)?
                .messages
                .into_iter()
                .filter(|m| unreceived.contains(&m.id))
                .filter_map(|m| m.metadata.time_zone.as_deref().and_then(known_zone))
                .next_back()
        };
        if let Some(zone) = time_zone {
            self.index
                .change(|tx| schema::set_user_time_zone(tx, &zone))?;
        }
        if !unreceived.is_empty() || reacted {
            let now = self.config.clock.now_ms();
            doc.change(|tx| {
                for id in &unreceived {
                    schema::set_received(tx, id, now);
                }
                schema::stamp_reactions(tx, now);
            })?;
        }
        Ok(!unreceived.is_empty() || reacted)
    }

    /// Tells the session's agents how each of its repositories stands, where that has changed since they were last told, returning whether there was anything to tell.
    ///
    /// Each notice is posted in the same change that records it was, decided from the document as that change finds it, so none is posted twice, and one added again is noticed afresh.
    fn notice_repositories(&self, doc: &Entry) -> anyhow::Result<bool> {
        let now = self.config.clock.now_ms();
        doc.change(|tx| {
            let changed: Vec<_> = Session::read(&*tx)
                .map(|s| s.repositories)
                .unwrap_or_default()
                .into_iter()
                .filter(|r| r.needs_notice())
                .collect();
            for repository in &changed {
                schema::push_informing_notice(
                    tx,
                    &schema::new_message_id(),
                    repositories::NOTICE_SOURCE,
                    &repositories::notice(repository),
                    now,
                );
                schema::set_repository_noticed(tx, &repository.name, repository.current_state());
            }
            !changed.is_empty()
        })
    }

    /// Delivers each of the session's reminders that has fallen due, as a notice addressed to the agent that set it, returning whether there were any.
    ///
    /// Each notice is posted in the same change that records the reminder was delivered, decided from the document as that change finds it, so none is delivered twice.
    ///
    /// `session` is the document as last read, which tells whether there's anything to do without reading it again.
    fn deliver_reminders(&self, doc: &Entry, session: &Session) -> anyhow::Result<bool> {
        let now = self.config.clock.now_ms();
        let any_due = session
            .reminders
            .iter()
            .any(|r| r.delivered.is_none() && r.due <= now);
        if !any_due {
            return Ok(false);
        }
        doc.change(|tx| {
            let due: Vec<Reminder> = Session::read(&*tx)
                .map(|s| s.reminders)
                .unwrap_or_default()
                .into_iter()
                .filter(|r| r.delivered.is_none() && r.due <= now)
                .collect();
            for reminder in &due {
                tracing::info!(
                    "session {}: delivering {}'s reminder {}",
                    self.id,
                    reminder.agent,
                    reminder.id
                );
                let id = schema::new_message_id();
                schema::push_message(
                    tx,
                    &id,
                    &Author::System(REMINDER_SOURCE.to_owned()),
                    &reminder_notice(reminder),
                    MessageStatus::Complete,
                    now,
                );
                schema::set_recipient(tx, &id, &Author::Agent(reminder.agent.clone()));
                schema::set_reminder_delivered(tx, &reminder.id, &id);
            }
            !due.is_empty()
        })
    }

    /// Whether the user has archived the session.
    fn archived(&self) -> bool {
        self.index.read(|doc| schema::is_archived(doc, &self.id))
    }

    /// Whether what the session is doing should be cut off: the user has stopped it, and the server hasn't acted on that yet, or archived it.
    ///
    /// Archiving wakes the document's subscribers, so a task waiting on changes to the document sees it.
    fn held(&self, doc: &Entry) -> bool {
        doc.read(schema::unhandled_stop) || self.archived()
    }

    fn set_status(&self, status: SessionStatus) -> anyhow::Result<()> {
        self.index
            .change(|tx| schema::set_session_status(tx, &self.id, status))
    }
}

/// Whether the session has something cut off left to finish off, as [`SessionTask::finish_stopped`] does: a reply or result still streaming, or calls of a finished reply without results.
fn unfinished(session: &Session) -> bool {
    session.messages.iter().any(|m| {
        m.author != Author::User
            && (m.status == MessageStatus::Streaming
                || (m.status == MessageStatus::Complete
                    && m.result.is_none()
                    && m.calls.iter().any(|c| session.result(&c.id).is_none())))
    })
}

/// Waits until the session should give `slot` up while a tool that started `running` runs, as [`Slot::until_wanted`] decides, or forever if the session holds none.
async fn until_wanted(slot: &Option<Held<'_>>, running: tokio::time::Instant) {
    match slot {
        Some(held) => held.slot.until_wanted(running).await,
        None => std::future::pending().await,
    }
}

/// When the next of the session's reminders is due, in milliseconds since the Unix epoch, if it has any left to deliver.
fn next_due(session: &Session) -> Option<i64> {
    session
        .reminders
        .iter()
        .filter(|r| r.delivered.is_none())
        .map(|r| r.due)
        .min()
}

/// Waits until `clock` reaches `due`, or forever if there's nothing due.
///
/// It looks at the clock at least once a minute, so a clock set forward, or the machine waking from sleep, delivers a reminder within a minute of it falling due rather than after however long was left.
async fn until_due(clock: &dyn Clock, due: Option<i64>) {
    const MOST: Duration = Duration::from_secs(60);
    let Some(due) = due else {
        return std::future::pending().await;
    };
    loop {
        let left = due - clock.now_ms();
        if left <= 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(left as u64).min(MOST)).await;
    }
}

/// The part of the server that posts reminders once they're due.
pub(crate) const REMINDER_SOURCE: &str = "scheduler";

/// The notice delivering `reminder`, which says when it was set and for when, as the notice's own time is when it was delivered.
fn reminder_notice(reminder: &Reminder) -> String {
    let due = utc(reminder.due);
    let due = match reminder
        .time_zone
        .as_deref()
        .and_then(|zone| local(reminder.due, zone))
    {
        Some(local) => format!("{due} ({local})"),
        None => due,
    };
    format!(
        "The reminder you set at {} for {due} is due:\n\n{}",
        utc(reminder.created),
        reminder.note
    )
}

/// How many times in a row the model's server may refuse a reply with the same status before it's given up on, which with the [backoff] between tries takes about half a minute, so a moment's trouble isn't taken for a refusal.
const REFUSALS: usize = 6;

/// The part of the server that posts the notice saying a reply was given up on.
const FAILURE_SOURCE: &str = "failure";

/// How much of what the model's server said a notice holds, in bytes, since an error can quote much of the request.
const SHORTENED: usize = 500;

/// `text` cut to about [`SHORTENED`] bytes, on a character boundary, marked where it was cut.
fn shorten(text: &str) -> String {
    if text.len() <= SHORTENED {
        return text.to_owned();
    }
    let end = text.floor_char_boundary(SHORTENED);
    format!("{}… ({} more bytes)", &text[..end], text.len() - end)
}

/// The id of the user's last message, if they've written.
fn last_from_user(session: &Session) -> Option<String> {
    session
        .messages
        .iter()
        .rfind(|m| m.author == Author::User)
        .map(|m| m.id.clone())
}

/// Whether the session has given up on a reply since the user last wrote, holding it until they write again.
fn gave_up(session: &Session) -> bool {
    since_user(session).iter().any(is_failure_notice)
}

/// What a call of `reply` whose arguments aren't valid JSON is answered with, saying they were cut off if the reply stopped at the model's token limit, as one writing a long call can.
fn invalid_arguments(session: &Session, reply: &str) -> String {
    let cut_off = session
        .messages
        .iter()
        .find(|m| m.id == reply)
        .is_some_and(|m| m.metadata.report.finish_reason.as_deref() == Some("length"));
    if cut_off {
        "the reply reached the model's token limit while writing this call, so its arguments were cut off and it wasn't run; make the call again with less in it, such as by splitting a long file into several writes".to_owned()
    } else {
        "the arguments aren't valid JSON, so this wasn't run".to_owned()
    }
}

/// `call` as a model is handed it back: arguments that aren't valid JSON, such as ones cut off partway, are handed back as an empty object, since APIs refuse a request holding a call whose arguments they can't parse, and the call's result says why it wasn't run.
fn handed_back(call: &ToolCall) -> ToolCall {
    let arguments = call.arguments.trim();
    if !arguments.is_empty() && serde_json::from_str::<serde_json::Value>(arguments).is_ok() {
        return call.clone();
    }
    ToolCall {
        arguments: "{}".to_owned(),
        ..call.clone()
    }
}

/// What a tool cut off by the user stopping the session is answered with.
const STOPPED_RUNNING: &str =
    "the user stopped the session while this was running, so it was cut off";

/// What a call that hadn't run when the user stopped the session is answered with.
const STOPPED_BEFORE: &str = "the user stopped the session before this ran, so it wasn't run";

/// The part of the server that tells an agent, in the conversation it's handed, where the user stopped it.
const STOP_SOURCE: &str = "stop";

/// What an agent is told in place of the user's stop, which has no text of its own.
const STOP_NOTICE: &str = "The user stopped the session here, cutting off whatever you were doing.";

/// The part of the server that tells an agent, in the conversation it's handed, where the user asked it to continue.
const CONTINUE_SOURCE: &str = "continue";

/// What an agent is told in place of the user asking it to continue right after its own message, which has no text of its own.
const CONTINUE_NOTICE: &str = "The user asked you to continue from here without writing anything, so carry on with what you were doing, without waiting for an answer to anything you've asked them.";

/// How many messages from other sessions a session answers in a row, with nothing from the user between them, before it stops and waits for the user, so two sessions can't keep each other replying forever.
const LIMIT: usize = 10;

/// The part of the server that posts the notice saying a session has stopped at the [`LIMIT`].
const LIMIT_SOURCE: &str = crate::provider::MESSAGING;

/// The other sessions whose messages `agent` is to answer: those it can see from their agents since its last reply.
fn answering(session: &Session, agent: &Author) -> Vec<SessionId> {
    let start = session
        .messages
        .iter()
        // Its tools' results are written as its own, but aren't replies.
        .rposition(|m| {
            &m.author == agent && m.status == MessageStatus::Complete && m.result.is_none()
        })
        .map_or(0, |at| at + 1);
    let mut sessions: Vec<SessionId> = session.messages[start..]
        .iter()
        .filter(|m| m.visible_to(agent))
        .filter_map(|m| m.author.session().map(|(session, _)| session))
        .collect();
    sessions.sort();
    sessions.dedup();
    sessions
}

/// The messages since the user last wrote in the session, or all of them if the user never has.
fn since_user(session: &Session) -> &[Message] {
    let start = session
        .messages
        .iter()
        .rposition(|m| m.author == Author::User)
        .map_or(0, |at| at + 1);
    &session.messages[start..]
}

fn is_failure_notice(message: &Message) -> bool {
    matches!(&message.author, Author::System(source) if source == FAILURE_SOURCE)
}

fn is_limit_notice(message: &Message) -> bool {
    matches!(&message.author, Author::System(source) if source == LIMIT_SOURCE)
}

/// Whether `agent` would be answering a message from another session past the [`LIMIT`].
///
/// Only a reply to such a message is held back: one carrying on after its tools' results isn't, even if a message from another session arrived while they ran, so a session can answer at most one more such message per run of tools.
///
/// The notice posted on reaching the limit is a message needing a reply like any other, so it's this that keeps the session from answering it, until the user writes.
fn over_limit(session: &Session, agent: &Author) -> bool {
    let messages = since_user(session);
    let theirs = messages
        .iter()
        .filter(|m| m.visible_to(agent) && &m.author != agent && !m.informs && !is_limit_notice(m));
    let answering_another_session = theirs
        .clone()
        .next_back()
        .is_some_and(|m| m.author.session().is_some());
    answering_another_session && theirs.filter(|m| m.author.session().is_some()).count() > LIMIT
}

/// Whether the session has said since the user last wrote that it's stopped at the [`LIMIT`].
fn limit_noticed(session: &Session) -> bool {
    since_user(session).iter().any(is_limit_notice)
}

/// What the server takes a provider to still have cached of an agent's conversation, which decides where [reactions](reaction_part) are handed over.
///
/// A reaction is best handed over right after the message it's on, where it reads most plainly, but putting it there once that message has been handed over would change a prompt the provider has cached, and have it process everything after again.
/// So one added since is handed over at the end instead, as a notice of when it was added, which leaves what came before as it was.
///
/// Every request carries on from the one before, so a message's place is first cached by the first reply of the agent after it, and a reaction added before that reply was started is handed over in place, as it was in that reply's prompt.
/// Once a provider has dropped its cache, though, nothing is lost by putting every reaction in place, so `since` is when the prompt it now has cached was first processed from scratch, and every reaction added before then is handed over in place too.
/// The server doesn't track that yet, so it takes every cache to last for ever.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Cache {
    /// When the provider last processed the agent's prompt from scratch, in milliseconds since the Unix epoch.
    pub since: i64,
}

/// The conversation to hand a provider, as `agent` sees it: every message it can see but interrupted replies, notices of replies [given up on](SessionTask::give_up) and `excluding`, with consecutive messages handed over as the same role joined.
///
/// A notice of a reply given up on is for the user: what the model's server said is no use to the model, and being told the session stopped trying leads it to think it can't carry on.
///
/// Replies are handed back without their reasoning, as reasoning models expect, and no agent is handed another's.
/// Their calls are [handed back](handed_back) with arguments that will parse.
/// Each finished result of a reply's tool calls follows the reply directly, in the order of the calls, since APIs expect them there, even if other messages were posted while the tools ran.
///
/// A message from another session is followed by a note saying how to answer it, since the agent's reply stays in this session.
///
/// Others' reactions to the messages it sees are handed over as notices, each after the message it's on or at the time it was added, as [`Cache`] decides.
fn conversation(
    session: &Session,
    replying: &Agent<'_>,
    excluding: Option<&str>,
    cache: &Cache,
) -> Vec<Turn> {
    let agent = &replying.author;
    let can_send = replying.template.tools.iter().any(|t| t == "send_message");
    let results: HashMap<&str, &Message> = session
        .messages
        .iter()
        .filter(|m| m.visible_to(agent) && m.status != MessageStatus::Streaming)
        .filter_map(|m| Some((m.result.as_ref()?.call.as_str(), m)))
        .collect();
    let mut turns: Vec<Turn> = Vec::new();
    let messages: Vec<&Message> = session
        .messages
        .iter()
        .filter(|m| {
            m.status != MessageStatus::Interrupted
                && m.result.is_none()
                && !is_failure_notice(m)
                && Some(m.id.as_str()) != excluding
                && m.visible_to(agent)
        })
        .collect();
    // Each reaction others added to a message the agent sees goes either right after that message, or after the agent's reply that first cached the message's place, at the time it was added.
    let mut later: Vec<(usize, &Message, &Reaction)> = Vec::new();
    let mut in_place: HashMap<&str, Vec<&Reaction>> = HashMap::new();
    for (at, m) in messages.iter().enumerate() {
        let cached = messages[at + 1..]
            .iter()
            .position(|later| &later.author == agent)
            .map(|n| at + 1 + n);
        for reaction in m.reactions.iter().filter(|r| &r.by != agent) {
            match cached {
                Some(cached) if reaction.sent() >= messages[cached].created.max(cache.since) => {
                    later.push((cached, m, reaction));
                }
                _ => in_place.entry(m.id.as_str()).or_default().push(reaction),
            }
        }
    }
    later.sort_by_key(|(_, _, r)| r.sent());
    for (at, m) in messages.iter().enumerate() {
        // Before the first message at or after its time, so a message added later at the same moment doesn't come before it, which would change a prompt already handed over.
        let (due, rest): (Vec<_>, Vec<_>) = later
            .into_iter()
            .partition(|(cached, _, r)| at > *cached && m.sent() >= r.sent());
        later = rest;
        for (_, on, reaction) in due {
            push_part(
                &mut turns,
                Role::User,
                reaction_part(on, reaction, agent),
                &[],
            );
        }
        let role = if &m.author == agent {
            Role::Assistant
        } else {
            Role::User
        };
        let notice = |source: &str, text: &str| Part {
            author: Author::System(source.to_owned()),
            text: text.to_owned(),
            time: m.sent(),
            time_zone: None,
            note: None,
        };
        let part = if m.stop {
            notice(STOP_SOURCE, STOP_NOTICE)
        } else if m.continues {
            // Only needed where the agent would otherwise be handed nothing after its own message.
            if turns.last().is_some_and(|t| t.role == Role::User) {
                continue;
            }
            notice(CONTINUE_SOURCE, CONTINUE_NOTICE)
        } else {
            Part {
                author: m.author.clone(),
                text: m.text.clone(),
                time: m.sent(),
                time_zone: m.metadata.time_zone.clone(),
                note: m
                    .author
                    .session()
                    .map(|(session, agent)| answering_note(&session, agent, can_send)),
            }
        };
        push_part(&mut turns, role, part, &m.calls);
        for call in &m.calls {
            let Some(message) = results.get(call.id.as_str()) else {
                continue;
            };
            let result = message.result.as_ref().expect("only results are listed");
            turns.push(Turn {
                role: Role::User,
                parts: vec![Part {
                    author: message.author.clone(),
                    text: tools::for_model(
                        result,
                        message.status,
                        message.metadata.finished.map(|f| (message.created, f)),
                    ),
                    time: message.sent(),
                    time_zone: None,
                    note: None,
                }],
                calls: Vec::new(),
                result_of: Some(call.id.clone()),
            });
        }
        for reaction in in_place.remove(m.id.as_str()).unwrap_or_default() {
            push_part(
                &mut turns,
                Role::User,
                reaction_part(m, reaction, agent),
                &[],
            );
        }
    }
    for (_, on, reaction) in later {
        push_part(
            &mut turns,
            Role::User,
            reaction_part(on, reaction, agent),
            &[],
        );
    }
    turns
}

/// Adds `part` to the conversation, joining it to the last turn if that's of the same role and not a tool's result.
fn push_part(turns: &mut Vec<Turn>, role: Role, part: Part, calls: &[ToolCall]) {
    match turns.last_mut() {
        Some(turn) if turn.role == role && turn.result_of.is_none() => {
            turn.parts.push(part);
            turn.calls.extend(calls.iter().map(handed_back));
        }
        _ => turns.push(Turn {
            role,
            parts: vec![part],
            calls: calls.iter().map(handed_back).collect(),
            result_of: None,
        }),
    }
}

/// The part of the server that tells agents of reactions.
const REACTIONS_SOURCE: &str = "reactions";

/// How long a quote of the message a reaction is on can get.
const REACTION_QUOTE: usize = 60;

/// The notice telling `agent` of `reaction` on `on`, which quotes the start of the message so it reads the same wherever it's handed over.
fn reaction_part(on: &Message, reaction: &Reaction, agent: &Author) -> Part {
    let by = match &reaction.by {
        Author::User => "The user".to_owned(),
        Author::Agent(name) => format!("Agent {name}"),
        Author::System(_) => "The server".to_owned(),
    };
    let whose = match &on.author {
        author if author == agent => "your message".to_owned(),
        Author::User => "the user's message".to_owned(),
        Author::Agent(name) => format!("{name}'s message"),
        Author::System(_) => "the server's notice".to_owned(),
    };
    Part {
        author: Author::System(REACTIONS_SOURCE.to_owned()),
        text: format!(
            "{by} reacted {} to {whose} starting \"{}\".",
            reaction.emoji,
            excerpt(&on.text, REACTION_QUOTE)
        ),
        time: reaction.sent(),
        time_zone: None,
        note: None,
    }
}

/// The start of `text`'s first line with anything in it, cut to `most` characters with `…` after.
pub(crate) fn excerpt(text: &str, most: usize) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or_default();
    if line.chars().count() <= most {
        return line.to_owned();
    }
    let cut: String = line.chars().take(most).collect();
    format!("{}…", cut.trim_end())
}

/// The note following a message from `agent` in `session`, reminding the agent replying that its reply won't reach them.
fn answering_note(session: &SessionId, agent: &str, can_send: bool) -> String {
    if can_send {
        format!(
            "That message came from another session, so your reply here won't reach it. \
            To answer it, call send_message with session {session} and agent {agent}."
        )
    } else {
        "That message came from another session, so your reply here won't reach it, and you have no tool to answer it with.".to_owned()
    }
}
