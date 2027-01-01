//! The components.

use fools_bar_protocol::SessionId;
use fools_bar_protocol::commands::{self, Command, Draft, Help};
use fools_bar_protocol::schema::{
    self, Author, ContextUsage, DEFAULT_AGENT, Index, LinkLabel, Message, MessageStatus, Metadata,
    Names, Session, SessionStatus, short_count,
};
use fools_bar_tools::State;
use fools_bar_tools::styled::Line;
use leptos::prelude::*;

use crate::grants::{
    GrantsSummary, GrantsView, RequestsView, SessionGrantsView, WaitingRequests, ask_again,
    template_of, waiting_count,
};
use crate::markdown;
use crate::route::{self, Page, Route};
use crate::{Client, Reconnect};

#[component]
pub fn App() -> impl IntoView {
    let route = Route::track();
    let page = route.page();
    #[cfg(target_arch = "wasm32")]
    let selected = route.selected();
    // A different server has none of the sessions this one had, so the picked one is gone.
    let client = expect_context::<Client>();
    Effect::watch(
        move || client.server_changes.get(),
        move |_, _, _| route.reset(),
        false,
    );
    // Each entry in the browser's history is named for what it shows.
    #[cfg(target_arch = "wasm32")]
    Effect::new(move || {
        let title = selected
            .get()
            .and_then(|id| client.index().get(&id).map(|e| e.title.clone()));
        document().set_title(&match title {
            Some(title) => format!("{title} · fools-bar"),
            None => "fools-bar".to_owned(),
        });
    });
    view! {
        // On a narrow screen only one of the sessions and the session shows, so which depends on whether one is picked.
        <div class="app" class:picked=move || page.with(|p| *p != Page::Sessions)>
            <aside>
                <Sessions route/>
            </aside>
            <main>
                {move || {
                    let back = Callback::new(move |()| route.back());
                    let open = Callback::new(move |id| route.open(id));
                    match page.get() {
                        Page::Session(id) => {
                            let grants = Callback::new({
                                let id = id.clone();
                                move |()| route.go(Page::SessionGrants(id.clone()))
                            });
                            view! { <SessionView id on_back=back on_open=open on_grants=grants/> }.into_any()
                        }
                        Page::SessionGrants(id) => view! { <SessionGrantsView id on_back=back on_session=open/> }.into_any(),
                        Page::Requests => view! { <RequestsView on_back=back on_open=open/> }.into_any(),
                        Page::Grants => view! { <GrantsView on_back=back/> }.into_any(),
                        Page::Mcp => view! { <crate::McpView on_back=back/> }.into_any(),
                        Page::Sessions => view! { <p class="placeholder">"Pick a session or start one."</p> }.into_any(),
                    }
                }}
            </main>
            <ConnectionStatus/>
        </div>
    }
}

#[component]
fn ConnectionStatus() -> impl IntoView {
    let client = expect_context::<Client>();
    // Another try would reach the same server, which this page can't talk to, so there's nothing to retry.
    let waiting = move || {
        !client.connected.get()
            && client.incompatible.with(Option::is_none)
            && matches!(client.reconnect.get(), Reconnect::Waiting { .. })
    };
    view! {
        <footer class="status" class:disconnected=move || !client.connected.get()>
            <span class="state">
                {move || match client.incompatible.get() {
                    Some(e) if e.server_is_newer() => "This page is older than the server, and reloading didn't bring a newer one".to_owned(),
                    Some(_) => "The server is older than this page, and needs updating".to_owned(),
                    None if client.connected.get() => "connected".to_owned(),
                    None => match client.reconnect.get() {
                        Reconnect::Connecting => "connecting…".to_owned(),
                        Reconnect::Waiting { seconds } => format!("disconnected, trying again in {seconds}s"),
                    },
                }}
            </span>
            <Show when=waiting>
                <button type="button" class="retry" on:click=move |_| client.retry()>"Retry now"</button>
            </Show>
            <Outdated/>
        </footer>
    }
}

/// Offers to reload for the server's newer web UI, which the page didn't do itself since it holds text the user hasn't sent, which reloading would lose.
#[component]
fn Outdated() -> impl IntoView {
    let client = expect_context::<Client>();
    view! {
        <Show when=move || client.connected.get() && client.outdated.get()>
            <span class="outdated">"A newer version of this page is available"</span>
            <button type="button" class="retry" on:click=move |_| client.reload_now()>"Reload"</button>
        </Show>
    }
}

#[component]
fn Sessions(route: Route) -> impl IntoView {
    let client = expect_context::<Client>();
    let index = Memo::new(move |_| client.index());
    let catalogue = Memo::new(move |_| client.catalogue());
    let title = RwSignal::new(String::new());
    let agent = RwSignal::new(DEFAULT_AGENT.to_owned());
    let create = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        let text = title.get_untracked();
        let text = if text.trim().is_empty() {
            "untitled".to_owned()
        } else {
            text
        };
        let id = client.create_session(&text, &agent.get_untracked());
        title.set(String::new());
        route.open(id);
    };
    view! {
        <nav>
            <h2>"Sessions"</h2>
            // The logo stays put behind the list, which scrolls over it as it grows, while the fields to start a session stay below both.
            <div class="session-list">
                <img class="logo" src="logo.svg" alt="fools-bar"/>
                // The archived sessions scroll with the rest, under them.
                // Its type is erased, as the list's whole type grows too deep to check otherwise.
                {view! {
                <div class="scroll">
                    <ul class="sessions">
                        // Keyed by depth too, so a session moves when it's found to have been created by another.
                        <For
                            each=move || index.with(|i| i.tree().iter().map(|t| (t.entry.id.clone(), t.depth)).collect::<Vec<_>>())
                            key=Clone::clone
                            children=move |(id, depth): (SessionId, usize)| view! { <SessionRow id depth index route/> }
                        />
                    </ul>
                    // Folded away by default, so archived sessions are out of the way until looked for.
                    {view! {
                    <Show when=move || index.with(|i| i.sessions.iter().any(|e| e.archived.is_some()))>
                        <details class="archived">
                            <summary>{move || format!("Archived ({})", index.with(|i| i.sessions.iter().filter(|e| e.archived.is_some()).count()))}</summary>
                            <ul class="sessions">
                                <For
                                    each=move || index.with(|i| i.archived_tree().iter().map(|t| (t.entry.id.clone(), t.depth)).collect::<Vec<_>>())
                                    key=Clone::clone
                                    children=move |(id, depth): (SessionId, usize)| view! { <SessionRow id depth index route/> }
                                />
                            </ul>
                        </details>
                    </Show>
                    }.into_any()}
                </div>
                }.into_any()}
            </div>
            <form class="new-session" on:submit=create>
                <input type="text" placeholder="New session title" bind:value=title/>
                <select
                    title="Agent"
                    prop:value=move || agent.get()
                    on:change=move |ev| agent.set(event_target_value(&ev))
                >
                    {move || {
                        catalogue
                            .with(|c| c.agents.clone())
                            .into_iter()
                            .map(|info| {
                                let selected = info.name == agent.get_untracked();
                                view! {
                                    <option
                                        value=info.name.clone()
                                        title=(!info.description.is_empty()).then(|| info.description.clone())
                                        selected=selected
                                    >
                                        {info.label().to_owned()}
                                    </option>
                                }
                            })
                            .collect_view()
                    }}
                </select>
                <button type="submit">"Start"</button>
            </form>
            <GlobalMenu route/>
        </nav>
    }
}

/// The menu below the fields to start a session, "Agent access", of the pages that aren't any one session's, all about what agents can reach: the requests waiting on the user, the grants held beyond single sessions, and the MCP servers.
///
/// How many requests are waiting shows on the button too, so it's seen without opening the menu.
#[component]
fn GlobalMenu(route: Route) -> impl IntoView {
    let client = expect_context::<Client>();
    let open = RwSignal::new(false);
    let page = route.page();
    let waiting =
        Memo::new(move |_| waiting_count(&client.grants()) + crate::mcp::waiting_count(client));
    let count = move || {
        (waiting.get() > 0).then(|| view! { " " <span class="count">{waiting.get()}</span> })
    };
    let focusout = move |ev: leptos::ev::FocusEvent| {
        if !focus_stays_inside(&ev) {
            open.set(false);
        }
    };
    let link = move |target: Page, label: &'static str| {
        let href = target.href();
        let current = {
            let target = target.clone();
            move || page.with(|p| *p == target)
        };
        view! {
            <a
                href=href
                role="menuitem"
                class:selected=current
                on:click=move |ev: leptos::ev::MouseEvent| {
                    if route::plain_click(&ev) {
                        ev.prevent_default();
                        open.set(false);
                        route.go(target.clone());
                    }
                }
            >
                {label}
                {(label == "Requests").then_some(count)}
            </a>
        }
    };
    view! {
        <div
            class="global-menu"
            on:focusout=focusout
            on:keydown=move |ev: leptos::ev::KeyboardEvent| if ev.key() == "Escape" { open.set(false) }
        >
            <button
                type="button"
                class="more"
                aria-haspopup="menu"
                aria-expanded=move || if open.get() { "true" } else { "false" }
                on:click=move |_| open.update(|o| *o = !*o)
            >
                "Agent access"
                {count}
            </button>
            <Show when=move || open.get()>
                <div class="menu" role="menu">
                    {link(Page::Requests, "Requests")}
                    {link(Page::Grants, "Grants")}
                    {link(Page::Mcp, "MCP servers")}
                </div>
            </Show>
        </div>
    }
}

/// Whether focus leaving a menu, as `ev` reports, is moving to somewhere else inside it.
fn focus_stays_inside(ev: &leptos::ev::FocusEvent) -> bool {
    use leptos::wasm_bindgen::JsCast;
    ev.related_target()
        .and_then(|t| t.dyn_into::<leptos::web_sys::Node>().ok())
        .zip(
            ev.current_target()
                .and_then(|t| t.dyn_into::<leptos::web_sys::Node>().ok()),
        )
        .is_some_and(|(to, menu)| menu.contains(Some(&to)))
}

/// A session's line in the list, `depth` sessions down from the one at the top level it was created from.
#[component]
fn SessionRow(id: SessionId, depth: usize, index: Memo<Index>, route: Route) -> impl IntoView {
    let selected = route.selected();
    let entry = Memo::new({
        let id = id.clone();
        move |_| index.with(|i| i.get(&id).cloned())
    });
    let is_selected = {
        let id = id.clone();
        move || selected.with(|s| s.as_ref() == Some(&id))
    };
    let status = move || entry.with(|e| e.as_ref().map_or(SessionStatus::Idle, |e| e.status));
    let unseen = move || entry.with(|e| e.as_ref().is_some_and(|e| e.unseen()));
    let created = depth > 0;
    // Links its place in the list doesn't already show.
    let links = Memo::new({
        let id = id.clone();
        move |_| {
            index.with(|i| {
                i.link_labels(&id)
                    .into_iter()
                    .filter(|l| l.outgoing && !(l.nests && created))
                    .map(|l| l.text)
                    .collect::<Vec<_>>()
                    .join(" · ")
            })
        }
    });
    let renaming = RwSignal::new(None::<String>);
    // Only whether it's being renamed decides what the row shows, so typing in the field doesn't build it again.
    let is_renaming = Memo::new(move |_| renaming.with(Option::is_some));
    let menu_open = RwSignal::new(false);
    view! {
        <li
            class:selected=is_selected
            class:created=created
            class:menu-open=move || menu_open.get()
            style=created.then(|| format!("--depth: {depth}"))
        >
            {
                let id = id.clone();
                move || match is_renaming.get() {
                    true => rename_form(id.clone(), renaming).into_any(),
                    // A link like any other to a session, so it can be opened in a new tab too.
                    false => session_link(id.clone(), None, None, Some(Callback::new(move |id| route.open(id))), view! {
                        {move || status_marker(status(), unseen())}
                        {move || entry.with(|e| e.as_ref().map(|e| e.title.clone()))}
                        {move || links.with(|l| (!l.is_empty()).then(|| view! { " " <span class="links">{l.clone()}</span> }))}
                    })
                    .into_any(),
                }
            }
            <SessionMenu id=id.clone() index open=menu_open renaming/>
        </li>
    }
}

/// The title of a session in the list as a field to rename it in, saved on Enter and left as it was on Escape or by leaving the field.
fn rename_form(id: SessionId, renaming: RwSignal<Option<String>>) -> impl IntoView {
    let client = expect_context::<Client>();
    let input = NodeRef::<leptos::html::Input>::new();
    // Focused once shown, so the title can be typed over at once.
    Effect::new(move || {
        if let Some(el) = input.get() {
            let _ = el.focus();
            el.select();
        }
    });
    let save = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        if let Some(title) = renaming.get_untracked()
            && !title.trim().is_empty()
        {
            client.rename(&id, title.trim());
        }
        renaming.set(None);
    };
    view! {
        <form class="rename" on:submit=save>
            <input
                type="text"
                aria-label="Title"
                node_ref=input
                prop:value=move || renaming.get().unwrap_or_default()
                on:input=move |ev| renaming.set(Some(event_target_value(&ev)))
                on:keydown=move |ev: leptos::ev::KeyboardEvent| if ev.key() == "Escape" { renaming.set(None) }
                on:blur=move |_| renaming.set(None)
            />
        </form>
    }
}

/// The `⋯` button beside a session in the list, and the menu it opens of what can be done to the session as a whole: rename it, archive it or bring it back, and delete it.
///
/// A session that created others is offered the same for it together with every session created from it.
/// Deleting can't be undone, so it asks to be confirmed by choosing it again.
/// The menu closes once something is chosen, on Escape, or when focus leaves it.
#[component]
pub fn SessionMenu(
    id: SessionId,
    index: Memo<Index>,
    open: RwSignal<bool>,
    renaming: RwSignal<Option<String>>,
) -> impl IntoView {
    let client = expect_context::<Client>();
    let archived = Memo::new({
        let id = id.clone();
        move |_| index.with(|i| i.get(&id).is_some_and(|e| e.archived.is_some()))
    });
    let created = Memo::new({
        let id = id.clone();
        move |_| index.with(|i| i.descendants(&id).len())
    });
    // The delete awaiting confirmation, and whether it takes in the sessions created from it.
    let confirming = RwSignal::new(None::<bool>);
    let close = move || {
        open.set(false);
        confirming.set(None);
    };
    let targets = {
        let id = id.clone();
        move |tree: bool| {
            let mut ids = vec![id.clone()];
            if tree {
                ids.extend(client.index().descendants(&id));
            }
            ids
        }
    };
    let focusout = move |ev: leptos::ev::FocusEvent| {
        if !focus_stays_inside(&ev) {
            close();
        }
    };
    let item = move |label: String, action: Box<dyn Fn() + Send + Sync>, danger: bool| {
        view! {
            <button type="button" role="menuitem" class:danger=danger on:click=move |_| action()>{label}</button>
        }
    };
    let menu = {
        let id = id.clone();
        let targets = targets.clone();
        move || {
            let tree_label = |verb: &str| match created.get() {
                1 => format!("{verb} with the session created from it"),
                n => format!("{verb} with the {n} sessions created from it"),
            };
            let mut items = Vec::new();
            items.push(item(
                "Rename".to_owned(),
                Box::new({
                    let id = id.clone();
                    move || {
                        let title = client
                            .index()
                            .get(&id)
                            .map(|e| e.title.clone())
                            .unwrap_or_default();
                        close();
                        renaming.set(Some(title));
                    }
                }),
                false,
            ));
            let verb = if archived.get() {
                "Unarchive"
            } else {
                "Archive"
            };
            for tree in [false, true] {
                if tree && created.get() == 0 {
                    continue;
                }
                let label = if tree {
                    tree_label(verb)
                } else {
                    verb.to_owned()
                };
                let targets = targets.clone();
                items.push(item(
                    label,
                    Box::new(move || {
                        client.set_archived(&targets(tree), !archived.get_untracked());
                        close();
                    }),
                    false,
                ));
            }
            for tree in [false, true] {
                if tree && created.get() == 0 {
                    continue;
                }
                let label = match (confirming.get() == Some(tree), tree) {
                    (true, false) => "Delete for good?".to_owned(),
                    (true, true) => format!("{} for good?", tree_label("Delete")),
                    (false, false) => "Delete".to_owned(),
                    (false, true) => tree_label("Delete"),
                };
                let targets = targets.clone();
                items.push(item(
                    label,
                    Box::new(move || {
                        if confirming.get_untracked() == Some(tree) {
                            client.delete(&targets(tree));
                            close();
                        } else {
                            confirming.set(Some(tree));
                        }
                    }),
                    true,
                ));
            }
            items.collect_view()
        }
    };
    // Brought into view as it opens, as a row near the bottom of the list would otherwise open it out of sight.
    let menu_ref = NodeRef::<leptos::html::Div>::new();
    // Only in the browser, where web-sys has these.
    #[cfg(target_arch = "wasm32")]
    Effect::new(move || {
        if let Some(menu) = menu_ref.get() {
            let options = leptos::web_sys::ScrollIntoViewOptions::new();
            options.set_block(leptos::web_sys::ScrollLogicalPosition::Nearest);
            menu.scroll_into_view_with_scroll_into_view_options(&options);
        }
    });
    view! {
        <div
            class="session-menu"
            on:focusout=focusout
            on:keydown=move |ev: leptos::ev::KeyboardEvent| if ev.key() == "Escape" { close() }
        >
            <button
                type="button"
                class="more"
                aria-label="Session actions"
                aria-haspopup="menu"
                aria-expanded=move || if open.get() { "true" } else { "false" }
                on:click=move |_| if open.get_untracked() { close() } else { open.set(true) }
            >
                "⋯"
            </button>
            <Show when=move || open.get()>
                <div class="menu" role="menu" node_ref=menu_ref>{menu.clone()}</div>
            </Show>
        </div>
    }
}

/// The dot a session's line in the list starts with, showing what the server is doing with it and whether it has messages the user hasn't seen.
///
/// It's filled while there's something new and hollow otherwise, and its colour and animation say what the server is doing, so an idle session with nothing new has none; it says all of that when hovered.
fn status_marker(status: SessionStatus, unseen: bool) -> impl IntoView {
    let doing = match status {
        SessionStatus::Idle => None,
        SessionStatus::Queued => Some("Waiting for a model"),
        SessionStatus::Running => Some("Running"),
        SessionStatus::Streaming => Some("Writing a reply"),
        SessionStatus::Waiting => Some("Waiting for you"),
    };
    let label = match (doing, unseen) {
        (None, false) => None,
        (None, true) => Some("New messages".to_owned()),
        (Some(doing), false) => Some(doing.to_owned()),
        (Some(doing), true) => Some(format!("{doing}, with new messages")),
    };
    let class = if unseen {
        format!("activity {status} new")
    } else {
        format!("activity {status}")
    };
    view! { <span class=class title=label.clone() aria-label=label></span> }
}

/// A link to another session, going there through `on_open` on a plain click if there's somewhere to go, and leaving any other to the browser, such as to open it in a new tab.
///
/// Its tooltip is `title`, or says which session it opens.
fn session_link(
    id: SessionId,
    class: Option<String>,
    title: Option<String>,
    on_open: Option<Callback<SessionId>>,
    children: impl IntoView + 'static,
) -> impl IntoView {
    let href = route::href(&id);
    let title = title.unwrap_or_else(|| format!("Open session {id}"));
    let click = move |ev: leptos::ev::MouseEvent| {
        // A tool folds and unfolds on a click anywhere else in it.
        ev.stop_propagation();
        if let Some(open) = on_open
            && route::plain_click(&ev)
        {
            ev.prevent_default();
            open.run(id.clone());
        }
    };
    match class {
        Some(class) => {
            view! { <a class=class href=href title=title on:click=click>{children}</a> }.into_any()
        }
        None => view! { <a href=href title=title on:click=click>{children}</a> }.into_any(),
    }
}

/// A link to another session, named by its title after the agent there it names, if any.
fn link_view(link: LinkLabel, on_open: Option<Callback<SessionId>>) -> impl IntoView {
    let title = session_link(link.session, None, None, on_open, link.title);
    let agent = link
        .agent
        .map(|agent| view! { <span class="agent">{format!("{agent} in")}</span> " " });
    view! { {agent}{title} }
}

/// One session: its messages, and a box to post a new one.
///
/// `on_back` is called by a button to go back to the sessions, shown only where they don't show beside it, and `on_open` with another session to show it, from a link to it.
#[component]
pub fn SessionView(
    id: SessionId,
    #[prop(optional, into)] on_back: Option<Callback<()>>,
    #[prop(optional, into)] on_open: Option<Callback<SessionId>>,
    /// Shows what the user has granted the session, as `/grants` asks.
    #[prop(optional, into)]
    on_grants: Option<Callback<()>>,
) -> impl IntoView {
    let client = expect_context::<Client>();
    client.open(&id);
    on_cleanup({
        let id = id.clone();
        move || client.close(&id)
    });

    let session = Memo::new({
        let id = id.clone();
        move |_| client.session(&id)
    });
    let id_for_grants = id.clone();
    let title = Memo::new({
        let id = id.clone();
        move |_| {
            client
                .index()
                .get(&id)
                .map(|e| e.title.clone())
                .unwrap_or_default()
        }
    });
    let names = Memo::new(move |_| {
        let catalogue = client.catalogue();
        session.with(|s| {
            s.as_ref()
                .map(|s| Names::new(s, &catalogue, &client.index()))
                .unwrap_or_default()
        })
    });
    // Where the messages the user hadn't seen start, marked until they leave the session.
    let first_new = Memo::new({
        let id = id.clone();
        move |_| client.first_new(&id)
    });
    let loading_latest = Memo::new({
        let id = id.clone();
        move |_| client.connected.get() && !client.synced(&id)
    });
    // A session opens at the end of the copy there is, then once it's up to date at its end again if it has nothing new, as one with something new moves on to where that starts.
    let messages = NodeRef::<leptos::html::Ol>::new();
    Effect::new({
        let id = id.clone();
        move |_| {
            if let Some(list) = messages.get()
                && client.take_to_end(&id)
            {
                list.set_scroll_top(list.scroll_height());
            }
        }
    });
    // Results are shown with the calls they answer, not as messages of their own, and a reply that only makes hidden calls isn't shown at all.
    let message_ids = Memo::new(move |_| {
        session.with(|s| {
            s.as_ref()
                .map(|s| {
                    s.messages
                        .iter()
                        .filter(|m| m.result.is_none())
                        .filter(|m| {
                            !(m.text.is_empty()
                                && m.reasoning.is_empty()
                                && !m.calls.is_empty()
                                && m.calls.iter().all(|c| !fools_bar_tools::shows(c)))
                        })
                        .map(|m| m.id.clone())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        })
    });

    // The user's messages the server hasn't recorded seeing, so they're shown as not yet sent.
    // Messages before the last one by anyone else were answered, so they reached the server even if, being older than receipts, they carry none.
    let unsent = Memo::new(move |_| {
        session.with(|s| {
            s.as_ref()
                .map(|s| {
                    s.messages
                        .iter()
                        .rev()
                        .take_while(|m| m.author == Author::User)
                        .filter(|m| m.metadata.received.is_none())
                        .map(|m| m.id.clone())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        })
    });

    // Whether there's anything to stop: the server is working on the session and the user hasn't already stopped it.
    let running = Memo::new({
        let id = id.clone();
        move |_| {
            let running = client.index().get(&id).is_some_and(|e| e.status.working());
            running && !session.with(|s| s.as_ref().is_some_and(Session::stopped))
        }
    });
    let stop = Callback::new({
        let id = id.clone();
        move |_: leptos::ev::MouseEvent| client.stop(&id)
    });

    let archived = Memo::new({
        let id = id.clone();
        move |_| {
            client
                .index()
                .get(&id)
                .is_some_and(|e| e.archived.is_some())
        }
    });
    let deleted = Memo::new({
        let id = id.clone();
        move |_| client.deleted(&id)
    });

    let id_for_links = id.clone();
    let id_for_requests = id.clone();
    let id_for_rows = StoredValue::new(id.clone());
    let id_for_session_links = id.clone();
    // Whether the session's details show beside it: as the user last left them where there's room, and otherwise only once asked for, over the session.
    let details_shown = RwSignal::new(details::initially_shown());
    let draft = RwSignal::new(String::new());
    // Where the cursor is in the draft, in bytes, or none for its end.
    let caret = RwSignal::new(None::<usize>);
    // The command picked in the list of those the draft could be, by its place.
    let picked = RwSignal::new(0usize);
    // Whether the help is hidden, until the draft changes.
    let hidden = RwSignal::new(false);
    // Why the draft couldn't be sent, until it changes.
    let error = RwSignal::new(None::<String>);
    // A draft whose command has to be confirmed, sent once, so sending it again runs it.
    let armed = RwSignal::new(None::<String>);
    let help = Memo::new(move |_| {
        if hidden.get() {
            return None;
        }
        draft.with(|text| {
            let end = caret.get().map_or(text.len(), |c| c.min(text.len()));
            commands::help(text.get(..end).unwrap_or(text), commands::Client::Web)
        })
    });
    let candidates = move || match help.get() {
        Some(Help::Names(names)) => names,
        _ => Vec::new(),
    };
    let input = NodeRef::<leptos::html::Input>::new();
    let track_caret = move || {
        let position = input
            .get_untracked()
            .and_then(|el| el.selection_start().ok().flatten());
        caret.set(position.map(|p| draft.with_untracked(|text| byte_offset(text, p as usize))));
    };
    let complete = move |command: &'static Command| {
        draft.set(commands::complete(command));
        caret.set(None);
        picked.set(0);
        error.set(None);
        if let Some(el) = input.get_untracked() {
            let _ = el.focus();
        }
    };
    let pick = Callback::new(complete);
    let edited = move |_| {
        track_caret();
        picked.set(0);
        hidden.set(false);
        error.set(None);
        armed.set(None);
    };
    let keydown = move |ev: leptos::ev::KeyboardEvent| {
        let names = candidates();
        match ev.key().as_str() {
            "ArrowUp" if !names.is_empty() => {
                ev.prevent_default();
                picked.update(|p| *p = p.saturating_sub(1));
            }
            "ArrowDown" if !names.is_empty() => {
                ev.prevent_default();
                picked.update(|p| *p = (*p + 1).min(names.len() - 1));
            }
            "Tab" => {
                if let Some(&command) = names.get(picked.get_untracked()) {
                    ev.prevent_default();
                    complete(command);
                }
            }
            "Escape" => {
                hidden.set(true);
                error.set(None);
                armed.set(None);
            }
            _ => {}
        }
    };
    let post = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        let text = draft.get_untracked();
        if text.trim().is_empty() {
            return;
        }
        match commands::parse(&text, commands::Client::Web) {
            Draft::Message(message) => client.post(&id, message),
            Draft::Command(invocation) => {
                if let Some(confirm) = invocation.confirm()
                    && armed.get_untracked().as_deref() != Some(text.as_str())
                {
                    armed.set(Some(text.clone()));
                    hidden.set(false);
                    error.set(Some(confirm.to_owned()));
                    return;
                }
                armed.set(None);
                if invocation.shows_grants() {
                    if let Some(grants) = on_grants {
                        grants.run(());
                    }
                } else {
                    client.run(&id, &invocation);
                }
            }
            Draft::Invalid(why) => {
                // Completing replaces the whole draft, so only a draft that is just a name is completed.
                let only_name = !text.trim().contains(char::is_whitespace);
                match candidates().get(picked.get_untracked()) {
                    Some(&command) if only_name => complete(command),
                    _ => {
                        hidden.set(false);
                        error.set(Some(why));
                    }
                }
                return;
            }
        }
        draft.set(String::new());
        caret.set(None);
    };

    view! {
        <section class="session">
            <header>
                {on_back.map(|back| view! {
                    <button type="button" class="back" aria-label="Back to sessions" on:click=move |_| back.run(())>"‹"</button>
                })}
                <h2>{title}</h2>
                {move || archived.get().then(|| view! { <span class="badge">"archived"</span> })}
                <button
                    type="button"
                    class="details-toggle"
                    class:shown=move || details_shown.get()
                    aria-controls="session-details"
                    aria-expanded=move || if details_shown.get() { "true" } else { "false" }
                    title=move || if details_shown.get() { "Hide the session's details" } else { "Show the session's details" }
                    aria-label="Session details"
                    on:click=move |_| {
                        let shown = !details_shown.get_untracked();
                        details_shown.set(shown);
                        details::remember(shown);
                    }
                >
                    // A window with a pane down its right side, filled while the pane shows.
                    <svg viewBox="0 0 20 20" width="20" height="20" aria-hidden="true">
                        <rect x="2.5" y="3.5" width="15" height="13" rx="2" fill="none" stroke="currentColor" stroke-width="1.5"/>
                        <rect class="pane" x="11.5" y="4.25" width="5.25" height="11.5" fill="currentColor"/>
                        <line x1="11.5" y1="4" x2="11.5" y2="16" stroke="currentColor" stroke-width="1.5"/>
                    </svg>
                </button>
            </header>
            <aside id="session-details" class="details" aria-label="Session details" hidden=move || !details_shown.get()>
                {move || {
                    let agents = session.with(|s| s.as_ref().map(|s| s.agents.clone()).unwrap_or_default());
                    (!agents.is_empty()).then(|| {
                        let items = agents
                            .into_iter()
                            .map(|agent| {
                                let label = names.with(|n| n.label(&agent.author()).to_owned());
                                let template = (agent.template != agent.id && agent.template != label)
                                    .then(|| view! { " " <span class="template">{agent.template.clone()}</span> });
                                view! { <li>{label}{template}</li> }
                            })
                            .collect_view();
                        view! {
                            <h3>"Agents"</h3>
                            <ul class="agents">{items}</ul>
                        }
                    })
                }}
                {
                    // Kept apart so the links are drawn again only when they change, not with every change to the documents.
                    let links = Memo::new(move |_| client.index().link_labels(&id_for_session_links));
                    // Each kind of link, in each direction, gets a section of its own, headed by what its links say of the sessions under it.
                    move || {
                        let mut sections: Vec<(String, Vec<LinkLabel>)> = Vec::new();
                        for link in links.get() {
                            match sections.iter_mut().find(|(relation, _)| *relation == link.relation) {
                                Some((_, links)) => links.push(link),
                                None => sections.push((link.relation.clone(), vec![link])),
                            }
                        }
                        sections
                            .into_iter()
                            .map(|(relation, links)| {
                                let items = links
                                    .into_iter()
                                    .map(|link| view! { <li>{link_view(link, on_open)}</li> })
                                    .collect_view();
                                // A kind's name may be hyphenated, as it's stored, which a heading reads better without.
                                view! {
                                    <h3>{relation.replace('-', " ")}</h3>
                                    <ul class="links">{items}</ul>
                                }
                            })
                            .collect_view()
                    }
                }
                {move || {
                    let usages = session.with(|s| s.as_ref().map(context_usages).unwrap_or_default());
                    (!usages.is_empty()).then(|| {
                        // An agent's name is only needed to tell its usage from another's.
                        let named = usages.len() > 1;
                        let items = usages
                            .into_iter()
                            .map(|(author, usage)| {
                                let label = named.then(|| names.with(|n| n.label(&author).to_owned()));
                                context_view(label, usage)
                            })
                            .collect_view();
                        view! {
                            <h3>"Context"</h3>
                            {items}
                        }
                    })
                }}
                {move || {
                    let repositories = session.with(|s| {
                        s.as_ref().map(|s| s.repositories.clone()).unwrap_or_default()
                    });
                    (!repositories.is_empty()).then(|| {
                        let items = repositories
                            .into_iter()
                            .map(|repository| {
                                let patch = repository.base.is_some().then(|| {
                                    let href = repository.patch_path(&id_for_links);
                                    view! { " " <a href=href target="_blank" rel="noopener">"patch"</a> }
                                });
                                view! {
                                    <li>
                                        <strong>{repository.name.clone()}</strong>
                                        " "
                                        <span class="state">{repository.state()}</span>
                                        {patch}
                                    </li>
                                }
                            })
                            .collect_view();
                        view! {
                            <h3>"Repositories"</h3>
                            <ul class="repositories">{items}</ul>
                        }
                    })
                }}
                // Its type is erased, as the details' whole type grows too deep to check otherwise.
                {view! {
                    <GrantsSummary
                        id=id_for_grants
                        template=Signal::derive(move || session.with(|s| s.as_ref().map(template_of)))
                        on_grants=Callback::new(move |()| if let Some(grants) = on_grants { grants.run(()) })
                    />
                }.into_any()}
            </aside>
            <Show
                when=move || session.with(Option::is_some) && !deleted.get()
                fallback=move || {
                    view! {
                        <p class="placeholder">
                            {move || {
                                if deleted.get() {
                                    "This session has been deleted."
                                } else if client.connected.get() {
                                    "Loading…"
                                } else {
                                    "This session hasn't been opened on this device while connected, so it can't be shown until it reconnects."
                                }
                            }}
                        </p>
                    }
                }
            >
                <ol class="messages" node_ref=messages>
                    <For
                        each=move || message_ids.get()
                        key=String::clone
                        children=move |message_id| view! { <MessageRow session session_id=id_for_rows.get_value() names unsent first_new message_id on_open/> }
                    />
                    // The copy shown may be one stored when the session was last left, so it says when there may be more to come.
                    {move || loading_latest.get().then(|| view! { <li class="loading-latest">"Loading the latest messages…"</li> })}
                </ol>
            </Show>
            <WaitingRequests session=id_for_requests/>
            // A message posted to a copy that isn't whole wouldn't show, nor be stored if the page closed before it was sent.
            <Show when=move || session.with(Option::is_some) && !deleted.get()>
                <form class="post" on:submit=post.clone()>
                    <CommandHelp help=help picked error pick/>
                    <input
                        type="text"
                        placeholder="Message"
                        node_ref=input
                        bind:value=draft
                        role="combobox"
                        aria-autocomplete="list"
                        aria-controls="command-help"
                        aria-expanded=move || if candidates().is_empty() { "false" } else { "true" }
                        aria-activedescendant=move || {
                            candidates().get(picked.get()).map(|c| format!("command-{}", c.name))
                        }
                        on:input=edited
                        on:keydown=keydown
                        on:keyup=move |_| track_caret()
                        on:click=move |_| track_caret()
                    />
                    <button type="submit">"Send"</button>
                    <Show when=move || running.get()>
                        <button type="button" class="stop" on:click=move |ev| stop.run(ev)>"Stop"</button>
                    </Show>
                </form>
            </Show>
        </section>
    }
}

/// The offset in bytes of the position `utf16` UTF-16 code units into `text`, as the browser counts a cursor's position.
fn byte_offset(text: &str, utf16: usize) -> usize {
    let mut units = 0;
    for (offset, c) in text.char_indices() {
        if units >= utf16 {
            return offset;
        }
        units += c.len_utf16();
    }
    text.len()
}

/// What a draft's command is, while one is typed: the commands it could be, the argument being typed of the one it is, and why it can't be run.
///
/// Picking a command from the list, by tapping it, completes its name in the draft through `pick`.
#[component]
pub fn CommandHelp(
    #[prop(into)] help: Signal<Option<Help>>,
    #[prop(into)] picked: Signal<usize>,
    #[prop(into)] error: Signal<Option<String>>,
    pick: Callback<&'static Command>,
) -> impl IntoView {
    let body = move || match help.get() {
        None => None,
        Some(Help::Names(names)) => {
            let items = names
                .into_iter()
                .enumerate()
                .map(|(i, command)| {
                    let selected = move || picked.get() == i;
                    view! {
                        <li
                            id=format!("command-{}", command.name)
                            role="option"
                            aria-selected=move || if selected() { "true" } else { "false" }
                            class:selected=selected
                            // Keeps the input focused, so the keyboard stays up on a phone.
                            on:mousedown=|ev| ev.prevent_default()
                            on:click=move |_| pick.run(command)
                        >
                            <code>{command.usage()}</code>
                            " "
                            <span class="summary">{command.summary}</span>
                        </li>
                    }
                })
                .collect_view();
            Some(view! { <ul id="command-help" role="listbox">{items}</ul> }.into_any())
        }
        Some(Help::Usage { command, argument }) => {
            let arguments = command
                .arguments
                .iter()
                .enumerate()
                .map(|(i, arg)| {
                    view! { " " <span class:current=i == argument>{arg.placeholder()}</span> }
                })
                .collect_view();
            let current = &command.arguments[argument];
            Some(
                view! {
                    <p class="usage"><code>{format!("/{}", command.name)}{arguments}</code></p>
                    <p class="argument">{format!("{}: {}", current.name, current.description)}</p>
                }
                .into_any(),
            )
        }
        Some(Help::Error(why)) => Some(view! { <p class="error">{why}</p> }.into_any()),
    };
    let shown = move || help.with(Option::is_some) || error.with(Option::is_some);
    view! {
        <Show when=shown>
            <div class="command-help">
                {body}
                {move || error.get().map(|why| view! { <p class="error" role="alert">{why}</p> })}
            </div>
        </Show>
    }
}

/// What's shown in place of the text of the user stopping a session, which has none.
const STOPPED: &str = "Stopped the session";

/// What's shown in place of the text of the user asking a session to continue, which has none.
const CONTINUED: &str = "Asked the session to continue";

/// A message, rerendering only the parts of it that change.
#[component]
fn MessageRow(
    session: Memo<Option<Session>>,
    session_id: SessionId,
    names: Memo<Names>,
    unsent: Memo<Vec<String>>,
    first_new: Memo<Option<String>>,
    message_id: String,
    on_open: Option<Callback<SessionId>>,
) -> impl IntoView {
    let client = expect_context::<Client>();
    // The first message the user hadn't seen is marked, and brought into view as it is, so they're read from there.
    let starts_new = {
        let message_id = message_id.clone();
        Memo::new(move |_| first_new.with(|f| f.as_ref() == Some(&message_id)))
    };
    let row = NodeRef::<leptos::html::Li>::new();
    Effect::new(move |_| {
        if let (true, Some(row)) = (starts_new.get(), row.get()) {
            row.scroll_into_view_with_bool(true);
        }
    });
    let is_unsent = {
        let message_id = message_id.clone();
        Memo::new(move |_| unsent.with(|u| u.contains(&message_id)))
    };
    let message = Memo::new({
        let message_id = message_id.clone();
        move |_| {
            session.with(|s| {
                s.as_ref()?
                    .messages
                    .iter()
                    .find(|m| m.id == message_id)
                    .cloned()
            })
        }
    });
    let call_ids = Memo::new(move |_| {
        message.with(|m| {
            m.as_ref()
                .map(|m| {
                    m.calls
                        .iter()
                        .filter(|c| fools_bar_tools::shows(c))
                        .map(|c| c.id.clone())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        })
    });
    let author = Memo::new(move |_| message.with(|m| m.as_ref().map(|m| m.author.clone())));
    // Agents write Markdown, while the user's and the server's text is shown as it was typed.
    let is_agent = move || author.with(|a| matches!(a, Some(Author::Agent(_))));
    // An agent in another session is named alone, with its session and the message's recipient on a line of their own above the text, so a long title doesn't crowd the column of names.
    let origin = Memo::new(move |_| {
        author.with(|a| {
            let a = a.as_ref()?;
            names.with(|n| n.origin(a).map(str::to_owned))
        })
    });
    let speaker = move || {
        message.with(|m| {
            m.as_ref()
                .map(|m| {
                    names.with(|n| {
                        if n.origin(&m.author).is_some() {
                            n.short_label(&m.author).to_owned()
                        } else {
                            n.speaker(m)
                        }
                    })
                })
                .unwrap_or_default()
        })
    };
    let recipient = Memo::new(move |_| {
        message.with(|m| {
            m.as_ref()
                .and_then(|m| names.with(|n| n.recipient(m).map(str::to_owned)))
        })
    });
    let from_session =
        Memo::new(move |_| author.with(|a| a.as_ref().and_then(|a| Some(a.session()?.0))));
    // The name of an agent in another session is marked as such, since this session's own agents may have the same names, and links to that session.
    let who = move || {
        match (origin.get(), from_session.get()) {
        (Some(title), Some(id)) => session_link(
            id,
            Some("who remote".to_owned()),
            Some(format!("Open {title}")),
            on_open,
            view! { {speaker}<span class="mark" aria-hidden="true">"↗"</span> },
        )
        .into_any(),
        (Some(_), None) => {
            view! { <span class="who remote">{speaker}<span class="mark" aria-hidden="true">"↗"</span></span> }
                .into_any()
        }
        _ => view! { <span class="who">{speaker}</span> }.into_any(),
    }
    };
    let source = move || {
        let title = origin.get()?;
        let id = from_session.get()?;
        let title_view = session_link(
            id,
            Some("title".to_owned()),
            Some(title.clone()),
            on_open,
            title,
        );
        let to = recipient
            .get()
            .map(|r| view! { <span class="to">{format!("→ {r}")}</span> });
        Some(view! { <div class="source"><span class="from">"from"</span>{title_view}{to}</div> })
    };
    let status = Memo::new(move |_| message.with(|m| m.as_ref().map(|m| m.status)));
    let text = Memo::new(move |_| message.with(|m| m.as_ref().map(|m| m.text.clone())));
    let stop = Memo::new(move |_| message.with(|m| m.as_ref().is_some_and(|m| m.stop)));
    let continues = Memo::new(move |_| message.with(|m| m.as_ref().is_some_and(|m| m.continues)));
    let reasoning = Memo::new(move |_| {
        message.with(|m| m.as_ref().map(|m| m.reasoning.clone()).unwrap_or_default())
    });
    let metadata = Memo::new(move |_| {
        message.with(|m| m.as_ref().map(|m| m.metadata.clone()).unwrap_or_default())
    });
    // Shown once the reply is no longer being written.
    let summary = move || {
        if status.get() == Some(MessageStatus::Streaming) {
            String::new()
        } else {
            metadata.with(Metadata::summary)
        }
    };
    // The model is still thinking until the reply's text starts.
    let thinking = move || {
        status.get() == Some(MessageStatus::Streaming) && text.with(|t| t.as_deref() == Some(""))
    };
    // Erased, as the row's type would otherwise grow past what the compiler lays out.
    let reactions =
        view! { <Reactions session_id=session_id.clone() message_id=message_id.clone() message/> }
            .into_any();
    view! {
        <li
            class="message"
            class:user=move || author.with(|a| matches!(a, Some(Author::User)))
            class:assistant=is_agent
            class:system=move || author.with(|a| matches!(a, Some(Author::System(_))))
            class:streaming=move || status.get() == Some(MessageStatus::Streaming)
            class:interrupted=move || status.get() == Some(MessageStatus::Interrupted)
            class:unsent=move || is_unsent.get()
            class:stop=move || stop.get()
            class:continue=move || continues.get()
            class:first-new=move || starts_new.get()
            node_ref=row
        >
            {who}
            <div class="body">
                {source}
                // Folded by default, so a long chain of thought doesn't push the reply out of view.
                <Show when=move || reasoning.with(|r| !r.is_empty())>
                    <details class="reasoning" class:thinking=thinking>
                        <summary>{move || if thinking() { "Thinking" } else { "Thought" }}</summary>
                        <div class="reasoning-text markdown" inner_html=move || markdown::to_html(&reasoning.get())></div>
                    </details>
                </Show>
                {move || if is_agent() {
                    view! { <div class="text markdown" inner_html=move || markdown::to_html(&text.get().unwrap_or_default())></div> }.into_any()
                } else {
                    view! {
                        <span class="text">
                            {move || if stop.get() {
                                STOPPED.to_owned()
                            } else if continues.get() {
                                CONTINUED.to_owned()
                            } else {
                                text.get().unwrap_or_default()
                            }}
                        </span>
                    }
                    .into_any()
                }}
                <For
                    each=move || call_ids.get()
                    key=String::clone
                    children=move |call_id| view! { <ToolCallView session session_id=session_id.clone() message_id=message_id.clone() call_id on_open/> }
                />
                {reactions}
                <Show when=move || is_unsent.get()>
                    <div class="meta pending">
                        {move || if client.connected.get() { "Sending…" } else { "Not sent yet: waiting for a connection" }}
                    </div>
                </Show>
                <Show when=move || !summary().is_empty()>
                    <div class="meta" title=move || metadata.with(details)>{summary}</div>
                </Show>
            </div>
        </li>
    }
}

/// The emoji offered first when adding a reaction; any other can be typed, as itself or its shortcode.
const QUICK_REACTIONS: &[&str] = &["👍", "❤️", "😂", "🎉", "👀", "✅"];

/// A message's reactions, each emoji with how many added it, which the user's own toggles, and a button to add another from a picker.
///
/// The button shows on hover or focus, or always where there's no hovering, and the picker closes once an emoji is chosen, on Escape, or when focus leaves it.
#[component]
fn Reactions(
    session_id: SessionId,
    message_id: String,
    message: Memo<Option<Message>>,
) -> impl IntoView {
    let client = expect_context::<Client>();
    let reactable = Memo::new(move |_| {
        message.with(|m| {
            m.as_ref()
                .is_some_and(|m| m.reactable() && m.status == MessageStatus::Complete)
        })
    });
    let grouped = Memo::new(move |_| {
        message.with(|m| {
            m.as_ref()
                .map(|m| {
                    m.reactions_by_emoji()
                        .into_iter()
                        .map(|(emoji, by)| {
                            let mine = by.contains(&&Author::User);
                            let names: Vec<&str> = by.iter().map(|a| a.label()).collect();
                            (emoji.to_owned(), by.len(), mine, names.join(", "))
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        })
    });
    let open = RwSignal::new(false);
    let typed = RwSignal::new(String::new());
    let react = Callback::new(move |emoji: String| {
        client.react(&session_id, &message_id, &emoji);
    });
    let close = move || {
        open.set(false);
        typed.set(String::new());
    };
    let pick = move |emoji: String| {
        react.run(emoji);
        close();
    };
    let chips = move || {
        grouped
            .get()
            .into_iter()
            .map(|(emoji, count, mine, names)| {
                let label = format!("{emoji} from {names}");
                let toggle = emoji.clone();
                view! {
                    <button
                        type="button"
                        class="reaction"
                        class:mine=mine
                        title=names
                        aria-label=label
                        aria-pressed=if mine { "true" } else { "false" }
                        on:click=move |_| react.run(toggle.clone())
                    >
                        {emoji}
                        {(count > 1).then(|| view! { <span class="count">{count}</span> })}
                    </button>
                }
            })
            .collect_view()
    };
    let quick = move || {
        QUICK_REACTIONS
            .iter()
            .map(|emoji| {
                view! {
                    <button type="button" role="menuitem" on:click=move |_| pick((*emoji).to_owned())>{*emoji}</button>
                }
            })
            .collect_view()
    };
    let valid = Memo::new(move |_| typed.with(|t| schema::emoji(t).map(str::to_owned)));
    let submit = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        if let Some(emoji) = valid.get_untracked() {
            pick(emoji);
        }
    };
    let focusout = move |ev: leptos::ev::FocusEvent| {
        if !focus_stays_inside(&ev) {
            close();
        }
    };
    view! {
        <Show when=move || reactable.get()>
            <div
                class="reactions"
                class:empty=move || grouped.with(Vec::is_empty)
                class:open=move || open.get()
                on:focusout=focusout
                on:keydown=move |ev: leptos::ev::KeyboardEvent| if ev.key() == "Escape" { close() }
            >
                {chips}
                <button
                    type="button"
                    class="add-reaction"
                    aria-label="Add a reaction"
                    aria-haspopup="menu"
                    aria-expanded=move || if open.get() { "true" } else { "false" }
                    on:click=move |_| if open.get_untracked() { close() } else { open.set(true) }
                >
                    "+"
                </button>
                <Show when=move || open.get()>
                    <div class="picker" role="menu">
                        <div class="quick">{quick}</div>
                        <form on:submit=submit>
                            <input
                                type="text"
                                placeholder="emoji or :shortcode:"
                                aria-label="Another emoji, or its shortcode"
                                prop:value=move || typed.get()
                                on:input=move |ev| typed.set(event_target_value(&ev))
                            />
                            <button type="submit" disabled=move || valid.with(Option::is_none)>
                                {move || valid.get().unwrap_or_else(|| "Add".to_owned())}
                            </button>
                        </form>
                    </div>
                </Show>
            </div>
        </Show>
    }
}

/// A reply's tool call with its result, as its tool's renderer draws it, folded to a summary until clicked.
#[component]
fn ToolCallView(
    session: Memo<Option<Session>>,
    session_id: SessionId,
    message_id: String,
    call_id: String,
    on_open: Option<Callback<SessionId>>,
) -> impl IntoView {
    let client = expect_context::<Client>();
    let expanded = RwSignal::new(false);
    let call_for_tokens = call_id.clone();
    // A fetch the user's grants refused, by the URL it asked for and the template of the agent asking.
    let refused = Memo::new({
        let message_id = message_id.clone();
        let call_id = call_id.clone();
        move |_| {
            session.with(|s| {
                let s = s.as_ref()?;
                let message = s.messages.iter().find(|m| m.id == message_id)?;
                let call = message.calls.iter().find(|c| c.id == call_id)?;
                if !matches!(call.name.as_str(), "fetch" | "download") {
                    return None;
                }
                let result = s.result(&call.id)?.result.as_ref()?;
                if !result.failed {
                    return None;
                }
                let url = call.parsed_arguments()?.get("url")?.as_str()?.to_owned();
                Some((template_of(s), url))
            })
        }
    });
    let lines = Memo::new(move |_| {
        let expanded = expanded.get();
        session
            .with(|s| {
                let s = s.as_ref()?;
                let message = s.messages.iter().find(|m| m.id == message_id)?;
                let call = message.calls.iter().find(|c| c.id == call_id)?;
                let result = s.result(&call.id);
                let state = State::of(message.status, result.map(|r| r.status));
                Some(fools_bar_tools::render(
                    call,
                    result.and_then(|r| r.result.as_ref()),
                    state,
                    expanded,
                ))
            })
            .unwrap_or_default()
    });
    // How much of the context the call and its result take, where it was counted.
    let tokens = Memo::new(move |_| {
        session.with(|s| {
            let result = s.as_ref()?.result(&call_for_tokens)?;
            result.metadata.tokens.map(|n| match n {
                1 => "1 token".to_owned(),
                n => format!("{} tokens", short_count(n)),
            })
        })
    });
    view! {
        <div
            class="tool"
            class:expanded=move || expanded.get()
            on:click=move |_| expanded.update(|e| *e = !*e)
        >
            {move || tokens.get().map(|tokens| view! { <span class="tool-tokens">{tokens}</span> })}
            {move || lines.get().into_iter().map(|line| line_view(line, on_open)).collect_view()}
            {move || refused.get().and_then(|(template, url)| ask_again(client, &session_id, &template, &url))}
        </div>
    }
}

/// A line a renderer drew, its spans that link to a session going there through `on_open`, if there's somewhere to go, and those that link to a page the server serves opening it beside the session.
fn line_view(line: Line, on_open: Option<Callback<SessionId>>) -> impl IntoView {
    let spans = line
        .into_iter()
        .map(|span| {
            let class = format!(
                "styled-{}{}",
                span.style.name(),
                if span.bold { " bold" } else { "" }
            );
            let target = span
                .session
                .as_deref()
                .and_then(|s| SessionId::parse(s).ok());
            if let Some(href) = span.href {
                // Opens beside the session, as a repository's patch does; the tool folds and unfolds on a click anywhere else in it.
                return view! {
                    <a class=class href=href target="_blank" rel="noopener" on:click=|ev| ev.stop_propagation()>{span.text}</a>
                }
                .into_any();
            }
            match target {
                Some(id) => session_link(id, Some(class), None, on_open, span.text).into_any(),
                None => view! { <span class=class>{span.text}</span> }.into_any(),
            }
        })
        .collect_view();
    view! { <div class="tool-line">{spans}</div> }
}

/// How much of its context each agent's latest finished reply filled, for those whose provider counted it, in the order the agents first replied.
fn context_usages(session: &Session) -> Vec<(Author, ContextUsage)> {
    let mut usages: Vec<(Author, ContextUsage)> = Vec::new();
    let replies = session
        .messages
        .iter()
        .filter(|m| matches!(m.author, Author::Agent(_)) && m.status != MessageStatus::Streaming);
    for message in replies {
        let Some(usage) = message.metadata.context_usage() else {
            continue;
        };
        match usages
            .iter_mut()
            .find(|(author, _)| *author == message.author)
        {
            Some((_, latest)) => *latest = usage,
            None => usages.push((message.author.clone(), usage)),
        }
    }
    usages
}

/// What share of `of` a count is, such as `4%`.
fn share(n: u64, of: u64) -> String {
    match of {
        0 => String::new(),
        of => format!("{:.0}%", n as f64 * 100.0 / of as f64),
    }
}

/// One agent's context usage: how much of the whole it filled, and a bar and a row for each kind of message it was filled with.
///
/// The bar spans the whole context where its size is known, and otherwise just what was used.
fn context_view(label: Option<String>, usage: ContextUsage) -> impl IntoView {
    // The reply's own tokens are shown under it, so this is the prompt it was given.
    let prompt = usage.used - usage.reply;
    let span = usage.window.unwrap_or(prompt).max(prompt).max(1);
    let total = match usage.window.filter(|w| *w > 0) {
        Some(window) => format!(
            "{} of {} tokens · {:.0}%",
            short_count(prompt),
            short_count(window),
            prompt as f64 * 100.0 / window as f64
        ),
        None => format!("{} tokens", short_count(prompt)),
    };
    let title = if usage.exact {
        "Each kind's share of the prompt was counted by the model's tokenizer"
    } else {
        "Each kind's share of the prompt is estimated from its characters"
    };
    let parts: Vec<(&'static str, &'static str, u64)> = usage
        .kinds
        .iter()
        .map(|(kind, n)| (kind.as_str(), kind.label(), *n))
        .filter(|(_, _, n)| *n > 0)
        .collect();
    let segments = parts
        .iter()
        .map(|(class, name, n)| {
            let width = format!("{:.3}%", *n as f64 * 100.0 / span as f64);
            let title = format!("{name}: {} · {}", short_count(*n), share(*n, prompt));
            view! { <span class=format!("segment {class}") style:width=width title=title></span> }
        })
        .collect_view();
    let rows = parts
        .iter()
        .map(|(class, name, n)| {
            view! {
                <li>
                    <span class=format!("swatch {class}") aria-hidden="true"></span>
                    <span class="kind">{*name}</span>
                    <span class="count">{short_count(*n)}</span>
                    <span class="share">{share(*n, prompt)}</span>
                </li>
            }
        })
        .collect_view();
    view! {
        <div class="context" title=title>
            {label.map(|label| view! { <div class="agent">{label}</div> })}
            <div class="total">{total}</div>
            <div class="bar" aria-hidden="true">{segments}</div>
            <ul class="kinds">{rows}</ul>
        </div>
    }
}

/// Everything recorded about how a reply was generated, a line each, for the tooltip of its summary.
fn details(metadata: &Metadata) -> String {
    let report = &metadata.report;
    let model = match (&metadata.provider, &metadata.model) {
        (Some(provider), Some(model)) => Some(format!("{provider} / {model}")),
        (provider, model) => provider.clone().or(model.clone()),
    };
    let prompt = report.prompt_tokens.map(|n| match report.cached_tokens {
        Some(cached) if cached > 0 => format!("{n} ({cached} cached)"),
        _ => n.to_string(),
    });
    let ms = |ms: Option<f64>| ms.map(|ms| format!("{:.2} s", ms / 1000.0));
    [
        ("Model", model),
        ("Answered as", report.response_model.clone()),
        ("Prompt tokens", prompt),
        (
            "Generated tokens",
            report.completion_tokens.map(|n| n.to_string()),
        ),
        (
            "Context",
            metadata.context_usage().map(|usage| match usage.window {
                Some(window) => format!("{} of {window} tokens", usage.used),
                None => format!("{} tokens", usage.used),
            }),
        ),
        ("Prompt time", ms(report.prompt_ms)),
        ("Generation time", ms(report.generation_ms)),
        (
            "Speed",
            report
                .tokens_per_second()
                .map(|r| format!("{r:.1} tokens/s")),
        ),
        ("Finish reason", report.finish_reason.clone()),
        ("Fingerprint", report.fingerprint.clone()),
        ("Completion id", report.response_id.clone()),
    ]
    .into_iter()
    .filter_map(|(label, value)| Some(format!("{label}: {}", value?)))
    .collect::<Vec<_>>()
    .join("\n")
}

/// Whether a session's details show beside it, remembered between sessions and visits where there's room for them beside the session.
///
/// Where there isn't, on a phone, they cover the session when shown, so they start hidden on each session opened and showing them isn't remembered.
mod details {
    #[cfg(target_arch = "wasm32")]
    fn narrow() -> bool {
        // Matches the stylesheet's breakpoint for a phone.
        leptos::prelude::window()
            .match_media("(max-width: 40rem)")
            .ok()
            .flatten()
            .is_some_and(|m| m.matches())
    }

    #[cfg(target_arch = "wasm32")]
    pub fn initially_shown() -> bool {
        !narrow() && crate::storage::details_shown().unwrap_or(true)
    }

    #[cfg(target_arch = "wasm32")]
    pub fn remember(shown: bool) {
        if !narrow() {
            crate::storage::set_details_shown(shown);
        }
    }

    /// Natively there's nowhere to remember it, and the details show as they first do on a wide screen.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn initially_shown() -> bool {
        true
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn remember(_shown: bool) {}
}

#[cfg(test)]
mod tests {
    use super::byte_offset;

    #[test]
    fn counts_the_cursor_in_bytes() {
        assert_eq!(byte_offset("/a ü b", 3), 3);
        assert_eq!(byte_offset("/a ü b", 4), 5);
        assert_eq!(byte_offset("😀x", 2), 4);
        assert_eq!(byte_offset("ab", 9), 2);
    }
}
