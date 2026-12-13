//! The web UI: the same sessions as the terminal client, in a browser.
//!
//! It runs in the browser as WebAssembly, holding its own copies of the documents and syncing them with the server over a WebSocket, like the terminal client does over its Unix socket.
//! Its components are built with Leptos, whose fine-grained reactivity edits the DOM nodes a change touches and nothing else, so a streaming reply updates one text node per piece.

mod client;
mod ui;

#[cfg(target_arch = "wasm32")]
mod socket;

pub use client::{CLIENT, Client, Sources};
pub use ui::{App, SessionView};

/// Mounts the UI on the page and connects it to the server it was loaded from.
#[cfg(target_arch = "wasm32")]
pub fn start() {
    use leptos::prelude::*;

    console_error_panic_hook::set_once();
    leptos::mount::mount_to_body(|| {
        let client = Client::new(Sources::browser());
        socket::connect(client);
        provide_context(client);
        view! { <App/> }
    });
}
