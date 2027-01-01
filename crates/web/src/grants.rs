//! What the user lets agents do: the cards answering requests waiting on them, and the pages listing their grants to take them back.

use fools_bar_protocol::SessionId;
use fools_bar_protocol::grants::{
    self, Choice, Effect, FETCH, Grant, Grants, Reach, Request, Resource, Scope,
};
use fools_bar_protocol::schema::{DEFAULT_AGENT, Session};
use leptos::prelude::*;

use crate::Client;
use crate::mcp::SignInCard;

/// The template the session's agent is an instance of.
pub fn template_of(session: &Session) -> String {
    session
        .agents
        .first()
        .map_or_else(|| DEFAULT_AGENT.to_owned(), |a| a.template.clone())
}

/// How the user names a template: by its display name if it has one.
fn template_label(client: Client, name: &str) -> String {
    client
        .catalogue()
        .get(name)
        .map_or_else(|| name.to_owned(), |info| info.label().to_owned())
}

/// How a scope is named in the lists of grants.
fn scope_heading(client: Client, scope: &Scope) -> String {
    match scope {
        Scope::Session(_) => "This session".to_owned(),
        Scope::Template(name) => format!("For every {} agent", template_label(client, name)),
        Scope::Global => "Everywhere".to_owned(),
    }
}

/// How an effect is named on a grant.
fn effect_label(effect: Effect) -> &'static str {
    match effect {
        Effect::Allow => "allowed",
        Effect::Ask => "ask",
        Effect::Deny => "denied",
    }
}

/// A card asking the user about `requests`, all for the same action on the same resource, with a button for each way of answering.
///
/// Its choices are worked out afresh from the grants as they change, so widening a grant is offered while there's one to widen.
/// In the list of every request, `inbox` names the sessions asking and links to them through `on_open`.
#[component]
pub fn RequestCard(
    requests: Vec<Request>,
    #[prop(optional)] inbox: bool,
    #[prop(optional)] on_open: Option<Callback<SessionId>>,
) -> impl IntoView {
    let client = expect_context::<Client>();
    let first = requests[0].clone();
    // An answer for just this once covers just the call asking, which for one asking ahead is none of the fetches it asks for.
    let once = requests.iter().all(|r| r.reason.is_none());
    let reach = RwSignal::new(Reach::Session);
    let choices = Memo::new({
        let first = first.clone();
        move |_| client.grants().choices(&first)
    });
    let agents = {
        let mut agents: Vec<&str> = requests.iter().map(|r| r.agent.as_str()).collect();
        agents.dedup();
        agents.join(", ")
    };
    let sessions: Vec<SessionId> = {
        let mut sessions: Vec<SessionId> = requests.iter().map(|r| r.session.clone()).collect();
        sessions.sort();
        sessions.dedup();
        sessions
    };
    let several = sessions.len() > 1;
    let reasons: Vec<String> = {
        let mut reasons: Vec<String> = requests.iter().filter_map(|r| r.reason.clone()).collect();
        reasons.dedup();
        reasons
    };
    let template = {
        let mut templates: Vec<&str> = requests.iter().map(|r| r.template.as_str()).collect();
        templates.dedup();
        match templates.as_slice() {
            [one] => format!("for every {} agent", template_label(client, one)),
            _ => "for every agent like theirs".to_owned(),
        }
    };
    let reach_label = move |r: Reach| match r {
        Reach::Once => "just this once".to_owned(),
        Reach::Session if several => "in each of these sessions".to_owned(),
        Reach::Session => "in this session".to_owned(),
        Reach::Template => template.clone(),
        Reach::Global => "everywhere".to_owned(),
    };
    let answer = {
        let requests = requests.clone();
        move |choice: Choice, effect: Effect| {
            let requests = requests.clone();
            let reach = reach.get_untracked();
            client.edit_grants(move |tx, now| {
                grants::answer_all(tx, &requests, &choice, effect, reach, now);
            });
        }
    };
    let session_links = inbox.then(|| {
        let index = client.index();
        let links = sessions
            .iter()
            .map(|id| {
                let id = id.clone();
                let title = index.title(&id);
                let href = crate::route::href(&id);
                view! {
                    <li>
                        <a href=href on:click=move |ev: leptos::ev::MouseEvent| {
                            if let Some(open) = on_open && crate::route::plain_click(&ev) {
                                ev.prevent_default();
                                open.run(id.clone());
                            }
                        }>{title}</a>
                    </li>
                }
            })
            .collect_view();
        view! { <ul class="asking-sessions">{links}</ul> }
    });
    let asking = first.asking();
    let what = match &first.resource {
        Resource::McpTool {
            server,
            tool: Some(tool),
        } => view! {
            " wants to call " <code>{tool.clone()}</code> " on " <code>{server.clone()}</code>
        }
        .into_any(),
        resource => view! {
            {format!(" wants to {} from ", first.action)} <code>{resource.label()}</code>
        }
        .into_any(),
    };
    view! {
        <div class="request" role="group" aria-label=format!("Request to {asking}")>
            <p class="asking">
                <strong>{agents}</strong>
                {what}
            </p>
            {reasons.into_iter().map(|r| view! { <p class="reason">{r}</p> }).collect_view()}
            {session_links}
            <label class="reach">
                "Answer "
                <select
                    prop:value=move || reach.get().word()
                    on:change=move |ev| {
                        if let Some(r) = Reach::from_word(&event_target_value(&ev)) {
                            reach.set(r);
                        }
                    }
                >
                    {Reach::ALL
                        .into_iter()
                        .filter(|r| once || *r != Reach::Once)
                        .map(|r| view! { <option value=r.word() selected=r == Reach::Session>{reach_label(r)}</option> })
                        .collect_view()}
                </select>
            </label>
            <ul class="choices">
                {move || {
                    choices
                        .get()
                        .into_iter()
                        .map(|choice| {
                            let answer = answer.clone();
                            match &choice {
                                Choice::New(resource) => {
                                    let label = resource.label();
                                    let (allow, deny) = (choice.clone(), choice);
                                    let answer_deny = answer.clone();
                                    view! {
                                        <li>
                                            <span class="choice">{label}</span>
                                            <button type="button" class="allow" on:click=move |_| answer(allow.clone(), Effect::Allow)>"Allow"</button>
                                            <button type="button" class="deny" on:click=move |_| answer_deny(deny.clone(), Effect::Deny)>"Deny"</button>
                                        </li>
                                    }
                                    .into_any()
                                }
                                Choice::Expand { grant, .. } => {
                                    let label = choice.label(|name| template_label(client, name));
                                    let effect = grant.effect;
                                    let verb = match effect {
                                        Effect::Deny => "Widen and deny",
                                        _ => "Widen and allow",
                                    };
                                    view! {
                                        <li class="expand">
                                            <span class="choice">{label}</span>
                                            <button type="button" on:click=move |_| answer(choice.clone(), effect)>{verb}</button>
                                        </li>
                                    }
                                    .into_any()
                                }
                            }
                        })
                        .collect_view()
                }}
            </ul>
        </div>
    }
}

/// The requests of `session` still waiting on the user, each answered on a card of its own, after a card for each MCP server its calls wait to be signed in to.
#[component]
pub fn WaitingRequests(session: SessionId) -> impl IntoView {
    let client = expect_context::<Client>();
    let waiting = Memo::new({
        let session = session.clone();
        move |_| {
            client
                .grants()
                .waiting_in(&session)
                .into_iter()
                .cloned()
                .collect::<Vec<_>>()
        }
    });
    let signing_in = Memo::new({
        let session = session.clone();
        move |_| {
            client
                .mcp()
                .waiting_in(&session)
                .into_iter()
                .map(|s| s.name.clone())
                .collect::<Vec<_>>()
        }
    });
    view! {
        <Show when=move || waiting.with(|w| !w.is_empty()) || signing_in.with(|s| !s.is_empty())>
            <div class="waiting-requests">
                <For
                    each=move || signing_in.get()
                    key=|name: &String| name.clone()
                    children={
                        let session = session.clone();
                        move |server: String| view! { <SignInCard server session=session.clone()/> }
                    }
                />
                <For
                    each=move || waiting.get()
                    key={|r: &Request| r.id.clone()}
                    children=move |request: Request| {
                        let requests = vec![request];
                        view! { <RequestCard requests/> }
                    }
                />
            </div>
        </Show>
    }
}

/// Every request waiting on the user, those asking for the same thing together, so one answer can settle them all, after a card for each MCP server calls wait to be signed in to.
#[component]
pub fn RequestsView(
    #[prop(optional, into)] on_back: Option<Callback<()>>,
    #[prop(optional, into)] on_open: Option<Callback<SessionId>>,
) -> impl IntoView {
    let client = expect_context::<Client>();
    let groups = Memo::new(move |_| client.grants().groups());
    let signing_in = Memo::new(move |_| {
        client
            .mcp()
            .needing_user()
            .into_iter()
            .map(|s| s.name.clone())
            .collect::<Vec<_>>()
    });
    view! {
        <section class="page requests">
            <header>
                {on_back.map(|back| view! {
                    <button type="button" class="back" aria-label="Back to sessions" on:click=move |_| back.run(())>"‹"</button>
                })}
                <h2>"Requests"</h2>
            </header>
            <div class="page-body">
                <Show
                    when=move || groups.with(|g| !g.is_empty()) || signing_in.with(|s| !s.is_empty())
                    fallback=|| view! { <p class="placeholder">"Nothing is waiting on you."</p> }
                >
                    <For
                        each=move || signing_in.get()
                        key=|name: &String| name.clone()
                        children=move |server: String| view! { <SignInCard server/> }
                    />
                    <For
                        each=move || groups.get()
                        key={|g: &grants::Group| g.requests.iter().map(|r| r.id.clone()).collect::<Vec<_>>()}
                        children=move |group: grants::Group| {
                            let requests = group.requests;
                            match on_open {
                                Some(on_open) => view! { <RequestCard requests inbox=true on_open/> }.into_any(),
                                None => view! { <RequestCard requests inbox=true/> }.into_any(),
                            }
                        }
                    />
                </Show>
            </div>
        </section>
    }
}

/// One grant in a list, with a button to take it back.
fn grant_row(client: Client, grant: Grant) -> impl IntoView {
    let id = grant.id.clone();
    let effect = grant.effect;
    view! {
        <li class="grant">
            <span class=format!("effect {effect}")>{effect_label(effect)}</span>
            " "
            <span class="action">{grant.action.clone()}</span>
            " "
            <code>{grant.resource.label()}</code>
            <button
                type="button"
                class="remove"
                aria-label=format!("Remove the rule for {}", grant.resource.label())
                on:click=move |_| {
                    let id = id.clone();
                    client.edit_grants(move |tx, _| grants::remove_grant(tx, &id));
                }
            >
                "Remove"
            </button>
        </li>
    }
}

/// The grants holding in every session, and in every session of each agent, to look over and take back.
#[component]
pub fn GrantsView(#[prop(optional, into)] on_back: Option<Callback<()>>) -> impl IntoView {
    let client = expect_context::<Client>();
    let sections = Memo::new(move |_| {
        let grants = client.grants();
        let mut sections: Vec<(Scope, Vec<Grant>)> = Vec::new();
        for grant in grants.wide() {
            match sections.iter_mut().find(|(scope, _)| *scope == grant.scope) {
                Some((_, list)) => list.push(grant.clone()),
                None => sections.push((grant.scope.clone(), vec![grant.clone()])),
            }
        }
        sections
    });
    view! {
        <section class="page grants">
            <header>
                {on_back.map(|back| view! {
                    <button type="button" class="back" aria-label="Back to sessions" on:click=move |_| back.run(())>"‹"</button>
                })}
                <h2>"Grants"</h2>
            </header>
            <div class="page-body">
                <p class="explain">"What you've allowed or denied every agent, or every agent of a kind. A session's own grants are shown from it."</p>
                <Show
                    when=move || sections.with(|s| !s.is_empty())
                    fallback=|| view! { <p class="placeholder">"Nothing is granted or denied beyond single sessions."</p> }
                >
                    {move || {
                        sections
                            .get()
                            .into_iter()
                            .map(|(scope, list)| {
                                let rows = list.into_iter().map(|g| grant_row(client, g)).collect_view();
                                view! {
                                    <h3>{scope_heading(client, &scope)}</h3>
                                    <ul class="grant-list">{rows}</ul>
                                }
                            })
                            .collect_view()
                    }}
                </Show>
            </div>
        </section>
    }
}

/// A few lines in a session's details of what it was granted: each grant of its own, and how many wider grants hold in it, linking to its page of grants.
#[component]
pub fn GrantsSummary(
    id: SessionId,
    /// The template of the session's agent.
    template: Signal<Option<String>>,
    #[prop(optional, into)] on_grants: Option<Callback<()>>,
) -> impl IntoView {
    let client = expect_context::<Client>();
    let own = Memo::new({
        let id = id.clone();
        move |_| {
            client
                .grants()
                .of_session(&id)
                .into_iter()
                .cloned()
                .collect::<Vec<_>>()
        }
    });
    let wider = Memo::new(move |_| {
        template.with(|t| t.as_ref().map_or(0, |t| client.grants().inherited(t).len()))
    });
    let href = crate::route::Page::SessionGrants(id.clone()).href();
    view! {
        <h3>"Grants"</h3>
        <Show when=move || own.with(|o| !o.is_empty())>
        <ul class="grants-summary">
            {move || {
                own.get()
                    .into_iter()
                    .map(|g| view! {
                        <li>
                            <span class=format!("effect {}", g.effect)>{effect_label(g.effect)}</span>
                            " "
                            <span class="action">{g.action.clone()}</span>
                            " "
                            <code>{g.resource.label()}</code>
                        </li>
                    })
                    .collect_view()
            }}
        </ul>
        </Show>
        <a class="all-grants" href=href on:click=move |ev: leptos::ev::MouseEvent| {
            if let Some(open) = on_grants && crate::route::plain_click(&ev) {
                ev.prevent_default();
                open.run(());
            }
        }>
            {move || match (own.with(Vec::len), wider.get()) {
                (0, 0) => "Nothing granted yet".to_owned(),
                (_, 0) => "Show and change".to_owned(),
                (_, 1) => "Show with 1 wider grant".to_owned(),
                (_, n) => format!("Show with {n} wider grants"),
            }}
        </a>
    }
}

/// What the user granted one session, and the wider grants holding in it, each of which it can override.
#[component]
pub fn SessionGrantsView(
    id: SessionId,
    #[prop(optional, into)] on_back: Option<Callback<()>>,
    #[prop(optional, into)] on_session: Option<Callback<SessionId>>,
) -> impl IntoView {
    let client = expect_context::<Client>();
    client.open(&id);
    on_cleanup({
        let id = id.clone();
        move || client.close(&id)
    });
    let template = Memo::new({
        let id = id.clone();
        move |_| client.session(&id).as_ref().map(template_of)
    });
    let title = Memo::new({
        let id = id.clone();
        move |_| client.index().title(&id)
    });
    let own = Memo::new({
        let id = id.clone();
        move |_| {
            client
                .grants()
                .of_session(&id)
                .into_iter()
                .cloned()
                .collect::<Vec<_>>()
        }
    });
    let inherited = Memo::new({
        let id = id.clone();
        move |_| {
            let grants = client.grants();
            template.with(|t| {
                t.as_ref()
                    .map(|t| {
                        grants
                            .inherited(t)
                            .into_iter()
                            .map(|g| (g.clone(), grants.override_of(&id, g).map(|o| o.effect)))
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default()
            })
        }
    });
    let session_link = {
        let id = id.clone();
        let href = crate::route::href(&id);
        view! {
            <a class="to-session" href=href on:click=move |ev: leptos::ev::MouseEvent| {
                if let Some(open) = on_session && crate::route::plain_click(&ev) {
                    ev.prevent_default();
                    open.run(id.clone());
                }
            }>"Back to the session"</a>
        }
    };
    let override_here = Callback::new({
        let id = id.clone();
        move |(grant, effect): (Grant, Effect)| {
            let scope = Scope::Session(id.clone());
            client.edit_grants(move |tx, now| {
                grants::put_grant(tx, &scope, &grant.resource, &grant.action, effect, now);
            });
        }
    });
    view! {
        <section class="page session-grants">
            <header>
                {on_back.map(|back| view! {
                    <button type="button" class="back" aria-label="Back to sessions" on:click=move |_| back.run(())>"‹"</button>
                })}
                <h2>{move || format!("Grants for {}", title.get())}</h2>
                {session_link}
            </header>
            <div class="page-body">
                <h3>"This session"</h3>
                <Show
                    when=move || own.with(|o| !o.is_empty())
                    fallback=|| view! { <p class="placeholder">"Nothing is granted or denied in this session alone."</p> }
                >
                    <ul class="grant-list">
                        {move || own.get().into_iter().map(|g| grant_row(client, g)).collect_view()}
                    </ul>
                </Show>
                <h3>"From wider grants"</h3>
                <Show
                    when=move || inherited.with(|i| !i.is_empty())
                    fallback=|| view! { <p class="placeholder">"No wider grant holds in this session."</p> }
                >
                    <ul class="grant-list inherited">
                        {move || {
                            inherited
                                .get()
                                .into_iter()
                                .map(|(grant, overridden)| {
                                    let effect = grant.effect;
                                    let scope = scope_heading(client, &grant.scope);
                                    let actions = match overridden {
                                        Some(e) => view! { <span class="overridden">{format!("overridden here: {}", effect_label(e))}</span> }.into_any(),
                                        None => [Effect::Allow, Effect::Deny, Effect::Ask]
                                            .into_iter()
                                            .filter(|e| *e != effect)
                                            .map(|e| {
                                                let grant = grant.clone();
                                                let label = match e {
                                                    Effect::Allow => "Allow here",
                                                    Effect::Deny => "Deny here",
                                                    Effect::Ask => "Ask here",
                                                };
                                                view! { <button type="button" on:click=move |_| override_here.run((grant.clone(), e))>{label}</button> }
                                            })
                                            .collect_view()
                                            .into_any(),
                                    };
                                    view! {
                                        <li class="grant">
                                            <span class=format!("effect {effect}")>{effect_label(effect)}</span>
                                            " "
                                            <span class="action">{grant.action.clone()}</span>
                                            " "
                                            <code>{grant.resource.label()}</code>
                                            " "
                                            <span class="scope">{scope}</span>
                                            <span class="overrides">{actions}</span>
                                        </li>
                                    }
                                })
                                .collect_view()
                        }}
                    </ul>
                </Show>
            </div>
        </section>
    }
}

/// A button under a fetch the user's grants refused, asking about the host in this session from now on, so the agent can be let try again.
///
/// It's shown only while a grant beyond the session denies it, so once pressed it goes, and not for a denial of the session's own.
pub fn ask_again(
    client: Client,
    session: &SessionId,
    template: &str,
    url: &str,
) -> Option<impl IntoView + use<>> {
    let host = grants::host_of(url).ok()?;
    let decision = client.grants().decide(session, template, FETCH, &host);
    // A denial of the session's own was the user's answer here, so asking again would only undo it; it's changed from the session's grants instead.
    let grant = decision
        .grant
        .filter(|g| decision.effect == Effect::Deny && !matches!(g.scope, Scope::Session(_)))?;
    let scope = Scope::Session(session.clone());
    let resource: Resource = grant.resource;
    let label = resource.label();
    Some(view! {
        <button
            type="button"
            class="ask-again"
            title=format!("Ask before fetching from {label} in this session, rather than refusing")
            on:click=move |ev: leptos::ev::MouseEvent| {
                // A tool folds and unfolds on a click anywhere else in it.
                ev.stop_propagation();
                let (scope, resource) = (scope.clone(), resource.clone());
                client.edit_grants(move |tx, now| {
                    grants::put_grant(tx, &scope, &resource, FETCH, Effect::Ask, now);
                });
            }
        >
            "Ask me in this session"
        </button>
    })
}

/// How many requests are waiting on the user, for the link to them.
pub fn waiting_count(grants: &Grants) -> usize {
    grants.groups().iter().map(|g| g.requests.len()).sum()
}
