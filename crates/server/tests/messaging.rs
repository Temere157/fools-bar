//! Agents in different sessions reading each other's conversations and sending each other messages, and sessions that stop answering each other after a while without the user.

mod common;

use std::path::{Path, PathBuf};

use common::llama::{FakeLlama, Step};
use common::{Client, FixedClock, TestServer, echo};
use fools_bar_protocol::schema::{self, Author, Instance, MessageStatus, Session};
use fools_bar_protocol::{DocId, SessionId};
use fools_bar_server::{Clock, ModelRef, OpenAi, ProviderEntry, Providers};
use serde_json::{Value as Json, json};

/// An agents directory in `dir` whose `default` template gives the tools for messaging.
fn agents(dir: &Path) -> PathBuf {
    let agents = dir.join("agents");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("default.md"),
        "---\ntools: [list_sessions, read_session, send_message]\n---\n",
    )
    .unwrap();
    agents
}

fn server(dir: &Path) -> TestServer {
    TestServer::with_agents(
        dir,
        Providers::single(echo(true), "test"),
        Some(agents(dir)),
    )
}

/// Waits until the session holds `n` messages and its last is finished.
async fn wait_for_messages(client: &mut Client, id: &SessionId, n: usize) -> Session {
    client
        .wait_session(id, |s| {
            let last = s.messages.last()?;
            (s.messages.len() == n && last.status != MessageStatus::Streaming).then(|| s.clone())
        })
        .await
}

/// Asks the session's agent to call `tool` with `arguments`, as the echo provider does for `!call`.
async fn call(
    client: &mut Client,
    session: &SessionId,
    message: &str,
    tool: &str,
    arguments: Json,
) {
    client
        .post(session, message, &format!("!call {tool} {arguments}"))
        .await;
}

#[tokio::test(start_paused = true)]
async fn sends_a_message_that_the_other_session_answers() {
    let dir = tempfile::tempdir().unwrap();
    let server = server(dir.path());
    let mut client = Client::connect(&server.socket).await;

    let from = client.create_session(1, "lead").await;
    let to = client.create_session(2, "worker").await;
    call(
        &mut client,
        &from,
        "m1",
        "send_message",
        json!({ "session": to.as_str(), "text": "build it" }),
    )
    .await;
    let sender = wait_for_messages(&mut client, &from, 4).await;
    let receiver = wait_for_messages(&mut client, &to, 2).await;
    server.stop().await;

    let result = sender.messages[2].result.as_ref().unwrap();
    assert!(!result.failed, "{result:?}");
    let [sent, answer] = &receiver.messages[..] else {
        panic!("{:?}", receiver.messages);
    };
    assert_eq!(sent.author, Author::in_session(&from, "default"));
    assert_eq!(sent.author.session(), Some((from.clone(), "default")));
    assert_eq!(sent.recipient, None);
    assert_eq!(sent.text, "build it");
    assert_eq!(result.details["message"], sent.id.as_str());
    assert_eq!(answer.author, Author::default_agent());
    assert_eq!(answer.text, "build it");

    // An answer in the receiving session doesn't reach the sender on its own.
    assert_eq!(
        sender.messages[3].text,
        format!(
            "Sent to session {} (worker). An answer will arrive as a new message from it.\n\n(Finished at 2023-11-14T22:13:20Z.)",
            to.as_str()
        )
    );
}

#[tokio::test(start_paused = true)]
async fn addresses_one_agent_or_refuses() {
    let dir = tempfile::tempdir().unwrap();
    let server = server(dir.path());
    let mut client = Client::connect(&server.socket).await;

    let from = client.create_session(1, "lead").await;
    let to = client.create_session(2, "worker").await;
    let reviewer = Instance {
        id: "reviewer".to_owned(),
        template: "default".to_owned(),
    };
    client.set_agents(&to, &[reviewer]).await;

    let named = format!("{}:reviewer", to.as_str());
    let attempts = [
        json!({ "session": to.as_str(), "text": "check it", "agent": "reviewer" }),
        // An agent's name from outside its session names it too.
        json!({ "session": named, "text": "and this" }),
        json!({ "session": named, "text": "check it", "agent": "default" }),
        json!({ "session": to.as_str(), "text": "check it", "agent": "default" }),
        json!({ "session": from.as_str(), "text": "hi" }),
        json!({ "session": SessionId::from_bytes([9; 8]).as_str(), "text": "hi" }),
    ];
    for (n, arguments) in attempts.into_iter().enumerate() {
        call(
            &mut client,
            &from,
            &format!("m{n}"),
            "send_message",
            arguments,
        )
        .await;
        wait_for_messages(&mut client, &from, 4 * (n + 1)).await;
    }
    let reviewer = Author::Agent("reviewer".to_owned());
    let receiver = client
        .wait_session(&to, |s| {
            let last = s.messages.last()?;
            let answered = last.author == reviewer && last.status == MessageStatus::Complete;
            (answered && s.messages.iter().any(|m| m.text == "and this")).then(|| s.clone())
        })
        .await;
    let sender = client.session(&from);
    server.stop().await;

    let sent: Vec<_> = receiver
        .messages
        .iter()
        .filter(|m| m.author != reviewer)
        .map(|m| (m.text.as_str(), m.recipient.as_ref()))
        .collect();
    assert_eq!(
        sent,
        [("check it", Some(&reviewer)), ("and this", Some(&reviewer))]
    );
    let errors: Vec<_> = sender
        .messages
        .iter()
        .filter_map(|m| m.result.as_ref())
        .filter(|r| r.failed)
        .map(|r| r.details["error"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        errors,
        [
            "`session` names agent reviewer, but `agent` names default".to_owned(),
            format!("session {} has no agent default", to.as_str()),
            "that's this session".to_owned(),
            format!(
                "there's no session {}",
                SessionId::from_bytes([9; 8]).as_str()
            ),
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn sends_once_when_a_call_is_run_again() {
    let dir = tempfile::tempdir().unwrap();
    let from = SessionId::from_bytes([1; 8]);
    let to = SessionId::from_bytes([2; 8]);
    let agent = Author::default_agent();
    let arguments = json!({ "session": to.as_str(), "text": "build it" }).to_string();
    // What a server that crashed while sending would leave behind, given whether the message had been posted.
    let crashed = |client: &mut Client| {
        let now = FixedClock.now_ms();
        client.replica.change(&DocId::Session(from.clone()), |tx| {
            schema::push_message(tx, "m1", &Author::User, "go", MessageStatus::Complete, now);
            schema::push_message(tx, "r1", &agent, "", MessageStatus::Complete, now);
            schema::push_call(tx, "r1", "c1", "send_message");
            schema::append_call_arguments(tx, "r1", &arguments);
            schema::push_result(tx, "t1", &agent, "c1", "send_message", now);
        });
    };

    let server = server(dir.path());
    let mut client = Client::connect(&server.socket).await;
    client.create_session(1, "lead").await;
    client.create_session(2, "worker").await;
    crashed(&mut client);
    client.flush().await;
    let sender = wait_for_messages(&mut client, &from, 4).await;
    wait_for_messages(&mut client, &to, 2).await;

    server.stop().await;

    // Leave the result cut off again, as if the server had crashed after posting but before recording it, with no reply after it.
    let reply = sender.messages[3].id.clone();
    client.replica.change(&DocId::Session(from.clone()), |tx| {
        schema::set_message_status(tx, &reply, MessageStatus::Interrupted);
        schema::set_result(tx, "t1", &Json::Null, false);
        schema::set_message_status(tx, "t1", MessageStatus::Streaming)
    });
    let server = self::server(dir.path());
    client.reconnect(&server.socket).await;
    let rerun = client
        .wait_session(&from, |s| {
            let result = s.messages.iter().find(|m| m.id == "t1")?;
            (result.status == MessageStatus::Complete).then(|| result.clone())
        })
        .await;
    server.stop().await;
    assert!(!rerun.result.as_ref().unwrap().failed);

    let receiver = client.session(&to);
    let sent: Vec<_> = receiver
        .messages
        .iter()
        .filter(|m| m.author != Author::default_agent())
        .collect();
    assert_eq!(sent.len(), 1, "{:?}", receiver.messages);
    let result = sender.messages[2].result.as_ref().unwrap();
    assert_eq!(result.details["message"], sent[0].id.as_str());
}

#[tokio::test(start_paused = true)]
async fn reads_another_sessions_conversation() {
    let dir = tempfile::tempdir().unwrap();
    let server = server(dir.path());
    let mut client = Client::connect(&server.socket).await;

    let from = client.create_session(1, "lead").await;
    let to = client.create_session(2, "worker").await;
    client.post(&to, "w1", "first").await;
    wait_for_messages(&mut client, &to, 2).await;
    client.post(&to, "w2", "second").await;
    wait_for_messages(&mut client, &to, 4).await;
    // A reply that only calls a tool, and the call's result, have nothing to read.
    call(&mut client, &to, "w3", "list_sessions", json!({})).await;
    let worker = wait_for_messages(&mut client, &to, 8).await;
    // Reading before a message that's left out, such as that reply, still works.
    let reply = &worker.messages[5].id;
    assert!(worker.messages[5].text.is_empty());
    call(
        &mut client,
        &from,
        "m1",
        "read_session",
        json!({ "session": to.as_str(), "before": reply, "limit": 2 }),
    )
    .await;
    let sender = wait_for_messages(&mut client, &from, 4).await;
    server.stop().await;

    let second_reply = &worker.messages[3].id;
    let id = to.as_str();
    let result = sender.messages[2].result.as_ref().unwrap();
    assert_eq!(
        result.details,
        json!({
            "session": id,
            "title": "worker",
            "messages": [
                { "id": second_reply, "from": "agent", "name": format!("{id}:default"), "text": "second", "time": 1_700_000_000_000_i64 },
                { "id": "w3", "from": "user", "name": null, "text": "!call list_sessions {}", "time": 1_700_000_000_000_i64 },
            ],
            "earlier": true,
        })
    );
    // The echo provider repeats what it's handed of the result, which holds message tags, so its reply ends at the first, as a model's would.
    assert_eq!(
        sender.messages[3].text,
        format!("Session {id} (worker):\n\n<!-- id: {second_reply} -->")
    );
}

#[tokio::test(start_paused = true)]
async fn lists_each_sessions_agents() {
    let dir = tempfile::tempdir().unwrap();
    let server = server(dir.path());
    let mut client = Client::connect(&server.socket).await;

    let from = client.create_session(1, "lead").await;
    call(&mut client, &from, "m1", "list_sessions", json!({})).await;
    let sender = wait_for_messages(&mut client, &from, 4).await;
    server.stop().await;

    assert_eq!(
        sender.messages[3].text,
        format!(
            "- {}: lead (running, agents: default, this session)\n\n(Finished at 2023-11-14T22:13:20Z.)",
            from.as_str()
        )
    );
}

#[tokio::test(start_paused = true)]
async fn stops_answering_other_sessions_until_the_user_writes() {
    let dir = tempfile::tempdir().unwrap();
    let server = server(dir.path());
    let mut client = Client::connect(&server.socket).await;

    let to = client.create_session(2, "worker").await;
    let other = Author::in_session(&SessionId::from_bytes([1; 8]), "default");
    let ids: Vec<String> = (0..11).map(|n| format!("o{n}")).collect();
    let ten: Vec<_> = ids[..10]
        .iter()
        .map(|id| (id.as_str(), other.clone(), None, "again"))
        .collect();
    client.post_all(&to, &ten).await;
    // Ten in a row are still answered.
    wait_for_messages(&mut client, &to, 11).await;
    client
        .post_all(&to, &[("o10", other.clone(), None, "again")])
        .await;
    let stopped = wait_for_messages(&mut client, &to, 13).await;
    let notice = &stopped.messages[12];
    assert_eq!(notice.author, Author::System("messaging".to_owned()));

    // It stays stopped as more arrive, without another notice.
    client
        .post_all(&to, &[("o11", other.clone(), None, "again")])
        .await;
    client.post(&to, "u1", "carry on").await;
    let resumed = wait_for_messages(&mut client, &to, 16).await;
    server.stop().await;

    assert_eq!(resumed.messages[13].id, "o11");
    assert_eq!(resumed.messages[15].author, Author::default_agent());
    assert_eq!(resumed.messages[15].text, "carry on");
}

#[tokio::test(start_paused = true)]
async fn reminds_the_model_how_to_answer_another_session() {
    let llama = FakeLlama::start([Step::Reply(&["on it"])]).await;
    let dir = tempfile::tempdir().unwrap();
    let entry = ProviderEntry {
        provider: Box::new(OpenAi::new(&llama.url, None, true).unwrap()),
        models: None,
        slots: None,
        context: None,
    };
    let default = ModelRef {
        provider: "llama".to_owned(),
        model: "qwen".to_owned(),
    };
    let providers = Providers::new([("llama".to_owned(), entry)], default).unwrap();
    let server = TestServer::with_agents(dir.path(), providers, Some(agents(dir.path())));
    let mut client = Client::connect(&server.socket).await;

    let to = client.create_session(2, "worker").await;
    let lead = SessionId::from_bytes([1; 8]);
    let other = Author::in_session(&lead, "lead");
    client
        .post_all(&to, &[("o1", other, None, "build it")])
        .await;
    wait_for_messages(&mut client, &to, 2).await;
    server.stop().await;

    let requests = llama.requests();
    let messages = requests[0].body["messages"].as_array().unwrap();
    let lead = lead.as_str();
    assert_eq!(
        messages[1]["content"],
        format!(
            "<message from=\"agent\" name=\"{lead}:lead\" time=\"2023-11-14T22:13:20Z\">\nbuild it\n</message>\n\n\
             <message from=\"system\" source=\"messaging\">\n\
             That message came from another session, so your reply here won't reach it. \
             To answer it, call send_message with session {lead} and agent lead.\n\
             </message>"
        )
    );
}
