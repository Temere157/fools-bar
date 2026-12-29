//! Agents creating sessions: the new session listed with a link back to the one that created it, holding the creating agent's message, and made only once however often the call is run.

mod common;

use std::path::{Path, PathBuf};

use common::{Client, TestServer, echo};
use fools_bar_protocol::schema::{
    self, Author, Index, Instance, Link, LinkKind, MessageStatus, Session,
};
use fools_bar_protocol::{DocId, SessionId};
use fools_bar_server::Providers;

/// An agents directory in `dir` whose `default` template can create sessions, beside a `helper` with no tools.
fn agents(dir: &Path) -> PathBuf {
    let agents = dir.join("agents");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("default.md"),
        "---\ntools:\n  - create_session\n---\n",
    )
    .unwrap();
    std::fs::write(agents.join("helper.md"), "---\n---\n").unwrap();
    agents
}

const CALL: &str = r#"!call create_session {"title": "helping", "message": "please help", "agents": ["helper"], "repositories": [{"url": "https://example.com/a.git", "branch": "dev"}]}"#;

/// Waits until the session holds `n` messages and its last is finished.
async fn wait_for_messages(client: &mut Client, id: &SessionId, n: usize) -> Session {
    client
        .wait_session(id, |s| {
            let last = s.messages.last()?;
            (s.messages.len() == n && last.status != MessageStatus::Streaming).then(|| s.clone())
        })
        .await
}

/// The session other than `creator` in the index, once there is one.
async fn wait_for_created(client: &mut Client, creator: &SessionId) -> SessionId {
    client
        .wait_for(|r| {
            let index = Index::read(r.doc(&DocId::Index)?).ok()?;
            let entry = index.sessions.iter().find(|e| &e.id != creator)?;
            Some(entry.id.clone())
        })
        .await
}

#[tokio::test(start_paused = true)]
async fn creates_a_session_linked_to_its_creator() {
    let dir = tempfile::tempdir().unwrap();
    let server = TestServer::with_agents(
        dir.path(),
        Providers::single(echo(true), "test"),
        Some(agents(dir.path())),
    );
    let mut client = Client::connect(&server.socket).await;

    let creator = client.create_session(1, "lead").await;
    client.post(&creator, "m1", CALL).await;
    let s = wait_for_messages(&mut client, &creator, 4).await;
    let created = wait_for_created(&mut client, &creator).await;
    client.open(&created).await;
    let new = wait_for_messages(&mut client, &created, 3).await;
    server.stop().await;

    let result = s.messages[2].result.as_ref().unwrap();
    assert!(!result.failed, "{result:?}");
    assert_eq!(result.details["id"], created.as_str());
    assert_eq!(
        s.messages[3].text,
        format!(
            "Created session {created} (helping), which has your message. If its agent can send messages, its answer will arrive as a message to you; otherwise read its session to see how it went.\n\n(Finished at 2023-11-14T22:13:20Z.)"
        )
    );

    let index = client.index();
    let entry = index.get(&created).unwrap();
    assert_eq!(entry.title, "helping");
    assert_eq!(
        entry.links,
        [Link {
            kind: LinkKind::CreatedBy,
            session: creator.clone(),
            agent: None,
            other_agent: Some("default".to_owned()),
        }]
    );
    assert_eq!(index.creator(&created).unwrap().id, creator);

    assert_eq!(
        new.agents,
        [Instance {
            id: "helper".to_owned(),
            template: "helper".to_owned(),
        }]
    );
    assert_eq!(new.repositories.len(), 1);
    assert_eq!(new.repositories[0].url, "https://example.com/a.git");
    assert_eq!(new.repositories[0].branch.as_deref(), Some("dev"));
    let [first, notice, reply] = &new.messages[..] else {
        panic!("{:?}", new.messages);
    };
    assert_eq!(first.author, Author::in_session(&creator, "default"));
    assert_eq!(first.recipient, None);
    assert_eq!(first.text, "please help");
    // Its agent is told of its repository before it first replies.
    assert_eq!(notice.author, Author::System("repositories".to_owned()));
    assert!(notice.informs);
    assert_eq!(
        notice.text,
        "The repository a was added to this session, from https://example.com/a.git, branch dev. It will be cloned into /workspace/a before the next command runs."
    );
    assert_eq!(reply.author, Author::Agent("helper".to_owned()));
}

#[tokio::test(start_paused = true)]
async fn creates_the_session_once_when_run_again() {
    let dir = tempfile::tempdir().unwrap();
    let server = TestServer::with_agents(
        dir.path(),
        Providers::single(echo(true), "test"),
        Some(agents(dir.path())),
    );
    let mut client = Client::connect(&server.socket).await;

    let creator = client.create_session(1, "lead").await;
    client.post(&creator, "m1", CALL).await;
    let s = wait_for_messages(&mut client, &creator, 4).await;
    let created = wait_for_created(&mut client, &creator).await;

    // As if the server crashed just before recording the result: the result left streaming, and the reply after it set aside, as cut off.
    let (result, reply) = (s.messages[2].id.clone(), s.messages[3].id.clone());
    client
        .replica
        .change(&DocId::Session(creator.clone()), |tx| {
            schema::set_message_status(tx, &result, MessageStatus::Streaming);
            schema::set_message_status(tx, &reply, MessageStatus::Interrupted);
        });
    client.flush().await;
    let s = client
        .wait_session(&creator, |s| {
            (s.messages[2].status == MessageStatus::Complete).then(|| s.clone())
        })
        .await;
    client.open(&created).await;
    let new = wait_for_messages(&mut client, &created, 3).await;
    server.stop().await;

    assert_eq!(s.messages[2].status, MessageStatus::Complete);
    assert_eq!(
        s.messages[2].result.as_ref().unwrap().details["id"],
        created.as_str()
    );
    assert_eq!(client.index().sessions.len(), 2);
    let firsts = new
        .messages
        .iter()
        .filter(|m| m.author == Author::in_session(&creator, "default"))
        .count();
    assert_eq!(firsts, 1, "{:?}", new.messages);
}

#[tokio::test(start_paused = true)]
async fn refuses_unknown_templates() {
    let dir = tempfile::tempdir().unwrap();
    let server = TestServer::with_agents(
        dir.path(),
        Providers::single(echo(true), "test"),
        Some(agents(dir.path())),
    );
    let mut client = Client::connect(&server.socket).await;

    let creator = client.create_session(1, "lead").await;
    client
        .post(
            &creator,
            "m1",
            r#"!call create_session {"title": "t", "message": "m", "agents": ["nobody"]}"#,
        )
        .await;
    let s = wait_for_messages(&mut client, &creator, 4).await;
    server.stop().await;

    let result = s.messages[2].result.as_ref().unwrap();
    assert!(result.failed);
    assert_eq!(
        s.messages[3].text,
        "error: there's no agent template named nobody\n\n(Finished at 2023-11-14T22:13:20Z.)"
    );
    assert_eq!(client.index().sessions.len(), 1);
}

#[tokio::test(start_paused = true)]
async fn passes_its_repositories_on_to_the_sessions_it_creates() {
    let dir = tempfile::tempdir().unwrap();
    let server = TestServer::with_agents(
        dir.path(),
        Providers::single(echo(true), "test"),
        Some(agents(dir.path())),
    );
    let mut client = Client::connect(&server.socket).await;

    let creator = client.create_session(1, "lead").await;
    client
        .add_repository(&creator, "https://example.com/a.git", Some("dev"))
        .await;
    client
        .add_repository(&creator, "https://example.org/a.git", None)
        .await;
    // One that couldn't be cloned is left out.
    client
        .add_repository(&creator, "ssh://example.invalid/c.git", None)
        .await;
    client
        .replica
        .change(&DocId::Session(creator.clone()), |tx| {
            schema::set_repository_cloned(tx, "c", Err("refused"));
        });
    client.flush().await;
    client
        .wait_session(&creator, |s| {
            s.repositories
                .iter()
                .all(|r| !r.needs_notice())
                .then_some(())
        })
        .await;
    // Inherited, they keep their names and branches, and one given again isn't added twice.
    client
        .post(
            &creator,
            "m1",
            r#"!call create_session {"title": "helping", "message": "please help", "inherit_repositories": true, "repositories": [{"url": "https://example.com/a.git", "branch": "dev"}, {"url": "https://example.net/b.git"}]}"#,
        )
        .await;
    let s = client
        .wait_session(&creator, |s| {
            let last = s.messages.last()?;
            (last.author == Author::Agent("default".to_owned())
                && last.status == MessageStatus::Complete
                && last.calls.is_empty())
            .then(|| s.clone())
        })
        .await;
    let created = wait_for_created(&mut client, &creator).await;
    client.open(&created).await;
    let new = wait_for_messages(&mut client, &created, 5).await;
    server.stop().await;

    let result = s.messages.iter().find_map(|m| m.result.as_ref()).unwrap();
    assert!(!result.failed, "{result:?}");
    assert_eq!(
        result.details["repositories"],
        serde_json::json!([
            "https://example.com/a.git",
            "https://example.org/a.git",
            "https://example.net/b.git",
        ])
    );
    let repositories: Vec<_> = new
        .repositories
        .iter()
        .map(|r| (r.name.as_str(), r.url.as_str(), r.branch.as_deref()))
        .collect();
    assert_eq!(
        repositories,
        [
            ("a", "https://example.com/a.git", Some("dev")),
            ("a-2", "https://example.org/a.git", None),
            ("b", "https://example.net/b.git", None),
        ]
    );
    let notices: Vec<_> = new.messages[1..4].iter().map(|m| m.text.as_str()).collect();
    assert_eq!(
        notices,
        [
            "The repository a was added to this session, from https://example.com/a.git, branch dev. It will be cloned into /workspace/a before the next command runs.",
            "The repository a-2 was added to this session, from https://example.org/a.git, its default branch. It will be cloned into /workspace/a-2 before the next command runs.",
            "The repository b was added to this session, from https://example.net/b.git, its default branch. It will be cloned into /workspace/b before the next command runs.",
        ]
    );
}
