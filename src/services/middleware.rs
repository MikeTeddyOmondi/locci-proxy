//! Gateway middlewares: token-bucket rate limiting, JWT auth and CORS.
//! Routes list them by name in `middlewares:`; they run in the order listed.

use dashmap::DashMap;
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use crate::config::{ApiGatewayConfig, AuthConfig, CorsConfig, RateLimitConfig};
use crate::errors::{ProxyError, ProxyResult};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    RateLimit,
    Auth,
    Cors,
}

impl Kind {
    /// Accepts both the short route names and the config section names.
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "rate_limit" | "rate_limiting" => Some(Self::RateLimit),
            "auth" | "authentication" => Some(Self::Auth),
            "cors" => Some(Self::Cors),
            _ => None,
        }
    }
}

pub struct Middlewares {
    pub rate_limit: Option<RateLimiter>,
    pub auth: Option<JwtAuth>,
    pub cors: Option<CorsConfig>,
}

impl Middlewares {
    /// Builds the configured middlewares and rejects any route that names an unknown
    /// or unconfigured one, so a route can never silently run unprotected.
    pub fn from_config(gw: &ApiGatewayConfig) -> ProxyResult<Self> {
        let cfg = &gw.middlewares;
        let auth = match &cfg.authentication {
            Some(a) => Some(
                JwtAuth::new(a).ok_or_else(|| ProxyError::InvalidMiddleware {
                    route: "*".into(),
                    name: "authentication".into(),
                    reason: "jwt_secret is required".into(),
                })?,
            ),
            None => None,
        };
        let mw = Self {
            rate_limit: cfg.rate_limiting.as_ref().map(RateLimiter::new),
            auth,
            cors: cfg.cors.clone(),
        };
        for (route_name, route) in &gw.routes {
            for name in &route.middlewares {
                let err = |reason: &str| ProxyError::InvalidMiddleware {
                    route: route_name.clone(),
                    name: name.clone(),
                    reason: reason.into(),
                };
                let configured = match Kind::parse(name).ok_or_else(|| err("unknown middleware"))? {
                    Kind::RateLimit => mw.rate_limit.is_some(),
                    Kind::Auth => mw.auth.is_some(),
                    Kind::Cors => mw.cors.is_some(),
                };
                if !configured {
                    return Err(err("not configured under api_gateway.middlewares"));
                }
            }
        }
        Ok(mw)
    }
}

/// Per-key token bucket: `burst_size` capacity, refilled at `requests_per_minute`.
/// Buckets are per process (no shared store), so N instances allow N times the limit.
pub struct RateLimiter {
    capacity: f64,
    per_sec: f64,
    pub key_header: Option<String>,
    buckets: DashMap<String, (f64, Instant)>,
    epoch: Instant,
    /// Seconds after `epoch` when the next sweep of full buckets is due.
    next_sweep: AtomicU64,
}

const SWEEP_EVERY_SECS: u64 = 60;

impl RateLimiter {
    pub fn new(cfg: &RateLimitConfig) -> Self {
        Self {
            capacity: cfg.burst_size.unwrap_or(cfg.requests_per_minute).max(1) as f64,
            per_sec: cfg.requests_per_minute as f64 / 60.0,
            key_header: cfg.key_header.clone(),
            buckets: DashMap::new(),
            epoch: Instant::now(),
            next_sweep: AtomicU64::new(SWEEP_EVERY_SECS),
        }
    }

    pub fn allow(&self, key: &str) -> bool {
        self.allow_at(key, Instant::now())
    }

    fn allow_at(&self, key: &str, now: Instant) -> bool {
        self.maybe_sweep(now);
        // Look up first so known keys cost no allocation.
        if let Some(mut b) = self.buckets.get_mut(key) {
            return self.take(&mut b, now);
        }
        let mut b = self
            .buckets
            .entry(key.to_owned())
            .or_insert((self.capacity, now));
        self.take(&mut b, now)
    }

    fn refill(&self, (tokens, last): (f64, Instant), now: Instant) -> f64 {
        (tokens + now.saturating_duration_since(last).as_secs_f64() * self.per_sec)
            .min(self.capacity)
    }

    fn take(&self, b: &mut (f64, Instant), now: Instant) -> bool {
        let tokens = self.refill(*b, now);
        let ok = tokens >= 1.0;
        *b = (if ok { tokens - 1.0 } else { tokens }, now);
        ok
    }

    /// At most once per interval, one caller drops buckets that have refilled to capacity.
    /// A full bucket behaves exactly like a missing one, so this changes no outcome and
    /// keeps memory bounded by recently active keys.
    fn maybe_sweep(&self, now: Instant) {
        let secs = now.saturating_duration_since(self.epoch).as_secs();
        let due = self.next_sweep.load(Ordering::Relaxed);
        if secs < due
            || self
                .next_sweep
                .compare_exchange(
                    due,
                    secs + SWEEP_EVERY_SECS,
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                )
                .is_err()
        {
            return;
        }
        self.buckets
            .retain(|_, b| self.refill(*b, now) < self.capacity);
    }
}

/// Last comma-separated entry, trimmed. For `X-Forwarded-For` that is the address the
/// nearest proxy appended, which clients cannot choose.
pub fn last_entry(value: &str) -> Option<&str> {
    let last = value.rsplit(',').next()?.trim();
    (!last.is_empty()).then_some(last)
}

/// HS256 bearer-token check. Tokens must carry a valid `exp`.
pub struct JwtAuth {
    key: DecodingKey,
    validation: Validation,
    excluded_paths: Vec<String>,
}

impl JwtAuth {
    pub fn new(cfg: &AuthConfig) -> Option<Self> {
        let secret = cfg.jwt_secret.as_deref().filter(|s| !s.is_empty())?;
        Some(Self {
            key: DecodingKey::from_secret(secret.as_bytes()),
            validation: Validation::new(Algorithm::HS256),
            excluded_paths: cfg.excluded_paths.clone(),
        })
    }

    /// `path` matches an excluded entry exactly or as a parent segment (`/health` covers `/health/live`).
    pub fn allows(&self, path: &str, authorization: Option<&str>) -> bool {
        let excluded = self.excluded_paths.iter().any(|p| {
            path == p
                || path
                    .strip_prefix(p.as_str())
                    .is_some_and(|rest| rest.starts_with('/'))
        });
        if excluded {
            return true;
        }
        let Some(token) = authorization.and_then(|h| h.strip_prefix("Bearer ")) else {
            return false;
        };
        decode::<serde_json::Value>(token, &self.key, &self.validation).is_ok()
    }
}

/// The `Access-Control-Allow-Origin` value for a request's `Origin`, if it is allowed.
pub fn cors_origin(cfg: &CorsConfig, origin: Option<&str>) -> Option<String> {
    if cfg.allowed_origins.iter().any(|o| o == "*") {
        return Some("*".into());
    }
    let origin = origin?;
    cfg.allowed_origins
        .iter()
        .any(|o| o == origin)
        .then(|| origin.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use jsonwebtoken::{EncodingKey, Header, encode};
    use std::time::Duration;

    #[test]
    fn rate_limiter_evicts_only_full_buckets() {
        let rl = RateLimiter::new(&RateLimitConfig {
            requests_per_minute: 60,
            burst_size: Some(10),
            key_header: None,
        });
        let t0 = rl.epoch;
        assert!(rl.allow_at("idle", t0));
        for _ in 0..10 {
            rl.allow_at("busy", t0 + Duration::from_secs(55));
        }
        // At 61s: "idle" refilled to 10 (full), "busy" has ~6 of 10 tokens.
        assert!(rl.allow_at("new", t0 + Duration::from_secs(61)));
        assert!(rl.buckets.get("idle").is_none(), "full bucket swept");
        assert!(rl.buckets.get("busy").is_some(), "partial bucket kept");
        assert!(
            rl.allow_at("idle", t0 + Duration::from_secs(61)),
            "swept key starts full"
        );
    }

    #[test]
    fn last_entry_takes_nearest_hop() {
        assert_eq!(last_entry("1.1.1.1, 2.2.2.2 , 3.3.3.3 "), Some("3.3.3.3"));
        assert_eq!(last_entry("key-abc"), Some("key-abc"));
        assert_eq!(last_entry("1.1.1.1, "), None);
    }

    #[test]
    fn rate_limiter_bursts_then_refills() {
        let rl = RateLimiter::new(&RateLimitConfig {
            requests_per_minute: 60,
            burst_size: Some(2),
            key_header: None,
        });
        let t0 = rl.epoch;
        assert!(rl.allow_at("a", t0));
        assert!(rl.allow_at("a", t0));
        assert!(!rl.allow_at("a", t0));
        assert!(rl.allow_at("b", t0), "keys are independent");
        assert!(
            rl.allow_at("a", t0 + Duration::from_secs(1)),
            "1 token/sec refill"
        );
        assert!(!rl.allow_at("a", t0 + Duration::from_secs(1)));
    }

    fn token(secret: &str, exp_offset: i64) -> String {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let claims = serde_json::json!({ "sub": "u1", "exp": now + exp_offset });
        encode(
            &Header::default(),
            &claims,
            &EncodingKey::from_secret(secret.as_bytes()),
        )
        .unwrap()
    }

    #[test]
    fn jwt_auth() {
        let auth = JwtAuth::new(&AuthConfig {
            jwt_secret: Some("s3cret".into()),
            excluded_paths: vec!["/health".into()],
        })
        .unwrap();
        let ok = format!("Bearer {}", token("s3cret", 300));
        assert!(auth.allows("/users", Some(&ok)));
        assert!(!auth.allows("/users", None));
        assert!(!auth.allows("/users", Some(&format!("Bearer {}", token("wrong", 300)))));
        assert!(!auth.allows("/users", Some(&format!("Bearer {}", token("s3cret", -300)))));
        assert!(auth.allows("/health", None));
        assert!(auth.allows("/health/live", None));
        assert!(!auth.allows("/healthz", None));
        assert!(
            JwtAuth::new(&AuthConfig {
                jwt_secret: None,
                excluded_paths: vec![]
            })
            .is_none()
        );
    }

    #[test]
    fn cors_origins() {
        let mut cfg = CorsConfig {
            allowed_origins: vec!["https://a.com".into()],
            allowed_methods: vec![],
            allowed_headers: vec![],
        };
        assert_eq!(
            cors_origin(&cfg, Some("https://a.com")).as_deref(),
            Some("https://a.com")
        );
        assert_eq!(cors_origin(&cfg, Some("https://b.com")), None);
        cfg.allowed_origins = vec!["*".into()];
        assert_eq!(cors_origin(&cfg, None).as_deref(), Some("*"));
    }
}
