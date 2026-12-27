# Releasing locci-proxy

A release is a merged release PR plus an annotated `v*` tag on its merge commit. Pushing the tag runs [`.github/workflows/release.yml`](../.github/workflows/release.yml), which builds and publishes everything. Nothing is built or uploaded by hand in the normal flow.

- [Versioning](#versioning)
- [Cutting a release](#cutting-a-release)
- [What the workflow does](#what-the-workflow-does)
- [Where releases land](#where-releases-land)
- [Checking a release](#checking-a-release)
- [When a run fails](#when-a-run-fails)
- [Secrets](#secrets)
- [Reproducing a release build](#reproducing-a-release-build)

## Versioning

[Semantic versioning](https://semver.org). Before 1.0, a minor bump (`0.2.0` to `0.3.0`) may break configs or behaviour, and a patch bump must not. Every breaking change gets a line in the CHANGELOG's **Breaking** section for that version.

A tag with a hyphen (`v0.3.0-rc.1`) is a pre-release: GitHub marks it so, and it doesn't move the `latest` Docker tag.

## Cutting a release

1. **Branch** from an up-to-date `main`: `git checkout -b release/v0.3.0`.
2. **Bump the version** in `Cargo.toml`, then run `cargo build` so `Cargo.lock` picks it up.
3. **CHANGELOG:** turn `## [Unreleased]` into `## [0.3.0] - <yyyy-mm-dd>`, leave a fresh empty `[Unreleased]` above it, and add a **Breaking** section if anything breaks. Update the compare links at the bottom (`[Unreleased]: .../compare/v0.3.0...HEAD` and `[0.3.0]: .../compare/v0.2.0...v0.3.0`).
4. **Docs:** bump `V=` in the install commands in [README.md](../README.md#install) and [INSTALL.md](INSTALL.md#pre-built-binaries), and the Docker tags.
5. **Commit** `chore: release v0.3.0`, push, and open the PR, titled `chore(release): v0.3.0 ...` and assigned to the maintainer. Wait for CI to pass.
6. **Merge** with a merge commit (not squash), subject `merge PR #<n> from <owner>/release/v0.3.0`, body `<PR title> (#<n>)`.
7. **Tag the merge commit,** only after the PR shows as merged:

   ```bash
   git checkout main && git pull
   git log -1 --format='%H %s'          # check: the merge commit of the release PR
   git tag -a v0.3.0 -m v0.3.0
   git push origin v0.3.0
   ```

Never tag first and open the release PR afterwards. The tag would point at a tree whose CHANGELOG and version say something else, and moving a published tag later would rebuild different binaries under the same name.

`just release <version>` exists but bumps, commits and pushes straight to `main` without a CHANGELOG or PR. Prefer the steps above.

## What the workflow does

Triggered by pushing a `v*` tag. It also has `workflow_dispatch`, but run it manually only against a tag ("Use workflow from" a tag). Every name in it comes from `github.ref_name`, so a run from a branch would publish under the branch name.

| Job | Runner | Does |
|---|---|---|
| `build` (x3, parallel) | ubuntu, ubuntu, macos | `cargo build --release --locked` per target. Packages `locci-proxy-<os>-<arch>.tar.gz` and its `.sha256` |
| `docker` | ubuntu | Copies the two Linux binaries into `docker/release.Dockerfile` (`distroless/static`, nonroot). Buildx assembles `linux/amd64` + `linux/arm64` and pushes to Docker Hub. No compiling, no QEMU |
| `release` | ubuntu | Writes a combined `checksums.sha256`, uploads everything to s3.locci.cloud, then creates the GitHub Release with the archives, checksums and generated notes |

Build targets:

| Target | Method | Archive |
|---|---|---|
| `x86_64-unknown-linux-musl` | `cargo zigbuild` (zig 0.16.0 as the C toolchain) | `locci-proxy-linux-amd64.tar.gz` |
| `aarch64-unknown-linux-musl` | `cargo zigbuild` | `locci-proxy-linux-arm64.tar.gz` |
| `aarch64-apple-darwin` | native | `locci-proxy-darwin-arm64.tar.gz` |

The Linux binaries are static musl builds and use mimalloc as the global allocator (`#[cfg(target_env = "musl")]` in `main.rs`), because musl's allocator serialises multi-threaded allocation.

The root `Dockerfile` builds from source and is for local use only (`just docker-build`, `compose.yaml`).

## Where releases land

| Where | What |
|---|---|
| GitHub Releases | `v0.3.0`: three archives, three `.sha256` files, `checksums.sha256`, generated notes |
| Docker Hub `locci/proxy` | `0.3.0`, `0.3`, `sha-<commit>`, and `latest` for stable tags |
| s3.locci.cloud | `locci-cloud/proxy/releases/v0.3.0/`: the same seven files, served publicly at `https://s3.locci.cloud/locci-cloud/proxy/releases/v0.3.0/<file>` |

The S3 upload uses the rustfs `rc` client (v0.1.38, checksum-verified), the same as locci-functions. `checksums.sha256` is uploaded last and marks the release as complete. If it already exists, the step leaves the release alone, so re-running a workflow never overwrites published files.

## Checking a release

```bash
gh run list --workflow release.yml --limit 1          # all jobs green?
gh release view v0.3.0 --json assets -q '.assets[].name'
docker buildx imagetools inspect locci/proxy:0.3.0    # linux/amd64 and linux/arm64

V=v0.3.0; B=https://s3.locci.cloud/locci-cloud/proxy/releases/$V
curl -fsSL "$B/checksums.sha256"
curl -fsSLO "$B/locci-proxy-linux-amd64.tar.gz" && grep linux-amd64 <(curl -fsSL "$B/checksums.sha256") | shasum -a 256 -c
```

Then follow [INSTALL.md](INSTALL.md#pre-built-binaries) on a clean machine and run `locci-proxy --version`.

## When a run fails

- **A `build` or `docker` job failed:** fix it on a branch and merge. For a fix that changes no shipped code (the workflow itself), re-run the failed jobs: `gh run rerun <id> --failed`. If shipped code changed, cut a new patch version instead of moving the tag.
- **The `release` job failed after `build` and `docker` succeeded:** the binaries and image are fine. Re-run the job with `gh run rerun <id> --failed`; the upload skips a release that is already complete. If the workflow file itself is broken for that tag, finish by hand from the run's artifacts, as was done for v0.2.0:

  ```bash
  gh run download <id> -p 'locci-proxy-*' -D dist
  cd dist && find . -name 'locci-proxy-*' -type f -exec mv {} . \;
  shasum -a 256 -c locci-proxy-*.tar.gz.sha256
  cat locci-proxy-*.tar.gz.sha256 > checksums.sha256
  # upload with rc (RC_HOST_locci set from LOCCI_S3_URL), checksums.sha256 last:
  for f in locci-proxy-*; do rc cp --overwrite=true "$f" "locci/<bucket>/proxy/releases/v0.3.0/$f"; done
  rc cp --overwrite=true --content-type text/plain checksums.sha256 locci/<bucket>/proxy/releases/v0.3.0/checksums.sha256
  gh release create v0.3.0 --verify-tag --title "Release v0.3.0" --generate-notes locci-proxy-*.tar.gz *.sha256
  ```

  Pass `rc` its options as `--flag=value`: a bare `--overwrite` takes the next argument (the file) as its value.

## Secrets

Set on the GitHub repository (Settings, then Secrets and variables, then Actions):

| Secret | Used by | Value |
|---|---|---|
| `DOCKERHUB_USERNAME` | `docker` | Docker Hub user that can push `locci/proxy` |
| `DOCKERHUB_TOKEN` | `docker` | A Docker Hub access token, not the password |
| `LOCCI_S3_URL` | `release` | `rc` host URL with credentials: `https://<access-key>:<secret-key>@s3.locci.cloud`, with both keys URL-encoded |
| `LOCCI_S3_BUCKET` | `release` | The bucket name |

`GITHUB_TOKEN` is provided by Actions. Set secrets from stdin so the values never reach shell history or logs, for example `gh secret set LOCCI_S3_BUCKET < bucket.txt`.

## Reproducing a release build

The Linux builds need no Docker and no emulation, on macOS or Linux:

```bash
# once: install zig (https://ziglang.org/download/) and cargo-zigbuild
cargo install cargo-zigbuild
rustup target add x86_64-unknown-linux-musl aarch64-unknown-linux-musl

cargo zigbuild --release --locked --target x86_64-unknown-linux-musl
cargo zigbuild --release --locked --target aarch64-unknown-linux-musl
file target/*-unknown-linux-musl/release/locci-proxy   # statically linked
```

To build the release image locally from those binaries:

```bash
mkdir -p dist/amd64 dist/arm64
cp target/x86_64-unknown-linux-musl/release/locci-proxy dist/amd64/
cp target/aarch64-unknown-linux-musl/release/locci-proxy dist/arm64/
# --load takes one platform; pick the one you will run
docker buildx build -f docker/release.Dockerfile --platform linux/arm64 --load -t locci/proxy:dev .
docker run --rm locci/proxy:dev --version
```
