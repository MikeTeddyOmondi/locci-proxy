# Using locci-proxy

locci-proxy runs in one of two modes, chosen by `mode` in a YAML file:

- **`load_balancer`** sends every request to the next healthy server of one upstream group.
- **`api_gateway`** matches each request against routes (path regex and method), runs the route's middlewares, and forwards it to that route's upstream group.

The YAML file is the only source of state. There is no database, and the control API can't change anything. Every instance started from the same file behaves the same, so you scale out by running more copies. To change routing, edit the file and send `SIGHUP`.

- [Running it](#running-it)
- [Configuration reference](#configuration-reference)
- [Upstreams](#upstreams)
- [Load balancer mode](#load-balancer-mode)
- [API gateway mode](#api-gateway-mode)
- [Middlewares](#middlewares)
- [TLS](#tls)
- [Timeouts and connection pooling](#timeouts-and-connection-pooling)
- [Logging](#logging)
- [Hot reload](#hot-reload)
- [Running several instances](#running-several-instances)
- [Known limitations](#known-limitations)

## Running it

```bash
locci-proxy --config config.yaml
```

```
locci-proxy [OPTIONS]

  -c, --config <FILE>   YAML config file [default: config.yaml]
      --mode <MODE>     Override mode: lb | gateway
      --bind <ADDR>     Override server.bind_address, e.g. 0.0.0.0:8080
  -h, --help
  -V, --version
```

Flags win over the file. A `.env` file in the working directory is loaded at startup, before anything else, so `RUST_LOG` can live there.

Startup stops with `error: ...` on stderr and exit code 1 if:
- the file can't be read or parsed,
- the section for the chosen mode is missing,
- a route names an unknown upstream or middleware,
- a regex doesn't compile, or an upstream group has no servers,
- a TLS cert or key file is missing,
- the control API is on a non-loopback address without `api_key`, or its port is taken.

Stopping: `SIGTERM` starts Pingora's graceful shutdown, which stops accepting connections and lets in-flight requests finish, so the process can take a while to exit. Use `SIGKILL` when you need it gone at once.

## Configuration reference

Every field, with its default. Fields marked required must be present even when empty.

```yaml
mode: api_gateway                  # required: load_balancer | api_gateway

server:                            # required
  bind_address: "0.0.0.0:8484"     # required: proxy listener, host:port
  workers: 4                       # Pingora worker threads (default: 1)
  tls:                             # serve HTTPS instead of HTTP
    cert_path: ./certs/cert.pem
    key_path: ./certs/key.pem
  upstream_connect_timeout_secs: 5 # TCP connect to an upstream (default: none)
  upstream_read_timeout_secs: 30   # wait for upstream response data (default: none)
  connection_pool:
    max_idle: 128                  # idle keepalive connections kept (Pingora default 128)
    idle_timeout_secs: 60          # close pooled connections idle this long (default: never)
    connect_timeout_secs: 5        # wins over upstream_connect_timeout_secs

logging:
  level: info                      # trace | debug | info | warn | error; RUST_LOG wins

upstreams:                         # required: named groups, shared by both modes
  users_service:
    servers: ["10.0.0.1:3000", "10.0.0.2:3000"]   # required, host:port, no scheme
    strategy: round_robin          # required; only round robin is implemented
    tls: false                     # connect to the servers over TLS
    sni: api.example.com           # TLS name; default: host of the first server
    health_check:
      interval_secs: 10            # required in the block
      timeout_secs: 2              # required in the block; not applied yet
      path: /health                # HTTP GET this path; omit for a TCP connect check

load_balancer:                     # required when mode: load_balancer
  upstream: users_service

api_gateway:                       # required when mode: api_gateway
  routes:                          # required (may be empty)
    users:
      path_pattern: "^/users"      # required: regex on the path (no query string)
      methods: [GET, POST]         # required: [] allows any method
      upstream: users_service      # required: a key of upstreams
      strip_prefix: false          # remove the matched part before forwarding
      timeout_secs: 30             # read timeout for this route
      middlewares: [cors, rate_limit, auth]   # required (may be empty), run in order
  middlewares:                     # required (may be {})
    rate_limiting: { requests_per_minute: 600, burst_size: 50, key_header: X-Real-IP }
    authentication: { jwt_secret: "change-me", excluded_paths: [/health] }
    cors: { allowed_origins: ["https://app.example.com"], allowed_methods: [GET, POST], allowed_headers: [Authorization, Content-Type] }

control_api:                       # required
  enabled: true                    # required
  bind_address: "127.0.0.1:8485"   # required
  api_key: "a-long-random-string"  # required when bind_address is not loopback
```

Working examples: [`config.yaml`](../config.yaml) (gateway), [`examples/config-gateway.yaml`](../examples/config-gateway.yaml) and [`examples/config-lb.yaml`](../examples/config-lb.yaml).

## Upstreams

An upstream group is a named list of servers. Both modes refer to groups by name, so you define pools once.

- **Addresses** are `host:port` with no scheme (`10.0.0.1:3000`, `api.internal:8080`, `[::1]:3000`). Hostnames are resolved when the pool is built (at startup or on reload), not per request.
- **Selection** is round robin over the servers currently marked healthy.
- **Health checks** run only when `health_check` is set: one background task per group probes every server each `interval_secs`. With `path`, a server is healthy when `GET <path>` returns exactly `200`; without it, a TCP connect is enough. One failed check takes a server out of the rotation, and one passing check brings it back.
- **Without `health_check`**, every server stays in the rotation and a dead one shows up as `502` responses.
- If every server in a group is unhealthy, requests to it get `500`.

## Load balancer mode

```yaml
mode: load_balancer
upstreams:
  app:
    servers: ["10.0.1.10:8080", "10.0.1.11:8080", "10.0.1.12:8080"]
    strategy: round_robin
    health_check: { interval_secs: 10, timeout_secs: 2, path: /health }
load_balancer:
  upstream: app
control_api: { enabled: true, bind_address: "127.0.0.1:8485" }
server: { bind_address: "0.0.0.0:8484" }
```

Every request on `server.bind_address` goes to the next healthy server in `app`. There's no routing and there are no middlewares. Method, path, query, headers and body pass through unchanged, except that the proxy adds `x-request-id`, sets `Host` for TLS upstreams, and rewrites absolute-form request lines (`GET http://host/path`) to origin form (`GET /path`).

## API gateway mode

```yaml
api_gateway:
  routes:
    users_read:
      path_pattern: "^/api/users"
      methods: [GET]
      upstream: users_service
      strip_prefix: true
      middlewares: [cors, rate_limit]
    users_write:
      path_pattern: "^/api/users"
      methods: [POST, PUT, DELETE]
      upstream: users_service
      strip_prefix: true
      middlewares: [cors, rate_limit, auth]
    web:
      path_pattern: "^/"
      methods: []
      upstream: web_service
      middlewares: []
  middlewares: { ... }
```

**Matching.** Routes are tried longest `path_pattern` first, whatever their order in the file, so `^/api/users` beats `^/`. A route matches when its regex matches the path and its `methods` contain the request method (case-insensitive, `[]` allows any). The first route that matches both wins, so two routes can share a path with different methods and middlewares, as above.

| Situation | Response |
|---|---|
| No route's pattern matches the path | `404`, empty body |
| A pattern matches, but no matching route allows the method | `405` with `Allow: <methods>` |
| `OPTIONS` on a route that lists `cors` | allowed, so preflights reach the cors middleware |

**Regex syntax** is Rust's [`regex`](https://docs.rs/regex) crate, matched anywhere in the path unless anchored, so start patterns with `^`. Matching uses the path only; the query string is forwarded but never matched.

**strip_prefix.** With `strip_prefix: true`, the part of the path the pattern matched is removed before forwarding: `^/api` turns `/api/users?page=2` into `/users?page=2`. If nothing is left, `/` is sent.

**timeout_secs** sets the upstream read timeout for this route and wins over `server.upstream_read_timeout_secs`.

## Middlewares

Configure each middleware once under `api_gateway.middlewares`, then list it by name on the routes that need it. They run in the order listed, before anything is forwarded. A route that names an unknown middleware, or one that isn't configured, stops startup (or the reload), so a typo can't leave a route unprotected.

| Name on a route | Config section | Rejects with |
|---|---|---|
| `rate_limit` or `rate_limiting` | `rate_limiting` | `429 Too Many Requests` |
| `auth` or `authentication` | `authentication` | `401 Unauthorized` |
| `cors` | `cors` | answers preflights itself with `204` |

Put `cors` first so browser preflights are answered before `auth` asks them for a token.

### rate_limiting

```yaml
rate_limiting:
  requests_per_minute: 600   # refill rate
  burst_size: 50             # bucket size (default: requests_per_minute)
  key_header: X-Real-IP      # what identifies a client (default: the connection's IP)
```

A token bucket per client key. Each request takes a token. Tokens refill at `requests_per_minute / 60` per second, up to `burst_size`.

- **The key** is the value of `key_header` if the request has it, otherwise the client IP. For a comma-separated header such as `X-Forwarded-For`, the last entry is used: the one your nearest proxy appended, which a client can't forge.
- **Behind a load balancer** the connection IP is the balancer's, so every client would share one bucket. Set `key_header` to a header your edge sets or overwrites (`X-Real-IP`, `CF-Connecting-IP`).
- **Keying on an API key header** limits honest clients only, unless `auth` checks that key on the same route. Otherwise a client can send a new value with every request.
- **Limits are per instance.** No shared store, by design. With N instances behind a balancer, the effective limit is N times the configured one.
- **Memory** tracks recently active clients only: buckets that have fully refilled are dropped, checked at most once a minute.

### authentication

```yaml
authentication:
  jwt_secret: "change-me"            # HS256 shared secret, required and non-empty
  excluded_paths: [/health, /public] # exact path or anything below it
```

Requires `Authorization: Bearer <jwt>`, where the token is signed with HS256 using `jwt_secret` and has an `exp` claim in the future. The token's claims aren't forwarded or checked further. `excluded_paths` skip the check for the exact path and its sub-paths (`/health` covers `/health/live`, not `/healthz`).

### cors

```yaml
cors:
  allowed_origins: ["https://app.example.com"]   # or ["*"]
  allowed_methods: [GET, POST, PUT, DELETE]
  allowed_headers: [Authorization, Content-Type]
```

- **Allowed `Origin`:** the response gets `Access-Control-Allow-Origin: <origin>` and `Vary: Origin`. With `"*"` in the list, it gets `*`.
- **Preflight** (`OPTIONS` with `Access-Control-Request-Method`): answered with `204` and the allowed methods and headers, without reaching the upstream.
- **Origin not allowed:** the request still goes through, just without CORS headers, so the browser blocks the response.

## TLS

**Terminating TLS at the proxy.** Set `server.tls`, and the listener on `bind_address` serves HTTPS (rustls) instead of HTTP. Both files must exist at startup. For local testing, `just certs` writes a self-signed certificate for `localhost` to `certs/`.

```yaml
server:
  bind_address: "0.0.0.0:8443"
  tls: { cert_path: /etc/locci/tls/cert.pem, key_path: /etc/locci/tls/key.pem }
```

Certificates are read at startup only. After renewing them, restart the proxy; `SIGHUP` doesn't reload `server`.

**TLS to upstreams.** Set `tls: true` on the group. The upstream certificate is verified against `sni`, which defaults to the host of the first server. Set it explicitly when servers are IPs or have different names. For TLS upstreams the `Host` header sent upstream is set to the `sni` name. HTTP health checks for the group use TLS too.

```yaml
upstreams:
  payments:
    servers: ["10.0.2.5:443", "10.0.2.6:443"]
    strategy: round_robin
    tls: true
    sni: payments.internal
```

## Timeouts and connection pooling

| Setting | Applies to | Default |
|---|---|---|
| `server.connection_pool.connect_timeout_secs` | TCP (and TLS) connect to an upstream | falls back to `upstream_connect_timeout_secs` |
| `server.upstream_connect_timeout_secs` | same, when the pool setting is unset | none |
| route `timeout_secs` | waiting for upstream response data, one route | falls back to `upstream_read_timeout_secs` |
| `server.upstream_read_timeout_secs` | same, every route and LB mode | none |
| `server.connection_pool.idle_timeout_secs` | closing idle pooled connections | never |
| `server.connection_pool.max_idle` | idle keepalive connections kept for reuse | 128 |

A connect failure or timeout answers `502`. Set both connect and read timeouts in production: without them a hung upstream holds the client connection open.

## Logging

Logs go to stdout. The level comes from, in order: `RUST_LOG` (environment or `.env`), then `logging.level`, then `info`.

```bash
RUST_LOG=locci_proxy=debug,pingora_core=warn locci-proxy -c config.yaml
```

Each request logs one line at `info`, and an upstream error logs at `warn`:

```
INFO locci_proxy::services::gateway: request request_id=1c0e... path=/users method=GET upstream=users_service server=10.0.0.1:3000 status=200 duration_ms=3
WARN locci_proxy::services::gateway: upstream error request_id=0706... path=/dead method=GET upstream=dead server=127.0.0.1:3092 error_type="ConnectRefused"
```

`request_id` is a UUID v4, also sent to the upstream as `x-request-id`, so upstream logs can be joined with proxy logs. It isn't returned to the client.

## Hot reload

```bash
kill -HUP <pid>                       # or: systemctl reload locci-proxy
docker kill --signal=HUP locci-proxy  # in Docker
```

On `SIGHUP` the proxy re-reads the file given by `--config`, builds and validates the new state, then swaps it in atomically. Nothing is dropped: open connections stay up, and requests already in flight finish with the config they started with.

| Reloaded on SIGHUP | Needs a restart |
|---|---|
| `upstreams` | `mode` |
| `load_balancer` | `server` (bind address, TLS, workers, timeouts, pool) |
| `api_gateway` routes and middlewares | `logging` |
| | `control_api` |

- **Unchanged groups keep their pool:** a group whose settings didn't change keeps its pool, health state included. Changed or new groups get a fresh pool.
- **A bad file changes nothing:** the log shows `reload failed, keeping current config: <reason>`.
- **Check what's live** with `GET /api/v1/config` on the control API ([API.md](API.md)).

## Running several instances

The design target is many identical, stateless instances behind a TCP or HTTP load balancer, or as replicas in an orchestrator:

- Ship the same YAML to every instance (config management, a ConfigMap, a baked image) and send each one `SIGHUP` after changing it.
- Nothing is shared between instances: rate limits are per instance, and so are health checks.
- Scrape each instance's `/api/v1/metrics` separately.

## Known limitations

These are accepted by the config but not implemented yet:

- **`strategy`** is required, but every group uses round robin.
- **`health_check.timeout_secs`** is required in the block but not applied; checks use Pingora's defaults (a 1 second connect timeout).
- **`locci_upstream_health`** is set to 1 for every server at startup and is not updated by health checks ([API.md](API.md#metrics)).
- **Subcommands** shown by `--help` (`start`, `status`, `add-route`, `remove-route`, `add-upstream`, `remove-upstream`) are leftovers and do nothing: the proxy starts normally whatever subcommand is given. State changes go through the YAML file.
- **`--help` lists `hybrid` for `--mode`**; only `lb` and `gateway` are accepted.
