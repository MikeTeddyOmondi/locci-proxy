# Architecture

How locci-proxy is put together, for people changing the code or running it at scale. All four diagrams are also in [architecture.pdf](architecture.pdf), and their source is [`diagrams/render.py`](diagrams/render.py). Regenerate both with `python3 docs/diagrams/render.py`, which needs Chrome or Chromium for the PDF.

- [Design rules](#design-rules)
- [System overview](#system-overview)
- [Startup](#startup)
- [Request flow: api_gateway](#request-flow-api_gateway)
- [Request flow: load_balancer](#request-flow-load_balancer)
- [State and hot reload](#state-and-hot-reload)
- [Threads and runtimes](#threads-and-runtimes)
- [Source map](#source-map)

## Design rules

- **The YAML file is the only state.** No database, no runtime mutation, no write API. Two instances started from the same file behave identically, so scaling out means starting more copies.
- **One process, one mode.** `load_balancer` or `api_gateway`, fixed at startup.
- **Fail at startup, not at request time.** Regexes, upstream references, middleware names, TLS files and control API security are checked before the listener serves anything. A reload runs the same checks and changes nothing if they fail.
- **Pingora does the proxying.** locci-proxy is a set of Pingora `ProxyHttp` hooks plus config, metrics and a control API. Connection handling, pooling, TLS and health checking come from Pingora 0.8.

## System overview

![System overview](diagrams/overview.svg)

| Part | What it is | Code |
|---|---|---|
| Proxy listener | A Pingora HTTP proxy service on `server.bind_address`, plain TCP or rustls TLS | `services/mod.rs` `add_listener` |
| `LbProxy` / `GatewayProxy` | The `ProxyHttp` implementation for the chosen mode. Exactly one is registered | `services/lb.rs`, `services/gateway.rs` |
| Upstream pools | One Pingora `LoadBalancer<RoundRobin>` per upstream group in use | `services/lb.rs` `build_lb`, `spawn_lb` |
| Health checks | Pingora `TcpHealthCheck` or `HttpHealthCheck`, run by a background task per pool | `services/lb.rs` `new_lb` |
| Middlewares | Rate limiter, JWT auth and CORS, built once from config | `services/middleware.rs` |
| `ServiceManager` | Holds the live config and the swappable proxy state, and does reloads | `services/mod.rs` |
| Control API | axum router: status, redacted config, metrics. Read-only | `api/handlers.rs` |
| Metrics registry | Global Prometheus registry with four metric families | `metrics.rs` |

## Startup

`main.rs`, in order:

1. Load `.env` if present, so `RUST_LOG` is set before anything reads it.
2. Parse flags and load the YAML (`config/mod.rs`). Errors go to stderr, since logging isn't up yet, and exit 1.
3. Start `tracing` with `RUST_LOG`, else `logging.level`, else `info`.
4. Apply `--mode` and `--bind`, then `UnifiedConfig::validate` (the control API needs a key off loopback). Warn about short keys.
5. Register the metric families so they appear in the first scrape.
6. Build Pingora's `ServerConf`: `workers` becomes `threads`, and `connection_pool.max_idle` becomes `upstream_keepalive_pool_size`. Then bootstrap the server.
7. Register the mode's service:
   - one pool per upstream group, each with a Pingora background service that runs its health checks (or just its initial update),
   - the proxy service with its listener.

   Any config error stops here.
8. Build the `ServiceManager` with the config and the state handle.
9. Start a tokio runtime. Install the `SIGHUP` handler and bind the control API port before serving, so an early `SIGHUP` can't kill the process and a busy port stops startup.
10. A background thread runs that runtime: the reload loop, plus the control API server.
11. `server.run_forever()` hands the main thread to Pingora.

## Request flow: api_gateway

![api_gateway request lifecycle](diagrams/gateway.svg)

Each box is a `ProxyHttp` hook in `services/gateway.rs`:

| Hook | Does |
|---|---|
| `new_ctx` | Generates the request id. Takes an `Arc` snapshot of `GatewayState`, so the request uses one consistent state even if a reload lands mid-request. |
| `request_filter` | `match_route`: walks routes (sorted longest pattern first at build time) and returns the first whose regex and method match, or the union of allowed methods for a `405`. Then runs the route's middlewares in order. Returns early with `405`, `429`, `401` or a `204` preflight. A path with no match falls through. |
| `upstream_peer` | No route means `404`. Otherwise selects a backend from the route's pool and builds the `HttpPeer` with TLS and SNI, connect, idle and read timeouts (route `timeout_secs` overrides the global read timeout). No healthy backend means `500`. |
| `upstream_request_filter` | Sets `x-request-id`, sets `Host` to the SNI name for TLS upstreams, rewrites the URI to origin form, applies `strip_prefix` with the regex compiled at build time, and keeps the query string. |
| `response_filter` | Adds the CORS headers decided in `request_filter`. |
| `logging` | One log line and the metrics, for every request including rejected ones. |

## Request flow: load_balancer

![load_balancer request flow and health checks](diagrams/load_balancer.svg)

`services/lb.rs` uses the same hooks minus routing and middlewares:
- `upstream_peer` selects from the single pool,
- `upstream_request_filter` sets `x-request-id`, `Host` for TLS, and the origin-form URI,
- `logging` records the request.

Health checks are Pingora's own: `LoadBalancer::health_check_frequency` plus a background task that calls `run_health_check`. Selection reads the backend health directly, so an unhealthy server stops getting traffic on the next request after the failing check.

## State and hot reload

![Hot reload on SIGHUP](diagrams/hot_reload.svg)

Proxy state is immutable and replaced whole:

- `GatewayState` holds the compiled routes, pools, middlewares, timeouts and SNI per group.
- `LbState` holds the pool, timeouts and SNI.
- Each lives in an `ArcSwap`, which both the proxy and `ServiceManager` hold. A request loads the current `Arc` once (`new_ctx`) and keeps it to the end, so readers never lock.

`ServiceManager::reload_from_file`:

1. **Parse** the file into a new `UnifiedConfig`, then copy `mode`, `server`, `logging` and `control_api` from the running config. Those need a restart: the listener, worker count and control API port are fixed once Pingora is serving.
2. **Build pools** for the groups the new config uses (`reuse_pools`):
   - A group whose config is equal to the running one keeps its existing pool `Arc`, so health state carries over.
   - Changed or new groups get a fresh pool from `spawn_lb`. Pingora no longer accepts services after startup, so their health checks run as a tokio task holding a `Weak` reference, and the task ends once a later reload drops the pool.
3. **Build** the new state with the same validation as startup (`GatewayState::new`, `LbState::new`, `Middlewares::from_config`).
4. **Swap:** only if every step succeeded, `store` the new state, then the new config. An error at any step returns before either store, so the running proxy is untouched and the log says `reload failed, keeping current config`.

Reloads are serialised: one task handles `SIGHUP` signals one at a time.

## Threads and runtimes

| Thread | Runs |
|---|---|
| main | Pingora's server: proxy workers (`server.workers`, default 1), background services (startup pools and health checks) |
| control thread | A separate multi-threaded tokio runtime: the `SIGHUP` reload loop, the axum control API, and health-check tasks for pools built by reloads |

Pingora manages its own runtimes, which is why `main` is a plain `fn` and the control side gets its own runtime instead of `#[tokio::main]`.

## Source map

```
src/
  main.rs               startup, signals, runtimes
  errors.rs             ProxyError (thiserror) and ProxyResult
  metrics.rs            Prometheus metric families and helpers
  config/
    mod.rs              UnifiedConfig and every config type, validation, SNI and timeout helpers
    cli.rs              clap flags (the subcommands are unused leftovers)
  api/
    handlers.rs         control API: bind, auth middleware, status, config, metrics
  services/
    mod.rs              listener setup, Proxy, ServiceManager, reload, pool reuse
    lb.rs               LbProxy, pool and health-check construction
    gateway.rs          GatewayProxy, route matching, middleware dispatch, URI rewrite
    middleware.rs       RateLimiter, JwtAuth, CORS helpers
```

Error handling follows one split:
- Setup code (config, constructors, `add_*_service`) returns `ProxyResult<T>` with a `ProxyError`.
- Pingora hooks return `pingora_core::Result<T>` and build errors with `Error::explain(ErrorType, msg)`, often using a `ProxyError`'s message.
