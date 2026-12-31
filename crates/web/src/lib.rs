//! The web UI: the same sessions as the terminal client, in a browser.
//!
//! It runs in the browser as WebAssembly, holding its own copies of the documents and syncing them with the server over a WebSocket, like the terminal client does over its Unix socket.
//! Its components are built with Leptos, whose fine-grained reactivity edits the DOM nodes a change touches and nothing else, so a streaming reply updates one text node per piece.

mod client;
mod copies;
mod grants;
mod markdown;
mod mcp;
mod route;
mod ui;

#[cfg(target_arch = "wasm32")]
mod socket;
#[cfg(target_arch = "wasm32")]
mod storage;

pub use client::{CLIENT, Client, Reconnect, Sources};
pub use copies::Storage;
pub use grants::{GrantsView, RequestCard, RequestsView, SessionGrantsView};
pub use mcp::{McpView, SignInCard};
pub use ui::{App, CommandHelp, SessionMenu, SessionView};

/// Mounts the UI on the page and connects it to the server it was loaded from.
#[cfg(target_arch = "wasm32")]
pub fn start() {
    use leptos::prelude::*;

    console_error_panic_hook::set_once();
    leptos::mount::mount_to_body(|| {
        let client = Client::new(Sources::browser());
        // A page opened in the background hasn't been seen yet.
        client.set_visible(document().visibility_state() == web_sys::VisibilityState::Visible);
        // Stored now and then rather than on every change, as a streaming reply changes many times a second, and when the page is hidden, since a phone may then close it without warning.
        set_interval(move || client.store(), std::time::Duration::from_secs(5));
        window_event_listener(leptos::ev::pagehide, move |_| client.store());
        window_event_listener(leptos::ev::visibilitychange, move |_| {
            client.store();
            let visible = document().visibility_state() == web_sys::VisibilityState::Visible;
            client.set_visible(visible);
            // A phone coming back to the page may have been waiting a long while to try again.
            if visible {
                client.retry();
            }
        });
        // The device getting a network back is the likeliest time the server can be reached again.
        window_event_listener(leptos::ev::online, move |_| client.retry());
        client.set_retry(move || socket::retry_now(client));
        socket::connect(client);
        provide_context(client);
        view! { <App/> }
    });
}
