//! Clients telling servers apart by their state's id, and refusing servers of other versions, before sending anything.

mod common;

use common::{Client, TestServer, echo};
use fools_bar_protocol::replica::ReceiveError;
use fools_bar_protocol::schema::{self, Index};
use fools_bar_protocol::wire::{
    self, DecodeError, Hello, Incompatible, PROTOCOL_VERSION, ServerMessage,
};
use fools_bar_protocol::{DocId, Replica, ServerId, SessionId};

fn sessions(r: &Replica) -> Option<usize> {
    if !r.loaded(&DocId::Index) {
        return None;
    }
    Some(Index::read(r.doc(&DocId::Index)?).ok()?.sessions.len())
}

#[tokio::test(start_paused = true)]
async fn keeps_its_id_across_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let server = TestServer::start(dir.path(), echo(true));
    let mut client = Client::connect(&server.socket).await;
    let session = client.create_session(1, "kept").await;
    client.open(&session).await;
    let id = client.replica.server().cloned().unwrap();
    server.stop().await;

    let server = TestServer::start(dir.path(), echo(true));
    client.reconnect(&server.socket).await;
    client.wait_for(|r| r.greeted().then_some(())).await;
    assert_eq!(client.replica.server(), Some(&id));
    // The same server, so the copies carry on syncing with it.
    assert!(client.replica.is_open(&DocId::Session(session)));
    server.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_wiped_server_gets_nothing_from_before() {
    let dir = tempfile::tempdir().unwrap();
    let server = TestServer::start(dir.path(), echo(true));
    let mut client = Client::connect(&server.socket).await;
    let session = client.create_session(1, "before").await;
    client.open(&session).await;
    client.wait_for(|r| (sessions(r)? == 1).then_some(())).await;
    let before = client.replica.server().cloned().unwrap();
    server.stop().await;

    std::fs::remove_dir_all(dir.path().join("state")).unwrap();
    let server = TestServer::start(dir.path(), echo(true));
    // Made while disconnected, so it's waiting to be sent when the server greets the reconnect.
    client.replica.change(&DocId::Index, |tx| {
        schema::add_session(tx, &SessionId::from_bytes([2; 8]), "offline", 0)
    });
    client.reconnect(&server.socket).await;
    client.wait_for(|r| r.greeted().then_some(())).await;
    assert_ne!(client.replica.server(), Some(&before));
    assert_eq!(client.replica.open_docs().count(), 0);

    client.replica.open(DocId::Index);
    client.flush().await;
    assert_eq!(client.wait_for(sessions).await, 0);
    let mut other = Client::connect(&server.socket).await;
    assert_eq!(other.wait_for(sessions).await, 0);
    server.stop().await;
}

#[test]
fn a_server_of_another_schema_is_refused_before_anything_is_sent() {
    let mut replica = Replica::new();
    replica.open(DocId::Index);
    let hello = Hello {
        schema: schema::VERSION + 1,
        ..Hello::new(ServerId::from_bytes([1; 16]), None)
    };
    let refused = replica.receive(ServerMessage::Hello(hello)).unwrap_err();
    let ReceiveError::Incompatible(incompatible) = refused else {
        panic!("refused for {refused}");
    };
    assert!(incompatible.server_is_newer());
    assert!(!replica.greeted());
    assert!(replica.take_outgoing().is_empty());
}

#[test]
fn a_server_of_another_protocol_is_refused_whatever_its_hello_holds() {
    // A later protocol's hello, whose fields after its version this one can't read.
    let mut bytes = wire::encode(&(0u32, PROTOCOL_VERSION + 1));
    bytes.extend_from_slice(&[0xff; 4]);
    let Err(DecodeError::Incompatible(incompatible)) = wire::decode_server(&bytes) else {
        panic!("decoded a later protocol's hello");
    };
    assert_eq!(
        incompatible,
        Incompatible {
            protocol: PROTOCOL_VERSION + 1,
            schema: None,
        }
    );
    assert!(incompatible.server_is_newer());
}

#[test]
fn sync_before_hello_is_refused() {
    let mut replica = Replica::new();
    replica.open(DocId::Index);
    let refused = replica
        .receive(ServerMessage::Sync(DocId::Index, Vec::new()))
        .unwrap_err();
    assert!(matches!(refused, ReceiveError::NotGreeted));
}
