//! A connection to the server's sync WebSocket over its Unix socket.

use std::io;
use std::path::Path;

use futures::{SinkExt, StreamExt};
use tokio::net::UnixStream;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::{self, Message};

use crate::Replica;
use crate::wire::{self, ClientMessage, SYNC_PATH, ServerMessage};

pub struct Connection {
    ws: WebSocketStream<UnixStream>,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("couldn't connect: {0}")]
    Connect(#[from] io::Error),
    #[error(transparent)]
    WebSocket(#[from] tungstenite::Error),
    #[error(transparent)]
    Decode(#[from] wire::DecodeError),
    #[error("server closed the connection")]
    Closed,
}

impl Connection {
    /// Connects to the server listening on `socket`, and starts the replica's sync over on it once the server's hello arrives.
    pub async fn connect(socket: &Path, replica: &mut Replica) -> Result<Self, Error> {
        let stream = UnixStream::connect(socket).await?;
        // The host is never looked at; it's only there to make a valid URL.
        let (ws, _) =
            tokio_tungstenite::client_async(format!("ws://localhost{SYNC_PATH}"), stream).await?;
        let mut connection = Self { ws };
        replica.reset();
        connection.send(replica).await?;
        Ok(connection)
    }

    /// Sends everything the replica has queued.
    pub async fn send(&mut self, replica: &mut Replica) -> Result<(), Error> {
        self.send_messages(replica.take_outgoing()).await
    }

    /// Sends messages taken from a replica.
    pub async fn send_messages(&mut self, messages: Vec<ClientMessage>) -> Result<(), Error> {
        for message in messages {
            self.ws
                .feed(Message::Binary(wire::encode(&message).into()))
                .await?;
        }
        self.ws.flush().await?;
        Ok(())
    }

    /// Waits for the next message from the server.
    ///
    /// Cancel-safe, so it can be raced against other events; hand the result to [`Replica::receive`] and then [`Connection::send`] the reply.
    pub async fn next_message(&mut self) -> Result<ServerMessage, Error> {
        loop {
            match self.ws.next().await.ok_or(Error::Closed)?? {
                Message::Binary(bytes) => return Ok(wire::decode_server(&bytes)?),
                Message::Close(_) => return Err(Error::Closed),
                _ => {}
            }
        }
    }
}
