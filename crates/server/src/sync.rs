//! The sync WebSocket: one connection per client, carrying sync for every document it has open.
//!
//! Every connection starts with the server's hello, naming the state and the versions the client checks before it sends anything.

use std::collections::HashMap;
use std::sync::Arc;

use automerge::sync;
use axum::extract::ws::{Message, WebSocket};
use fools_bar_protocol::DocId;
use fools_bar_protocol::wire::{self, ClientMessage, Hello, ServerMessage};
use futures::StreamExt;
use tokio_stream::StreamMap;
use tokio_stream::wrappers::WatchStream;
use tokio_util::sync::CancellationToken;

use crate::store::{Entry, Store};

struct Peer {
    entry: Arc<Entry>,
    state: sync::State,
}

pub async fn serve(ws: WebSocket, store: Arc<Store>, shutdown: CancellationToken) {
    if let Err(e) = run(ws, &store, &shutdown).await {
        tracing::debug!("sync connection ended: {e:#}");
    }
}

async fn run(mut ws: WebSocket, store: &Store, shutdown: &CancellationToken) -> anyhow::Result<()> {
    let mut peers: HashMap<DocId, Peer> = HashMap::new();
    // Yields a document's id when it's opened and after each change to it.
    let mut changes: StreamMap<DocId, WatchStream<()>> = StreamMap::new();
    let hello = ServerMessage::Hello(Hello::new(store.id().clone()));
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
                    Message::Binary(bytes) => handle(wire::decode(&bytes)?, store, &mut peers, &mut changes)?,
                    Message::Close(_) => return Ok(()),
                    _ => None,
                }
            }
        };
        if let Some(id) = to_send
            && let Some(peer) = peers.get_mut(&id)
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
) -> anyhow::Result<Option<DocId>> {
    Ok(match message {
        ClientMessage::Open(id) => {
            let entry = store.get(&id)?;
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
