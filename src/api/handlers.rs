use axum::{
    Router,
    extract::{Request, State},
    http::StatusCode,
    middleware::{self, Next},
    response::{IntoResponse, Json, Response},
    routing::get,
};
use serde_json::{Value, json};
use std::sync::Arc;

use crate::{
    config::{ControlApiConfig, OperationMode},
    errors::{ProxyError, ProxyResult},
    metrics,
    services::ServiceManager,
};

/// Read-only by design: proxy state comes only from the yaml config (reload with SIGHUP).
/// Binds the control API listener. Call inside a tokio runtime, at startup, so a busy
/// port stops the process instead of failing silently later.
pub fn bind(cfg: &ControlApiConfig) -> ProxyResult<tokio::net::TcpListener> {
    let err = |source| ProxyError::ControlApiBind {
        addr: cfg.bind_address.clone(),
        source,
    };
    let listener = std::net::TcpListener::bind(&cfg.bind_address).map_err(err)?;
    listener.set_nonblocking(true).map_err(err)?;
    tokio::net::TcpListener::from_std(listener).map_err(err)
}

pub async fn start_control_api(manager: Arc<ServiceManager>, listener: tokio::net::TcpListener) {
    let app = Router::new()
        .route("/api/v1/status", get(get_status))
        .route("/api/v1/config", get(get_config))
        .route("/api/v1/metrics", get(get_metrics))
        // Auth middleware uses the same Arc<ServiceManager> state as the route handlers
        // so it can read control_api.api_key without a separate state type.
        .layer(middleware::from_fn_with_state(
            manager.clone(),
            auth_middleware,
        ))
        .with_state(manager);

    if let Ok(addr) = listener.local_addr() {
        tracing::info!("Control API listening on {addr}");
    }
    if let Err(e) = axum::serve(listener, app).await {
        tracing::error!("control API stopped: {e}");
    }
}

/// Bearer token middleware. Passes through when `control_api.api_key` is `None`.
/// Returns `401 Unauthorized` when the header is missing or the token does not match.
async fn auth_middleware(
    State(mgr): State<Arc<ServiceManager>>,
    request: Request,
    next: Next,
) -> Response {
    if let Some(key) = mgr.config().control_api.key() {
        let token = request
            .headers()
            .get("Authorization")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "));

        if !token.is_some_and(|t| constant_time_eq(t.as_bytes(), key.as_bytes())) {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "error": "unauthorized" })),
            )
                .into_response();
        }
    }
    next.run(request).await
}

/// Compares without an early exit, so response time does not reveal how much of a guess matched.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

async fn get_status(State(mgr): State<Arc<ServiceManager>>) -> Json<Value> {
    let config = mgr.config();
    Json(json!({
        "status": "running",
        "mode": format!("{:?}", config.mode),
        "lb_enabled":      matches!(config.mode, OperationMode::LoadBalancer),
        "gateway_enabled": matches!(config.mode, OperationMode::ApiGateway),
    }))
}

/// Returns the full config with sensitive fields redacted.
async fn get_config(State(mgr): State<Arc<ServiceManager>>) -> Json<Value> {
    let mut cfg = json!(&*mgr.config());
    redact_sensitive(&mut cfg);
    Json(cfg)
}

/// Replace known sensitive leaf values with `"[redacted]"` in-place.
fn redact_sensitive(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (key, val) in map.iter_mut() {
                if matches!(key.as_str(), "api_key" | "jwt_secret") && val.is_string() {
                    *val = json!("[redacted]");
                } else {
                    redact_sensitive(val);
                }
            }
        }
        Value::Array(arr) => arr.iter_mut().for_each(redact_sensitive),
        _ => {}
    }
}

async fn get_metrics(State(mgr): State<Arc<ServiceManager>>) -> axum::response::Response {
    let body = metrics::render_metrics_with_health(mgr.upstream_health());
    axum::response::Response::builder()
        .status(StatusCode::OK)
        .header("Content-Type", "text/plain; version=0.0.4; charset=utf-8")
        .body(axum::body::Body::from(body))
        .unwrap()
}

#[cfg(test)]
mod tests {
    use super::constant_time_eq;

    #[test]
    fn constant_time_eq_matches_only_equal() {
        assert!(constant_time_eq(b"secret", b"secret"));
        assert!(!constant_time_eq(b"secret", b"secreT"));
        assert!(!constant_time_eq(b"secret", b"secret2"));
        assert!(!constant_time_eq(b"", b"x"));
    }
}
