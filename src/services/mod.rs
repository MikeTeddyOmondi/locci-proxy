use pingora_core::services::listening::Service;

use crate::config::{ServerConfig, UnifiedConfig};
use crate::errors::{ProxyError, ProxyResult};

pub mod gateway;
pub mod lb;
pub mod middleware;

/// Bind the proxy listener: TLS when `server.tls` is set, plain TCP otherwise.
pub(crate) fn add_listener<A>(svc: &mut Service<A>, server: &ServerConfig) -> ProxyResult<()> {
    let addr = &server.bind_address;
    let Some(tls) = &server.tls else {
        svc.add_tcp(addr);
        return Ok(());
    };
    for (kind, path) in [("cert", &tls.cert_path), ("key", &tls.key_path)] {
        if !std::path::Path::new(path).is_file() {
            return Err(ProxyError::TlsFileMissing {
                kind,
                path: path.clone(),
            });
        }
    }
    svc.add_tls(addr, &tls.cert_path, &tls.key_path)
        .map_err(|e| ProxyError::TlsListener {
            addr: addr.clone(),
            reason: e.to_string(),
        })
}

pub(crate) fn next_request_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// Lightweight handle used by the control API.
pub struct ServiceManager {
    pub config: UnifiedConfig,
}

impl ServiceManager {
    pub fn new(config: UnifiedConfig) -> Self {
        Self { config }
    }
}
