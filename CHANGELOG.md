# Changelog

All notable changes to locci-proxy are documented here.

Format follows [Keep a Changelog](https://keepachangelog.com/en/1.0.0/).
Versioning follows [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

---

## [Unreleased]

### Changed
- README: Install section with download, checksum and install commands for the release archives (GitHub Releases or s3.locci.cloud) and the Docker image; Docker tag corrected from `1.0.0` to `0.2.0`

### Fixed
- Release: the storage upload passed `--overwrite` without a value, so `rc` read the file path as the value and the v0.2.0 run stopped before uploading (v0.2.0 was finished by hand from that run's artifacts)

---

## [0.2.0] - 2026-12-27

### Breaking
- Control API is read-only: `POST /api/v1/routes`, `DELETE /api/v1/routes/:name` and the upstream endpoints are gone. The yaml file is the only source of state; change it and send `SIGHUP`.
- The proxy refuses to start when `control_api.bind_address` is not loopback and `api_key` is unset.
- Routes now enforce `methods`: requests with other methods get `405` where they were forwarded before.
- Upstreams with `tls: true` are now reached over verified TLS (they were silently plain HTTP); set `sni` when servers are IPs.
- Release assets are `.tar.gz` archives with `.sha256` files instead of bare binaries; Linux binaries are static musl builds.

### Added
- TASK-009: Hot reload: `SIGHUP` reloads upstreams, `load_balancer` and `api_gateway` from the config file, validated and swapped atomically via `ArcSwap` without dropping connections (invalid configs are logged and ignored; unchanged upstream pools keep their health state); control API is read-only (removed the route and upstream mutation stubs) so the yaml stays the only source of state
- TASK-005: Middleware engine: per-route `rate_limit` (token bucket per `key_header` or client IP, 429), `auth` (HS256 JWT bearer tokens, `excluded_paths`, 401) and `cors` (allowed-origin headers, 204 preflight); runs in `request_filter` in route order; unknown or unconfigured middleware names fail at startup
- TASK-010: Connection pool config: `server.connection_pool` with `max_idle` (Pingora `upstream_keepalive_pool_size`), `idle_timeout_secs` and `connect_timeout_secs`, applied to upstream peers in both lb and gateway modes
- TASK-006: TLS termination at the listener: `server.tls` now binds an HTTPS listener (Pingora `rustls` backend) in both modes; startup fails with a clear error if the cert or key file is missing; `just certs` makes a self-signed cert for local testing
- TASK-012: Go bench upstreams — `examples/go/lb-upstream.go` and `examples/go/gateway-upstream.go`; multi-threaded stdlib servers serving the same JSON shape as json-server fixtures, eliminating the Node.js single-thread ceiling from benchmark results
- TASK-012: Expanded justfile — Docker/compose recipes (`docker-build`, `docker-run`, `docker-run-lb`, `docker-run-gateway`, `compose-up`, `compose-down`, etc.); Go bench recipes (`servers-lb-go`, `bench-lb-go`, `bench-gateway-go`, `bench-go`, `bench-gateway-go-full`); all bench recipes now self-contained (build → start servers → start proxy → benchmark → cleanup)
- TASK-007: Prometheus metrics — `locci_requests_total`, `locci_request_duration_seconds`, `locci_upstream_health`, `locci_errors_total`; Grafana monitoring stack in `monitoring/`; `just monitor` to start ([#17](https://github.com/MikeTeddyOmondi/locci-proxy/pull/17))
- TASK-003: Control API bearer token auth — 401 on missing/wrong token; `api_key` and `jwt_secret` redacted in `/api/v1/config` response; auth skipped when `api_key` is unset ([#16](https://github.com/MikeTeddyOmondi/locci-proxy/pull/16))
- TASK-002: Request timeout enforcement — `upstream_connect_timeout_secs` and `upstream_read_timeout_secs` added to `ServerConfig`; per-route `timeout_secs` overrides the global read timeout in gateway mode ([#15](https://github.com/MikeTeddyOmondi/locci-proxy/pull/15))
- TASK-001: Gateway upstream load balancing — each upstream group in `api_gateway` now gets its own `LoadBalancer<RoundRobin>` with health-check background task; `upstream_peer` calls `lb.select()` instead of `servers.first()` ([#14](https://github.com/MikeTeddyOmondi/locci-proxy/pull/14))

### Fixed
- TASK-016: Control API hardening: refuses to start on a non-loopback address without `api_key`; warns on keys under 32 characters; binds at startup and exits if the port is taken (was a silent thread panic); constant-time key comparison; SIGHUP handler installed before serving so an early SIGHUP cannot kill the process
- TASK-015: Rate limiter memory is bounded: buckets that have refilled to capacity are swept at most once a minute; known keys no longer allocate per request; for comma-separated `key_header` values (`X-Forwarded-For`) the last entry is used so clients cannot rotate it
- TASK-014: Upstream `tls: true` and `sni` are honoured: peers connect over verified TLS with SNI (default: host of the first server) and send it as `Host`; previously all upstream traffic was plain HTTP
- TASK-013: Route `methods` are enforced: routes match on path and method, `405` with `Allow` when only the method is wrong; the matched route is resolved once per request instead of three regex scans
- TASK-013: Gateway mode no longer drops the query string when forwarding (`/users?page=2` reached the upstream as `/users`)
- TASK-012: Absolute-form URI forwarding — proxy was passing `GET http://host/path HTTP/1.1` verbatim to upstreams (origin form `GET /path` required); caused 100% HTTP 404 on all bench and rewrk traffic in both lb and gateway modes
- TASK-012: Wire `workers` config to Pingora `ServerConf::threads` — field was parsed but `Server::new(None)` discarded it, leaving every deployment silently running on a single proxy thread
- TASK-004: Pre-compile strip-prefix regex at startup — eliminates runtime `unwrap()` on the hot path ([#12](https://github.com/MikeTeddyOmondi/locci-proxy/pull/12))
- TASK-008: Health check background task now registered with Pingora server — checks were configured but never ran ([#13](https://github.com/MikeTeddyOmondi/locci-proxy/pull/13))

### Changed
- Release: Linux binaries are static musl builds via `cargo zigbuild` (no Docker, no emulation) with mimalloc as the allocator; the Docker image copies those binaries into `distroless/static` (no QEMU); assets are `.tar.gz` + `.sha256`; releases are mirrored to s3.locci.cloud under `proxy/releases/<tag>/`; CI runs on every PR, including stacked ones
- TASK-012: Release profile optimisations — `opt-level=3`, `lto=thin`, `codegen-units=1`, `strip=true`, `panic=abort` added to `Cargo.toml`
- TASK-012: Relocate example configs — `config-lb.yaml` and `config-gateway.yaml` moved from `examples/json-server/` to `examples/` root

---

## [0.1.0] — 2026-03-09

Initial release.

### Added

#### Core
- Single binary operating in two exclusive modes: `load_balancer` and `api_gateway`
- Powered by Cloudflare's [Pingora](https://github.com/cloudflare/pingora) 0.8 framework
- `fn main()` entry point (no `#[tokio::main]`) — Pingora owns the async runtime

#### Configuration system
- YAML configuration file with full type-safe deserialization via `serde_yaml`
- Top-level `upstreams` section shared between both modes — upstream groups are defined once and referenced by name
- `load_balancer` section names the upstream group to balance; `api_gateway` section defines routes and middlewares
- `logging.level` field with priority chain: `RUST_LOG` env var > `config.yaml` > `"info"` built-in default
- `.env` file support via `dotenvy` — loaded before tracing init so `RUST_LOG` in `.env` takes effect
- CLI overrides: `--config`, `--mode`, `--bind` flags via `clap`
- `OperationMode` enum: `load_balancer` | `api_gateway` (hybrid mode removed as redundant)

#### Load balancer mode
- Round-robin distribution across all servers in the named upstream group
- Active health checks: HTTP (configurable path) or TCP fallback
- Configurable health check interval and timeout per upstream group
- TLS upstream support with optional SNI configuration

#### API gateway mode
- Path-based routing using per-route regex patterns
- Longest-pattern-first matching — specific routes always beat catch-alls (e.g. `^/users` wins over `^/`)
- `strip_prefix` support: matched path portion removed before forwarding upstream
- Per-route `methods` allowlist, `timeout_secs`, and `middlewares` list (middleware execution stubbed)
- Middleware config schema: `rate_limiting`, `authentication` (JWT), `cors` — parsed and stored, not yet enforced

#### Error handling
- Central `ProxyError` enum in `src/errors.rs` via `thiserror`
- `ProxyResult<T>` type alias used throughout setup and init code
- Pingora proxy trait methods use `Error::explain()` with `ProxyError` display strings for structured error messages
- Clear error messages for missing config sections, invalid regex, empty upstreams, bad URIs

#### Control API
- Separate axum HTTP server on a configurable bind address (default `:8485`)
- Runs on its own Tokio runtime in a background thread, independent of the Pingora proxy
- `GET /api/v1/status` — returns running mode and active service flags
- `GET /api/v1/config` — returns full loaded config serialised to JSON
- `GET /api/v1/metrics` — stub (returns a note; not yet wired to Prometheus)
- `POST /api/v1/routes`, `DELETE /api/v1/routes/:name` — stub (`501 Not Implemented`)
- `POST /api/v1/upstreams`, `DELETE /api/v1/upstreams/:name/servers/:server` — stub

#### Observability
- Structured logging via `tracing` and `tracing-subscriber` with `EnvFilter`
- Log level configurable from config file or environment variable

#### Docker
- Multi-stage `Dockerfile` using `cargo-chef` for dependency layer caching
- Distroless Debian 12 runtime image (`gcr.io/distroless/cc-debian12`)
- Multi-platform build: `linux/amd64` and `linux/arm64` via QEMU + Buildx
- Image published to Docker Hub as `locci/proxy`
- `compose.yaml` with Traefik for TLS termination and automatic Let's Encrypt certificates

#### CI/CD
- GitHub Actions CI workflow: `cargo fmt --check`, `cargo clippy -- -D warnings`, `cargo test` on every push and pull request to `main`
- GitHub Actions Release workflow triggered on version tags (`v*`) or `workflow_dispatch`:
  - Binary builds: `linux/amd64`, `linux/arm64` (via `cross`), `darwin/arm64`
  - Docker image push to `locci/proxy:<version>` on Docker Hub
  - GitHub Release created with binaries attached and formatted release notes

#### Developer experience
- `just` task runner with recipes for build, lint, test, run, demo, benchmark, and release
- `just ci` — fmt + clippy + test in one command
- `just demo-gateway` / `just demo-lb` — starts json-server upstreams and the proxy in the correct mode
- `just bench` — automated benchmark using `rewrk`: baseline (direct to upstream) vs proxied, release binary, all platforms
- `just release <version>` — bumps `Cargo.toml`, commits, tags, and pushes
- `.http` file with ready-to-run requests for VS Code REST Client and JetBrains HTTP Client
- `examples/json-server/` — three-server gateway demo and three-instance LB round-robin demo

#### Documentation
- `README.md` — project overview, quick start, mode comparison, links
- `GUIDE.md` — comprehensive guide covering configuration, modes, upstreams, logging, control API, Docker, CI/CD, and examples
- `REFERENCE.md` — internal code structure and type reference
- `TASKS.md` — production readiness task list with branch names and work items
- `examples/README.md` — json-server demo walkthrough for both modes
- `LICENSE` — Apache 2.0, Copyright 2025 Locci Cloud

### Known limitations (addressed in upcoming tasks)
- Gateway routes pick `servers.first()` — no load balancing or failover within a gateway upstream group (TASK-001)
- Health check loop is never started — checks are configured but do not run (TASK-008)
- Middleware config is parsed but not enforced — routes with `rate_limit` or `auth` are unprotected (TASK-005)
- Control API has no authentication enforcement — `api_key` is stored but not checked (TASK-003)
- `timeout_secs` in route config is not wired to Pingora (TASK-002)
- Strip-prefix uses a runtime `unwrap()` on regex in the request hot path (TASK-004)
- No Prometheus metrics or structured per-request logging (TASK-007, TASK-011)

---

[Unreleased]: https://github.com/MikeTeddyOmondi/locci-proxy/compare/v0.2.0...HEAD
[0.2.0]: https://github.com/MikeTeddyOmondi/locci-proxy/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/MikeTeddyOmondi/locci-proxy/releases/tag/v0.1.0
