# API reference

locci-proxy exposes two HTTP surfaces:

- **The control API**, a small read-only JSON and Prometheus API on `control_api.bind_address`.
- **The proxy listener** on `server.bind_address`, which forwards traffic. This page also lists the responses and headers the proxy itself produces there.

- [Control API](#control-api)
  - [Authentication](#authentication)
  - [GET /api/v1/status](#get-apiv1status)
  - [GET /api/v1/config](#get-apiv1config)
  - [GET /api/v1/metrics](#get-apiv1metrics)
- [Metrics](#metrics)
- [Proxy responses and headers](#proxy-responses-and-headers)

## Control API

Enabled with `control_api.enabled: true`. It runs in its own thread, separate from the proxy workers, and its port is bound at startup: if the port is taken, the proxy exits instead of running without it.

The API is **read-only by design**. Proxy state comes only from the YAML file (see [USAGE.md](USAGE.md#hot-reload)), so there are no write endpoints. Only `GET` is routed. Any other method gets `405`, and unknown paths get `404` with an empty body.

| Method | Path | Returns |
|---|---|---|
| GET | `/api/v1/status` | Mode and liveness, JSON |
| GET | `/api/v1/config` | The live config, secrets redacted, JSON |
| GET | `/api/v1/metrics` | Prometheus text format |

### Authentication

With `control_api.api_key` set, every request needs:

```
Authorization: Bearer <api_key>
```

A missing or wrong token gets:

```http
HTTP/1.1 401 Unauthorized
content-type: application/json

{"error":"unauthorized"}
```

- The comparison is constant-time.
- On a loopback address (`127.0.0.1`, `::1`, `localhost`) the key is optional.
- On any other address it's required: the proxy refuses to start without it.
- A key shorter than 32 characters on a non-loopback address logs a warning. The example configs ship a demo key (`admin-key-12345`): replace it before exposing the port.
- `control_api` changes need a restart, so a new key takes effect only after one.

```bash
curl -H "Authorization: Bearer $LOCCI_API_KEY" http://127.0.0.1:8485/api/v1/status
```

### GET /api/v1/status

```json
{
  "status": "running",
  "mode": "ApiGateway",
  "lb_enabled": false,
  "gateway_enabled": true
}
```

| Field | Values |
|---|---|
| `status` | always `running` while the process serves requests |
| `mode` | `LoadBalancer` or `ApiGateway` |
| `lb_enabled`, `gateway_enabled` | exactly one is `true` |

Good for a liveness probe. It checks that the process is up, not that any upstream is healthy.

### GET /api/v1/config

The config the proxy is running now, after any reloads, as JSON. The field names are the YAML ones, and unset optional fields appear as `null`. Every `api_key` and `jwt_secret` value is replaced with `"[redacted]"`.

```json
{
  "mode": "api_gateway",
  "server": { "bind_address": "0.0.0.0:8484", "workers": null, "tls": null, "...": "..." },
  "upstreams": {
    "users_service": { "servers": ["127.0.0.1:3001"], "strategy": "round_robin", "tls": false, "sni": null, "health_check": { "interval_secs": 10, "timeout_secs": 2, "path": "/users" } }
  },
  "api_gateway": { "routes": { "...": "..." }, "middlewares": { "authentication": { "jwt_secret": "[redacted]", "excluded_paths": ["/health"] } } },
  "control_api": { "enabled": true, "bind_address": "0.0.0.0:8485", "api_key": "[redacted]" }
}
```

Use it after a `SIGHUP` to confirm the reload took. `mode`, `server`, `logging` and `control_api` always show the values from startup, because a reload keeps them.

### GET /api/v1/metrics

Prometheus text exposition format (`text/plain; version=0.0.4`). Behind the same bearer auth as the other endpoints, so give Prometheus the key:

```yaml
scrape_configs:
  - job_name: locci-proxy
    metrics_path: /api/v1/metrics
    authorization:
      type: Bearer
      credentials_file: /etc/prometheus/locci-proxy.key
    static_configs:
      - targets: ["proxy-1:8485", "proxy-2:8485"]
```

[`monitoring/`](../monitoring) has a ready Prometheus and Grafana setup with a dashboard (`just monitor`).

## Metrics

All four metric families are registered at startup, so they show up in the first scrape before any traffic arrives.

| Metric | Type | Labels | Meaning |
|---|---|---|---|
| `locci_requests_total` | counter | `mode`, `upstream`, `status` | Requests answered without a proxy error, by status code |
| `locci_request_duration_seconds` | histogram | `mode`, `upstream` | Time from receiving the request to finishing the response |
| `locci_errors_total` | counter | `mode`, `error_type` | Requests that failed or were rejected |
| `locci_upstream_health` | gauge | `upstream`, `server` | 1 if the server is in the rotation, 0 if a health check took it out |

Label values:

- **`mode`:** `lb` or `gateway`.
- **`upstream`:** the upstream group name, or `unknown` when the request never reached one (a `405`, or a middleware rejection).
- **`status`:** the HTTP status sent to the client, as a string.
- **`error_type`:**
  - `upstream_error`: anything that failed inside the proxy pipeline, including no matching route (`404`), connect failures (`502`) and no healthy server (`500`).
  - `rate_limited`: answered `429`.
  - `unauthorized`: answered `401`.

Histogram buckets: 1, 5, 10, 25, 50, 100, 250, 500 ms, 1 s, 5 s.

`locci_upstream_health` is read from the live pools at each scrape, so it follows health checks and reloads: a server removed from the config disappears from the output. The `server` label is the resolved `ip:port`, so a hostname that resolves to two addresses gives two series. Without `health_check` every server reports 1.

Useful queries:

```promql
# Requests per second by upstream
sum by (upstream) (rate(locci_requests_total[5m]))

# 5xx ratio
sum(rate(locci_requests_total{status=~"5.."}[5m])) / sum(rate(locci_requests_total[5m]))

# p95 latency by upstream
histogram_quantile(0.95, sum by (le, upstream) (rate(locci_request_duration_seconds_bucket[5m])))

# Rejections by reason
sum by (error_type) (rate(locci_errors_total[5m]))

# Servers out of the rotation, per group (alert when > 0)
count by (upstream) (locci_upstream_health == 0)
```

## Proxy responses and headers

What a client can get from the proxy itself, as opposed to the upstream:

| Status | Mode | When |
|---|---|---|
| `404 Not Found` | gateway | No route's `path_pattern` matches the path |
| `405 Method Not Allowed` | gateway | A pattern matches but no matching route allows the method. The `Allow` header lists the methods those routes accept |
| `429 Too Many Requests` | gateway | `rate_limit` middleware: the client's bucket is empty |
| `401 Unauthorized` | gateway | `auth` middleware: no `Bearer` token, a bad signature, or an expired token |
| `204 No Content` | gateway | `cors` middleware answering a preflight |
| `500 Internal Server Error` | both | The upstream group has no healthy server |
| `502 Bad Gateway` | both | Connecting to the upstream failed or timed out, or the upstream connection broke mid-request |

These responses have an empty body.

Headers the proxy adds or changes:

| Header | Direction | Value |
|---|---|---|
| `x-request-id` | to the upstream | A new UUID v4 per request, also logged as `request_id`. Replaces any incoming value. Not returned to the client. |
| `Host` | to the upstream | Set to the group's `sni` name for `tls: true` upstreams; passed through unchanged otherwise |
| `Access-Control-Allow-Origin`, `Vary: Origin` | to the client | Added by the `cors` middleware for allowed origins |
| `Access-Control-Allow-Methods`, `Access-Control-Allow-Headers` | to the client | On `cors` preflight responses |

The request line is always sent upstream in origin form (`GET /path?query HTTP/1.1`), even when the client sent an absolute URI. With `strip_prefix: true`, the matched prefix is removed from the path and the query string is kept.
