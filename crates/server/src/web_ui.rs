//! Serving the web UI's files, with its page at every path that isn't one of them.
//!
//! The files aren't versioned by name, and a build's files may all carry the same modification time, as Nix gives every file it builds, so revalidating by date would tell a browser its copy from before an upgrade is still current.
//! Each file is instead tagged with a hash of every file the UI was started with, which changes whenever any of them does, and browsers are told to revalidate before every use, which costs a request with an empty answer while nothing has changed.
//! The UI is hashed as a whole rather than file by file since its files change together in practice, and a page is never paired with a bundle from another build that way.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;
use sha2::{Digest, Sha256};
use tower::ServiceExt;
use tower_http::services::{ServeDir, ServeFile};

#[derive(Clone)]
pub struct WebUi {
    files: ServeDir<ServeFile>,
    /// The hash of the UI's files, in hex, which each file's tag starts with.
    version: Arc<str>,
}

impl WebUi {
    /// Serves the files in `root`, hashing them now, so a change to them is only seen by a server started after it.
    pub async fn new(root: PathBuf) -> std::io::Result<Self> {
        let version = tokio::task::spawn_blocking({
            let root = root.clone();
            move || hash_files(&root)
        })
        .await
        .expect("hashing the web UI's files panicked")?;
        // A path that isn't one of the UI's files is one of its pages, which the page itself tells apart.
        // Any file may have compressed copies beside it, named for their encoding, which are served in its place to a browser that accepts them, since the bundle is large enough that a slow connection takes a long while to fetch it whole.
        let page = ServeFile::new(root.join("index.html"))
            .precompressed_br()
            .precompressed_gzip();
        let files = ServeDir::new(root)
            .precompressed_br()
            .precompressed_gzip()
            .fallback(page);
        Ok(Self {
            files,
            version: version.into(),
        })
    }

    /// The hash the UI's files are tagged with, as the page reads it from the bundle's tag.
    pub fn version(&self) -> Arc<str> {
        self.version.clone()
    }

    pub async fn serve(self, mut request: Request) -> Response {
        let headers = request.headers_mut();
        // Dates say nothing here, so only the tags decide what's current.
        headers.remove(header::IF_MODIFIED_SINCE);
        headers.remove(header::IF_UNMODIFIED_SINCE);
        let if_none_match: Vec<HeaderValue> = headers
            .get_all(header::IF_NONE_MATCH)
            .iter()
            .cloned()
            .collect();
        headers.remove(header::IF_NONE_MATCH);
        // Resuming part of a file needs it unchanged, which only a strong date could show, so a resumption gets the whole file instead.
        if headers.remove(header::IF_RANGE).is_some() {
            headers.remove(header::RANGE);
        }
        let response = match self.files.oneshot(request).await {
            Ok(response) => response.map(Body::new),
            Err(never) => match never {},
        };
        let status = response.status();
        let (mut parts, body) = response.into_parts();
        // Whichever copy was served, a cache between here and the browser must keep them apart.
        parts
            .headers
            .append(header::VARY, HeaderValue::from_static("accept-encoding"));
        if !status.is_success() {
            return Response::from_parts(parts, body);
        }
        parts.headers.remove(header::LAST_MODIFIED);
        // Each compressed copy is a different run of bytes from the file, so it needs its own tag.
        let encoding = parts
            .headers
            .get(header::CONTENT_ENCODING)
            .and_then(|e| e.to_str().ok())
            .unwrap_or("identity");
        let tag = HeaderValue::from_str(&format!("\"{}-{encoding}\"", self.version))
            .expect("a hash and an encoding make a valid tag");
        parts
            .headers
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
        if if_none_match.iter().any(|wanted| matches(wanted, &tag)) {
            let mut response = Response::new(Body::empty());
            *response.status_mut() = StatusCode::NOT_MODIFIED;
            let headers = response.headers_mut();
            copy(&parts.headers, headers, header::VARY);
            copy(&parts.headers, headers, header::CACHE_CONTROL);
            headers.insert(header::ETAG, tag);
            return response;
        }
        parts.headers.insert(header::ETAG, tag);
        Response::from_parts(parts, body)
    }
}

fn copy(from: &HeaderMap, to: &mut HeaderMap, name: header::HeaderName) {
    for value in from.get_all(&name) {
        to.append(name.clone(), value.clone());
    }
}

/// Whether an `If-None-Match` header names `tag`, comparing weakly, as that header does.
fn matches(wanted: &HeaderValue, tag: &HeaderValue) -> bool {
    let Ok(wanted) = wanted.to_str() else {
        return false;
    };
    let tag = tag.to_str().expect("tags are ASCII");
    wanted.trim() == "*"
        || wanted
            .split(',')
            .map(|w| w.trim().trim_start_matches("W/"))
            .any(|w| w == tag)
}

/// Hashes every file under `root`, with its path, in an order that doesn't depend on the directory's.
fn hash_files(root: &Path) -> std::io::Result<String> {
    let mut files = Vec::new();
    list_files(root, Path::new(""), &mut files)?;
    files.sort();
    let mut hasher = Sha256::new();
    for path in files {
        let contents = std::fs::read(root.join(&path))?;
        let name = path.to_string_lossy();
        // Lengths first, so no two different sets of files run together into the same bytes.
        hasher.update((name.len() as u64).to_le_bytes());
        hasher.update(name.as_bytes());
        hasher.update((contents.len() as u64).to_le_bytes());
        hasher.update(&contents);
    }
    let digest = hasher.finalize();
    Ok(digest[..8].iter().map(|b| format!("{b:02x}")).collect())
}

fn list_files(root: &Path, dir: &Path, files: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(root.join(dir))? {
        let path = dir.join(entry?.file_name());
        // Following links, as the files are served through them.
        if std::fs::metadata(root.join(&path))?.is_dir() {
            list_files(root, &path, files)?;
        } else {
            files.push(path);
        }
    }
    Ok(())
}
