# Multi-stage Dockerfile for gottwoapples-master.
#
# Build from the repository root using `master` as the build context:
#   docker build -f master/deploy/Dockerfile -t gottwoapples-master master
#
# Or from inside `master/`:
#   docker build -f deploy/Dockerfile -t gottwoapples-master .

FROM rust:1-bookworm AS builder

WORKDIR /build

# Copy manifest first to cache dependency downloads across code edits.
COPY Cargo.toml ./
# Stub both targets the manifest declares (lib + bin) so only dependencies build here.
RUN mkdir -p src && echo "fn main() {}" > src/main.rs && touch src/lib.rs
RUN cargo build --release && rm -rf src target/release/.fingerprint/gottwoapples-master-* target/release/deps/*gottwoapples_master*

# Copy actual source and build the release binary.
COPY src ./src
RUN touch src/main.rs src/lib.rs && cargo build --release --bin gottwoapples-master
RUN strip /build/target/release/gottwoapples-master

FROM debian:bookworm-slim AS runtime

RUN useradd --system --no-create-home --shell /usr/sbin/nologin gottwoapples

COPY --from=builder /build/target/release/gottwoapples-master /usr/local/bin/gottwoapples-master

USER gottwoapples

# Inside a container, bind 0.0.0.0:8080 and publish only to 127.0.0.1 on the host:
#   docker run -p 127.0.0.1:8080:8080 -e TRUSTED_PROXY=172.16.0.0/12,127.0.0.1 gottwoapples-master
ENV BIND_ADDR=0.0.0.0:8080
ENV RUST_LOG=gottwoapples_master=info

EXPOSE 8080

ENTRYPOINT ["/usr/local/bin/gottwoapples-master"]
