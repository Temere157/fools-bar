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
use fools_bar_protocol::schema::{Author, Message, MessageStatus, ToolResult};
use fools_bar_server::{Echo, Providers, SandboxConfig};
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
            .layer(axum::middleware::from_fn_with_state(hits.clone(), count));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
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

/// An agents directory in `dir` whose `default` template gives `fetch`, `download` and `shell`.
fn agents(dir: &Path) -> PathBuf {
    let agents = dir.join("agents");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("default.md"),
        "---\ntools:\n  - fetch\n  - download\n  - shell\n---\n",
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
    let before = client.session(session).messages.len();
    let text = format!("!call {tool} {arguments}");
    client.post(session, &format!("m{before}"), &text).await;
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
