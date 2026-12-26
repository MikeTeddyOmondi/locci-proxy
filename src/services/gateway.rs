use async_trait::async_trait;
use pingora_core::prelude::*;
use pingora_core::server::Server;
use pingora_http::RequestHeader;
use pingora_load_balancing::{LoadBalancer, selection::RoundRobin};
use pingora_proxy::{ProxyHttp, Session, http_proxy_service};
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use crate::config::{RouteConfig, UnifiedConfig};
use crate::errors::{ProxyError, ProxyResult};
use crate::metrics;
use crate::services::lb::build_lb;

pub struct GatewayProxy {
    // (match_regex, strip_prefix_regex, route)
    // strip_prefix_regex is pre-compiled at startup when strip_prefix: true,
    // eliminating the runtime unwrap() on the hot path.
    routes: Vec<(regex::Regex, Option<regex::Regex>, RouteConfig)>,
    // Each upstream group has its own LoadBalancer — round-robin with health
    // check support, identical to lb mode.
    upstreams: Arc<HashMap<String, Arc<LoadBalancer<RoundRobin>>>>,
    /// Global connect timeout applied to every upstream peer.
    connect_timeout: Option<Duration>,
    /// Global read timeout fallback — overridden per route by RouteConfig.timeout_secs.
    read_timeout: Option<Duration>,
}

/// Per-request context for the gateway proxy.
pub struct GatewayCtx {
    pub start: Instant,
    /// Upstream group name resolved during upstream_peer — used in logging.
    pub upstream: String,
    pub request_id: String,
    pub server: String,
}

impl GatewayProxy {
    fn new(
        config: &UnifiedConfig,
        upstreams: HashMap<String, Arc<LoadBalancer<RoundRobin>>>,
    ) -> ProxyResult<Self> {
        let gw_cfg =
            config
                .api_gateway
                .as_ref()
                .ok_or_else(|| ProxyError::MissingConfigSection {
                    mode: format!("{:?}", config.mode),
                    section: "api_gateway",
                })?;

        let mut routes = Vec::new();
        for route in gw_cfg.routes.values() {
            let match_re =
                regex::Regex::new(&route.path_pattern).map_err(|e| ProxyError::InvalidRegex {
                    pattern: route.path_pattern.clone(),
                    source: e,
                })?;

            // Pre-compile the strip-prefix regex so the hot path never calls
            // Regex::new at request time.
            let strip_re = if route.strip_prefix.unwrap_or(false) {
                let re = regex::Regex::new(&route.path_pattern).map_err(|e| {
                    ProxyError::InvalidRegex {
                        pattern: route.path_pattern.clone(),
                        source: e,
                    }
                })?;
                Some(re)
            } else {
                None
            };

            // Validate that the route's upstream exists in the map at startup,
            // not at request time.
            if !upstreams.contains_key(&route.upstream) {
                return Err(ProxyError::UpstreamNotFound {
                    name: route.upstream.clone(),
                });
            }

            routes.push((match_re, strip_re, route.clone()));
        }

        // Sort longest pattern first so specific routes always beat catch-alls (e.g. ^/).
        routes.sort_by_key(|(b, _, _)| std::cmp::Reverse(b.as_str().len()));

        Ok(Self {
            routes,
            upstreams: Arc::new(upstreams),
            connect_timeout: config
                .server
                .upstream_connect_timeout_secs
                .map(Duration::from_secs),
            read_timeout: config
                .server
                .upstream_read_timeout_secs
                .map(Duration::from_secs),
        })
    }

    fn match_route(
        &self,
        path: &str,
    ) -> Option<&(regex::Regex, Option<regex::Regex>, RouteConfig)> {
        self.routes.iter().find(|(re, _, _)| re.is_match(path))
    }
}

#[async_trait]
impl ProxyHttp for GatewayProxy {
    type CTX = GatewayCtx;
    fn new_ctx(&self) -> Self::CTX {
        GatewayCtx {
            start: Instant::now(),
            upstream: String::new(),
            request_id: super::next_request_id(),
            server: String::new(),
        }
    }

    async fn upstream_peer(
        &self,
        session: &mut Session,
        ctx: &mut Self::CTX,
    ) -> Result<Box<HttpPeer>> {
        let path = session.req_header().uri.path().to_owned();

        let (_, _, route) = self.match_route(&path).ok_or_else(|| {
            Error::explain(
                HTTPStatus(404),
                ProxyError::NoMatchingRoute { path: path.clone() }.to_string(),
            )
        })?;

        let lb = self.upstreams.get(&route.upstream).ok_or_else(|| {
            Error::explain(
                InternalError,
                ProxyError::UpstreamNotFound {
                    name: route.upstream.clone(),
                }
                .to_string(),
            )
        })?;

        // Use the request path as selection key — for RoundRobin the key is
        // ignored, but it prepares for future consistent-hash support.
        let backend = lb.select(path.as_bytes(), 256).ok_or_else(|| {
            Error::explain(
                InternalError,
                ProxyError::NoHealthyPeers {
                    name: route.upstream.clone(),
                }
                .to_string(),
            )
        })?;

        // Store upstream name in ctx so logging() can label metrics correctly.
        ctx.upstream.clone_from(&route.upstream);
        ctx.server = backend.addr.to_string();

        let mut peer = HttpPeer::new(backend, false, String::new());
        peer.options.connection_timeout = self.connect_timeout;
        // Per-route timeout_secs overrides the global read timeout fallback.
        peer.options.read_timeout = route
            .timeout_secs
            .map(Duration::from_secs)
            .or(self.read_timeout);
        Ok(Box::new(peer))
    }

    async fn upstream_request_filter(
        &self,
        session: &mut Session,
        upstream_request: &mut RequestHeader,
        ctx: &mut Self::CTX,
    ) -> Result<()> {
        upstream_request
            .insert_header("x-request-id", ctx.request_id.as_str())
            .or_err(InternalError, "insert x-request-id")?;

        // Proxy clients send absolute-form URIs ("GET http://host/path HTTP/1.1").
        // Upstreams expect origin form ("GET /path HTTP/1.1"). Always normalise,
        // and additionally strip the route prefix when strip_prefix: true.
        let path = session.req_header().uri.path().to_owned();

        let new_path = if let Some((_, Some(strip_re), _)) = self.match_route(&path) {
            let stripped = strip_re.replace(&path, "").to_string();
            if stripped.is_empty() {
                "/".to_owned()
            } else {
                stripped
            }
        } else {
            path
        };

        let uri = new_path.parse().map_err(|_| {
            Error::explain(
                InternalError,
                ProxyError::InvalidUri {
                    uri: new_path.clone(),
                }
                .to_string(),
            )
        })?;
        upstream_request.set_uri(uri);
        Ok(())
    }

    async fn logging(&self, session: &mut Session, e: Option<&Error>, ctx: &mut Self::CTX) {
        let duration = ctx.start.elapsed();
        let upstream = if ctx.upstream.is_empty() {
            "unknown"
        } else {
            &ctx.upstream
        };
        let method = session.req_header().method.as_str().to_owned();
        let path = session.req_header().uri.path().to_owned();
        let status = session
            .response_written()
            .map(|r| r.status.as_u16())
            .unwrap_or(0);

        if let Some(err) = e {
            tracing::warn!(
                request_id = %ctx.request_id,
                path = %path,
                method = %method,
                upstream = %upstream,
                server = %ctx.server,
                error_type = err.etype().as_str(),
                "upstream error"
            );
            metrics::record_error("gateway", "upstream_error");
        } else {
            tracing::info!(
                request_id = %ctx.request_id,
                path = %path,
                method = %method,
                upstream = %upstream,
                server = %ctx.server,
                status = status,
                duration_ms = duration.as_millis(),
                "request"
            );
            metrics::record_request(
                "gateway",
                upstream,
                &status.to_string(),
                duration.as_secs_f64(),
            );
        }
    }
}

pub fn add_gateway_service(server: &mut Server, config: &UnifiedConfig) -> ProxyResult<()> {
    let gw_cfg = config
        .api_gateway
        .as_ref()
        .ok_or_else(|| ProxyError::MissingConfigSection {
            mode: format!("{:?}", config.mode),
            section: "api_gateway",
        })?;

    // Build one LoadBalancer per unique upstream referenced across all routes.
    // Each gets its own background health-check task registered with the server.
    let mut upstreams: HashMap<String, Arc<LoadBalancer<RoundRobin>>> = HashMap::new();
    for route in gw_cfg.routes.values() {
        if upstreams.contains_key(&route.upstream) {
            continue;
        }
        let lb_arc = build_lb(server, config, &route.upstream)?;
        upstreams.insert(route.upstream.clone(), lb_arc);
    }

    let proxy = GatewayProxy::new(config, upstreams)?;
    let addr = &config.server.bind_address;
    let mut svc = http_proxy_service(&server.configuration, proxy);
    super::add_listener(&mut svc, &config.server)?;
    server.add_service(svc);
    let scheme = if config.server.tls.is_some() {
        "https"
    } else {
        "http"
    };
    tracing::info!("API gateway listening on {scheme}://{addr}");
    Ok(())
}
