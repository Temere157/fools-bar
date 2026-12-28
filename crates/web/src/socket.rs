//! The connection to the server, over the browser's WebSocket.

use std::cell::Cell;
use std::time::Duration;

use fools_bar_protocol::Replica;
use fools_bar_protocol::wire::{self, SYNC_PATH};
use leptos::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use web_sys::{BinaryType, MessageEvent, WebSocket};

use crate::{Client, Reconnect};

/// The longest wait between tries, so a server that's been down a while is still found soon after it's back.
const MAX_WAIT_SECONDS: u32 = 30;

thread_local! {
    /// Tries in a row that haven't reached the server, each doubling the wait before the next.
    static FAILURES: Cell<u32> = const { Cell::new(0) };
    /// Counts down the wait before the next try, while there is one.
    static COUNTDOWN: Cell<Option<IntervalHandle>> = const { Cell::new(None) };
}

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

/// Connects, and connects again each time the connection drops, waiting longer after each try that fails.
pub fn connect(client: Client) {
    client.reconnect.set(Reconnect::Connecting);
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
                        FAILURES.set(0);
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

/// Waits before trying again, showing how long is left: a second after the first failure, doubling after each one after.
fn retry(client: Client) {
    let failures = FAILURES.get();
    FAILURES.set(failures + 1);
    let seconds = 1u32
        .checked_shl(failures)
        .map_or(MAX_WAIT_SECONDS, |s| s.min(MAX_WAIT_SECONDS));
    client.reconnect.set(Reconnect::Waiting { seconds });
    let countdown = set_interval_with_handle(
        move || match client.reconnect.get_untracked() {
            Reconnect::Waiting { seconds } if seconds > 1 => {
                client.reconnect.set(Reconnect::Waiting {
                    seconds: seconds - 1,
                });
            }
            _ => try_again(client),
        },
        Duration::from_secs(1),
    );
    match countdown {
        Ok(handle) => COUNTDOWN.set(Some(handle)),
        Err(e) => {
            leptos::logging::error!("can't wait to try again: {e:?}");
            connect(client);
        }
    }
}

/// Tries again straight away if waiting to; does nothing while connecting or connected.
///
/// A try brought forward that fails waits as long as the one it cut short, rather than twice as long.
pub fn retry_now(client: Client) {
    if COUNTDOWN.with(|c| c.get().is_some()) {
        FAILURES.set(FAILURES.get().saturating_sub(1));
        try_again(client);
    }
}

fn try_again(client: Client) {
    if let Some(countdown) = COUNTDOWN.take() {
        countdown.clear();
        connect(client);
    }
}
