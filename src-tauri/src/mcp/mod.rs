//! Fork addition: a local MCP server inside the Skim process.
//!
//! An MCP client (Claude Code) talks to `http://127.0.0.1:<port>/mcp` with a
//! bearer token. Tools call the same `commands::*` the UI uses, so every
//! mutation goes through the offline op queue and the single DB writer.
//!
//! Settings (table `settings`):
//! - `mcp_enabled`  `"1"` (default) / `"0"`
//! - `mcp_port`     default [`DEFAULT_PORT`]
//! - `mcp_send_policy:<account_id>`  `drafts` | `confirm` (default) | `direct`
//!
//! The token lives in Windows Credential Manager (`Skim` / [`TOKEN_KEY`]).

pub mod attachments;
pub mod rules;
pub mod window;
mod tools;

use crate::db::queries::get_setting;
use crate::secrets;
use crate::state::AppState;
use axum::{
    extract::Request,
    http::{header, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use rmcp::transport::streamable_http_server::{
    session::local::LocalSessionManager, StreamableHttpServerConfig, StreamableHttpService,
};
use std::sync::Arc;
use tauri::{AppHandle, Manager};

pub const DEFAULT_PORT: u16 = 47811;
pub const TOKEN_KEY: &str = "mcp_token";

/// Start the server in the background if enabled. Never fails the app start:
/// a busy port or a missing credential store only logs.
pub fn start(app: &AppHandle) {
    let db = app.state::<AppState>().db.clone();
    if let Err(e) = rules::ensure_schema(&db) {
        tracing::warn!("rules: schema: {e}");
    }
    let setting = |key: &str| db.with(|c| get_setting(c, key)).ok().flatten();
    if setting("mcp_enabled").is_some_and(|v| v == "0") {
        tracing::info!("mcp: disabled");
        return;
    }
    let port = setting("mcp_port")
        .and_then(|v| v.parse::<u16>().ok())
        .unwrap_or(DEFAULT_PORT);
    let token = match ensure_token() {
        Ok(t) => Arc::new(t),
        Err(e) => {
            tracing::warn!("mcp: no token, server not started: {e}");
            return;
        }
    };

    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let handler_app = app.clone();
        let service = StreamableHttpService::new(
            move || Ok(tools::SkimMcp::new(handler_app.clone())),
            LocalSessionManager::default().into(),
            // Default allowed hosts are localhost/127.0.0.1/::1 (DNS-rebinding guard).
            StreamableHttpServerConfig::default(),
        );
        let router = axum::Router::new()
            .route_service("/mcp", service)
            .layer(middleware::from_fn(move |req, next| {
                let token = token.clone();
                async move { auth(token, req, next).await }
            }));
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
        match tokio::net::TcpListener::bind(addr).await {
            Ok(listener) => {
                tracing::info!("mcp: listening on http://{addr}/mcp");
                if let Err(e) = axum::serve(listener, router).await {
                    tracing::warn!("mcp: server stopped: {e}");
                }
            }
            Err(e) => tracing::warn!("mcp: cannot bind {addr}: {e}"),
        }
    });
}

/// The bearer token, created on first use (32 random bytes, hex).
pub fn ensure_token() -> crate::error::Result<String> {
    if let Some(t) = secrets::get(TOKEN_KEY)?.filter(|t| !t.is_empty()) {
        return Ok(t);
    }
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|e| crate::error::SkimError::other("mcp", e.to_string()))?;
    let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    secrets::set(TOKEN_KEY, &token)?;
    Ok(token)
}

async fn auth(token: Arc<String>, req: Request, next: Next) -> Response {
    let presented = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("");
    if constant_time_eq(presented.as_bytes(), token.as_bytes()) {
        next.run(req).await
    } else {
        (StatusCode::UNAUTHORIZED, "unauthorized").into_response()
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::constant_time_eq;

    #[test]
    fn token_compare() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"abcd"));
        assert!(!constant_time_eq(b"", b"a"));
    }
}
