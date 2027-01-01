//! The sync WebSocket: one connection per client, carrying sync for every document it has open.
//!
//! Every connection starts with the server's hello, naming the state and the versions the client checks before it sends anything.
//!
//! A deleted document is never synced: opening one is answered by saying it's gone, as is having one open when it's deleted, and what the client sends for it after that is ignored, as it may have been sent before the client heard.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use automerge::sync;
use axum::extract::ws::{Message, WebSocket};
use fools_bar_protocol::DocId;
use fools_bar_protocol::wire::{self, ClientMessage, Hello, ServerMessage};
use futures::StreamExt;
use tokio_stream::StreamMap;
use tokio_stream::wrappers::WatchStream;
use tokio_util::sync::CancellationToken;

use crate::store::{Entry, Gone, Store};

struct Peer {
    entry: Arc<Entry>,
    state: sync::State,
}

pub async fn serve(
    ws: WebSocket,
    store: Arc<Store>,
    web: Option<Arc<str>>,
    shutdown: CancellationToken,
) {
    if let Err(e) = run(ws, &store, web.as_deref(), &shutdown).await {
        tracing::debug!("sync connection ended: {e:#}");
    }
}

async fn run(
    mut ws: WebSocket,
    store: &Store,
    web: Option<&str>,
    shutdown: &CancellationToken,
) -> anyhow::Result<()> {
    let mut peers: HashMap<DocId, Peer> = HashMap::new();
    // The documents the client has been told are gone, whose sync is ignored.
    let mut gone: HashSet<DocId> = HashSet::new();
    // Yields a document's id when it's opened and after each change to it.
    let mut changes: StreamMap<DocId, WatchStream<()>> = StreamMap::new();
    let hello = ServerMessage::Hello(Hello::new(store.id().clone(), web.map(str::to_owned)));
    ws.send(Message::Binary(wire::encode(&hello).into()))
        .await?;

    loop {
        let to_send = tokio::select! {
            () = shutdown.cancelled() => {
                ws.send(Message::Close(None)).await?;
                return Ok(());
            }
            Some((id, ())) = changes.next() => Some(id),
            message = ws.next() => {
                let Some(message) = message else { return Ok(()) };
                match message? {
                    Message::Binary(bytes) => handle(wire::decode(&bytes)?, store, &mut peers, &mut changes, &gone)?,
                    Message::Close(_) => return Ok(()),
                    _ => None,
                }
            }
        };
        let Some(id) = to_send else { continue };
        // Opened since it was deleted, or deleted while open.
        if store.is_gone(&id) && !gone.contains(&id) {
            peers.remove(&id);
            changes.remove(&id);
            gone.insert(id.clone());
            let message = ServerMessage::Gone(id);
            ws.send(Message::Binary(wire::encode(&message).into()))
                .await?;
            continue;
        }
        if let Some(peer) = peers.get_mut(&id)
            && let Some(message) = peer.entry.sync_message(&mut peer.state)
        {
            let message = ServerMessage::Sync(id, message.encode());
            ws.send(Message::Binary(wire::encode(&message).into()))
                .await?;
        }
    }
}

/// Handles a message from the client, returning the document to send sync for, if any.
fn handle(
    message: ClientMessage,
    store: &Store,
    peers: &mut HashMap<DocId, Peer>,
    changes: &mut StreamMap<DocId, WatchStream<()>>,
    gone: &HashSet<DocId>,
) -> anyhow::Result<Option<DocId>> {
    Ok(match message {
        // Returned to be told it's gone.
        ClientMessage::Open(id) if store.is_gone(&id) => Some(id),
        ClientMessage::Open(id) => {
            // Removed since it was looked for just above.
            let entry = match store.get(&id) {
                Err(e) if e.is::<Gone>() => return Ok(Some(id)),
                entry => entry?,
            };
            // The stream yields once at the start, which sends the client its first sync message.
            changes.insert(id.clone(), WatchStream::new(entry.subscribe()));
            peers.insert(
                id,
                Peer {
                    entry,
                    state: sync::State::new(),
                },
            );
            None
        }
        ClientMessage::Close(id) => {
            peers.remove(&id);
            changes.remove(&id);
            None
        }
        ClientMessage::Sync(id, _) if gone.contains(&id) || store.is_gone(&id) => None,
        ClientMessage::Sync(id, bytes) => {
            let Some(peer) = peers.get_mut(&id) else {
                anyhow::bail!("sync for {id}, which isn't open");
            };
            peer.entry
                .receive(&mut peer.state, sync::Message::decode(&bytes)?)?;
            // The client may be waiting on a reply even if it brought nothing new.
            Some(id)
        }
    })
}
