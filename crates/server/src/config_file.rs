//! The configuration file, which sets up the providers replies come from and chooses the default model.
//!
//! Agents are defined in files of their own, in the `agents` directory beside it.
//!
//! ```toml
//! [default]
//! provider = "llama"
//! model = "qwen3"
//!
//! [providers.llama]
//! kind = "openai"
//! url = "http://127.0.0.1:8080/v1"
//! # As many as llama-server's `--parallel`, so each session keeps its prompt cached in a slot of its own while it runs.
//! slots = 1
//! # Counts each reply's prompt exactly, and asks how large the context is, through llama-server's own endpoints; `llama-swap` if it's behind llama-swap.
//! counts = "llama-server"
//!
//! [providers.echo]
//! kind = "echo"
//! models = ["echo"]
//!
//! # Who agents' commits are by, and trailers they end with, `{agent}` being the agent's id and `{session}` its session's.
//! [commits]
//! name = "{agent}"
//! email = "{agent}@{session}.fools-bar.invalid"
//! trailers = ["Fools-Bar-Session: {session}"]
//!
//! # How agents' fetches from the web are limited.
//! [fetch]
//! # How old, in seconds, a cached download can be before it's fetched again.
//! max_age_secs = 86400
//! # The largest body fetched, in bytes.
//! max_bytes = 67108864
//! timeout_secs = 60
//! user_agent = "fools-bar"
//!
//! # The MCP servers agents can use tools from, each named as templates name it.
//! [mcp]
//! # Where the user's browser reaches the server, which servers using OAuth send it back to once signed in.
//! public_url = "https://fools-bar.example.com"
//!
//! [mcp.servers.docs]
//! url = "https://mcp.example.com/mcp"
//!
//! # Headers sent with every request, each a value, or read from a file or a systemd credential with an optional prefix.
//! [mcp.servers.github]
//! url = "https://api.githubcopilot.com/mcp/"
//! headers = { Authorization = { credential = "github-token", prefix = "Bearer " } }
//!
//! # Signed in to with OAuth, registering the client as the authorization server allows: a client registered by hand if `client_id` is given, else a client id metadata document at `metadata_url` if the server takes them, else registering itself.
//! [mcp.servers.linear]
//! url = "https://mcp.linear.app/mcp"
//! # The metadata document is hosted by the user, from the template in docs/mcp-client.json.
//! oauth = { metadata_url = "https://example.github.io/fools-bar-client/client.json" }
//! ```
//!
//! Without a file the server runs just the echo provider, as `echo`, and its default is that provider's `echo` model.
//! Unknown keys are refused, so a misspelt one stops the server instead of being ignored.

use std::collections::BTreeMap;
use std::path::PathBuf;

use anyhow::Context;

use fools_bar_server::{Commits, FetchConfig, McpAuth, McpConfig, McpOAuth, McpServer};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigFile {
    /// The model agents reply with when their template doesn't choose one.
    pub default: DefaultModel,
    /// The providers, by the names `default` refers to them by.
    pub providers: BTreeMap<String, ProviderConfig>,
    /// Who agents' commits are by, and the trailers they end with; each has a default.
    #[serde(default)]
    pub commits: Commits,
    /// How agents' fetches from the web are limited; each has a default.
    #[serde(default)]
    pub fetch: FetchConfig,
    /// The MCP servers agents can use tools from.
    #[serde(default)]
    pub mcp: McpFile,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpFile {
    /// The address the user's browser reaches the server at, which the redirect back from signing in to a server with OAuth is made from.
    pub public_url: Option<String>,
    /// The servers, by the names templates name them by.
    #[serde(default)]
    pub servers: BTreeMap<String, McpServerFile>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpServerFile {
    /// Its Streamable HTTP endpoint.
    pub url: String,
    /// Headers sent with every request, such as a bearer token.
    #[serde(default)]
    pub headers: BTreeMap<String, Secret>,
    /// Signing in with OAuth, rather than sending headers.
    pub oauth: Option<OAuthFile>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OAuthFile {
    /// The id of a client registered by hand with the authorization server.
    pub client_id: Option<String>,
    /// Its secret, if it has one.
    pub client_secret: Option<Secret>,
    /// The URL of a client id metadata document, hosted where the authorization server can fetch it.
    pub metadata_url: Option<String>,
    /// The scopes to ask for, or those the server suggests if left out.
    #[serde(default)]
    pub scopes: Vec<String>,
}

/// A value that may be secret: given as it is, or read from a file or a systemd credential, with `prefix` before what's read, such as `Bearer `.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum Secret {
    Value(String),
    File(SecretFile),
    Credential(SecretCredential),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecretFile {
    pub file: PathBuf,
    #[serde(default)]
    pub prefix: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecretCredential {
    /// The name of a credential the unit passes with `LoadCredential=`.
    pub credential: String,
    #[serde(default)]
    pub prefix: String,
}

impl Secret {
    /// The value, read from where it's kept, without the whitespace a file ends with.
    pub fn read(&self) -> anyhow::Result<String> {
        let (path, prefix) = match self {
            Secret::Value(value) => return Ok(value.clone()),
            Secret::File(file) => (file.file.clone(), &file.prefix),
            Secret::Credential(credential) => {
                let dir = std::env::var_os("CREDENTIALS_DIRECTORY").with_context(|| {
                    format!(
                        "credential {} needs CREDENTIALS_DIRECTORY, which systemd sets for a unit with LoadCredential=",
                        credential.credential
                    )
                })?;
                (
                    std::path::Path::new(&dir).join(&credential.credential),
                    &credential.prefix,
                )
            }
        };
        let value = std::fs::read_to_string(&path)
            .with_context(|| format!("reading {}", path.display()))?;
        Ok(format!("{prefix}{}", value.trim()))
    }
}

impl McpServerFile {
    /// How the server is authenticated to, with its secrets read.
    fn auth(&self) -> anyhow::Result<McpAuth> {
        Ok(match (self.headers.is_empty(), &self.oauth) {
            (true, None) => McpAuth::None,
            (false, None) => McpAuth::Headers(
                self.headers
                    .iter()
                    .map(|(header, value)| {
                        let value = value.read().with_context(|| format!("header {header}"))?;
                        Ok((header.clone(), value))
                    })
                    .collect::<anyhow::Result<_>>()?,
            ),
            (true, Some(oauth)) => McpAuth::OAuth(McpOAuth {
                client_id: oauth.client_id.clone(),
                client_secret: oauth
                    .client_secret
                    .as_ref()
                    .map(Secret::read)
                    .transpose()
                    .context("its client_secret")?,
                metadata_url: oauth.metadata_url.clone(),
                scopes: oauth.scopes.clone(),
            }),
            (false, Some(_)) => anyhow::bail!("it can't have both headers and oauth"),
        })
    }
}

impl McpFile {
    /// The servers as the server takes them, with their secrets read.
    pub fn resolve(self) -> anyhow::Result<McpConfig> {
        let servers = self
            .servers
            .into_iter()
            .map(|(name, server)| {
                let auth = server
                    .auth()
                    .with_context(|| format!("in MCP server {name}"))?;
                Ok(McpServer {
                    name,
                    url: server.url,
                    auth,
                })
            })
            .collect::<anyhow::Result<_>>()?;
        Ok(McpConfig {
            public_url: self.public_url,
            servers,
        })
    }
}

impl Default for ConfigFile {
    fn default() -> Self {
        Self {
            default: DefaultModel {
                provider: "echo".to_owned(),
                model: "echo".to_owned(),
            },
            providers: [(
                "echo".to_owned(),
                ProviderConfig::Echo(EchoConfig::default()),
            )]
            .into(),
            commits: Commits::default(),
            fetch: FetchConfig::default(),
            mcp: McpFile::default(),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DefaultModel {
    pub provider: String,
    pub model: String,
}

/// A provider's table, its `kind` naming what it is and the other keys its settings.
#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum ProviderConfig {
    /// Replies with the user's message, word by word, standing in for a model.
    Echo(EchoConfig),
    /// A model served over the OpenAI-compatible chat completions API, such as llama.cpp's `llama-server`.
    Openai(OpenAiConfig),
}

impl Default for ProviderConfig {
    fn default() -> Self {
        Self::Echo(EchoConfig::default())
    }
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EchoConfig {
    /// The models it answers as, all alike; any name is taken if this is left out.
    pub models: Option<Vec<String>>,
    /// How long it waits before replying, in milliseconds.
    pub delay_ms: u64,
    /// How long it waits before each word, in milliseconds.
    pub word_delay_ms: u64,
    /// Whether it continues cut-off replies in place, or starts them over.
    pub continues: bool,
    /// Whether it reasons before replying, like a reasoning model.
    pub reasons: bool,
    /// How many replies it generates at once, standing in for a server with few slots; without it, every session's request is answered as it comes.
    pub slots: Option<usize>,
    /// How long, in seconds, a running session keeps its slot while another waits for one, before giving it up at the next chance, between replies or while a tool runs; 300 if left out.
    pub share_after_secs: Option<u64>,
    /// How many tokens it pretends its models' context holds, so clients can be tried showing how much of it replies fill.
    pub context: Option<u64>,
}

impl Default for EchoConfig {
    fn default() -> Self {
        Self {
            models: None,
            delay_ms: 1000,
            word_delay_ms: 200,
            continues: true,
            reasons: false,
            slots: None,
            share_after_secs: None,
            context: None,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenAiConfig {
    /// The base URL of the API, under which `chat/completions` is found; by default a local `llama-server`'s.
    #[serde(default = "default_url")]
    pub url: String,
    /// The models to offer, of those the server lists; all of them if this is left out.
    pub models: Option<Vec<String>>,
    /// Whether the server continues a conversation ending with the assistant's message, so cut-off replies are carried on in place rather than started over.
    ///
    /// llama.cpp does, except when serving a reasoning model with thinking on.
    #[serde(default = "yes")]
    pub prefill: bool,
    /// A file holding the API key, sent as a bearer token.
    ///
    /// Without it, the key is read from the systemd credential named for the provider, `<name>-api-key`, if the unit passes one with `LoadCredential=`, and otherwise none is sent.
    pub api_key_file: Option<PathBuf>,
    /// How many replies it generates at once; without it, every session's request is sent as it comes.
    ///
    /// For `llama-server`, its number of slots, `--parallel`: a session keeps a slot while it runs, through its tool calls, so its prompt stays cached rather than being evicted by another session's.
    pub slots: Option<usize>,
    /// How long, in seconds, a running session keeps its slot while another waits for one, before giving it up at the next chance, between replies or while a tool runs; 300 if left out.
    pub share_after_secs: Option<u64>,
    /// How many tokens its models' context holds, so clients can show how much of it each reply fills.
    ///
    /// For `llama-server`, the context each of its slots gets, which its `/slots` endpoint gives as `n_ctx`; with `counts` set, it's asked for it instead.
    pub context: Option<u64>,
    /// The `llama-server` to count prompts' tokens with exactly, after each reply while its model is still loaded, which also says how large its context is.
    ///
    /// `llama-server` is the server itself, behind `url`, and `llama-swap` a `llama-server` behind `llama-swap`, reached under `upstream/<model>/`.
    pub counts: Option<Counts>,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Counts {
    LlamaServer,
    LlamaSwap,
}

impl From<Counts> for fools_bar_server::Native {
    fn from(counts: Counts) -> Self {
        match counts {
            Counts::LlamaServer => Self::LlamaServer,
            Counts::LlamaSwap => Self::LlamaSwap,
        }
    }
}

fn default_url() -> String {
    "http://127.0.0.1:8080/v1".to_owned()
}

fn yes() -> bool {
    true
}
