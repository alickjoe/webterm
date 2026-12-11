# syntax=docker/dockerfile:1
FROM rust:1-alpine AS builder

WORKDIR /app

# Cache dependency builds separately from application sources.
# Behind a TLS-intercepting proxy, provide a CA bundle for crates.io:
#   docker build --secret id=cacert,src=/etc/ssl/certs/ca-certificates.crt .
COPY Cargo.toml Cargo.lock ./
RUN --mount=type=secret,id=cacert,required=false \
    if [ -s /run/secrets/cacert ]; then export CARGO_HTTP_CAINFO=/run/secrets/cacert; fi \
    && mkdir src && echo 'fn main() {}' > src/main.rs && touch src/lib.rs \
    && cargo fetch --locked \
    && cargo build --release --locked --offline \
    && rm -rf src

COPY src ./src
RUN touch src/main.rs src/lib.rs && cargo build --release --locked --offline

FROM alpine:3

# No extra packages needed: busybox wget serves the compose healthcheck and the
# binary handles SIGTERM/SIGINT itself (graceful shutdown) when running as PID 1.
RUN mkdir -p /app/data
WORKDIR /app
COPY --from=builder /app/target/release/webterm-backend /usr/local/bin/webterm-backend

ENV NODE_ENV=production \
    PORT=3000 \
    ROCKSDB_PATH=/app/data/rocksdb

EXPOSE 3000

# Runs as root like the previous Node image so existing data volumes stay writable.
CMD ["webterm-backend"]
