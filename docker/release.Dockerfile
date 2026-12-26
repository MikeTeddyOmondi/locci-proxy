# The release workflow builds statically linked musl binaries and copies one in;
# nothing is compiled here, so buildx needs no QEMU emulation for arm64.
#
# distroless/static rather than scratch: it supplies CA certificates (TLS upstreams),
# /etc/passwd and tzdata, and runs as nonroot.
FROM gcr.io/distroless/static-debian12:nonroot

# Set by buildx per platform; the workflow lays the binaries out to match.
ARG TARGETARCH

COPY dist/${TARGETARCH}/locci-proxy /locci-proxy

# The default --config is ./config.yaml, so mount it at /app/config.yaml.
WORKDIR /app
# Proxy port | Control API port
EXPOSE 8484 8485
ENTRYPOINT ["/locci-proxy"]
