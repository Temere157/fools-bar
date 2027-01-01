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

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(n, _)| n == name)
        .map(|(_, value)| value.as_str())
}

#[tokio::test]
async fn revalidates_by_the_files_contents_not_their_dates() {
    let dir = tempfile::tempdir().unwrap();
    let web = dir.path().join("web");
    std::fs::create_dir(&web).unwrap();
    std::fs::write(web.join("index.html"), "the page").unwrap();
    std::fs::write(web.join("style.css"), "the style").unwrap();
    std::fs::write(web.join("style.css.gz"), "the style, in gzip").unwrap();
    let server = TestServer::with_web_root(dir.path(), web.clone());

    let (status, headers, _) = http_get_with(&server.socket, "/style.css", &[]).await;
    assert_eq!(status, 200);
    assert_eq!(header(&headers, "cache-control"), Some("no-cache"));
    assert_eq!(header(&headers, "last-modified"), None, "{headers:?}");
    let plain = header(&headers, "etag").expect("a tag").to_owned();
    let (_, headers, _) =
        http_get_with(&server.socket, "/style.css", &[("Accept-Encoding", "gzip")]).await;
    let gzip = header(&headers, "etag").expect("a tag").to_owned();
    assert_ne!(plain, gzip, "each copy has its own tag");

    // A tag that's still current gets an empty answer, for the file and a compressed copy of it, still saying how to cache it.
    for (path, encoding, tag) in [
        ("/style.css", "", plain.as_str()),
        ("/style.css", "gzip", gzip.as_str()),
    ] {
        let (status, headers, body) = http_get_with(
            &server.socket,
            path,
            &[("Accept-Encoding", encoding), ("If-None-Match", tag)],
        )
        .await;
        assert_eq!(
            (status, body.as_slice()),
            (304, &b""[..]),
            "{path} {encoding}"
        );
        assert_eq!(header(&headers, "etag"), Some(tag));
        assert_eq!(header(&headers, "cache-control"), Some("no-cache"));
        assert_eq!(header(&headers, "vary"), Some("accept-encoding"));
    }
    // So does the page at any path, with the tag among others, possibly on several lines.
    let (_, headers, _) = http_get_with(&server.socket, "/", &[]).await;
    let page = header(&headers, "etag").expect("a tag").to_owned();
    let (status, _, _) = http_get_with(
        &server.socket,
        "/sessions/11111111111",
        &[
            ("If-None-Match", "\"other\""),
            ("If-None-Match", &format!("\"another\", W/{page}")),
        ],
    )
    .await;
    assert_eq!(status, 304);

    // However recent the browser's copy, a date alone never says it's current, as every file may carry the same one.
    let (status, _, body) = http_get_with(
        &server.socket,
        "/style.css",
        &[("If-Modified-Since", "Fri, 01 Jan 2100 00:00:00 GMT")],
    )
    .await;
    assert_eq!((status, body.as_slice()), (200, &b"the style"[..]));
    server.stop().await;

    // Once the files change, a server started on them no longer accepts the old tags, even for a file that's unchanged.
    std::fs::write(web.join("index.html"), "the new page").unwrap();
    let server = TestServer::with_web_root(dir.path(), web);
    let (status, headers, body) =
        http_get_with(&server.socket, "/style.css", &[("If-None-Match", &plain)]).await;
    assert_eq!((status, body.as_slice()), (200, &b"the style"[..]));
    assert_ne!(header(&headers, "etag"), Some(plain.as_str()));
    server.stop().await;
}

#[tokio::test]
async fn tells_sync_clients_the_version_its_files_are_tagged_with() {
    use fools_bar_protocol::Replica;
    use fools_bar_protocol::connection::Connection;
    use fools_bar_protocol::wire::ServerMessage;

    let dir = tempfile::tempdir().unwrap();
    let web = dir.path().join("web");
    std::fs::create_dir(&web).unwrap();
    std::fs::write(web.join("index.html"), "the page").unwrap();
    let server = TestServer::with_web_root(dir.path(), web);

    let (_, headers, _) = http_get_with(&server.socket, "/", &[]).await;
    let tag = header(&headers, "etag").expect("a tag");
    let (version, _) = tag.trim_matches('"').rsplit_once('-').unwrap();
    let mut connection = Connection::connect(&server.socket, &mut Replica::new())
        .await
        .unwrap();
    let ServerMessage::Hello(hello) = connection.next_message().await.unwrap() else {
        panic!("the first message isn't a hello");
    };
    assert_eq!(hello.web.as_deref(), Some(version));
    drop(connection);
    server.stop().await;
}
