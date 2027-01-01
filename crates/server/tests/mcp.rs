//! Tools from MCP servers: offered to agents whose templates name them, called once the user allows it, and signed in to with OAuth when the server needs it.

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use common::mcp::{FakeMcp, Requires};
use common::{Client, TestServer, http_get};
use fools_bar_protocol::SessionId;
use fools_bar_protocol::grants::{self, CALL, Choice, Effect, Reach, Resource, Scope};
use fools_bar_protocol::mcp::{self, Action};
use fools_bar_protocol::schema::{Author, Message, MessageStatus, SessionStatus, ToolResult};
use fools_bar_server::{Echo, McpAuth, McpConfig, McpOAuth, McpServer, Providers};
use serde_json::{Value as Json, json};

/// Where the tests say the user's browser reaches the server.
const PUBLIC_URL: &str = "https://fools-bar.test";

/// An agents directory in `dir` whose `default` template gives `tools`.
fn agents(dir: &Path, tools: &[&str]) -> PathBuf {
    let agents = dir.join("agents");
    std::fs::create_dir_all(&agents).unwrap();
    let list: String = tools.iter().map(|t| format!("  - {t}\n")).collect();
    std::fs::write(
        agents.join("default.md"),
        format!("---\ntools:\n{list}---\n"),
    )
    .unwrap();
    agents
}

fn start(dir: &Path, tools: &[&str], servers: Vec<McpServer>) -> TestServer {
    start_at(dir, tools, servers, Some(PUBLIC_URL))
}

/// Starts a server as [`start`] does, telling it the user's browser reaches it at `public_url`, if anywhere.
fn start_at(
    dir: &Path,
    tools: &[&str],
    servers: Vec<McpServer>,
    public_url: Option<&str>,
) -> TestServer {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_test_writer()
        .try_init();
    let echo = Echo {
        delay: Duration::ZERO,
        word_delay: Duration::ZERO,
        continues: true,
        reasons: false,
    };
    TestServer::with_mcp(
        dir,
        Providers::single(echo, "test"),
        Some(agents(dir, tools)),
        McpConfig {
            public_url: public_url.map(str::to_owned),
            servers,
        },
    )
}

fn server(fake: &FakeMcp, auth: McpAuth) -> McpServer {
    McpServer {
        name: "fake".to_owned(),
        url: fake.url.clone(),
        auth,
    }
}

/// Lets every agent call every tool of the fake server.
async fn allow_fake(client: &mut Client) {
    client
        .change_grants(|tx| {
            grants::put_grant(
                tx,
                &Scope::Global,
                &Resource::McpTool {
                    server: "fake".to_owned(),
                    tool: None,
                },
                CALL,
                Effect::Allow,
                1,
            );
        })
        .await;
}

/// Has the agent call `tool` with `arguments`, returning how many messages the session had before.
async fn post_call(client: &mut Client, session: &SessionId, tool: &str, arguments: Json) -> usize {
    let before = client.session(session).messages.len();
    let text = format!("!call {tool} {arguments}");
    client.post(session, &format!("m{before}"), &text).await;
    before
}

/// Waits for the call posted after the session's first `before` messages to finish, returning its result and what the model was handed of it.
async fn finish_call(
    client: &mut Client,
    session: &SessionId,
    before: usize,
) -> (ToolResult, String) {
    let messages: Vec<Message> = client
        .wait_session(session, |s| {
            let last = s.messages.last()?;
            let has_result = s.messages[before..].iter().any(|m| m.result.is_some());
            (has_result
                && last.author == Author::Agent("default".to_owned())
                && last.status == MessageStatus::Complete
                && last.calls.is_empty())
            .then(|| s.messages[before..].to_vec())
        })
        .await;
    let result = messages.iter().find_map(|m| m.result.clone()).unwrap();
    (result, messages.last().unwrap().text.clone())
}

async fn call(
    client: &mut Client,
    session: &SessionId,
    tool: &str,
    arguments: Json,
) -> (ToolResult, String) {
    let before = post_call(client, session, tool, arguments).await;
    finish_call(client, session, before).await
}

/// Waits until the index shows `session` with `status`.
async fn wait_status(client: &mut Client, session: &SessionId, status: SessionStatus) {
    client
        .wait_for(|r| {
            let index =
                fools_bar_protocol::schema::Index::read(r.doc(&fools_bar_protocol::DocId::Index)?)
                    .ok()?;
            (index.get(session)?.status == status).then_some(())
        })
        .await;
}

#[tokio::test]
async fn offers_a_servers_tools_and_calls_them_once_allowed() {
    let fake = FakeMcp::start(Requires::None).await;
    let dir = tempfile::tempdir().unwrap();
    let server = start(dir.path(), &["fake"], vec![server(&fake, McpAuth::None)]);
    let mut client = Client::connect(&server.socket).await;
    let session = client.create_session(1, "first").await;

    let before = post_call(
        &mut client,
        &session,
        "fake__echo",
        json!({ "text": "hello" }),
    )
    .await;
    let asked = client
        .wait_grants(|g| {
            let waiting: Vec<grants::Request> =
                g.waiting_in(&session).into_iter().cloned().collect();
            (!waiting.is_empty()).then_some(waiting)
        })
        .await;
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].asking(), "call echo on fake");
    wait_status(&mut client, &session, SessionStatus::Waiting).await;
    let request = asked[0].clone();
    let choices = client.wait_grants(|g| Some(g.choices(&request))).await;
    assert_eq!(
        choices[1],
        Choice::New(Resource::McpTool {
            server: "fake".into(),
            tool: None
        })
    );
    client
        .change_grants(|tx| {
            grants::answer_all(tx, &[request], &choices[1], Effect::Allow, Reach::Global, 1)
        })
        .await;
    let (result, handed) = finish_call(&mut client, &session, before).await;
    assert!(!result.failed, "{result:?}");
    assert_eq!(
        result.details,
        json!({ "server": "fake", "tool": "echo", "content": [{ "type": "text", "text": "hello" }] })
    );
    assert!(handed.starts_with("hello\n\n(Finished at"), "{handed}");

    // The whole server is allowed now, so another tool isn't asked about, and the server's own name for it is used.
    let (result, _) = call(&mut client, &session, "fake__files_write", json!({})).await;
    assert!(!result.failed, "{result:?}");
    assert_eq!(fake.seen().calls.last().unwrap().0, "files.write");

    // The servers document lists what the server offers.
    let tools = client
        .wait_mcp(|s| {
            let server = s.get("fake")?;
            (!server.tools.is_empty()).then(|| server.tools.clone())
        })
        .await;
    let names: Vec<(&str, &str, bool)> = tools
        .iter()
        .map(|t| (t.name.as_str(), t.original.as_str(), t.read_only))
        .collect();
    assert_eq!(
        names,
        [
            ("fake__echo", "echo", true),
            ("fake__fail", "fail", false),
            ("fake__files_write", "files.write", false)
        ]
    );
    server.stop().await;
}

#[tokio::test]
async fn a_tool_reporting_an_error_fails_its_call() {
    let fake = FakeMcp::start(Requires::None).await;
    let dir = tempfile::tempdir().unwrap();
    let server = start(
        dir.path(),
        &["fake__fail"],
        vec![server(&fake, McpAuth::None)],
    );
    let mut client = Client::connect(&server.socket).await;
    allow_fake(&mut client).await;
    let session = client.create_session(1, "first").await;

    let (result, handed) = call(&mut client, &session, "fake__fail", json!({})).await;
    assert!(result.failed);
    assert!(handed.starts_with("error: it broke"), "{handed}");

    // Only the tool the template names is offered, so the agent can't call another of the server's.
    client.post(&session, "m9", "!call fake__echo {}").await;
    let messages = client.wait_idle(&session).await;
    assert_eq!(messages.last().unwrap().2, "!call fake__echo {}");
    assert_eq!(fake.seen().calls.len(), 1);
    server.stop().await;
}

#[tokio::test]
async fn sends_the_headers_the_configuration_gives() {
    let fake = FakeMcp::start(Requires::Bearer).await;
    let dir = tempfile::tempdir().unwrap();
    let headers = McpAuth::Headers(vec![(
        "Authorization".to_owned(),
        "Bearer secret".to_owned(),
    )]);
    let server = start(dir.path(), &["fake"], vec![server(&fake, headers)]);
    let mut client = Client::connect(&server.socket).await;
    allow_fake(&mut client).await;
    let session = client.create_session(1, "first").await;

    let (result, _) = call(&mut client, &session, "fake__echo", json!({ "text": "hi" })).await;
    assert!(!result.failed, "{result:?}");
    assert!(
        fake.seen()
            .authorizations
            .iter()
            .all(|a| a.as_deref() == Some("Bearer secret"))
    );
    server.stop().await;
}

/// A server refusing the configuration's headers can't be fixed by signing in, so a reply goes ahead without its tools rather than waiting.
#[tokio::test]
async fn a_server_refusing_its_headers_is_left_out_of_a_reply() {
    let fake = FakeMcp::start(Requires::Bearer).await;
    let dir = tempfile::tempdir().unwrap();
    let headers = McpAuth::Headers(vec![(
        "Authorization".to_owned(),
        "Bearer expired".to_owned(),
    )]);
    let server = start(dir.path(), &["fake"], vec![server(&fake, headers)]);
    let mut client = Client::connect(&server.socket).await;
    let session = client.create_session(1, "first").await;

    client.post(&session, "m1", "hello").await;
    let messages = client.wait_idle(&session).await;
    assert_eq!(messages.last().unwrap().2, "hello");
    let error = client.wait_mcp(|s| s.get("fake")?.error.clone()).await;
    assert!(error.contains("refused the credentials"), "{error}");
    let servers = client.wait_mcp(|s| Some(s.clone())).await;
    assert!(servers.needing_user().is_empty(), "{servers:?}");
    server.stop().await;
}

/// Follows the link to sign in that the servers document offers for `fake`, as the user's browser would, and the redirect back to the server, returning the page the server answers with.
async fn sign_in(client: &mut Client, server: &TestServer) -> String {
    let link = client.wait_mcp(|s| s.get("fake")?.sign_in.clone()).await;
    let response = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
        .get(&link)
        .send()
        .await
        .unwrap();
    let location = response.headers()[reqwest::header::LOCATION]
        .to_str()
        .unwrap()
        .to_owned();
    let path = location
        .strip_prefix(PUBLIC_URL)
        .expect("redirected to the server");
    let (status, body) = http_get(&server.socket, path).await;
    let body = String::from_utf8(body).unwrap();
    assert_eq!(status, 200, "{body}");
    body
}

fn oauth(client_id: Option<&str>, metadata_url: Option<&str>) -> McpAuth {
    McpAuth::OAuth(McpOAuth {
        client_id: client_id.map(str::to_owned),
        client_secret: None,
        metadata_url: metadata_url.map(str::to_owned),
        scopes: Vec::new(),
    })
}

#[tokio::test]
async fn a_reply_waits_for_the_user_to_sign_in_and_signing_out_forgets_the_tokens() {
    let fake = FakeMcp::start(Requires::OAuth {
        cimd: false,
        dcr: true,
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let server = start(
        dir.path(),
        &["fake"],
        vec![server(&fake, oauth(None, None))],
    );
    let mut client = Client::connect(&server.socket).await;
    allow_fake(&mut client).await;
    let session = client.create_session(1, "first").await;

    let before = post_call(
        &mut client,
        &session,
        "fake__echo",
        json!({ "text": "signed" }),
    )
    .await;
    let waiting = client
        .wait_mcp(|s| {
            let server = s.get("fake")?;
            (!server.waiting.is_empty() && server.sign_in.is_some()).then(|| server.waiting.clone())
        })
        .await;
    assert_eq!(waiting[0].session, session);
    assert_eq!(waiting[0].call, "reply");
    wait_status(&mut client, &session, SessionStatus::Waiting).await;

    let page = sign_in(&mut client, &server).await;
    assert!(page.contains("Signed in to fake"), "{page}");
    let (result, _) = finish_call(&mut client, &session, before).await;
    assert!(!result.failed, "{result:?}");
    assert_eq!(fake.seen().clients, ["registered-client"]);
    let shown = client
        .wait_mcp(|s| {
            let server = s.get("fake")?;
            (server.signed_in && server.waiting.is_empty() && server.sign_in.is_none())
                .then(|| server.clone())
        })
        .await;
    assert_eq!(shown.scopes, ["read"]);
    let tokens = dir.path().join("state/mcp/fake.json");
    assert!(tokens.exists());
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(&tokens).unwrap().permissions().mode() & 0o777,
        0o600
    );

    // The tokens outlast the server.
    server.stop().await;
    let server = start(
        dir.path(),
        &["fake"],
        vec![self::server(&fake, oauth(None, None))],
    );
    client.reconnect(&server.socket).await;
    let (result, _) = call(
        &mut client,
        &session,
        "fake__echo",
        json!({ "text": "again" }),
    )
    .await;
    assert!(!result.failed, "{result:?}");

    client
        .change_mcp(|tx| mcp::want(tx, "fake", Action::SignOut, 2))
        .await;
    client
        .wait_mcp(|s| (!s.get("fake")?.signed_in).then_some(()))
        .await;
    assert!(!tokens.exists());
    server.stop().await;
}

#[tokio::test]
async fn signs_in_ahead_with_a_client_registered_by_hand() {
    let fake = FakeMcp::start(Requires::OAuth {
        cimd: true,
        dcr: true,
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let server = start(
        dir.path(),
        &["fake"],
        vec![server(
            &fake,
            oauth(
                Some("by-hand"),
                Some("https://example.github.io/client.json"),
            ),
        )],
    );
    let mut client = Client::connect(&server.socket).await;
    client.wait_mcp(|s| s.get("fake").map(|_| ())).await;
    client
        .change_mcp(|tx| mcp::want(tx, "fake", Action::SignIn, 2))
        .await;
    sign_in(&mut client, &server).await;
    client
        .wait_mcp(|s| s.get("fake")?.signed_in.then_some(()))
        .await;
    assert_eq!(fake.seen().clients, ["by-hand"]);
    server.stop().await;
}

#[tokio::test]
async fn signs_in_with_a_client_id_metadata_document() {
    let fake = FakeMcp::start(Requires::OAuth {
        cimd: true,
        dcr: true,
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let document = "https://example.github.io/fools-bar/client.json";
    let server = start(
        dir.path(),
        &["fake"],
        vec![server(&fake, oauth(None, Some(document)))],
    );
    let mut client = Client::connect(&server.socket).await;
    client.wait_mcp(|s| s.get("fake").map(|_| ())).await;
    client
        .change_mcp(|tx| mcp::want(tx, "fake", Action::SignIn, 2))
        .await;
    sign_in(&mut client, &server).await;
    client
        .wait_mcp(|s| s.get("fake")?.signed_in.then_some(()))
        .await;
    assert_eq!(fake.seen().clients, [document]);
    server.stop().await;
}

#[tokio::test]
async fn stopping_a_reply_waiting_to_sign_in_withdraws_it() {
    let fake = FakeMcp::start(Requires::OAuth {
        cimd: false,
        dcr: true,
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let server = start(
        dir.path(),
        &["fake"],
        vec![server(&fake, oauth(None, None))],
    );
    let mut client = Client::connect(&server.socket).await;
    let session = client.create_session(1, "first").await;
    client.post(&session, "m1", "hello").await;
    client
        .wait_mcp(|s| (!s.get("fake")?.waiting.is_empty()).then_some(()))
        .await;
    client.stop(&session, "m2").await;
    client
        .wait_mcp(|s| s.get("fake")?.waiting.is_empty().then_some(()))
        .await;
    server.stop().await;
}

#[test]
fn refuses_a_redirect_it_did_not_start() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let fake = FakeMcp::start(Requires::OAuth {
            cimd: false,
            dcr: true,
        })
        .await;
        let dir = tempfile::tempdir().unwrap();
        let server = start(
            dir.path(),
            &["fetch"],
            vec![server(&fake, oauth(None, None))],
        );
        let (status, body) = http_get(&server.socket, "/api/mcp/callback?code=x&state=nope").await;
        assert_eq!(status, 400);
        assert!(
            String::from_utf8(body)
                .unwrap()
                .contains("no sign-in under way")
        );
        server.stop().await;
    });
}

/// Replies needing the same server signed in to at once share one link, so none replaces a link the user may already have open.
#[tokio::test]
async fn replies_waiting_on_one_server_share_a_link_to_sign_in() {
    let fake = FakeMcp::start(Requires::OAuth {
        cimd: false,
        dcr: true,
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let server = start(
        dir.path(),
        &["fake"],
        vec![server(&fake, oauth(None, None))],
    );
    let mut client = Client::connect(&server.socket).await;
    let first = client.create_session(1, "first").await;
    let second = client.create_session(2, "second").await;
    client.post(&first, "m1", "one").await;
    client.post(&second, "m2", "two").await;
    client
        .wait_mcp(|s| {
            let server = s.get("fake")?;
            (server.waiting.len() == 2 && server.sign_in.is_some()).then_some(())
        })
        .await;
    assert_eq!(fake.seen().registrations, 1);

    let page = sign_in(&mut client, &server).await;
    assert!(page.contains("Signed in to fake"), "{page}");
    assert_eq!(client.wait_idle(&first).await.last().unwrap().2, "one");
    assert_eq!(client.wait_idle(&second).await.last().unwrap().2, "two");
    client
        .wait_mcp(|s| s.needing_user().is_empty().then_some(()))
        .await;
    server.stop().await;
}

/// A session archived while its reply waits to sign in no longer waits.
#[tokio::test]
async fn archiving_a_session_withdraws_its_wait_to_sign_in() {
    let fake = FakeMcp::start(Requires::OAuth {
        cimd: false,
        dcr: true,
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let server = start(
        dir.path(),
        &["fake"],
        vec![server(&fake, oauth(None, None))],
    );
    let mut client = Client::connect(&server.socket).await;
    let session = client.create_session(1, "first").await;
    client.post(&session, "m1", "hello").await;
    client
        .wait_mcp(|s| (!s.needing_user().is_empty()).then_some(()))
        .await;

    client
        .replica
        .change(&fools_bar_protocol::DocId::Index, |tx| {
            fools_bar_protocol::schema::archive_session(tx, &session, 1);
        });
    client.flush().await;
    client
        .wait_mcp(|s| s.needing_user().is_empty().then_some(()))
        .await;
    server.stop().await;
}

/// A server using OAuth that can't be signed in to, here for want of an address to be sent back to, is left out of a reply rather than holding it.
#[tokio::test]
async fn a_server_that_cant_be_signed_in_to_is_left_out_of_a_reply() {
    let fake = FakeMcp::start(Requires::OAuth {
        cimd: false,
        dcr: true,
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let server = start_at(
        dir.path(),
        &["fake"],
        vec![server(&fake, oauth(None, None))],
        None,
    );
    let mut client = Client::connect(&server.socket).await;
    let session = client.create_session(1, "first").await;

    client.post(&session, "m1", "hello").await;
    assert_eq!(client.wait_idle(&session).await.last().unwrap().2, "hello");
    let error = client.wait_mcp(|s| s.get("fake")?.error.clone()).await;
    assert!(error.contains("public_url"), "{error}");
    let servers = client.wait_mcp(|s| Some(s.clone())).await;
    assert!(servers.needing_user().is_empty(), "{servers:?}");
    server.stop().await;
}
