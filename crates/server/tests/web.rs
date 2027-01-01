//! Serving the web UI: its files where they are, its page at every other path so the page can show the one asked for, and nothing of it under the path everything else is served under.

mod common;

use common::{TestServer, http_get, http_get_with};

#[tokio::test]
async fn serves_the_page_at_every_path_but_its_files_and_the_api() {
    let dir = tempfile::tempdir().unwrap();
    let web = dir.path().join("web");
    std::fs::create_dir(&web).unwrap();
    std::fs::write(web.join("index.html"), "the page").unwrap();
    std::fs::write(web.join("style.css"), "the style").unwrap();
    let server = TestServer::with_web_root(dir.path(), web);

    for (path, expected) in [
        ("/", "the page"),
        ("/style.css", "the style"),
        ("/sessions/11111111111", "the page"),
        ("/anything/else", "the page"),
    ] {
        let (status, body) = http_get(&server.socket, path).await;
        assert_eq!(
            (status, body.as_slice()),
            (200, expected.as_bytes()),
            "{path}"
        );
    }

    let (status, body) = http_get(&server.socket, "/api/health").await;
    assert_eq!((status, body.as_slice()), (200, &b"ok"[..]));
    for path in ["/api/nothing", "/api/sessions/11111111111"] {
        let (status, _) = http_get(&server.socket, path).await;
        assert_eq!(status, 404, "{path}");
    }
    server.stop().await;
}

#[tokio::test]
async fn serves_compressed_copies_to_browsers_that_accept_them() {
    let dir = tempfile::tempdir().unwrap();
    let web = dir.path().join("web");
    std::fs::create_dir(&web).unwrap();
    std::fs::write(web.join("index.html"), "the page").unwrap();
    std::fs::write(web.join("index.html.br"), "the page, in brotli").unwrap();
    std::fs::write(web.join("index.html.gz"), "the page, in gzip").unwrap();
    std::fs::write(web.join("style.css"), "the style").unwrap();
    std::fs::write(web.join("style.css.gz"), "the style, in gzip").unwrap();
    let server = TestServer::with_web_root(dir.path(), web);

    for (path, accepted, encoding, expected) in [
        (
            "/style.css",
            "gzip, deflate, br",
            Some("gzip"),
            "the style, in gzip",
        ),
        ("/style.css", "", None, "the style"),
        ("/", "gzip, br", Some("br"), "the page, in brotli"),
        (
            "/sessions/11111111111",
            "gzip",
            Some("gzip"),
            "the page, in gzip",
        ),
        ("/sessions/11111111111", "", None, "the page"),
    ] {
        let headers: &[(&str, &str)] = if accepted.is_empty() {
            &[]
        } else {
            &[("Accept-Encoding", accepted)]
        };
        let (status, headers, body) = http_get_with(&server.socket, path, headers).await;
        let served = headers
            .iter()
            .find(|(name, _)| name == "content-encoding")
            .map(|(_, value)| value.as_str());
        assert_eq!(
            (status, served, body.as_slice()),
            (200, encoding, expected.as_bytes()),
            "{path} accepting {accepted:?}"
        );
        assert!(
            headers
                .iter()
                .any(|(name, value)| name == "vary" && value.contains("accept-encoding")),
            "{path} accepting {accepted:?} doesn't vary by encoding: {headers:?}"
        );
    }
    server.stop().await;
}
