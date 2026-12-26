use async_trait::async_trait;
use pingora_core::prelude::*;
use pingora_core::server::Server;
use pingora_core::services::background::background_service;
use pingora_load_balancing::{
    LoadBalancer,
    health_check::{HttpHealthCheck, TcpHealthCheck},
    selection::RoundRobin,
};
use pingora_proxy::{ProxyHttp, Session, http_proxy_service};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use crate::config::UnifiedConfig;
use crate::errors::{ProxyError, ProxyResult};
use crate::metrics;

use arc_swap::ArcSwap;
#[allow(unused_imports)]
use http;
use pingora_http::RequestHeader;

use crate::services::Pool;

/// Everything a request needs, rebuilt and swapped as a whole on reload.
pub struct LbState {
    pub lb: Pool,
    pub upstream_name: String,
    /// SNI when the upstream uses TLS (also sent as Host); `None` means plain HTTP.
    sni: Option<String>,
    connect_timeout: Option<Duration>,
    idle_timeout: Option<Duration>,
    read_timeout: Option<Duration>,
}

impl LbState {
    pub fn new(config: &UnifiedConfig, lb: Pool) -> ProxyResult<Self> {
        let lb_cfg =
            config
                .load_balancer
                .as_ref()
                .ok_or_else(|| ProxyError::MissingConfigSection {
                    mode: format!("{:?}", config.mode),
                    section: "load_balancer",
                })?;
        Ok(Self {
            lb,
            upstream_name: lb_cfg.upstream.clone(),
            sni: config
                .upstreams
                .get(&lb_cfg.upstream)
                .and_then(|u| u.tls_sni()),
            connect_timeout: config.server.connect_timeout(),
            idle_timeout: config.server.idle_timeout(),
            read_timeout: config
                .server
                .upstream_read_timeout_secs
                .map(Duration::from_secs),
        })
    }
}

pub struct LbProxy {
    state: Arc<ArcSwap<LbState>>,
}

/// Per-request context for the LB proxy.
pub struct LbCtx {
    pub start: Instant,
    pub request_id: String,
    pub server: String,
    /// Snapshot taken when the request starts, so a reload never changes it mid-request.
    pub state: Arc<LbState>,
}

#[async_trait]
impl ProxyHttp for LbProxy {
    type CTX = LbCtx;
    fn new_ctx(&self) -> Self::CTX {
        LbCtx {
            start: Instant::now(),
            request_id: super::next_request_id(),
            server: String::new(),
            state: self.state.load_full(),
        }
    }

    async fn upstream_peer(
        &self,
        _session: &mut Session,
        ctx: &mut Self::CTX,
    ) -> Result<Box<HttpPeer>> {
        let st = ctx.state.clone();
        let backend = st.lb.select(b"", 256).ok_or_else(|| {
            Error::explain(
                InternalError,
                ProxyError::NoHealthyPeers {
                    name: st.upstream_name.clone(),
                }
                .to_string(),
            )
        })?;

        ctx.server = backend.addr.to_string();
        let mut peer = HttpPeer::new(
            backend,
            st.sni.is_some(),
            st.sni.clone().unwrap_or_default(),
        );
        peer.options.connection_timeout = st.connect_timeout;
        peer.options.idle_timeout = st.idle_timeout;
        peer.options.read_timeout = st.read_timeout;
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
        if let Some(sni) = &ctx.state.sni {
            upstream_request
                .insert_header("host", sni.as_str())
                .or_err(InternalError, "insert host")?;
        }

        // Proxy clients send absolute-form URIs ("GET http://host/path HTTP/1.1").
        // Upstreams expect origin form ("GET /path HTTP/1.1"). Normalise here.
        let pq = session
            .req_header()
            .uri
            .path_and_query()
            .map(|pq| pq.as_str())
            .unwrap_or("/");
        let origin_uri = pq
            .parse::<http::Uri>()
            .or_err(InternalError, "rewrite upstream uri to origin form")?;
        upstream_request.set_uri(origin_uri);

        Ok(())
    }

    async fn logging(&self, session: &mut Session, e: Option<&Error>, ctx: &mut Self::CTX) {
        let duration = ctx.start.elapsed();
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
                upstream = %ctx.state.upstream_name,
                server = %ctx.server,
                error_type = err.etype().as_str(),
                "upstream error"
            );
            metrics::record_error("lb", "upstream_error");
        } else {
            tracing::info!(
                request_id = %ctx.request_id,
                path = %path,
                method = %method,
                upstream = %ctx.state.upstream_name,
                server = %ctx.server,
                status = status,
                duration_ms = duration.as_millis(),
                "request"
            );
            metrics::record_request(
                "lb",
                &ctx.state.upstream_name,
                &status.to_string(),
                duration.as_secs_f64(),
            );
        }
    }
}

/// Build an unregistered [`LoadBalancer`] for the named upstream group, with its
/// health check configured. Callers decide who runs the health checks.
fn new_lb(config: &UnifiedConfig, upstream_name: &str) -> ProxyResult<LoadBalancer<RoundRobin>> {
    let upstream =
        config
            .upstreams
            .get(upstream_name)
            .ok_or_else(|| ProxyError::UpstreamNotFound {
                name: upstream_name.to_owned(),
            })?;

    if upstream.servers.is_empty() {
        return Err(ProxyError::EmptyUpstream {
            name: upstream_name.to_owned(),
        });
    }

    // Initialise the health gauge for every server in this upstream group.
    // Default to healthy (1) — health checks will update the gauge over time
    // when a health_check block is configured.
    for server_addr in &upstream.servers {
        metrics::set_upstream_health(upstream_name, server_addr, true);
    }

    let mut lb =
        LoadBalancer::try_from_iter(upstream.servers.iter().map(|s| s.as_str())).map_err(|e| {
            ProxyError::LoadBalancerBuild {
                name: upstream_name.to_owned(),
                source: e,
            }
        })?;

    if let Some(hc) = &upstream.health_check {
        let checker: Box<dyn pingora_load_balancing::health_check::HealthCheck + Send + Sync> =
            match &hc.path {
                Some(path) => {
                    let mut http_hc =
                        HttpHealthCheck::new(&upstream.servers[0], upstream.tls.unwrap_or(false));
                    http_hc.req.set_uri(path.parse::<http::Uri>().map_err(|e| {
                        ProxyError::InvalidHealthCheckUri {
                            uri: path.clone(),
                            reason: e.to_string(),
                        }
                    })?);
                    Box::new(http_hc)
                }
                None => TcpHealthCheck::new(),
            };

        lb.set_health_check(checker);
        lb.health_check_frequency = Some(Duration::from_secs(hc.interval_secs));
    }
    Ok(lb)
}

/// Build a [`LoadBalancer`] for the named upstream group and register a background
/// health-check service with the Pingora server. Returns the shared [`Arc`] so the
/// proxy and the background task operate on the same instance.
pub(crate) fn build_lb(
    server: &mut Server,
    config: &UnifiedConfig,
    upstream_name: &str,
) -> ProxyResult<Pool> {
    let lb = new_lb(config, upstream_name)?;
    if let Some(secs) = lb.health_check_frequency.map(|f| f.as_secs()) {
        // Pingora calls lb.update() and runs health checks at health_check_frequency.
        let bg = background_service(&format!("health check: {upstream_name}"), lb);
        let lb_arc = bg.task();
        server.add_service(bg);
        tracing::info!(
            upstream = upstream_name,
            interval_secs = secs,
            "health check background task registered"
        );
        return Ok(lb_arc);
    }
    // No health check configured: wrap anyway so the LoadBalancer runs its
    // initial update() to populate the backend selection index.
    let bg = background_service(&format!("lb: {upstream_name}"), lb);
    let lb_arc = bg.task();
    server.add_service(bg);
    Ok(lb_arc)
}

/// Build a [`LoadBalancer`] after startup (hot reload), when Pingora no longer accepts
/// services. Health checks run on the current tokio runtime and stop once the pool is
/// dropped, i.e. after a later reload replaces it. Must be called inside a tokio runtime.
pub(crate) fn spawn_lb(config: &UnifiedConfig, upstream_name: &str) -> ProxyResult<Pool> {
    let lb = Arc::new(new_lb(config, upstream_name)?);
    if let Some(freq) = lb.health_check_frequency {
        let weak = Arc::downgrade(&lb);
        tokio::spawn(async move {
            while let Some(lb) = weak.upgrade() {
                lb.backends()
                    .run_health_check(lb.parallel_health_check)
                    .await;
                drop(lb);
                tokio::time::sleep(freq).await;
            }
        });
    }
    Ok(lb)
}

pub fn add_lb_service(
    server: &mut Server,
    config: &UnifiedConfig,
) -> ProxyResult<Arc<ArcSwap<LbState>>> {
    let lb_cfg = config
        .load_balancer
        .as_ref()
        .ok_or_else(|| ProxyError::MissingConfigSection {
            mode: format!("{:?}", config.mode),
            section: "load_balancer",
        })?;

    let lb_arc = build_lb(server, config, &lb_cfg.upstream)?;

    let state = Arc::new(ArcSwap::from_pointee(LbState::new(config, lb_arc)?));
    let proxy = LbProxy {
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
    tracing::info!("Load balancer listening on {scheme}://{addr}");
    Ok(state)
}
