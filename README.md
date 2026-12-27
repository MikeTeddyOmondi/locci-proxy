# locci-proxy

A high-performance reverse proxy built on [Pingora](https://github.com/cloudflare/pingora) that runs as either a **load balancer** or an **API gateway** from a single binary. Configured via YAML, with environment variable overrides and a built-in HTTP control API.

![CI](https://github.com/MikeTeddyOmondi/locci-proxy/actions/workflows/ci.yml/badge.svg)
[![License](https://img.shields.io/badge/license-Apache%202.0-blue.svg)](LICENSE)
[![Docker](https://img.shields.io/docker/v/locci/proxy?label=docker)](https://hub.docker.com/r/locci/proxy)

---

## Features

- Two operation modes from one binary — `load_balancer` and `api_gateway`
- Round-robin load balancing with active health checks (HTTP or TCP)
- Path-based routing using regex patterns, longest-match-first
- TLS termination at the listener, and verified TLS to upstreams with configurable SNI
- Gateway middlewares: token-bucket rate limiting, HS256 JWT auth, CORS
- Hot reload of upstreams and routes on `SIGHUP`, without dropping connections
- Stateless by design: the YAML file is the only state, so instances scale out with nothing to sync
- Prometheus metrics, structured logging with a request id per request
- Read-only HTTP control API for status, live config and metrics
- `.env` file support via `dotenvy`
- Multi-platform Docker image (`linux/amd64`, `linux/arm64`)

---

## Install

Pre-built binaries are on [GitHub Releases](https://github.com/MikeTeddyOmondi/locci-proxy/releases) and mirrored at `https://s3.locci.cloud/locci-cloud/proxy/releases/<version>/`. Pick the archive for your platform:

| Platform | Archive |
|---|---|
| Linux x64 (static, musl) | `locci-proxy-linux-amd64.tar.gz` |
| Linux arm64 (static, musl) | `locci-proxy-linux-arm64.tar.gz` |
| macOS Apple Silicon | `locci-proxy-darwin-arm64.tar.gz` |

```bash
V=v0.2.0
T=locci-proxy-linux-amd64.tar.gz   # or linux-arm64 / darwin-arm64
curl -fsSLO "https://s3.locci.cloud/locci-cloud/proxy/releases/$V/$T"
curl -fsSLO "https://s3.locci.cloud/locci-cloud/proxy/releases/$V/$T.sha256"
shasum -a 256 -c "$T.sha256"       # or: sha256sum -c "$T.sha256"
tar xzf "$T"
sudo mv locci-proxy /usr/local/bin/
locci-proxy --version
```

The Linux binaries are statically linked and run on any distribution. The macOS binary is not notarised: if you downloaded it with a browser, clear the quarantine flag once with `xattr -d com.apple.quarantine /usr/local/bin/locci-proxy`.

Docker (`linux/amd64`, `linux/arm64`):

```bash
docker pull locci/proxy:0.2.0
```

---

## Quick start

```bash
# Build from source (or use an installed binary)
cargo build --release

# Run with the example config
cp config.yaml my-config.yaml   # edit upstreams and mode
./target/release/locci-proxy --config my-config.yaml
```

Or with Docker:

```bash
docker run \
  -v $(pwd)/config.yaml:/app/config.yaml:ro \
  -p 8484:8484 -p 8485:8485 \
  locci/proxy:latest
```

---

## Configuration at a glance

```yaml
mode: api_gateway   # load_balancer | api_gateway

server:
  bind_address: "0.0.0.0:8484"

logging:
  level: info       # overridden by RUST_LOG

# Upstream groups — shared by both modes
upstreams:
  users_service:
    servers: ["10.0.0.1:3000", "10.0.0.2:3000"]
    strategy: round_robin
    tls: false
    health_check:
      interval_secs: 30
      timeout_secs: 5
      path: /health

# --- api_gateway mode ---
api_gateway:
  routes:
    users_api:
      path_pattern: "^/users"
      methods: [GET, POST, PUT, DELETE]
      upstream: users_service
      strip_prefix: false
      middlewares: []
  middlewares: {}

# --- load_balancer mode ---
# load_balancer:
#   upstream: users_service

control_api:
  enabled: true
  bind_address: "0.0.0.0:8485"
  api_key: "your-api-key"
```

See [docs/USAGE.md](docs/USAGE.md) for the full configuration reference.

---

## Operation modes

### `load_balancer`

Every request is forwarded to the next healthy server in the upstream group using round-robin. No path matching — pure traffic distribution.

```
client → locci-proxy:8484 → server-1:3000
                           → server-2:3000  (round-robin)
                           → server-3:3000
```

### `api_gateway`

Request path is matched against regex route patterns. Each route forwards to a named upstream group. Routes are evaluated longest-pattern-first so catch-alls never shadow specific routes.

```
/users/*    → users_service  (10.0.0.1:3000)
/products/* → products_service (10.0.0.2:3000)
/           → web_service    (10.0.0.3:8080)
```

---

## Control API

Read-only. Send the `control_api.api_key` as a bearer token (required when the API is not on loopback):

```bash
H="Authorization: Bearer $LOCCI_API_KEY"
curl -H "$H" http://localhost:8485/api/v1/status    # mode and liveness
curl -H "$H" http://localhost:8485/api/v1/config    # live config, secrets redacted
curl -H "$H" http://localhost:8485/api/v1/metrics   # Prometheus metrics
```

To change routes or upstreams, edit the YAML and send `SIGHUP`. Details in [docs/API.md](docs/API.md).

---

## Development

Requires [just](https://github.com/casey/just):

```bash
just build       # compile debug binary
just ci          # fmt + clippy + test
just demo-gateway  # start json-server upstreams + run gateway mode
just demo-lb       # start identical instances + run lb mode
just curl-lb       # fire 6 requests and watch round-robin
just stop          # kill proxy + all upstream servers
just              # list all recipes
```

See [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md) for setup, testing and benchmarks, and [examples/README.md](examples/README.md) for the demo fixtures.

---

## Docker Compose

```bash
docker compose up -d
```

Starts locci-proxy with `config.yaml` mounted. Its labels route `PROXY_HOST` and `CONTROL_HOST` through an existing Traefik on the `locci-network` network (Traefik itself is not started). See [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md#docker-and-compose).

---

## Releases

Pushing a `v*` tag builds the binaries and the Docker image, then publishes them to GitHub Releases, Docker Hub and `s3.locci.cloud/locci-cloud/proxy/releases/<tag>/` (see [Install](#install)). Each archive has a `.sha256` next to it, and `checksums.sha256` covers all of them. The process is in [docs/RELEASE.md](docs/RELEASE.md).

---

## Documentation

| Doc | Covers |
|---|---|
| [docs/INSTALL.md](docs/INSTALL.md) | Binaries, Docker, building from source, systemd, upgrading from 0.1 |
| [docs/USAGE.md](docs/USAGE.md) | Every config field, both modes, middlewares, TLS, timeouts, logging, hot reload |
| [docs/API.md](docs/API.md) | Control API, metrics, and the responses and headers the proxy adds |
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | Design, request flows, state and reload, with diagrams ([PDF](docs/architecture.pdf)) |
| [docs/RELEASE.md](docs/RELEASE.md) | Cutting a release, the release workflow, recovering a failed run |
| [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md) | Local setup, demos, tests, benchmarks, monitoring, conventions |
| [examples/README.md](examples/README.md) | The json-server and Go demo upstreams |

---

## License

Apache 2.0 — see [LICENSE](LICENSE).
