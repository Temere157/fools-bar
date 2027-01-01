//! The MCP servers the server calls tools from: a page showing each one with its tools and buttons to sign in, sign out and list its tools again, and the cards asking the user to sign in for calls waiting on it.

use fools_bar_protocol::SessionId;
use fools_bar_protocol::mcp::{Action, Auth, Server, Tool};
use leptos::prelude::*;

use crate::Client;

/// How a server's state is summed up under its name.
fn status(server: &Server) -> String {
    match server.auth {
        Auth::OAuth if server.sign_in.is_some() => "Signing in".to_owned(),
        Auth::OAuth if server.signed_in && server.scopes.is_empty() => "Signed in".to_owned(),
        Auth::OAuth if server.signed_in => format!("Signed in for {}", server.scopes.join(", ")),
        Auth::OAuth => "Not signed in".to_owned(),
        Auth::None | Auth::Headers => format!("Uses {}", server.auth.label()),
    }
}

/// The words for what a tool says of itself.
fn annotations(tool: &Tool) -> Vec<&'static str> {
    let mut words = Vec::new();
    if tool.read_only {
        words.push("read-only");
    }
    if tool.destructive {
        words.push("destructive");
    }
    if tool.idempotent && !tool.read_only {
        words.push("idempotent");
    }
    words
}

/// The link to sign in with while signing in is under way, otherwise a button starting it.
fn sign_in(client: Client, server: &Server) -> AnyView {
    // The server only offers web links, and anything else is never made a link, such as a `javascript:` one.
    let link = server
        .sign_in
        .as_ref()
        .filter(|l| l.starts_with("https://") || l.starts_with("http://"));
    match link {
        Some(link) => view! {
            <a class="sign-in" href=link.clone() target="_blank" rel="noopener noreferrer">"Open the sign-in page"</a>
        }
        .into_any(),
        None => {
            let name = server.name.clone();
            let asked = server.wanted(Action::SignIn).is_some();
            let label = match (asked, server.signed_in) {
                (true, _) => "Signing in…",
                (false, true) => "Sign in again",
                (false, false) => "Sign in",
            };
            view! {
                <button type="button" class="sign-in" disabled=asked on:click=move |_| client.want_mcp(&name, Action::SignIn)>
                    {label}
                </button>
            }
            .into_any()
        }
    }
}

/// A button asking for `action` on `server`, showing it's under way until the server has acted on it.
fn action_button(
    client: Client,
    server: &Server,
    action: Action,
    label: &'static str,
    busy: &'static str,
) -> impl IntoView + use<> {
    let name = server.name.clone();
    let asked = server.wanted(action).is_some();
    view! {
        <button type="button" class=action.as_str() disabled=asked on:click=move |_| client.want_mcp(&name, action)>
            {if asked { busy } else { label }}
        </button>
    }
}

/// One server on the page.
fn server_section(client: Client, server: Server) -> impl IntoView {
    let actions = view! {
        <div class="actions">
            {(server.auth == Auth::OAuth).then(|| sign_in(client, &server))}
            {(server.auth == Auth::OAuth && (server.signed_in || server.sign_in.is_some()))
                .then(|| {
                    let label = if server.signed_in { "Sign out" } else { "Stop signing in" };
                    action_button(client, &server, Action::SignOut, label, "Signing out…")
                })}
            {action_button(client, &server, Action::Refresh, "List tools again", "Listing…")}
        </div>
    };
    let waiting = (!server.waiting.is_empty()).then(|| {
        let n = server.waiting.len();
        let calls = if n == 1 { "call is" } else { "calls are" };
        view! { <p class="waiting">{format!("{n} {calls} waiting for you to sign in.")}</p> }
    });
    let tools = if server.tools.is_empty() {
        let none = match server.listed {
            Some(_) => "It offers no tools.",
            None => "Its tools haven't been listed yet.",
        };
        view! { <p class="placeholder">{none}</p> }.into_any()
    } else {
        let rows = server
            .tools
            .iter()
            .map(|tool| {
                let notes = annotations(tool)
                    .into_iter()
                    .map(|w| view! { <span class=format!("note {w}")>{w}</span> })
                    .collect_view();
                let description = (!tool.description.is_empty())
                    .then(|| view! { <p class="description">{tool.description.clone()}</p> });
                view! {
                    <li class="mcp-tool">
                        <div class="name">
                            <code>{tool.original.clone()}</code>
                            {(tool.name != format!("{}__{}", server.name, tool.original))
                                .then(|| view! { " " <span class="offered">{format!("offered as {}", tool.name)}</span> })}
                            {notes}
                        </div>
                        {description}
                    </li>
                }
            })
            .collect_view();
        view! { <ul class="mcp-tools">{rows}</ul> }.into_any()
    };
    view! {
        <section class="mcp-server" aria-label=server.name.clone()>
            <h3>{server.name.clone()}</h3>
            <p class="url"><code>{server.url.clone()}</code></p>
            <p class="status">{status(&server)}</p>
            {server.error.clone().map(|e| view! { <p class="error">{e}</p> })}
            {waiting}
            {actions}
            {tools}
        </section>
    }
}

/// The MCP servers the server is configured with, each with its tools and what can be done with it.
#[component]
pub fn McpView(#[prop(optional, into)] on_back: Option<Callback<()>>) -> impl IntoView {
    let client = expect_context::<Client>();
    let servers = Memo::new(move |_| client.mcp().servers);
    view! {
        <section class="page mcp">
            <header>
                {on_back.map(|back| view! {
                    <button type="button" class="back" aria-label="Back to sessions" on:click=move |_| back.run(())>"‹"</button>
                })}
                <h2>"MCP servers"</h2>
            </header>
            <div class="page-body">
                <p class="explain">"The servers agents can call tools from. A template names a server to offer all its tools, or one of them as server__tool."</p>
                <Show
                    when=move || servers.with(|s| !s.is_empty())
                    fallback=|| view! { <p class="placeholder">"No MCP servers are configured."</p> }
                >
                    {move || servers.get().into_iter().map(|s| server_section(client, s)).collect_view()}
                </Show>
            </div>
        </section>
    }
}

/// A card asking the user to sign in to `server`, for the calls waiting on it, or only those of `session`.
#[component]
pub fn SignInCard(server: String, #[prop(optional)] session: Option<SessionId>) -> impl IntoView {
    let client = expect_context::<Client>();
    let found = Memo::new(move |_| client.mcp().get(&server).cloned());
    move || {
        found.get().map(|server| {
            let mut agents: Vec<&str> = server
                .waiting
                .iter()
                .filter(|w| session.as_ref().is_none_or(|s| *s == w.session))
                .map(|w| w.agent.as_str())
                .collect();
            agents.sort_unstable();
            agents.dedup();
            let agents = agents.join(", ");
            view! {
                <div class="request sign-in-request" role="group" aria-label=format!("Sign in to {}", server.name)>
                    <p class="asking">
                        <strong>{agents}</strong>
                        " is waiting for you to sign in to "
                        <code>{server.name.clone()}</code>
                    </p>
                    {server.error.clone().map(|e| view! { <p class="reason">{e}</p> })}
                    <div class="actions">{sign_in(client, &server)}</div>
                </div>
            }
        })
    }
}

/// How many servers have calls waiting on the user to sign in, for the count of what's waiting on them.
pub fn waiting_count(client: Client) -> usize {
    client.mcp().needing_user().len()
}
