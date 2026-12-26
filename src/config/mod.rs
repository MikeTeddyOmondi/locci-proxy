use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::time::Duration;

use crate::errors::{ProxyError, ProxyResult};

pub mod api;
pub mod cli;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnifiedConfig {
    pub mode: OperationMode,
    pub server: ServerConfig,
    pub logging: Option<LoggingConfig>,
    /// Upstream groups shared by both modes.
    pub upstreams: HashMap<String, UpstreamConfig>,
    /// Required when mode = load_balancer.
    pub load_balancer: Option<LoadBalancerConfig>,
    /// Required when mode = api_gateway.
    pub api_gateway: Option<ApiGatewayConfig>,
    pub control_api: ControlApiConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationMode {
    LoadBalancer,
    ApiGateway,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoggingConfig {
    /// Log level: trace | debug | info | warn | error
    /// Overridden by the RUST_LOG environment variable when set.
    pub level: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerConfig {
    pub bind_address: String,
    pub workers: Option<usize>,
    pub tls: Option<TlsConfig>,
    /// Seconds to wait for a TCP connection to an upstream server. Default: no timeout.
    pub upstream_connect_timeout_secs: Option<u64>,
    /// Seconds to wait for the upstream to send a response after the request is sent.
    /// Overridden per route by `RouteConfig.timeout_secs` in api_gateway mode.
    /// Default: no timeout.
    pub upstream_read_timeout_secs: Option<u64>,
    pub connection_pool: Option<ConnectionPoolConfig>,
}

/// Upstream connection pool settings, shared by both modes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectionPoolConfig {
    /// Idle keepalive connections kept per worker. Pingora default: 128.
    pub max_idle: Option<usize>,
    /// Seconds an idle pooled connection is kept before being closed. Default: no limit.
    pub idle_timeout_secs: Option<u64>,
    /// Takes precedence over `server.upstream_connect_timeout_secs` when set.
    pub connect_timeout_secs: Option<u64>,
}

impl UpstreamConfig {
    /// SNI name when the upstream uses TLS: `sni`, else the host of the first server.
    /// `None` for plain HTTP upstreams.
    pub fn tls_sni(&self) -> Option<String> {
        if !self.tls.unwrap_or(false) {
            return None;
        }
        let host = || {
            let s = self.servers.first()?;
            let host = s.rsplit_once(':').map_or(s.as_str(), |(h, _)| h);
            Some(
                host.trim_start_matches('[')
                    .trim_end_matches(']')
                    .to_owned(),
            )
        };
        self.sni.clone().filter(|s| !s.is_empty()).or_else(host)
    }
}

impl ServerConfig {
    pub fn connect_timeout(&self) -> Option<Duration> {
        self.connection_pool
            .as_ref()
            .and_then(|p| p.connect_timeout_secs)
            .or(self.upstream_connect_timeout_secs)
            .map(Duration::from_secs)
    }

    pub fn idle_timeout(&self) -> Option<Duration> {
        self.connection_pool
            .as_ref()
            .and_then(|p| p.idle_timeout_secs)
            .map(Duration::from_secs)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TlsConfig {
    pub cert_path: String,
    pub key_path: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UpstreamConfig {
    /// List of "host:port" strings. Pingora works at the TCP layer — no scheme prefix.
    pub servers: Vec<String>,
    pub strategy: String, // "round_robin" | "weighted" | "consistent"
    pub tls: Option<bool>,
    pub sni: Option<String>,
    pub health_check: Option<HealthCheckConfig>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HealthCheckConfig {
    pub interval_secs: u64,
    pub timeout_secs: u64,
    /// HTTP path for active health checks; omit for TCP-only checks.
    pub path: Option<String>,
}

/// Load-balancer mode config — only names which upstream group to balance across.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoadBalancerConfig {
    /// Name of the upstream group (defined in top-level `upstreams`) to distribute traffic across.
    pub upstream: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiGatewayConfig {
    pub routes: HashMap<String, RouteConfig>,
    pub middlewares: MiddlewareConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteConfig {
    pub path_pattern: String,
    pub methods: Vec<String>,
    /// Name of the upstream group (defined in top-level `upstreams`) to forward to.
    pub upstream: String,
    pub strip_prefix: Option<bool>,
    pub timeout_secs: Option<u64>,
    pub middlewares: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MiddlewareConfig {
    pub rate_limiting: Option<RateLimitConfig>,
    pub authentication: Option<AuthConfig>,
    pub cors: Option<CorsConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RateLimitConfig {
    pub requests_per_minute: u32,
    pub burst_size: Option<u32>,
    pub key_header: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthConfig {
    pub jwt_secret: Option<String>,
    pub excluded_paths: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CorsConfig {
    pub allowed_origins: Vec<String>,
    pub allowed_methods: Vec<String>,
    pub allowed_headers: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlApiConfig {
    pub enabled: bool,
    pub bind_address: String,
    pub api_key: Option<String>,
}

impl ControlApiConfig {
    /// The key, unless unset or empty.
    pub fn key(&self) -> Option<&str> {
        self.api_key.as_deref().filter(|k| !k.is_empty())
    }

    pub fn is_loopback(&self) -> bool {
        let host = self
            .bind_address
            .rsplit_once(':')
            .map_or(self.bind_address.as_str(), |(h, _)| h)
            .trim_start_matches('[')
            .trim_end_matches(']');
        host == "localhost"
            || host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    }
}

impl UnifiedConfig {
    /// Checks that need the whole config, after CLI overrides.
    pub fn validate(&self) -> ProxyResult<()> {
        let api = &self.control_api;
        if api.enabled && !api.is_loopback() && api.key().is_none() {
            return Err(ProxyError::InsecureControlApi {
                addr: api.bind_address.clone(),
            });
        }
        Ok(())
    }

    pub fn load_from_file(path: &str) -> ProxyResult<Self> {
        let content = std::fs::read_to_string(path).map_err(|e| ProxyError::ConfigFileRead {
            path: path.to_owned(),
            source: e,
        })?;
        let config: UnifiedConfig =
            serde_yaml::from_str(&content).map_err(|e| ProxyError::ConfigFileParse {
                path: path.to_owned(),
                source: e,
            })?;
        Ok(config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn up(servers: &[&str], tls: Option<bool>, sni: Option<&str>) -> UpstreamConfig {
        UpstreamConfig {
            servers: servers.iter().map(|s| s.to_string()).collect(),
            strategy: "round_robin".into(),
            tls,
            sni: sni.map(str::to_owned),
            health_check: None,
        }
    }

    #[test]
    fn control_api_needs_key_off_loopback() {
        let api = |bind: &str, key: Option<&str>| ControlApiConfig {
            enabled: true,
            bind_address: bind.into(),
            api_key: key.map(str::to_owned),
        };
        for bind in ["127.0.0.1:8485", "[::1]:8485", "localhost:8485"] {
            assert!(api(bind, None).is_loopback(), "{bind}");
        }
        for bind in [
            "0.0.0.0:8485",
            "10.0.0.5:8485",
            "[::]:8485",
            "proxy.internal:8485",
        ] {
            assert!(!api(bind, None).is_loopback(), "{bind}");
        }
        assert_eq!(api("0.0.0.0:1", Some("")).key(), None);
        assert_eq!(api("0.0.0.0:1", Some("k")).key(), Some("k"));
    }

    #[test]
    fn tls_sni_defaults_to_first_server_host() {
        assert_eq!(up(&["api.example.com:443"], None, None).tls_sni(), None);
        assert_eq!(
            up(&["api.example.com:443"], Some(false), Some("x")).tls_sni(),
            None
        );
        assert_eq!(
            up(&["api.example.com:443", "10.0.0.2:443"], Some(true), None)
                .tls_sni()
                .as_deref(),
            Some("api.example.com")
        );
        assert_eq!(
            up(&["10.0.0.1:443"], Some(true), Some("svc.internal"))
                .tls_sni()
                .as_deref(),
            Some("svc.internal")
        );
        assert_eq!(
            up(&["[::1]:443"], Some(true), Some(""))
                .tls_sni()
                .as_deref(),
            Some("::1")
        );
    }
}
