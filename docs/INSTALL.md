# Installing locci-proxy

locci-proxy is one binary plus one YAML file. Pick a way to get the binary, write a config ([USAGE.md](USAGE.md)), and run it.

- [Pre-built binaries](#pre-built-binaries)
- [Docker](#docker)
- [From source](#from-source)
- [Run it as a service](#run-it-as-a-service)
- [Upgrading from 0.1](#upgrading-from-01)

## Pre-built binaries

Every release is published to [GitHub Releases](https://github.com/MikeTeddyOmondi/locci-proxy/releases) and mirrored at `https://s3.locci.cloud/locci-cloud/proxy/releases/<version>/`.

| Platform | Archive |
|---|---|
| Linux x64 (static, musl) | `locci-proxy-linux-amd64.tar.gz` |
| Linux arm64 (static, musl) | `locci-proxy-linux-arm64.tar.gz` |
| macOS Apple Silicon | `locci-proxy-darwin-arm64.tar.gz` |

Each archive holds just the `locci-proxy` binary. Next to it is a `.sha256` file, and `checksums.sha256` lists all of them.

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

Without `sudo`, move it to `~/.local/bin` and make sure that directory is on your `PATH`.

- **Linux:** the binaries are statically linked against musl and use mimalloc, so they run on any distribution, Alpine and distroless included.
- **macOS:** the binary is not notarised. `curl` does not set the quarantine flag, but a browser download does; clear it once with `xattr -d com.apple.quarantine /usr/local/bin/locci-proxy`.
- **Windows:** no build. Use Docker or WSL.

## Docker

Images for `linux/amd64` and `linux/arm64` are on Docker Hub as `locci/proxy`.

| Tag | Points to |
|---|---|
| `0.2.0` | that exact release |
| `0.2` | the newest `0.2.x` |
| `latest` | the newest stable release (pre-releases never move it) |
| `sha-<commit>` | the build of one commit |

The image is `distroless/static` running as a non-root user, with the binary at `/locci-proxy` and the working directory `/app`. It reads `/app/config.yaml` by default:

```bash
docker run -d --name locci-proxy \
  -v "$PWD/config.yaml:/app/config.yaml:ro" \
  -p 8484:8484 -p 8485:8485 \
  -e RUST_LOG=info \
  locci/proxy:0.2.0
```

Pass flags after the image name, for example `locci/proxy:0.2.0 --config /app/other.yaml`. Reload a changed config with `docker kill --signal=HUP locci-proxy`.

Inside a container, bind to `0.0.0.0`. A control API on a non-loopback address must have an `api_key`, or the proxy refuses to start (see [API.md](API.md#authentication)).

`compose.yaml` in the repo runs the proxy with Traefik labels for an existing Traefik. See [DEVELOPMENT.md](DEVELOPMENT.md#docker-and-compose).

## From source

Needs a Rust toolchain with edition 2024 support (Rust 1.85 or newer; CI uses current stable) and a C compiler.

```bash
git clone https://github.com/MikeTeddyOmondi/locci-proxy.git
cd locci-proxy
cargo build --release --locked
./target/release/locci-proxy --version
```

TLS uses rustls, so OpenSSL is not required. To build the static Linux binaries the way releases do, see [RELEASE.md](RELEASE.md#reproducing-a-release-build).

## Run it as a service

A minimal systemd unit. `ExecReload` sends `SIGHUP`, which reloads upstreams and routes without dropping connections ([USAGE.md](USAGE.md#hot-reload)).

```ini
# /etc/systemd/system/locci-proxy.service
[Unit]
Description=locci-proxy
After=network-online.target
Wants=network-online.target

[Service]
ExecStart=/usr/local/bin/locci-proxy --config /etc/locci/proxy.yaml
ExecReload=/bin/kill -HUP $MAINPID
Restart=on-failure
DynamicUser=yes
# Only needed to bind ports below 1024:
AmbientCapabilities=CAP_NET_BIND_SERVICE
Environment=RUST_LOG=info

[Install]
WantedBy=multi-user.target
```

```bash
sudo systemctl daemon-reload
sudo systemctl enable --now locci-proxy
sudo systemctl reload locci-proxy     # after editing /etc/locci/proxy.yaml
journalctl -u locci-proxy -f
```

The config file must be readable by the service user. A file that fails to load at startup stops the process with an error. A file that fails on reload is logged and the running config is kept.

## Upgrading from 0.1

0.2.0 changes behaviour in ways a 0.1 config can trip over. The full list is in the [CHANGELOG](../CHANGELOG.md#020---2026-12-27).

- **The control API is read-only.** The route and upstream write endpoints are gone. Edit the YAML and send `SIGHUP`.
- **The control API needs `api_key` off loopback.** With `bind_address: 0.0.0.0:8485` and no key, the proxy exits at startup.
- **Route `methods` are enforced.** Methods not listed get `405` where 0.1 forwarded them. Use `methods: []` to allow any.
- **`tls: true` upstreams really use TLS now.** Set `sni` when the servers are IP addresses.
- **Release assets are `.tar.gz` archives**, not bare binaries. Update download scripts.
