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
ARG TARGETARCH
RUN case "$TARGETARCH" in \
      amd64) echo x86_64-unknown-linux-musl ;; \
      arm64) echo aarch64-unknown-linux-musl ;; \
      *) echo "unsupported architecture: $TARGETARCH" >&2; exit 1 ;; \
    esac > /target
ENV CARGO_PROFILE_RELEASE_STRIP=true

# Compile the dependencies in a layer of their own, against empty crates. It is reused until a
# manifest or Cargo.lock changes. CI keeps layers between runs, but not cache mounts.
COPY Cargo.toml Cargo.lock ./
COPY crates/reroute-engine/Cargo.toml crates/reroute-engine/
COPY crates/rustroute-cli/Cargo.toml crates/rustroute-cli/
COPY crates/rustroute-core/Cargo.toml crates/rustroute-core/
COPY crates/rustroute-osm/Cargo.toml crates/rustroute-osm/
RUN mkdir crates/reroute-engine/src crates/rustroute-cli/src crates/rustroute-core/src crates/rustroute-osm/src \
    && echo 'fn main() {}' > crates/reroute-engine/src/main.rs \
    && echo 'fn main() {}' > crates/rustroute-cli/src/main.rs \
    && touch crates/reroute-engine/src/lib.rs crates/rustroute-core/src/lib.rs crates/rustroute-osm/src/lib.rs \
    && cargo zigbuild --release --locked -p rustroute-cli -p reroute-engine --target "$(cat /target)"

# Cargo compares modification times, and the real sources can be older than the empty ones.
# The build output is removed so that it does not end up in the layer cache.
COPY crates/ crates/
RUN find crates -name '*.rs' -exec touch {} + \
    && cargo zigbuild --release --locked -p rustroute-cli -p reroute-engine --target "$(cat /target)" \
    && cp "target/$(cat /target)/release/rustroute" /rustroute \
    && cp "target/$(cat /target)/release/reroute-engine" /reroute-engine \
    && rm -rf target

FROM scratch
COPY --from=build /rustroute /rustroute
COPY --from=build /reroute-engine /reroute-engine
WORKDIR /data
EXPOSE 8091
ENTRYPOINT ["/rustroute"]
