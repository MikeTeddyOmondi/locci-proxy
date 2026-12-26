use arc_swap::ArcSwap;
use async_trait::async_trait;
use pingora_core::prelude::*;
use pingora_core::server::Server;
use pingora_http::{RequestHeader, ResponseHeader};
use pingora_proxy::{ProxyHttp, Session, http_proxy_service};
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use crate::config::{RouteConfig, UnifiedConfig};
use crate::errors::{ProxyError, ProxyResult};
use crate::metrics;
use crate::services::Pool;
use crate::services::lb::build_lb;
use crate::services::middleware::{Kind, Middlewares, cors_origin};

/// Everything a request needs, rebuilt and swapped as a whole on reload.
pub struct GatewayState {
    // (match_regex, strip_prefix_regex, route)
    // strip_prefix_regex is pre-compiled at startup when strip_prefix: true,
    // eliminating the runtime unwrap() on the hot path.
    routes: Vec<(regex::Regex, Option<regex::Regex>, RouteConfig)>,
    // Each upstream group has its own LoadBalancer — round-robin with health
    // check support, identical to lb mode.
    upstreams: HashMap<String, Pool>,
    /// Global connect timeout applied to every upstream peer.
    connect_timeout: Option<Duration>,
    idle_timeout: Option<Duration>,
    /// Global read timeout fallback — overridden per route by RouteConfig.timeout_secs.
    read_timeout: Option<Duration>,
    middlewares: Middlewares,
}

pub struct GatewayProxy {
    state: Arc<ArcSwap<GatewayState>>,
}

/// Per-request context for the gateway proxy.
pub struct GatewayCtx {
    pub start: Instant,
    /// Upstream group name resolved during upstream_peer — used in logging.
    pub upstream: String,
    pub request_id: String,
    pub server: String,
    /// Set by the cors middleware; added to the response in response_filter.
    pub cors_origin: Option<String>,
    /// Snapshot taken when the request starts, so a reload never changes it mid-request.
    pub state: Arc<GatewayState>,
}

impl GatewayState {
    pub fn new(config: &UnifiedConfig, upstreams: HashMap<String, Pool>) -> ProxyResult<Self> {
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
            middlewares: Middlewares::from_config(gw_cfg)?,
            routes,
            upstreams,
            connect_timeout: config.server.connect_timeout(),
            idle_timeout: config.server.idle_timeout(),
            read_timeout: config
                .server
                .upstream_read_timeout_secs
                .map(Duration::from_secs),
        })
    }

    pub fn upstreams(&self) -> &HashMap<String, Pool> {
        &self.upstreams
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
            cors_origin: None,
            state: self.state.load_full(),
        }
    }

    /// Runs the matched route's middlewares in order. Returns true when a response
    /// (429, 401 or a 204 preflight) has already been sent.
    async fn request_filter(&self, session: &mut Session, ctx: &mut Self::CTX) -> Result<bool> {
        let st = ctx.state.clone();
        let path = session.req_header().uri.path().to_owned();
        let Some((_, _, route)) = st.match_route(&path) else {
            return Ok(false); // upstream_peer answers 404
        };
        let header = |s: &Session, name: &str| {
            s.req_header()
                .headers
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
        };
        for name in &route.middlewares {
            match Kind::parse(name) {
                Some(Kind::RateLimit) => {
                    let Some(rl) = &st.middlewares.rate_limit else {
                        continue;
                    };
                    let key = rl
                        .key_header
                        .as_deref()
                        .and_then(|h| header(session, h))
                        .or_else(|| {
                            session
                                .client_addr()
                                .and_then(|a| a.as_inet())
                                .map(|a| a.ip().to_string())
                        })
                        .unwrap_or_default();
                    if !rl.allow(&key) {
                        metrics::record_error("gateway", "rate_limited");
                        session.respond_error(429).await?;
                        return Ok(true);
                    }
                }
                Some(Kind::Auth) => {
                    // Fail closed: a missing auth config rejects (startup validation should prevent it).
                    let allowed = st.middlewares.auth.as_ref().is_some_and(|a| {
                        a.allows(&path, header(session, "authorization").as_deref())
                    });
                    if !allowed {
                        metrics::record_error("gateway", "unauthorized");
                        session.respond_error(401).await?;
                        return Ok(true);
                    }
                }
                Some(Kind::Cors) => {
                    let Some(cors) = &st.middlewares.cors else {
                        continue;
                    };
                    ctx.cors_origin = cors_origin(cors, header(session, "origin").as_deref());
                    let preflight = session.req_header().method == http::Method::OPTIONS
                        && session
                            .req_header()
                            .headers
                            .contains_key("access-control-request-method");
                    if preflight {
                        let mut resp = ResponseHeader::build(204, Some(4))?;
                        if let Some(origin) = &ctx.cors_origin {
                            resp.insert_header("access-control-allow-origin", origin.as_str())?;
                            resp.insert_header(
                                "access-control-allow-methods",
                                cors.allowed_methods.join(", "),
                            )?;
                            resp.insert_header(
                                "access-control-allow-headers",
                                cors.allowed_headers.join(", "),
                            )?;
                            resp.insert_header("vary", "Origin")?;
                        }
                        session.write_response_header(Box::new(resp), true).await?;
                        return Ok(true);
                    }
                }
                None => {} // rejected at startup
            }
        }
        Ok(false)
    }

    async fn response_filter(
        &self,
        _session: &mut Session,
        upstream_response: &mut ResponseHeader,
        ctx: &mut Self::CTX,
    ) -> Result<()> {
        if let Some(origin) = &ctx.cors_origin {
            upstream_response.insert_header("access-control-allow-origin", origin.as_str())?;
            upstream_response.append_header("vary", "Origin")?;
        }
        Ok(())
    }

    async fn upstream_peer(
        &self,
        session: &mut Session,
        ctx: &mut Self::CTX,
    ) -> Result<Box<HttpPeer>> {
        let st = ctx.state.clone();
        let path = session.req_header().uri.path().to_owned();

        let (_, _, route) = st.match_route(&path).ok_or_else(|| {
            Error::explain(
                HTTPStatus(404),
                ProxyError::NoMatchingRoute { path: path.clone() }.to_string(),
            )
        })?;

        let lb = st.upstreams.get(&route.upstream).ok_or_else(|| {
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
        peer.options.connection_timeout = st.connect_timeout;
        peer.options.idle_timeout = st.idle_timeout;
        // Per-route timeout_secs overrides the global read timeout fallback.
        peer.options.read_timeout = route
            .timeout_secs
            .map(Duration::from_secs)
            .or(st.read_timeout);
        Ok(Box::new(peer))
    }

    async fn upstream_request_filter(
        &self,
        session: &mut Session,
        upstream_request: &mut RequestHeader,
        ctx: &mut Self::CTX,
    ) -> Result<()> {
        let st = ctx.state.clone();
        upstream_request
            .insert_header("x-request-id", ctx.request_id.as_str())
            .or_err(InternalError, "insert x-request-id")?;

        // Proxy clients send absolute-form URIs ("GET http://host/path HTTP/1.1").
        // Upstreams expect origin form ("GET /path HTTP/1.1"). Always normalise,
        // and additionally strip the route prefix when strip_prefix: true.
        let path = session.req_header().uri.path().to_owned();

        let new_path = if let Some((_, Some(strip_re), _)) = st.match_route(&path) {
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

pub fn add_gateway_service(
    server: &mut Server,
    config: &UnifiedConfig,
) -> ProxyResult<Arc<ArcSwap<GatewayState>>> {
    let gw_cfg = config
        .api_gateway
        .as_ref()
        .ok_or_else(|| ProxyError::MissingConfigSection {
            mode: format!("{:?}", config.mode),
            section: "api_gateway",
        })?;

    // Build one LoadBalancer per unique upstream referenced across all routes.
    // Each gets its own background health-check task registered with the server.
    let mut upstreams: HashMap<String, Pool> = HashMap::new();
    for route in gw_cfg.routes.values() {
        if upstreams.contains_key(&route.upstream) {
            continue;
        }
        let lb_arc = build_lb(server, config, &route.upstream)?;
        upstreams.insert(route.upstream.clone(), lb_arc);
    }

    let state = Arc::new(ArcSwap::from_pointee(GatewayState::new(config, upstreams)?));
    let proxy = GatewayProxy {
        state: state.clone(),
    };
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
    Ok(state)
}
