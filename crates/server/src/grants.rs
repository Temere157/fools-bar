//! Applying the user's [grants](fools_bar_protocol::grants) to what tools do: a tool asks before acting on a resource, and waits for the user when nothing decides it.
//!
//! A call waiting on the user records a request in the grants document and tells its session, which gives up its provider's slot and shows that it needs the user, then waits for the answer or a grant that decides it.
//! A call run again after a crash finds its request under the same id, with any answer the user gave meanwhile.

use fools_bar_protocol::DocId;
use fools_bar_protocol::grants::{self, Effect, Grants, Request, Resource};
use tokio::sync::watch;

use crate::tools::Context;

/// Waits until the user lets the calling agent take `action` on `host`, returning why not if they don't.
pub async fn ensure(cx: &Context<'_>, action: &str, host: &str) -> Result<(), String> {
    ensure_resource(cx, action, &Resource::host(host)).await
}

/// Waits until the user lets the calling agent take `action` on `resource`, which names exactly one thing, returning why not if they don't.
pub async fn ensure_resource(
    cx: &Context<'_>,
    action: &str,
    resource: &Resource,
) -> Result<(), String> {
    ensure_resources(cx, action, std::slice::from_ref(resource), None)
        .await?
        .remove(0)
}

/// Waits until the user has decided whether the calling agent can take `action` on each of `hosts`, asking about every one nothing decides at once, and returns the outcome for each, in order.
///
/// `reason` is what the agent said it needs them for, shown to the user with the requests.
pub async fn ensure_all(
    cx: &Context<'_>,
    action: &str,
    hosts: &[String],
    reason: Option<&str>,
) -> Result<Vec<Result<(), String>>, String> {
    let resources: Vec<Resource> = hosts.iter().map(|h| Resource::host(h)).collect();
    ensure_resources(cx, action, &resources, reason).await
}

/// [`ensure_all`] for resources of any kind, each naming exactly one thing.
async fn ensure_resources(
    cx: &Context<'_>,
    action: &str,
    resources: &[Resource],
    reason: Option<&str>,
) -> Result<Vec<Result<(), String>>, String> {
    let doc = cx
        .store
        .get(&DocId::Grants)
        .map_err(|e| format!("couldn't read the grants: {e:#}"))?;
    let mut changed = doc.subscribe();
    let mut outcomes: Vec<Option<Result<(), String>>> = vec![None; resources.len()];
    let mut waiting: Option<Waiting<'_>> = None;
    // The requests this call wrote, so one removed by anything else, such as its session being deleted, isn't written again.
    let mut asked: Vec<String> = Vec::new();
    loop {
        changed.borrow_and_update();
        let read = doc
            .read(Grants::read)
            .map_err(|e| format!("couldn't read the grants: {e}"))?;
        let mut asking = Vec::new();
        let mut settled = Vec::new();
        for (resource, outcome) in resources.iter().zip(&mut outcomes) {
            if outcome.is_some() {
                continue;
            }
            let Some(target) = resource.target() else {
                *outcome = Some(Err(format!("can't ask about {resource}")));
                continue;
            };
            let what = grants::asking(action, resource);
            let id = grants::request_id(cx.session, cx.call, resource);
            let request = read.request(&id);
            let effect = match request {
                Some(request) => read.settles(request),
                None => read.decide(cx.session, cx.template, action, target).effect,
            };
            let answered = request.is_some_and(|r| r.answer.is_some());
            if request.is_none() && asked.contains(&id) {
                *outcome = Some(Err(format!("the request to {what} was withdrawn")));
                continue;
            }
            *outcome = match effect {
                Effect::Allow => Some(Ok(())),
                Effect::Deny if answered => {
                    Some(Err(format!("the user declined to let you {what}")))
                }
                Effect::Deny => Some(Err(format!("the user doesn't allow agents to {what}"))),
                Effect::Ask => None,
            };
            match (outcome.is_some(), request) {
                // An answer is kept until the call finishes, so a redirect back to the same host finds it rather than asking again; one a grant settled needs no keeping, as the grant still settles it.
                (true, Some(request)) if request.answer.is_none() => settled.push(id),
                (false, None) => asking.push(Request {
                    id,
                    session: cx.session.clone(),
                    agent: cx.agent.label().to_owned(),
                    template: cx.template.to_owned(),
                    call: cx.call.to_owned(),
                    resource: resource.clone(),
                    action: action.to_owned(),
                    reason: reason.map(str::to_owned),
                    created: cx.clock.now_ms(),
                    answer: None,
                }),
                _ => {}
            }
        }
        if !settled.is_empty() || !asking.is_empty() {
            doc.change(|tx| {
                for id in &settled {
                    grants::remove_request(tx, id);
                }
                for request in &asking {
                    tracing::info!("session {}: asking to {}", cx.session, request.asking());
                    grants::add_request(tx, request);
                }
            })
            .map_err(|e| format!("couldn't ask the user: {e:#}"))?;
            asked.extend(asking.into_iter().map(|r| r.id));
        }
        if outcomes.iter().all(Option::is_some) {
            return Ok(outcomes.into_iter().flatten().collect());
        }
        waiting.get_or_insert_with(|| Waiting::start(cx.waiting));
        if changed.changed().await.is_err() {
            return Err("the server is shutting down".to_owned());
        }
    }
}

/// Tells the session its call is waiting on the user until it's dropped.
struct Waiting<'a>(&'a watch::Sender<bool>);

impl<'a> Waiting<'a> {
    fn start(sender: &'a watch::Sender<bool>) -> Self {
        sender.send_replace(true);
        Self(sender)
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.send_replace(false);
    }
}
