# GotTwoApples MP dedicated server (gottwoapples-mp-server) for Linux.
#
# Build from the repository root (it needs mp-server/ and crates/gottwoapples-mp-proto/):
#   docker build -f mp-server/deploy/Dockerfile -t gottwoapples-mp-server .
# or use mp-server/deploy/docker-compose.yml.

FROM rust:1-bookworm AS builder

WORKDIR /build

# Only the two crates the server needs, in a tiny workspace of their own (the repository's
# root workspace also holds Windows-only crates).
COPY crates/gottwoapples-mp-proto crates/gottwoapples-mp-proto
COPY mp-server mp-server
RUN printf '[workspace]\nmembers = ["mp-server", "crates/gottwoapples-mp-proto"]\nresolver = "3"\n' > Cargo.toml
RUN cargo build --release -p gottwoapples-mp-server --bin gottwoapples-mp-server \
    && strip target/release/gottwoapples-mp-server

FROM debian:bookworm-slim AS runtime

RUN useradd --system --no-create-home --shell /usr/sbin/nologin gottwoapples
COPY --from=builder /build/target/release/gottwoapples-mp-server /usr/local/bin/gottwoapples-mp-server

USER gottwoapples
WORKDIR /tmp

# Settings come from environment variables (see docker-compose.yml / .env.example).
ENV MP_PORT=27460
EXPOSE 27460/udp

ENTRYPOINT ["/usr/local/bin/gottwoapples-mp-server", "--no-tunnel", "--no-upnp"]
