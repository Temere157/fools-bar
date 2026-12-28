//! The connection to the server, over the browser's WebSocket.

use fools_bar_protocol::Replica;
use fools_bar_protocol::wire::{self, SYNC_PATH};
use leptos::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use web_sys::{BinaryType, MessageEvent, WebSocket};

use crate::Client;

/// The sync URL, relative to the page, so the UI works behind a proxy that serves it under a path.
fn sync_url() -> Option<String> {
    let location = window().location();
    let url =
        web_sys::Url::new_with_base(SYNC_PATH.trim_start_matches('/'), &location.href().ok()?)
            .ok()?;
    url.set_protocol(if url.protocol() == "https:" {
        "wss:"
    } else {
        "ws:"
    });
    Some(url.href())
}

/// Connects, and connects again a second after each time the connection drops.
pub fn connect(client: Client) {
    let Some(url) = sync_url() else {
        leptos::logging::error!("can't work out the sync URL");
        return;
    };
    let ws = match WebSocket::new(&url) {
        Ok(ws) => ws,
        Err(e) => {
            leptos::logging::error!("can't connect: {e:?}");
            retry(client);
            return;
        }
    };
    ws.set_binary_type(BinaryType::Arraybuffer);

    let send = {
        let ws = ws.clone();
        move |replica: &mut Replica| {
            if ws.ready_state() != WebSocket::OPEN {
                return;
            }
            for message in replica.take_outgoing() {
                let _ = ws.send_with_u8_array(&wire::encode(&message));
            }
        }
    };

    // Each connection's handlers live as long as the page; reconnects are rare enough that keeping them is fine.
    let on_open = Closure::<dyn FnMut()>::new({
        let send = send.clone();
        move || {
            client.set_flush(send.clone());
            client.update(Replica::reset);
        }
    });
    ws.set_onopen(Some(on_open.as_ref().unchecked_ref()));
    on_open.forget();

    let on_message = Closure::<dyn FnMut(MessageEvent)>::new({
        let ws = ws.clone();
        move |event: MessageEvent| {
            let Ok(buffer) = event.data().dyn_into::<js_sys::ArrayBuffer>() else {
                return;
            };
            let bytes = js_sys::Uint8Array::new(&buffer).to_vec();
            match wire::decode_server(&bytes) {
                Ok(message) => {
                    let was_connected = client.connected.get_untracked();
                    client.receive(message);
                    if !was_connected && client.connected.get_untracked() {
                        crate::storage::talked_to_server();
                    }
                    if client.incompatible.with_untracked(Option::is_some) {
                        let _ = ws.close();
                    }
                }
                Err(wire::DecodeError::Incompatible(e)) => {
                    client.refuse(e);
                    let _ = ws.close();
                }
                Err(e) => leptos::logging::warn!("{e}"),
            }
        }
    });
    ws.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
    on_message.forget();

    let on_close = Closure::<dyn FnMut()>::new(move || {
        client.set_flush(|_| {});
        client.connected.set(false);
        // Another try would reach the same server, which this page can't talk to.
        if client.incompatible.with_untracked(Option::is_none) {
            retry(client);
        }
    });
    ws.set_onclose(Some(on_close.as_ref().unchecked_ref()));
    on_close.forget();
}

fn retry(client: Client) {
    set_timeout(move || connect(client), std::time::Duration::from_secs(1));
}
