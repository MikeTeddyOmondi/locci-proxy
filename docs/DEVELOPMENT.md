# Developing locci-proxy

- [Setup](#setup)
- [Everyday commands](#everyday-commands)
- [Running locally](#running-locally)
- [Testing](#testing)
- [Benchmarks](#benchmarks)
- [Monitoring](#monitoring)
- [Docker and compose](#docker-and-compose)
- [Code conventions](#code-conventions)
- [Contributing](#contributing)

How the code is organised: [ARCHITECTURE.md](ARCHITECTURE.md). How releases are cut: [RELEASE.md](RELEASE.md).

## Setup

| Tool | Why | Install |
|---|---|---|
| Rust, stable (1.85+, edition 2024) | build | [rustup](https://rustup.rs) |
| [just](https://github.com/casey/just) | task runner, recipes in `.justfile` | `brew install just` or `cargo install just` |
| [Bun](https://bun.sh) + `json-server` | example upstreams | `bun add -g json-server` |
| Go (optional) | faster upstreams for benchmarks | [go.dev](https://go.dev/dl/) |
| [rewrk](https://github.com/lnx-search/rewrk) (optional) | benchmarks | `cargo install rewrk` |
| Docker (optional) | images, compose, monitoring | |
| zig + cargo-zigbuild (optional) | static Linux builds like releases | see [RELEASE.md](RELEASE.md#reproducing-a-release-build) |

After cloning, enable the repo's git hooks once:

```bash
just hooks        # git config core.hooksPath .githooks
```

- **`pre-commit`** rejects em and en dashes in added lines. Use a period, comma, colon or parentheses instead; hyphens are fine.
- **`commit-msg`** rejects AI attribution trailers in commit messages.

## Everyday commands

```bash
just              # list every recipe
just build        # cargo build
just check        # cargo check, fast, no linking
just fmt          # cargo fmt
just lint         # cargo clippy -- -D warnings
just test         # cargo test
just ci           # fmt + lint + test, what CI runs
```

CI ([`.github/workflows/ci.yml`](../.github/workflows/ci.yml)) runs `cargo fmt --all -- --check`, `cargo clippy --all-targets --all-features -- -D warnings` and `cargo test --all-features`. It runs on every pull request, whatever its base branch, so stacked PRs are checked too, and on pushes to `main`. Run `just ci` before pushing.

## Running locally

The example configs use ports 8484 (proxy) and 8485 (control API), with upstreams on 3001 to 3003.

```bash
just demo-gateway   # three json-servers (users, products, pages) + the proxy in api_gateway mode
just demo-lb        # three identical json-servers + the proxy in load_balancer mode
```

In another terminal:

```bash
just curl-all       # /users, /products, /pages through the gateway
just curl-lb        # six requests to /instance, cycling server-1, -2, -3
just status         # control API status
just config         # live config, secrets redacted
just stop           # stop the proxy and every json-server
```

`just run`, `just run-gateway` and `just run-lb` start only the proxy (debug build) with `config.yaml`, `examples/config-gateway.yaml` or `examples/config-lb.yaml`. `just kill` stops any running proxy, by name and by port. The json-server logs go to `/tmp/json-*.log` (`just logs-gateway`, `just logs-lb`). More on the fixtures: [examples/README.md](../examples/README.md).

To try changes to routing without restarting, edit the config and send `kill -HUP $(pgrep -f locci-proxy)`. Then check `just config`.

For TLS: `just certs` writes a self-signed `localhost` certificate to `certs/`. Point `server.tls` at it and use `curl -k https://localhost:8484/`.

The `.http` file has ready requests for editor HTTP clients (VS Code REST Client, JetBrains).

## Testing

```bash
cargo test                       # everything
cargo test rate_limiter          # by name
cargo test -- --nocapture        # show output
```

Unit tests live next to the code they test (`#[cfg(test)] mod tests`). They cover config validation and SNI defaults, route matching (path plus method, `405`, preflights), pool reuse on reload, the rate limiter's refill and eviction, JWT checks, and the control API's constant-time key comparison. Tests that build pools are `#[tokio::test]`, because `spawn_lb` needs a runtime.

There is no automated end-to-end suite. Before a PR that touches request handling, run both demos and check:

- **Gateway:** reads and writes on `/users`, a query string, `405` for an unlisted method, and the catch-all route.
- **Control API:** `401` without the key, the key redacted in `/api/v1/config`.
- **LB:** requests spread evenly across the three servers, and after you stop one json-server, the health check removes it within `interval_secs` with no client errors.

## Benchmarks

Benchmarks always use the release binary (`just build-release`) and `rewrk` with 100 connections:

```bash
just bench                 # json-server upstreams: direct baseline, then through the proxy (lb)
just bench-go              # Go upstreams (much faster than json-server): baseline, then lb
just bench-gateway-go-full # Go upstreams, gateway mode: baseline, then proxied
```

The baseline hits an upstream directly and is the ceiling the proxy can't beat. Compare the proxied numbers with it, not with a previous run on different hardware. The Go upstreams are in `examples/go/`.

## Monitoring

```bash
just monitor        # Prometheus on :9090, Grafana on :3000 (admin / admin)
just monitor-stop
```

Prometheus scrapes `host.docker.internal:8485/api/v1/metrics` using the demo key from [`monitoring/prometheus.yml`](../monitoring/prometheus.yml). Grafana is provisioned with the Prometheus data source and the `locci-proxy` dashboard (`monitoring/grafana/dashboards/locci-proxy.json`). The metrics are described in [API.md](API.md#metrics).

## Docker and compose

```bash
just docker-build          # root Dockerfile: builds from source (cargo-chef), distroless/cc runtime
just docker-run            # run it with config.yaml
just docker-run-lb         # ... with examples/config-lb.yaml
just docker-stop
```

The root `Dockerfile` is for local use. Releases use `docker/release.Dockerfile`, which only copies in a prebuilt static binary.

`compose.yaml` runs the proxy (built from the root `Dockerfile`) with `config.yaml` mounted, on a bridge network named `locci-network`, publishing 8484 and 8485:

```bash
docker compose up -d     # or: just compose-up
```

It also carries Traefik labels for an existing Traefik on the same network. That Traefik needs `web` and `websecure` entrypoints and a `letsencrypt` certificate resolver; compose doesn't start one. The labels route:

| Variable | Routed to | Default host |
|---|---|---|
| `PROXY_HOST` | the proxy port, HTTP redirected to HTTPS | `proxy.locci.cloud` |
| `CONTROL_HOST` | the control API, HTTPS only | `control.proxy.locci.cloud` |

`RUST_LOG` (default `info`) is passed through. Without Traefik, have locci-proxy terminate TLS itself: set `server.tls`, mount the certificates and drop the labels (see the comment in `compose.yaml`).

## Code conventions

- **State comes from the YAML only.** No stores, no runtime mutation, no write endpoints. A feature that needs state must express it in the config file and reload with it. See [ARCHITECTURE.md](ARCHITECTURE.md#design-rules).
- **Validate at build time.** Anything that can be checked when the state is built (regexes, references, middleware names) is checked in the constructors, so it fails at startup or on reload, never per request.
- **Errors:**
  - Setup code returns `ProxyResult<T>` with a variant of `ProxyError` (`src/errors.rs`).
  - Pingora hooks return `pingora_core::Result<T>`; build dynamic errors with `Error::explain(ErrorType, String)` and use `.or_err(...)` for std errors.
  - Don't `unwrap` on the request path.
- **Pingora 0.8.** Keep all `pingora*` crates on the same version.
- **Comments say why, not what.** No em or en dashes anywhere (code, docs, commits); the pre-commit hook enforces it.
- **New behaviour** comes with a unit test next to it and a CHANGELOG line under `[Unreleased]`.

## Contributing

- **Branches:** `<type>/<short-topic>`, for example `fix/route-methods`, `feat/hot-reload`, `docs/readme-install`.
- **Commits:** one line in conventional-commit form, `<type>(<scope>): <lowercase summary>`, no body. Put longer explanations in the CHANGELOG or the PR. No AI attribution (the commit-msg hook enforces it).
- **PRs:** the title in the same form. The description is short plain prose: what changed and why, what you verified, and anything that must happen after merge.
- **Stacked work:** open the dependent PR against the branch it depends on.
- **Merges** use a merge commit, not squash, so the branch's commits stay in history. The subject is `merge PR #<n> from <owner>/<branch>` and the body is `<PR title> (#<n>)`.
- **CHANGELOG:** every user-visible change gets a line under `[Unreleased]`, in Added, Changed, Fixed or Breaking.
