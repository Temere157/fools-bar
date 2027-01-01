//! An MCP server standing in for a remote one, with an OAuth authorization server of its own when it needs one.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::{Form, Query, Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Json, Redirect, Response};
use axum::routing::{get, post};
use rmcp::ErrorData;
use rmcp::handler::server::ServerHandler;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ListToolsResult,
    PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool, ToolAnnotations,
};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use serde_json::json;

/// How the fake server wants to be authenticated to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Requires {
    None,
    /// `Authorization: Bearer secret`.
    Bearer,
    /// OAuth, with its own authorization server, which takes client id metadata documents if `cimd` and lets clients register themselves if `dcr`.
    OAuth {
        cimd: bool,
        dcr: bool,
    },
}

/// What the fake has seen, for tests to check.
#[derive(Default)]
pub struct Seen {
    /// The tools called, by name, with their arguments.
    pub calls: Vec<(String, serde_json::Value)>,
    /// The client ids codes were redeemed for.
    pub clients: Vec<String>,
    /// How many clients registered themselves.
    pub registrations: usize,
    /// The `Authorization` headers MCP requests came with.
    pub authorizations: Vec<Option<String>>,
}

pub struct FakeMcp {
    /// Where it serves MCP.
    pub url: String,
    pub base: String,
    pub seen: Arc<Mutex<Seen>>,
}

const TOKEN: &str = "token-1";

#[derive(Clone)]
struct Tools {
    seen: Arc<Mutex<Seen>>,
}

impl ServerHandler for Tools {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let schema = |properties: serde_json::Value| {
            let serde_json::Value::Object(map) =
                json!({ "type": "object", "properties": properties })
            else {
                unreachable!()
            };
            Arc::new(map)
        };
        Ok(ListToolsResult::with_all_items(vec![
            Tool::new(
                "echo",
                "Says the text back.",
                schema(json!({ "text": { "type": "string" } })),
            )
            .with_annotations(ToolAnnotations::new().read_only(true)),
            Tool::new("fail", "Always fails.", schema(json!({}))),
            Tool::new("files.write", "Writes a file.", schema(json!({}))),
        ]))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let arguments = serde_json::Value::Object(request.arguments.clone().unwrap_or_default());
        self.seen
            .lock()
            .unwrap()
            .calls
            .push((request.name.to_string(), arguments.clone()));
        let result = match request.name.as_ref() {
            "echo" => CallToolResult::success(vec![ContentBlock::text(
                arguments["text"].as_str().unwrap_or_default(),
            )]),
            "fail" => CallToolResult::error(vec![ContentBlock::text("it broke")]),
            _ => CallToolResult::success(vec![ContentBlock::text("written")]),
        };
        Ok(CallToolResponse::Complete(result))
    }
}

#[derive(Clone)]
struct Site {
    base: String,
    auth: Requires,
    seen: Arc<Mutex<Seen>>,
}

impl FakeMcp {
    pub async fn start(auth: Requires) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let base = format!("http://127.0.0.1:{port}");
        let seen = Arc::new(Mutex::new(Seen::default()));
        let tools = Tools { seen: seen.clone() };
        let service = StreamableHttpService::new(
            move || Ok(tools.clone()),
            Arc::new(LocalSessionManager::default()),
            StreamableHttpServerConfig::default(),
        );
        let site = Site {
            base: base.clone(),
            auth,
            seen: seen.clone(),
        };
        let mcp = Router::new()
            .nest_service("/mcp", service)
            .layer(axum::middleware::from_fn_with_state(site.clone(), guard));
        let router = Router::new()
            .route(
                "/.well-known/oauth-protected-resource",
                get(resource_metadata),
            )
            .route(
                "/.well-known/oauth-protected-resource/mcp",
                get(resource_metadata),
            )
            .route(
                "/.well-known/oauth-authorization-server",
                get(server_metadata),
            )
            .route("/register", post(register))
            .route("/authorize", get(authorize))
            .route("/token", post(token))
            .with_state(site)
            .merge(mcp);
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self {
            url: format!("{base}/mcp"),
            base,
            seen,
        }
    }

    pub fn seen(&self) -> std::sync::MutexGuard<'_, Seen> {
        self.seen.lock().unwrap()
    }
}

/// Lets MCP requests through only with the authorization the fake wants.
async fn guard(State(site): State<Site>, request: Request, next: Next) -> Response {
    let authorization = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    site.seen
        .lock()
        .unwrap()
        .authorizations
        .push(authorization.clone());
    let wanted = match site.auth {
        Requires::None => return next.run(request).await,
        Requires::Bearer => "Bearer secret".to_owned(),
        Requires::OAuth { .. } => format!("Bearer {TOKEN}"),
    };
    if authorization.as_deref() == Some(wanted.as_str()) {
        return next.run(request).await;
    }
    let challenge = format!(
        "Bearer resource_metadata=\"{}/.well-known/oauth-protected-resource/mcp\"",
        site.base
    );
    (
        StatusCode::UNAUTHORIZED,
        [(header::WWW_AUTHENTICATE, challenge)],
    )
        .into_response()
}

async fn resource_metadata(State(site): State<Site>) -> Response {
    if !matches!(site.auth, Requires::OAuth { .. }) {
        return StatusCode::NOT_FOUND.into_response();
    }
    Json(json!({
        "resource": format!("{}/mcp", site.base),
        "authorization_servers": [site.base],
    }))
    .into_response()
}

async fn server_metadata(State(site): State<Site>) -> Response {
    let Requires::OAuth { cimd, dcr } = site.auth else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut metadata = json!({
        "issuer": site.base,
        "authorization_endpoint": format!("{}/authorize", site.base),
        "token_endpoint": format!("{}/token", site.base),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none", "client_secret_post", "client_secret_basic"],
        "authorization_response_iss_parameter_supported": true,
        "client_id_metadata_document_supported": cimd,
        "scopes_supported": ["read"],
    });
    if dcr {
        metadata["registration_endpoint"] = json!(format!("{}/register", site.base));
    }
    Json(metadata).into_response()
}

async fn register(State(site): State<Site>, Json(request): Json<serde_json::Value>) -> Response {
    site.seen.lock().unwrap().registrations += 1;
    (
        StatusCode::CREATED,
        Json(json!({
            "client_id": "registered-client",
            "redirect_uris": request["redirect_uris"],
            "token_endpoint_auth_method": "none",
        })),
    )
        .into_response()
}

/// Signs the user in at once, sending them back with a code that names the client it was for.
async fn authorize(
    State(site): State<Site>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let redirect = &query["redirect_uri"];
    let mut url = url::Url::parse(redirect).unwrap();
    url.query_pairs_mut()
        .append_pair("code", &format!("code-for:{}", query["client_id"]))
        .append_pair("state", &query["state"])
        .append_pair("iss", &site.base);
    Redirect::to(url.as_str()).into_response()
}

async fn token(State(site): State<Site>, Form(form): Form<HashMap<String, String>>) -> Response {
    let client = match form.get("grant_type").map(String::as_str) {
        Some("authorization_code") => form["code"].strip_prefix("code-for:").unwrap().to_owned(),
        _ => form.get("client_id").cloned().unwrap_or_default(),
    };
    site.seen.lock().unwrap().clients.push(client);
    Json(json!({
        "access_token": TOKEN,
        "token_type": "Bearer",
        "expires_in": 3600,
        "refresh_token": "refresh-1",
        "scope": "read",
    }))
    .into_response()
}
