use arc_swap::ArcSwap;
use pingora_core::services::listening::Service;
use pingora_load_balancing::{LoadBalancer, selection::RoundRobin};
use std::collections::HashMap;
use std::sync::Arc;

use crate::config::{ServerConfig, UnifiedConfig};
use crate::errors::{ProxyError, ProxyResult};
use gateway::GatewayState;
use lb::LbState;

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

pub type Pool = Arc<LoadBalancer<RoundRobin>>;

/// The running proxy's swappable state.
pub enum Proxy {
    Lb(Arc<ArcSwap<LbState>>),
    Gateway(Arc<ArcSwap<GatewayState>>),
}

/// Owns the live config and swaps the running proxy's state on reload.
pub struct ServiceManager {
    config: ArcSwap<UnifiedConfig>,
    proxy: Proxy,
}

impl ServiceManager {
    pub fn new(config: UnifiedConfig, proxy: Proxy) -> Self {
        Self {
            config: ArcSwap::from_pointee(config),
            proxy,
        }
    }

    pub fn config(&self) -> Arc<UnifiedConfig> {
        self.config.load_full()
    }

    /// (upstream, server, healthy) for every backend of the pools in use now. `server` is
    /// the resolved `ip:port`. Without a health check every backend reports healthy.
    pub fn upstream_health(&self) -> Vec<(String, String, bool)> {
        let pools: Vec<(String, Pool)> = match &self.proxy {
            Proxy::Gateway(state) => state
                .load()
                .upstreams()
                .iter()
                .map(|(name, pool)| (name.clone(), pool.clone()))
                .collect(),
            Proxy::Lb(state) => {
                let st = state.load();
                vec![(st.upstream_name.clone(), st.lb.clone())]
            }
        };
        let mut out = Vec::new();
        for (name, pool) in pools {
            let backends = pool.backends();
            for b in backends.get_backend().iter() {
                out.push((name.clone(), b.addr.to_string(), backends.ready(b)));
            }
        }
        out.sort();
        out
    }

    /// Re-reads the yaml at `path`, rebuilds and validates the proxy state, then swaps it
    /// in atomically. On any error the running state is untouched. In-flight requests keep
    /// the snapshot they started with. Reloaded: upstreams, `load_balancer`, `api_gateway`.
    /// `mode`, `server`, `logging` and `control_api` need a restart, so the running values
    /// are kept. Call from one task at a time, inside a tokio runtime.
    pub fn reload_from_file(&self, path: &str) -> ProxyResult<()> {
        let old = self.config.load_full();
        let mut new = UnifiedConfig::load_from_file(path)?;
        new.mode = old.mode.clone();
        new.server = old.server.clone();
        new.control_api = old.control_api.clone();
        new.logging = old.logging.clone();
        match &self.proxy {
            Proxy::Gateway(state) => {
                let gw = new
                    .api_gateway
                    .as_ref()
                    .ok_or(ProxyError::MissingConfigSection {
                        mode: "ApiGateway".into(),
                        section: "api_gateway",
                    })?;
                let names = gw.routes.values().map(|r| r.upstream.as_str());
                let pools = reuse_pools(&old, &new, state.load().upstreams(), names)?;
                state.store(Arc::new(GatewayState::new(&new, pools)?));
            }
            Proxy::Lb(state) => {
                let cur = state.load();
                let lb_cfg =
                    new.load_balancer
                        .as_ref()
                        .ok_or(ProxyError::MissingConfigSection {
                            mode: "LoadBalancer".into(),
                            section: "load_balancer",
                        })?;
                let current = HashMap::from([(cur.upstream_name.clone(), cur.lb.clone())]);
                let mut pools = reuse_pools(&old, &new, &current, [lb_cfg.upstream.as_str()])?;
                let pool = pools.remove(&lb_cfg.upstream).expect("pool built above");
                state.store(Arc::new(LbState::new(&new, pool)?));
            }
        }
        self.config.store(Arc::new(new));
        Ok(())
    }
}

/// Pools for `names` under `new`: keeps a current pool when its upstream config is
/// unchanged (so health state survives), builds a fresh one otherwise.
fn reuse_pools<'a>(
    old: &UnifiedConfig,
    new: &UnifiedConfig,
    current: &HashMap<String, Pool>,
    names: impl IntoIterator<Item = &'a str>,
) -> ProxyResult<HashMap<String, Pool>> {
    let mut pools = HashMap::new();
    for name in names {
        if pools.contains_key(name) {
            continue;
        }
        let unchanged =
            old.upstreams.contains_key(name) && old.upstreams.get(name) == new.upstreams.get(name);
        let pool = match current.get(name) {
            Some(p) if unchanged => p.clone(),
            _ => lb::spawn_lb(new, name)?,
        };
        pools.insert(name.to_owned(), pool);
    }
    Ok(pools)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CFG: &str = r#"
mode: load_balancer
server: { bind_address: "127.0.0.1:0" }
upstreams:
  a: { servers: ["127.0.0.1:1"], strategy: round_robin }
  b: { servers: ["127.0.0.1:2"], strategy: round_robin }
load_balancer: { upstream: a }
control_api: { enabled: false, bind_address: "127.0.0.1:0" }
"#;

    #[tokio::test]
    async fn reuse_pools_keeps_unchanged_upstreams() {
        let old: UnifiedConfig = serde_yaml::from_str(CFG).unwrap();
        let mut new = old.clone();
        new.upstreams.get_mut("b").unwrap().servers = vec!["127.0.0.1:3".into()];
        let current = HashMap::from([
            ("a".to_owned(), lb::spawn_lb(&old, "a").unwrap()),
            ("b".to_owned(), lb::spawn_lb(&old, "b").unwrap()),
        ]);
        let pools = reuse_pools(&old, &new, &current, ["a", "b", "a"]).unwrap();
        assert!(Arc::ptr_eq(&pools["a"], &current["a"]));
        assert!(!Arc::ptr_eq(&pools["b"], &current["b"]));
        assert!(reuse_pools(&old, &new, &current, ["missing"]).is_err());
    }

    #[tokio::test]
    async fn upstream_health_follows_health_checks() {
        // Port 1 refuses connections, so one TCP check marks it down.
        let cfg: UnifiedConfig = serde_yaml::from_str(
            &CFG.replace(
                r#"a: { servers: ["127.0.0.1:1"], strategy: round_robin }"#,
                r#"a: { servers: ["127.0.0.1:1"], strategy: round_robin, health_check: { interval_secs: 3600, timeout_secs: 1 } }"#,
            ),
        )
        .unwrap();
        let pool = lb::spawn_lb(&cfg, "a").unwrap();
        let state = Arc::new(ArcSwap::from_pointee(
            LbState::new(&cfg, pool.clone()).unwrap(),
        ));
        let mgr = ServiceManager::new(cfg, Proxy::Lb(state));

        let up = |h| vec![("a".to_owned(), "127.0.0.1:1".to_owned(), h)];
        assert_eq!(
            mgr.upstream_health(),
            up(true),
            "healthy until a check fails"
        );
        pool.backends().run_health_check(false).await;
        assert_eq!(mgr.upstream_health(), up(false));

        let text = crate::metrics::render_metrics_with_health(mgr.upstream_health());
        assert!(
            text.contains(r#"locci_upstream_health{server="127.0.0.1:1",upstream="a"} 0"#),
            "{text}"
        );
    }
}
