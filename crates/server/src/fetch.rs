//! Fetching URLs for agents' tools, into a cache in the server's state that every session shares.
//!
//! A download is kept under an id made from its URL and body, in a directory holding what was fetched and what's known about it, beside the text made from it once something has asked for that.
//! Each URL fetched points at its latest download, which is used again until it's older than the configured age.
//! Files are written whole and renamed into place, so a crash leaves either the old file or the new one, never a part.
//!
//! Every host a fetch reaches, the first and each one a redirect leads to, is checked first by the caller, which is how the user's [grants](crate::grants) are applied, and a download read from the cache is checked the same way, so the cache is never a way around them.
//! Hosts resolving to loopback, private or link-local addresses are refused whatever the grants say, unless the configuration allows them.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use anyhow::Context as _;
use fools_bar_tools::details::size;
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt as _;

/// How fetching is limited, each with a default.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FetchConfig {
    /// How old, in seconds, a download can be before fetching its URL fetches it again.
    pub max_age_secs: u64,
    /// The largest body fetched, in bytes; a larger one is refused rather than kept in part.
    pub max_bytes: u64,
    /// How long, in seconds, a fetch can take before it's given up on.
    pub timeout_secs: u64,
    /// The `User-Agent` requests are sent with.
    pub user_agent: String,
    /// Whether fetches can reach loopback, private and link-local addresses, such as the server's own and a cloud's metadata service, which they're refused by default.
    pub private_addresses: bool,
}

impl Default for FetchConfig {
    fn default() -> Self {
        Self {
            max_age_secs: 24 * 60 * 60,
            max_bytes: 64 * 1024 * 1024,
            timeout_secs: 60,
            user_agent: concat!("fools-bar/", env!("CARGO_PKG_VERSION")).to_owned(),
            private_addresses: false,
        }
    }
}

/// The largest HTML page converted to Markdown, or JSON document pretty-printed, in bytes, since parsing takes time and memory in proportion to it; a larger one is given as it came.
const MAX_CONVERTED: usize = 8 * 1024 * 1024;

/// What a fetch asks before it reaches a host: given the host, as grants name it, it gives why it mustn't if it mustn't.
pub type Check<'a> = &'a (dyn Fn(String) -> BoxFuture<'a, Result<(), String>> + Send + Sync);

/// A host a fetch reached that hasn't been checked yet, and the URL redirected to there, if it was a redirect rather than a cached download.
struct Unchecked {
    host: String,
    url: Option<reqwest::Url>,
}

/// Why downloading stopped short.
enum Stop {
    Failed(String),
    Unchecked(Unchecked),
}

impl From<String> for Stop {
    fn from(e: String) -> Self {
        Stop::Failed(e)
    }
}

/// The most redirects a fetch follows.
const MAX_REDIRECTS: usize = 10;

/// What's known about a download, kept beside its body.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Download {
    /// Made from the URL and the body, so fetching a page that hasn't changed finds the same download.
    pub id: String,
    /// The URL asked for.
    pub url: String,
    /// Where it was fetched from, after redirects.
    pub final_url: String,
    pub status: u16,
    /// The `Content-Type` it was served with, or empty if it had none.
    pub content_type: String,
    pub bytes: u64,
    /// When it was fetched, in milliseconds since the Unix epoch.
    pub fetched_at: i64,
    /// The file name it was served with, by `Content-Disposition`, or else the last part of its URL's path, if either gives one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_name: Option<String>,
}

impl Download {
    /// The name to give a file it's written to when only a directory is given.
    pub fn name(&self) -> &str {
        self.file_name.as_deref().unwrap_or("download")
    }
}

/// What a download's body is, as far as reading it as text goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Form {
    Html,
    Json,
    Text,
    /// Not text, such as an image, a PDF or an archive.
    Binary,
}

impl Form {
    /// The form of a body served as `content_type`, looking at the body when that says nothing useful.
    pub fn of(content_type: &str, body: &[u8]) -> Self {
        let essence = content_type
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        let looks_textual = || {
            let head = &body[..body.len().min(8192)];
            // A character cut off at the end of the head doesn't make it binary.
            !head.contains(&0)
                && std::str::from_utf8(head).map_or_else(|e| e.error_len().is_none(), |_| true)
        };
        match essence.as_str() {
            "text/html" | "application/xhtml+xml" => Self::Html,
            e if e == "application/json" || e.ends_with("+json") => Self::Json,
            e if e.starts_with("text/")
                || e.ends_with("+xml")
                || e.ends_with("/xml")
                || e.contains("javascript")
                || e.contains("ecmascript")
                || e.contains("yaml")
                || e.contains("toml") =>
            {
                Self::Text
            }
            "" | "application/octet-stream" if !body.is_empty() && looks_textual() => Self::Text,
            _ => Self::Binary,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Html => "markdown",
            Self::Json => "json",
            Self::Text => "text",
            Self::Binary => "binary",
        }
    }
}

/// A download's body as text, as `fetch` reads it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Text {
    /// The page's title, if it's HTML with one.
    pub title: Option<String>,
    pub text: String,
}

/// Every download, under one directory of the server's state.
pub struct Fetches {
    root: PathBuf,
    config: FetchConfig,
    /// Made on the first fetch, since making it reads the system's certificates, which a server whose agents never fetch shouldn't need.
    client: OnceLock<Result<reqwest::Client, String>>,
    /// A lock for each URL being fetched, so fetches of one URL at once wait for the first rather than each fetching it.
    busy: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

/// Makes the names of temporary files unique within the process.
static TEMPORARY: AtomicU64 = AtomicU64::new(0);

impl Fetches {
    pub fn new(root: PathBuf, config: FetchConfig) -> Self {
        Self {
            root,
            config,
            client: OnceLock::new(),
            busy: Mutex::new(HashMap::new()),
        }
    }

    fn client(&self) -> Result<&reqwest::Client, String> {
        self.client
            .get_or_init(|| {
                let builder = reqwest::Client::builder()
                    .user_agent(self.config.user_agent.clone())
                    .timeout(Duration::from_secs(self.config.timeout_secs))
                    // Followed here, so each host is checked before it's reached.
                    .redirect(reqwest::redirect::Policy::none());
                let builder = if self.config.private_addresses {
                    builder
                } else {
                    builder.dns_resolver(Arc::new(PublicOnly))
                };
                builder.build().map_err(|e| {
                    format!("couldn't make the client for fetching: {}", error_chain(&e))
                })
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    /// The latest download of `url`, fetched now if there's none younger than the maximum age at `now`, or if `refresh` asks for it, and whether it came from the cache.
    ///
    /// `check` is given each host before it's reached, and the hosts a cached download came from, and stops the fetch with the error it gives.
    pub async fn get(
        &self,
        url: &str,
        refresh: bool,
        now: i64,
        check: Check<'_>,
    ) -> Result<(Download, bool), String> {
        let parsed = reqwest::Url::parse(url).map_err(|e| format!("{url:?} isn't a URL: {e}"))?;
        let host = self.reachable(&parsed)?;
        check(host.clone()).await?;
        // The hosts checked for this fetch, so a redirect back to one isn't checked again.
        let mut checked = vec![host];
        // As parsed, so URLs differing only in how they're written share a download, and the URL recorded is the one fetched.
        let url = parsed.as_str().to_owned();
        let url = url.as_str();
        let lock = {
            let mut busy = self.busy.lock().expect("the lock isn't poisoned");
            busy.entry(url.to_owned()).or_default().clone()
        };
        // A host still to be checked is checked with the URL's lock let go, since that can wait on the user, and the fetch then starts again, as another may have fetched it meanwhile.
        let result = loop {
            let held = lock.lock().await;
            let result = self
                .get_held(url, parsed.clone(), refresh, now, &checked)
                .await;
            drop(held);
            match result {
                Err(Unchecked { host, url: next }) => {
                    let checking = check(host.clone()).await;
                    if let Err(e) = checking {
                        break Err(match next {
                            Some(next) => format!("{url} redirected to {next}, and {e}"),
                            None => e,
                        });
                    }
                    checked.push(host);
                }
                Ok(result) => break result,
            }
        };
        // The last to finish with the URL removes its lock, so the map holds only URLs being fetched.
        let mut busy = self.busy.lock().expect("the lock isn't poisoned");
        if Arc::strong_count(&lock) == 2 {
            busy.remove(url);
        }
        result
    }

    async fn get_held(
        &self,
        url: &str,
        parsed: reqwest::Url,
        refresh: bool,
        now: i64,
        checked: &[String],
    ) -> Result<Result<(Download, bool), String>, Unchecked> {
        let max_age =
            i64::try_from(self.config.max_age_secs.saturating_mul(1000)).unwrap_or(i64::MAX);
        if !refresh
            && let Some(download) = self.latest(url).await
            && now.saturating_sub(download.fetched_at) <= max_age
        {
            // Whoever fetched it was let reach where it was redirected to, which this caller may not be.
            if download.final_url != url
                && let Ok(final_url) = reqwest::Url::parse(&download.final_url)
            {
                match self.reachable(&final_url) {
                    Err(e) => return Ok(Err(e)),
                    Ok(host) if !checked.contains(&host) => {
                        return Err(Unchecked { host, url: None });
                    }
                    Ok(_) => {}
                }
            }
            return Ok(Ok((download, true)));
        }
        let (download, body) = match self.download(url, parsed, now, checked).await? {
            Ok(fetched) => fetched,
            Err(e) => return Ok(Err(e)),
        };
        Ok(self
            .store(&download, &body)
            .await
            .map(|()| (download, false))
            .map_err(|e| format!("couldn't keep the download: {e:#}")))
    }

    async fn download(
        &self,
        url: &str,
        parsed: reqwest::Url,
        now: i64,
        checked: &[String],
    ) -> Result<Result<(Download, Vec<u8>), String>, Unchecked> {
        Ok(
            match self.download_checked(url, parsed, now, checked).await {
                Ok(fetched) => Ok(fetched),
                Err(Stop::Failed(e)) => Err(e),
                Err(Stop::Unchecked(unchecked)) => return Err(unchecked),
            },
        )
    }

    async fn download_checked(
        &self,
        url: &str,
        parsed: reqwest::Url,
        now: i64,
        checked: &[String],
    ) -> Result<(Download, Vec<u8>), Stop> {
        let mut next = parsed;
        let mut redirects = 0;
        let mut response = loop {
            let response = self
                .client()?
                .get(next.clone())
                .send()
                .await
                .map_err(|e| format!("couldn't fetch {url}: {}", error_chain(&e)))?;
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok());
            let Some(location) = location.filter(|_| response.status().is_redirection()) else {
                break response;
            };
            if redirects == MAX_REDIRECTS {
                return Err(format!("{url} redirected more than {MAX_REDIRECTS} times").into());
            }
            redirects += 1;
            next = next.join(location).map_err(|e| {
                format!("{next} redirected to {location:?}, which isn't a URL: {e}")
            })?;
            let host = self.reachable(&next)?;
            if !checked.contains(&host) {
                // Let go of before waiting on the check, so the connection isn't held open meanwhile.
                drop(response);
                return Err(Stop::Unchecked(Unchecked {
                    host,
                    url: Some(next),
                }));
            }
        };
        let max = self.config.max_bytes;
        let too_large = || format!("{url} is larger than the {} limit", size(max));
        if response.content_length().is_some_and(|n| n > max) {
            return Err(too_large().into());
        }
        let final_url = response.url().to_string();
        let status = response.status().as_u16();
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let disposition = response
            .headers()
            .get(reqwest::header::CONTENT_DISPOSITION)
            .and_then(|v| v.to_str().ok());
        let file_name = disposition
            .and_then(disposition_file_name)
            .or_else(|| url_file_name(response.url()));
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|e| format!("couldn't fetch {url}: {}", error_chain(&e)))?
        {
            if (body.len() + chunk.len()) as u64 > max {
                return Err(too_large().into());
            }
            body.extend_from_slice(&chunk);
        }
        let mut hash = Sha256::new();
        hash.update(url.as_bytes());
        hash.update([0]);
        hash.update(&body);
        let id = hex(&hash.finalize()[..12]);
        let download = Download {
            id,
            url: url.to_owned(),
            final_url,
            status,
            content_type,
            bytes: body.len() as u64,
            fetched_at: now,
            file_name,
        };
        Ok((download, body))
    }

    /// Keeps a download and points its URL at it, the download first so the URL never points at one that isn't there.
    async fn store(&self, download: &Download, body: &[u8]) -> anyhow::Result<()> {
        let dir = self.download_dir(&download.id);
        tokio::fs::create_dir_all(&dir).await?;
        write(&dir.join("body"), body).await?;
        write(
            &dir.join("download.json"),
            &serde_json::to_vec_pretty(download)?,
        )
        .await?;
        let urls = self.root.join("urls");
        tokio::fs::create_dir_all(&urls).await?;
        write(&urls.join(url_key(&download.url)), download.id.as_bytes()).await?;
        Ok(())
    }

    /// The download `url` points at, if it's been fetched.
    async fn latest(&self, url: &str) -> Option<Download> {
        let id = tokio::fs::read_to_string(self.root.join("urls").join(url_key(url)))
            .await
            .ok()?;
        self.find(id.trim()).await
    }

    /// The download with the id `id`, if there is one.
    pub async fn find(&self, id: &str) -> Option<Download> {
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let meta = tokio::fs::read(self.download_dir(id).join("download.json"))
            .await
            .ok()?;
        serde_json::from_slice(&meta).ok()
    }

    /// The body of `download`, as it was fetched.
    pub async fn body(&self, download: &Download) -> anyhow::Result<Vec<u8>> {
        let path = self.download_dir(&download.id).join("body");
        tokio::fs::read(&path)
            .await
            .with_context(|| format!("couldn't read {}", path.display()))
    }

    /// `download` as text, HTML converted to Markdown unless `raw` asks for it as it came and JSON pretty-printed, or `None` if it isn't text.
    ///
    /// What's made from it is kept beside it, so reading it again a page at a time converts it once.
    pub async fn text(
        &self,
        download: &Download,
        raw: bool,
    ) -> anyhow::Result<(Form, Option<Text>)> {
        let body = self.body(download).await?;
        let form = Form::of(&download.content_type, &body);
        let made = match (form, raw) {
            (Form::Binary, _) => return Ok((form, None)),
            (Form::Html, false) => "markdown.json",
            (Form::Json, false) => "pretty.json",
            (_, _) => {
                let text = String::from_utf8_lossy(&body).into_owned();
                return Ok((form, Some(Text { title: None, text })));
            }
        };
        let path = self.download_dir(&download.id).join(made);
        if let Ok(kept) = tokio::fs::read(&path).await
            && let Ok(text) = serde_json::from_slice(&kept)
        {
            return Ok((form, Some(text)));
        }
        let url = download.final_url.clone();
        let text = tokio::task::spawn_blocking(move || match form {
            Form::Html => markdown(&body, &url),
            _ => pretty(&body),
        })
        .await
        .context("converting the download failed")?;
        write(&path, &serde_json::to_vec(&text)?).await?;
        Ok((form, Some(text)))
    }

    fn download_dir(&self, id: &str) -> PathBuf {
        self.root.join("downloads").join(id)
    }

    /// The host `url` fetches from, as grants name it, or why it can't be fetched from: it isn't http or https, or it's an address fetches can't reach.
    ///
    /// A name resolving to such an address is refused when it's resolved, by [`PublicOnly`].
    fn reachable(&self, url: &reqwest::Url) -> Result<String, String> {
        if !matches!(url.scheme(), "http" | "https") {
            return Err(format!(
                "only http and https URLs can be fetched, not {:?}",
                url.as_str()
            ));
        }
        let host = fools_bar_protocol::grants::host_of_parsed(url)
            .ok_or_else(|| format!("{url} has no host"))?;
        let address = match url.host() {
            Some(url::Host::Ipv4(ip)) => Some(IpAddr::V4(ip)),
            Some(url::Host::Ipv6(ip)) => Some(IpAddr::V6(ip)),
            _ => None,
        };
        if !self.config.private_addresses
            && let Some(ip) = address
            && !is_public(ip)
        {
            return Err(format!(
                "{host} is a private address, which fetches can't reach"
            ));
        }
        Ok(host)
    }
}

/// Resolves names as the system does, refusing any that resolve to an address that isn't public.
struct PublicOnly;

impl reqwest::dns::Resolve for PublicOnly {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(async move {
            let host = name.as_str().to_owned();
            let addresses: Vec<SocketAddr> =
                tokio::net::lookup_host((host.as_str(), 0)).await?.collect();
            if let Some(private) = addresses.iter().find(|a| !is_public(a.ip())) {
                let error = format!(
                    "{host} resolves to {}, a private address, which fetches can't reach",
                    private.ip()
                );
                return Err(error.into());
            }
            let addresses: reqwest::dns::Addrs = Box::new(addresses.into_iter());
            Ok(addresses)
        })
    }
}

/// Whether `ip` is on the public internet: not loopback, private, link-local, shared, reserved, multicast or unspecified.
fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, ..] = ip.octets();
            !(ip.is_loopback()
                || ip.is_private()
                || ip.is_link_local()
                || ip.is_unspecified()
                || ip.is_broadcast()
                || ip.is_multicast()
                || ip.is_documentation()
                // Shared address space, for carrier-grade NAT.
                || (a == 100 && (64..128).contains(&b))
                || a == 0
                || a >= 240)
        }
        IpAddr::V6(ip) => {
            if let Some(v4) = ip.to_ipv4_mapped() {
                return is_public(IpAddr::V4(v4));
            }
            let first = ip.segments()[0];
            !(ip.is_loopback()
                || ip.is_unspecified()
                || ip.is_multicast()
                // Unique local addresses.
                || (first & 0xfe00) == 0xfc00
                // Link-local addresses.
                || (first & 0xffc0) == 0xfe80)
        }
    }
}

/// Writes `contents` to `path` whole, through a temporary file renamed into place.
async fn write(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    let n = TEMPORARY.fetch_add(1, Ordering::Relaxed);
    let temporary = path.with_extension(format!("tmp-{}-{n}", std::process::id()));
    let mut file = tokio::fs::File::create(&temporary).await?;
    file.write_all(contents).await?;
    // Synced before it's renamed into place, so a crash of the whole machine can't leave the name pointing at a part.
    file.sync_data().await?;
    drop(file);
    tokio::fs::rename(&temporary, path).await
}

/// `url` as a file name, a hash so that any URL makes one.
fn url_key(url: &str) -> String {
    hex(&Sha256::digest(url.as_bytes())[..16])
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// An error and its causes, which reqwest's errors keep apart, on one line.
fn error_chain(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

/// The file name a `Content-Disposition` header gives, preferring the encoded `filename*` to the plain `filename`.
fn disposition_file_name(header: &str) -> Option<String> {
    let parameters = header_parameters(header);
    let find = |name: &str| {
        parameters
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    };
    let encoded = find("filename*").and_then(|v| {
        // charset'language'percent-encoded, as RFC 8187 has it; UTF-8 is the only charset worth reading.
        let mut parts = v.splitn(3, '\'');
        let charset = parts.next()?;
        let value = parts.nth(1)?;
        charset
            .eq_ignore_ascii_case("utf-8")
            .then(|| {
                percent_encoding::percent_decode_str(value)
                    .decode_utf8()
                    .ok()
            })
            .flatten()
            .map(|v| v.into_owned())
    });
    encoded
        .and_then(|n| clean_name(&n))
        .or_else(|| find("filename").and_then(clean_name))
}

/// The parameters after a header's first value, as `name=value` pairs separated by `;`, with quoted values unquoted, so a `;` or `=` in quotes stays in the value.
fn header_parameters(header: &str) -> Vec<(String, String)> {
    let mut parameters = Vec::new();
    let mut chars = header.chars().peekable();
    // Skip the first value, such as `attachment`.
    for c in chars.by_ref() {
        if c == ';' {
            break;
        }
    }
    while chars.peek().is_some() {
        let name: String = chars
            .by_ref()
            .take_while(|&c| c != '=' && c != ';')
            .collect();
        let mut value = String::new();
        while chars.next_if(|c| c.is_whitespace()).is_some() {}
        if chars.next_if_eq(&'"').is_some() {
            while let Some(c) = chars.next() {
                match c {
                    '"' => break,
                    '\\' => value.extend(chars.next()),
                    c => value.push(c),
                }
            }
            for c in chars.by_ref() {
                if c == ';' {
                    break;
                }
            }
        } else {
            value = chars.by_ref().take_while(|&c| c != ';').collect();
        }
        let name = name.trim();
        if !name.is_empty() {
            parameters.push((name.to_owned(), value.trim().to_owned()));
        }
    }
    parameters
}

/// The last part of a URL's path, decoded, if it has one.
fn url_file_name(url: &reqwest::Url) -> Option<String> {
    let last = url.path_segments()?.rev().find(|s| !s.is_empty())?;
    clean_name(&percent_encoding::percent_decode_str(last).decode_utf8_lossy())
}

/// A name made safe to be one file's name in a directory: only what follows its last slash, without control characters, and neither empty nor `.` or `..`.
fn clean_name(name: &str) -> Option<String> {
    let name = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let name: String = name.chars().filter(|c| !c.is_control()).collect();
    let mut name = name.trim().to_owned();
    // Most filesystems take at most 255 bytes in a name.
    while name.len() > 255 {
        name.pop();
    }
    (!name.is_empty() && name != "." && name != "..").then_some(name)
}

/// An HTML page as Markdown: its article, as Readability finds it, or the whole page if it finds none.
///
/// A page too large to parse in reasonable time is given as it came.
fn markdown(body: &[u8], url: &str) -> Text {
    let html = String::from_utf8_lossy(body);
    if html.len() > MAX_CONVERTED {
        return Text {
            title: None,
            text: html.into_owned(),
        };
    }
    let converter = htmd::HtmlToMarkdown::builder()
        .skip_tags(vec!["script", "style", "noscript", "template", "head"])
        .build();
    let article = dom_smoothie::Readability::new(html.as_ref(), Some(url), None)
        .or_else(|_| dom_smoothie::Readability::new(html.as_ref(), None, None))
        .and_then(|mut r| r.parse());
    let (title, converted) = match article {
        Ok(article) => {
            let title = Some(article.title.trim().to_owned()).filter(|t| !t.is_empty());
            (title, converter.convert(article.content.as_ref()))
        }
        Err(_) => (None, converter.convert(html.as_ref())),
    };
    let text = converted
        .map(|t| tidy(&t))
        .unwrap_or_else(|_| html.into_owned());
    Text { title, text }
}

/// JSON pretty-printed, so its lines can be paged and searched, or as it came if it doesn't parse, such as JSON Lines, or is too large to parse in reasonable memory.
fn pretty(body: &[u8]) -> Text {
    if body.len() > MAX_CONVERTED {
        let text = String::from_utf8_lossy(body).into_owned();
        return Text { title: None, text };
    }
    let text = serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|v| serde_json::to_string_pretty(&v).ok())
        .unwrap_or_else(|| String::from_utf8_lossy(body).into_owned());
    Text { title: None, text }
}

/// Markdown without trailing spaces or runs of blank lines.
fn tidy(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut blank = 0;
    for line in text.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            blank += 1;
            continue;
        }
        if !out.is_empty() {
            out.push_str(if blank > 0 { "\n\n" } else { "\n" });
        }
        blank = 0;
        out.push_str(line);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_forms_apart() {
        assert_eq!(Form::of("text/html; charset=utf-8", b""), Form::Html);
        assert_eq!(Form::of("application/vnd.api+json", b"{}"), Form::Json);
        assert_eq!(Form::of("image/svg+xml", b"<svg/>"), Form::Text);
        assert_eq!(Form::of("application/pdf", b"%PDF-"), Form::Binary);
        assert_eq!(Form::of("", b"plain words"), Form::Text);
        assert_eq!(
            Form::of("application/octet-stream", b"\0\x01"),
            Form::Binary
        );
    }

    #[test]
    fn converts_an_article_to_markdown() {
        let paragraph = "This is a paragraph of the article, long enough for Readability to take it as the article's content rather than as boilerplate. ";
        let html = format!(
            "<html><head><title>A page</title><script>alert(1)</script></head><body>\
             <nav><a href=\"/\">Home</a></nav>\
             <article><h1>A page</h1><p>{0}<a href=\"/next\">next</a></p><p>{0}</p><p>{0}</p></article>\
             </body></html>",
            paragraph.repeat(3)
        );
        let text = markdown(html.as_bytes(), "https://example.com/page");
        assert_eq!(text.title.as_deref(), Some("A page"));
        assert!(
            text.text.contains("[next](https://example.com/next)"),
            "{}",
            text.text
        );
        assert!(!text.text.contains("alert"), "{}", text.text);
    }

    #[test]
    fn converts_a_page_without_an_article_whole() {
        let text = markdown(b"<p>Just <b>this</b>.</p>", "https://example.com/");
        assert_eq!(text.text, "Just **this**.");
    }

    #[test]
    fn pretty_prints_json() {
        assert_eq!(pretty(br#"{"a":[1]}"#).text, "{\n  \"a\": [\n    1\n  ]\n}");
        assert_eq!(
            pretty(b"{\"a\":1}\n{\"a\":2}\n").text,
            "{\"a\":1}\n{\"a\":2}\n"
        );
    }

    #[test]
    fn names_downloads() {
        assert_eq!(
            disposition_file_name(r#"attachment; filename="a \"b\".txt""#).as_deref(),
            Some(r#"a "b".txt"#)
        );
        assert_eq!(
            disposition_file_name(
                "attachment; filename=plain.txt; filename*=UTF-8''%E2%82%AC%20rates.csv"
            )
            .as_deref(),
            Some("€ rates.csv")
        );
        assert_eq!(
            disposition_file_name(r#"attachment; filename="../../etc/passwd""#).as_deref(),
            Some("passwd")
        );
        assert_eq!(
            disposition_file_name(r#"attachment; filename="a;b=c.txt"; size=3"#).as_deref(),
            Some("a;b=c.txt")
        );
        assert_eq!(disposition_file_name("inline"), None);
        assert_eq!(disposition_file_name(r#"attachment; filename="..""#), None);
        let url = |u| url_file_name(&reqwest::Url::parse(u).unwrap());
        assert_eq!(
            url("https://example.com/files/a%20b.tar.gz?x=1").as_deref(),
            Some("a b.tar.gz")
        );
        assert_eq!(url("https://example.com/files/").as_deref(), Some("files"));
        assert_eq!(url("https://example.com/"), None);
    }

    #[test]
    fn tells_public_addresses_apart() {
        for ip in ["93.184.215.14", "2606:2800:21f:cb07:6820:80da:af6b:8b2c"] {
            assert!(is_public(ip.parse().unwrap()), "{ip}");
        }
        for ip in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "::1",
            "fe80::1",
            "fd00::1",
            "::ffff:127.0.0.1",
        ] {
            assert!(!is_public(ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn tidies_blank_lines() {
        assert_eq!(tidy("a  \n\n\n\nb\nc\n\n"), "a\n\nb\nc");
    }
}
