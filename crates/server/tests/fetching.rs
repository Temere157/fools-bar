//! Fetching: agents reading URLs as text a page at a time and downloading them into their sandboxes, through a cache every session shares.

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::Router;
use axum::extract::State;
use axum::http::header;
use axum::response::IntoResponse;
use axum::routing::get;
use common::{Client, TestServer};
use fools_bar_protocol::SessionId;
use fools_bar_protocol::grants::{self, Choice, Effect, Reach, Resource, Scope};
use fools_bar_protocol::schema::SessionStatus;
use fools_bar_protocol::schema::{Author, Message, MessageStatus, ToolResult};
use fools_bar_server::{Echo, FetchConfig, Providers, SandboxConfig};
use serde_json::{Value as Json, json};

const PAGE: &str = r#"<html><head><title>Fetching</title><style>body { color: red }</style></head><body>
<nav><a href="/">Home</a> <a href="/about">About</a></nav>
<article>
<h1>Fetching</h1>
<p>Agents read pages from the web through the server, which keeps what it fetched so that every session can read it again without fetching it twice. This paragraph is long enough to be taken as the article.</p>
<p>The page links to <a href="/next">the next page</a>, which an agent could follow by fetching it, and goes on for a while longer so Readability is sure of it.</p>
</article>
</body></html>"#;

/// The `n`th line of the long text, long so that few lines fill a page, in few words so the echo provider is quick to repeat it.
fn long_line(n: u64) -> String {
    format!("line {n} {}", "x".repeat(200))
}

/// A website standing in for the web, counting the requests it's sent.
struct Site {
    url: String,
    hits: Arc<AtomicUsize>,
}

impl Site {
    async fn start() -> Self {
        let hits = Arc::new(AtomicUsize::new(0));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let url = format!("http://127.0.0.1:{port}");
        let router = Router::new()
            .route(
                "/page",
                get(|| async { ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], PAGE) }),
            )
            .route(
                "/long",
                get(|| async {
                    (1..=500)
                        .map(|n| format!("{}\n", long_line(n)))
                        .collect::<String>()
                }),
            )
            .route(
                "/data.json",
                get(|| async {
                    (
                        [(header::CONTENT_TYPE, "application/json")],
                        r#"{"name":"fools-bar","tools":["fetch","download"]}"#,
                    )
                }),
            )
            .route(
                "/image.png",
                get(|| async {
                    (
                        [(header::CONTENT_TYPE, "image/png")],
                        b"\x89PNG\r\n\x1a\n\0\0".to_vec(),
                    )
                }),
            )
            .route(
                "/export",
                get(|| async {
                    (
                        [(
                            header::CONTENT_DISPOSITION,
                            r#"attachment; filename="report.csv""#,
                        )],
                        "a,b\n1,2\n",
                    )
                }),
            )
            .route(
                "/missing",
                get(|| async { (axum::http::StatusCode::SERVICE_UNAVAILABLE, "try later") }),
            )
            .route(
                "/moved",
                get(|| async { axum::response::Redirect::temporary("/data.json") }),
            )
            // The same site under another name, which grants tell apart.
            .route(
                "/elsewhere",
                get(move || async move {
                    axum::response::Redirect::temporary(&format!(
                        "http://localhost:{port}/data.json"
                    ))
                }),
            )
            .layer(axum::middleware::from_fn_with_state(hits.clone(), count));
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self { url, hits }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.url)
    }

    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }
}

async fn count(
    State(hits): State<Arc<AtomicUsize>>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> impl IntoResponse {
    hits.fetch_add(1, Ordering::SeqCst);
    next.run(request).await
}

/// Lets every session fetch from the site, as the user would to get on with the tests that aren't about asking.
async fn allow_site(client: &mut Client) {
    client
        .grant(Scope::Global, Resource::host("127.0.0.1"), Effect::Allow)
        .await;
}

/// An agents directory in `dir` whose `default` template gives `fetch`, `download` and `shell`.
fn agents(dir: &Path) -> PathBuf {
    let agents = dir.join("agents");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("default.md"),
        "---\ntools:\n  - fetch\n  - download\n  - shell\n  - request_access\n---\n",
    )
    .unwrap();
    agents
}

fn start(dir: &Path) -> TestServer {
    let echo = Echo {
        delay: Duration::ZERO,
        word_delay: Duration::ZERO,
        continues: true,
        reasons: false,
    };
    TestServer::with_sandbox(
        dir,
        Providers::single(echo, "test"),
        Some(agents(dir)),
        SandboxConfig::from_env(),
    )
}

/// Has the agent call `tool` with `arguments`, returning the result and what the model was handed of it, which the echo provider replies with.
async fn call(
    client: &mut Client,
    session: &SessionId,
    tool: &str,
    arguments: Json,
) -> (ToolResult, String) {
    let before = post_call(client, session, tool, arguments).await;
    finish_call(client, session, before).await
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

#[tokio::test]
async fn reads_a_page_as_markdown_cached_for_every_session() {
    let site = Site::start().await;
    let dir = tempfile::tempdir().unwrap();
    let server = start(dir.path());
    let mut client = Client::connect(&server.socket).await;
    allow_site(&mut client).await;
    let first = client.create_session(1, "first").await;
    let second = client.create_session(2, "second").await;

    let url = site.url("/page");
    let (result, handed) = call(&mut client, &first, "fetch", json!({ "url": url })).await;
    assert!(!result.failed, "{result:?}");
    assert_eq!(result.details["form"], "markdown");
    assert_eq!(result.details["title"], "Fetching");
    assert_eq!(result.details["status"], 200);
    assert!(result.details.get("cached").is_none());
    assert!(
        handed.starts_with(&format!("{url}: status 200, text/html; charset=utf-8, ")),
        "{handed}"
    );
    assert!(handed.contains("\nTitle: Fetching\n"), "{handed}");
    assert!(
        handed.contains(&format!("[the next page]({})", site.url("/next"))),
        "{handed}"
    );
    assert!(!handed.contains("color: red"), "{handed}");
    assert!(
        !handed.contains("About"),
        "the navigation is left out: {handed}"
    );

    let (again, handed) = call(&mut client, &second, "fetch", json!({ "url": url })).await;
    assert_eq!(again.details["cached"], true);
    assert_eq!(again.details["download"], result.details["download"]);
    assert!(
        handed.contains("(cached: set `refresh` to fetch it again)"),
        "{handed}"
    );
    assert_eq!(site.hits(), 1, "the second session read the cache");

    let (raw, _) = call(
        &mut client,
        &second,
        "fetch",
        json!({ "url": url, "raw": true }),
    )
    .await;
    assert_eq!(raw.details["form"], "html");
    assert!(raw.details["text"].as_str().unwrap().contains("<article>"));

    let (refreshed, _) = call(
        &mut client,
        &second,
        "fetch",
        json!({ "url": url, "refresh": true }),
    )
    .await;
    assert!(refreshed.details.get("cached").is_none());
    assert_eq!(
        refreshed.details["download"], result.details["download"],
        "an unchanged page is the same download"
    );
    assert_eq!(site.hits(), 2);
    server.stop().await;
}

#[tokio::test]
async fn reads_a_long_text_a_page_at_a_time_and_searches_it() {
    let site = Site::start().await;
    let dir = tempfile::tempdir().unwrap();
    let server = start(dir.path());
    let mut client = Client::connect(&server.socket).await;
    allow_site(&mut client).await;
    let session = client.create_session(1, "reading").await;
    let url = site.url("/long");

    let (first, handed) = call(&mut client, &session, "fetch", json!({ "url": url })).await;
    assert_eq!(first.details["form"], "text");
    assert_eq!(first.details["lines"], 500);
    assert_eq!(first.details["first"], 1);
    let last = first.details["last"].as_u64().unwrap();
    assert!((50..500).contains(&last), "{last}");
    assert!(
        handed.contains(&format!("\n\n{}\n{}\n", long_line(1), long_line(2))),
        "{handed}"
    );
    assert!(
        handed.contains(&format!(
            "(Lines 1 to {last} of 500. Read on with `offset` {}.)",
            last + 1
        )),
        "{handed}"
    );

    let (next, handed) = call(
        &mut client,
        &session,
        "fetch",
        json!({ "url": url, "offset": last + 1, "limit": 3 }),
    )
    .await;
    assert_eq!(
        next.details["text"],
        format!(
            "{}\n{}\n{}",
            long_line(last + 1),
            long_line(last + 2),
            long_line(last + 3)
        )
    );
    assert!(
        handed.contains(&format!("Read on with `offset` {}.", last + 4)),
        "{handed}"
    );

    let (end, handed) = call(
        &mut client,
        &session,
        "fetch",
        json!({ "url": url, "offset": 499 }),
    )
    .await;
    assert_eq!(
        end.details["text"],
        format!("{}\n{}", long_line(499), long_line(500))
    );
    assert!(
        handed.ends_with("(Lines 499 to 500 of 500.)\n\n(Finished at 2023-11-14T22:13:20Z.)"),
        "{handed}"
    );

    let (found, handed) = call(
        &mut client,
        &session,
        "fetch",
        json!({ "url": url, "pattern": "^line 42[01] ", "context": 1 }),
    )
    .await;
    assert_eq!(found.details["matches"], 2);
    assert_eq!(
        found.details["text"],
        [(419, '-'), (420, ':'), (421, ':'), (422, '-')]
            .map(|(n, mark)| format!("{n}{mark} {}", long_line(n)))
            .join("\n")
    );
    assert!(
        handed
            .contains("(2 of its 500 lines match `^line 42[01] `; read around one with `offset`.)"),
        "{handed}"
    );

    let (none, handed) = call(
        &mut client,
        &session,
        "fetch",
        json!({ "url": url, "pattern": "nothing" }),
    )
    .await;
    assert_eq!(none.details["matches"], 0);
    assert!(
        handed.contains("No line of its 500 matches `nothing`."),
        "{handed}"
    );

    let (bad, _) = call(
        &mut client,
        &session,
        "fetch",
        json!({ "url": url, "pattern": "(" }),
    )
    .await;
    assert!(bad.failed, "{bad:?}");
    assert_eq!(
        site.hits(),
        1,
        "every read after the first was from the cache"
    );
    server.stop().await;
}

#[tokio::test]
async fn pretty_prints_json_follows_redirects_and_describes_binaries() {
    let site = Site::start().await;
    let dir = tempfile::tempdir().unwrap();
    let server = start(dir.path());
    let mut client = Client::connect(&server.socket).await;
    allow_site(&mut client).await;
    let session = client.create_session(1, "kinds").await;

    let moved = site.url("/moved");
    let (json, handed) = call(&mut client, &session, "fetch", json!({ "url": moved })).await;
    assert_eq!(json.details["form"], "json");
    assert_eq!(json.details["final_url"], site.url("/data.json"));
    assert_eq!(
        json.details["text"],
        "{\n  \"name\": \"fools-bar\",\n  \"tools\": [\n    \"fetch\",\n    \"download\"\n  ]\n}"
    );
    assert!(
        handed.contains(&format!(", redirected from {moved}.")),
        "{handed}"
    );

    let (image, handed) = call(
        &mut client,
        &session,
        "fetch",
        json!({ "url": site.url("/image.png") }),
    )
    .await;
    assert_eq!(image.details["form"], "binary");
    assert_eq!(image.details["text"], "");
    assert!(
        handed.contains("It isn't text, so it isn't shown. To work on it, download it into your sandbox with the download tool"),
        "{handed}"
    );

    let missing = json!({ "url": site.url("/missing") });
    let (first, _) = call(&mut client, &session, "fetch", missing.clone()).await;
    assert_eq!(first.details["status"], 503);
    let (second, _) = call(&mut client, &session, "fetch", missing).await;
    assert_eq!(
        second.details["cached"], true,
        "a failure is reused like a success"
    );

    let (file, _) = call(
        &mut client,
        &session,
        "fetch",
        json!({ "url": "file:///etc/passwd" }),
    )
    .await;
    assert!(file.failed);
    assert_eq!(
        file.details["error"],
        "only http and https URLs can be fetched, not \"file:///etc/passwd\""
    );
    server.stop().await;
}

#[tokio::test]
async fn downloads_into_the_sandbox() {
    let site = Site::start().await;
    let dir = tempfile::tempdir().unwrap();
    let server = start(dir.path());
    let mut client = Client::connect(&server.socket).await;
    allow_site(&mut client).await;
    let session = client.create_session(1, "downloading").await;

    let url = site.url("/image.png");
    let (download, handed) = call(
        &mut client,
        &session,
        "download",
        json!({ "url": url, "path": "assets/image.png" }),
    )
    .await;
    assert!(!download.failed, "{download:?}");
    assert_eq!(download.details["path"], "/workspace/assets/image.png");
    assert_eq!(download.details["bytes"], 10);
    assert!(
        handed.contains("\nWritten to /workspace/assets/image.png."),
        "{handed}"
    );

    let (shell, _) = call(
        &mut client,
        &session,
        "shell",
        json!({ "command": "od -An -tx1 assets/image.png" }),
    )
    .await;
    assert_eq!(
        shell.details["output"].as_str().unwrap().trim(),
        "89 50 4e 47 0d 0a 1a 0a 00 00"
    );

    let (again, _) = call(
        &mut client,
        &session,
        "download",
        json!({ "url": url, "path": "/workspace/again.png" }),
    )
    .await;
    assert_eq!(again.details["cached"], true);
    assert_eq!(site.hits(), 1);

    let into = |path: Option<&str>| match path {
        Some(path) => json!({ "url": site.url("/export"), "path": path }),
        None => json!({ "url": site.url("/export") }),
    };
    let (named, _) = call(&mut client, &session, "download", into(Some("reports/"))).await;
    assert_eq!(named.details["path"], "/workspace/reports/report.csv");
    let (existing, _) = call(&mut client, &session, "download", into(Some("reports"))).await;
    assert_eq!(existing.details["path"], "/workspace/reports/report.csv");
    let (default, _) = call(&mut client, &session, "download", into(None)).await;
    assert_eq!(default.details["path"], "/workspace/report.csv");
    let (by_url, _) = call(
        &mut client,
        &session,
        "download",
        json!({ "url": url, "path": "/workspace/assets" }),
    )
    .await;
    assert_eq!(by_url.details["path"], "/workspace/assets/image.png");
    let (shell, _) = call(
        &mut client,
        &session,
        "shell",
        json!({ "command": "cat reports/report.csv report.csv" }),
    )
    .await;
    assert_eq!(shell.details["output"], "a,b\n1,2\na,b\n1,2\n");
    server.stop().await;
}

/// Waits until `session` is waiting on the user to answer requests, returning them.
async fn wait_asked(client: &mut Client, session: &SessionId) -> Vec<grants::Request> {
    client
        .wait_grants(|g| {
            let waiting: Vec<grants::Request> =
                g.waiting_in(session).into_iter().cloned().collect();
            (!waiting.is_empty()).then_some(waiting)
        })
        .await
}

/// Answers `request` as the user does, by picking `choice`, `effect` and `reach`.
async fn answer(
    client: &mut Client,
    request: &grants::Request,
    choice: Choice,
    effect: Effect,
    reach: Reach,
) {
    let request = request.clone();
    client
        .change_grants(move |tx| {
            grants::answer_all(tx, &[request], &choice, effect, reach, 1);
        })
        .await;
}

fn status(client: &Client, session: &SessionId) -> SessionStatus {
    client.index().get(session).unwrap().status
}

#[tokio::test]
async fn asks_before_fetching_from_a_new_host_and_remembers_the_answer() {
    let site = Site::start().await;
    let dir = tempfile::tempdir().unwrap();
    let server = start(dir.path());
    let mut client = Client::connect(&server.socket).await;
    let first = client.create_session(1, "first").await;
    let second = client.create_session(2, "second").await;
    let url = site.url("/page");

    let before = post_call(&mut client, &first, "fetch", json!({ "url": url })).await;
    let asked = wait_asked(&mut client, &first).await;
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].resource, Resource::host("127.0.0.1"));
    assert_eq!(asked[0].template, "default");
    assert_eq!(site.hits(), 0, "nothing is fetched before the user answers");
    client
        .wait_for(|r| {
            let index =
                fools_bar_protocol::schema::Index::read(r.doc(&fools_bar_protocol::DocId::Index)?)
                    .ok()?;
            (index.get(&first)?.status == SessionStatus::Waiting).then_some(())
        })
        .await;

    answer(
        &mut client,
        &asked[0],
        Choice::New(Resource::host("127.0.0.1")),
        Effect::Allow,
        Reach::Session,
    )
    .await;
    let (result, _) = finish_call(&mut client, &first, before).await;
    assert!(!result.failed, "{result:?}");
    assert_eq!(site.hits(), 1);
    client
        .wait_grants(|g| g.requests.is_empty().then_some(()))
        .await;
    assert_ne!(status(&client, &first), SessionStatus::Waiting);

    // The session's grant answers its next fetch.
    let (again, _) = call(
        &mut client,
        &first,
        "fetch",
        json!({ "url": site.url("/long") }),
    )
    .await;
    assert!(!again.failed, "{again:?}");

    // Another session is asked, even for what's in the cache.
    let before = post_call(&mut client, &second, "fetch", json!({ "url": url })).await;
    let asked = wait_asked(&mut client, &second).await;
    answer(
        &mut client,
        &asked[0],
        Choice::New(Resource::host("127.0.0.1")),
        Effect::Deny,
        Reach::Global,
    )
    .await;
    let (refused, handed) = finish_call(&mut client, &second, before).await;
    assert!(refused.failed);
    assert_eq!(
        refused.details["error"],
        "the user declined to let you fetch from 127.0.0.1"
    );
    assert!(handed.contains("declined"), "{handed}");

    // A denial everywhere refuses without asking, but not where the session allows it.
    let (refused, _) = call(&mut client, &second, "fetch", json!({ "url": url })).await;
    assert_eq!(
        refused.details["error"],
        "the user doesn't allow agents to fetch from 127.0.0.1"
    );
    let (allowed, _) = call(&mut client, &first, "fetch", json!({ "url": url })).await;
    assert!(!allowed.failed, "{allowed:?}");

    // Asking again in the session overrides the denial.
    client
        .grant(
            Scope::Session(second.clone()),
            Resource::host("127.0.0.1"),
            Effect::Ask,
        )
        .await;
    let before = post_call(&mut client, &second, "fetch", json!({ "url": url })).await;
    let asked = wait_asked(&mut client, &second).await;
    answer(
        &mut client,
        &asked[0],
        Choice::New(Resource::host("127.0.0.1")),
        Effect::Allow,
        Reach::Once,
    )
    .await;
    let (allowed, _) = finish_call(&mut client, &second, before).await;
    assert!(!allowed.failed, "{allowed:?}");
    assert_eq!(site.hits(), 2, "the rest came from the cache");
    server.stop().await;
}

#[tokio::test]
async fn a_redirect_back_to_the_same_host_isn_t_asked_about_again() {
    let site = Site::start().await;
    let dir = tempfile::tempdir().unwrap();
    let server = start(dir.path());
    let mut client = Client::connect(&server.socket).await;
    let session = client.create_session(1, "redirected").await;

    let before = post_call(
        &mut client,
        &session,
        "fetch",
        json!({ "url": site.url("/moved") }),
    )
    .await;
    let asked = wait_asked(&mut client, &session).await;
    answer(
        &mut client,
        &asked[0],
        Choice::New(Resource::host("127.0.0.1")),
        Effect::Allow,
        Reach::Once,
    )
    .await;
    let (result, _) = finish_call(&mut client, &session, before).await;
    assert!(!result.failed, "{result:?}");
    assert_eq!(result.details["final_url"], site.url("/data.json"));
    let grants = client
        .wait_grants(|g| g.requests.is_empty().then(|| g.grants.clone()))
        .await;
    assert!(grants.is_empty(), "once writes no grant: {grants:?}");
    server.stop().await;
}

#[tokio::test]
async fn asks_about_each_host_a_redirect_reaches() {
    let site = Site::start().await;
    let dir = tempfile::tempdir().unwrap();
    let server = start(dir.path());
    let mut client = Client::connect(&server.socket).await;
    allow_site(&mut client).await;
    let session = client.create_session(1, "redirected").await;

    let elsewhere = site.url("/elsewhere");
    let before = post_call(&mut client, &session, "fetch", json!({ "url": elsewhere })).await;
    let asked = wait_asked(&mut client, &session).await;
    assert_eq!(asked[0].resource, Resource::host("localhost"));
    answer(
        &mut client,
        &asked[0],
        Choice::New(Resource::host("localhost")),
        Effect::Deny,
        Reach::Once,
    )
    .await;
    let (refused, _) = finish_call(&mut client, &session, before).await;
    let port = elsewhere
        .split(':')
        .nth(2)
        .unwrap()
        .split('/')
        .next()
        .unwrap();
    assert_eq!(
        refused.details["error"],
        format!(
            "{elsewhere} redirected to http://localhost:{port}/data.json, and the user declined to let you fetch from localhost"
        )
    );

    client
        .grant(Scope::Global, Resource::host("localhost"), Effect::Allow)
        .await;
    let (followed, _) = call(&mut client, &session, "fetch", json!({ "url": elsewhere })).await;
    assert!(!followed.failed, "{followed:?}");

    // What was cached through the redirect is checked against where it came from.
    client
        .grant(
            Scope::Session(session.clone()),
            Resource::host("localhost"),
            Effect::Deny,
        )
        .await;
    let (refused, _) = call(&mut client, &session, "fetch", json!({ "url": elsewhere })).await;
    assert_eq!(
        refused.details["error"],
        "the user doesn't allow agents to fetch from localhost"
    );
    server.stop().await;
}

#[tokio::test]
async fn asks_for_several_hosts_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let server = start(dir.path());
    let mut client = Client::connect(&server.socket).await;
    client
        .grant(
            Scope::Global,
            Resource::Domain {
                host: "rust-lang.org".into(),
                subdomains: true,
            },
            Effect::Allow,
        )
        .await;
    client
        .grant(Scope::Global, Resource::host("evil.example"), Effect::Deny)
        .await;
    let session = client.create_session(1, "planning").await;

    let arguments = json!({
        "hosts": ["doc.rust-lang.org", "https://docs.rs/serde", "crates.io", "evil.example"],
        "reason": "to read the docs of the crates the task uses",
    });
    let before = post_call(&mut client, &session, "request_access", arguments).await;
    let asked = wait_asked(&mut client, &session).await;
    let mut hosts: Vec<_> = asked.iter().map(|r| r.host().unwrap().to_owned()).collect();
    hosts.sort();
    assert_eq!(
        hosts,
        ["crates.io", "docs.rs"],
        "only what nothing decides is asked"
    );
    let docs = asked.iter().find(|r| r.host() == Some("docs.rs")).unwrap();
    let crates = asked
        .iter()
        .find(|r| r.host() == Some("crates.io"))
        .unwrap();
    assert_eq!(
        asked[0].reason.as_deref(),
        Some("to read the docs of the crates the task uses")
    );
    answer(
        &mut client,
        docs,
        Choice::New(Resource::host("docs.rs")),
        Effect::Allow,
        Reach::Session,
    )
    .await;
    answer(
        &mut client,
        crates,
        Choice::New(Resource::host("crates.io")),
        Effect::Deny,
        Reach::Session,
    )
    .await;
    let (result, handed) = finish_call(&mut client, &session, before).await;
    assert!(!result.failed, "{result:?}");
    assert_eq!(
        handed.split("\n\n").next().unwrap(),
        "- doc.rust-lang.org: you may fetch from it\n\
         - docs.rs: you may fetch from it\n\
         - crates.io: refused, as the user declined to let you fetch from crates.io\n\
         - evil.example: refused, as the user doesn't allow agents to fetch from evil.example"
    );
    server.stop().await;
}

#[tokio::test]
async fn stopping_a_call_waiting_on_the_user_withdraws_its_request() {
    let site = Site::start().await;
    let dir = tempfile::tempdir().unwrap();
    let server = start(dir.path());
    let mut client = Client::connect(&server.socket).await;
    let session = client.create_session(1, "stopped").await;

    post_call(
        &mut client,
        &session,
        "fetch",
        json!({ "url": site.url("/page") }),
    )
    .await;
    wait_asked(&mut client, &session).await;
    client.stop(&session, "stop").await;
    client
        .wait_grants(|g| g.requests.is_empty().then_some(()))
        .await;
    client
        .wait_for(|r| {
            let index =
                fools_bar_protocol::schema::Index::read(r.doc(&fools_bar_protocol::DocId::Index)?)
                    .ok()?;
            (index.get(&session)?.status == SessionStatus::Idle).then_some(())
        })
        .await;
    assert_eq!(site.hits(), 0);
    server.stop().await;
}

#[tokio::test]
async fn refuses_private_addresses_whatever_the_grants_say() {
    let site = Site::start().await;
    let dir = tempfile::tempdir().unwrap();
    let echo = Echo {
        delay: Duration::ZERO,
        word_delay: Duration::ZERO,
        continues: true,
        reasons: false,
    };
    let server = TestServer::with_fetch(
        dir.path(),
        Providers::single(echo, "test"),
        Some(agents(dir.path())),
        FetchConfig::default(),
    );
    let mut client = Client::connect(&server.socket).await;
    client
        .grant(Scope::Global, Resource::PublicInternet, Effect::Allow)
        .await;
    allow_site(&mut client).await;
    let session = client.create_session(1, "private").await;

    let (literal, _) = call(
        &mut client,
        &session,
        "fetch",
        json!({ "url": site.url("/page") }),
    )
    .await;
    assert_eq!(
        literal.details["error"],
        "127.0.0.1 is a private address, which fetches can't reach"
    );
    let named = site.url("/page").replace("127.0.0.1", "localhost");
    let (named, _) = call(&mut client, &session, "fetch", json!({ "url": named })).await;
    let error = named.details["error"].as_str().unwrap();
    assert!(
        error.contains("localhost resolves to") && error.contains("a private address"),
        "{error}"
    );
    assert_eq!(site.hits(), 0);
    server.stop().await;
}

#[tokio::test]
async fn deleting_a_session_removes_its_grants() {
    let dir = tempfile::tempdir().unwrap();
    let server = start(dir.path());
    let mut client = Client::connect(&server.socket).await;
    let kept = client.create_session(1, "kept").await;
    let deleted = client.create_session(2, "deleted").await;
    for session in [&kept, &deleted] {
        client
            .grant(
                Scope::Session(session.clone()),
                Resource::host("docs.rs"),
                Effect::Allow,
            )
            .await;
    }
    // The server has to have the grants to remove them.
    client
        .wait_for(|r| r.synced(&fools_bar_protocol::DocId::Grants).then_some(()))
        .await;
    client
        .replica
        .change(&fools_bar_protocol::DocId::Index, |tx| {
            fools_bar_protocol::schema::delete_session(tx, &deleted, 1)
        });
    client.flush().await;
    let left = client
        .wait_grants(|g| (g.grants.len() == 1).then(|| g.grants[0].scope.clone()))
        .await;
    assert_eq!(left, Scope::Session(kept));
    server.stop().await;
}
