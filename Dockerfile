# syntax=docker/dockerfile:1
#
# rustroute as a static binary on an empty image.
#
# The build stage runs on the build machine's architecture and cross-compiles to the target's
# with cargo-zigbuild (Zig as the C compiler for mimalloc), so building both
# platforms needs no emulation:
#
#   docker buildx build --platform linux/amd64,linux/arm64 -t rustroute .
#
# Run it with the working directory mounted at /data:
#
#   docker run --rm -v "$PWD:/data" --user "$(id -u):$(id -g)" rustroute inspect in/monaco.osm.pbf
#
# Serve a graph over HTTP (listen on all interfaces inside the container):
#
#   docker run --rm -p 8091:8091 -v "$PWD:/data" -e RUSTROUTE_API_KEY rustroute \
#     serve out/romania.rr --listen 0.0.0.0:8091

FROM --platform=$BUILDPLATFORM rust:1.100-alpine3.24 AS build
RUN apk add --no-cache zig cargo-zigbuild \
    && rustup target add x86_64-unknown-linux-musl aarch64-unknown-linux-musl
WORKDIR /src
COPY . .
ARG TARGETARCH
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target,id=rustroute-target-$TARGETARCH \
    case "$TARGETARCH" in \
      amd64) target=x86_64-unknown-linux-musl ;; \
      arm64) target=aarch64-unknown-linux-musl ;; \
      *) echo "unsupported architecture: $TARGETARCH" >&2; exit 1 ;; \
    esac \
    && CARGO_PROFILE_RELEASE_STRIP=true \
      cargo zigbuild --release --locked -p rustroute-cli --target "$target" \
    && cp "target/$target/release/rustroute" /rustroute

FROM scratch
COPY --from=build /rustroute /rustroute
WORKDIR /data
EXPOSE 8091
ENTRYPOINT ["/rustroute"]
