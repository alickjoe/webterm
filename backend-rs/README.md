# WebTerm backend (Rust)

English | [简体中文](./README.zh-CN.md)

A Rust implementation of the WebTerm backend (axum + tokio + russh). It is a
**drop-in replacement** for the legacy Node.js backend in [`../backend`](../backend):

- The HTTP API is the same: routes, status codes, JSON shapes, zod-style validation errors and the SSE event format. The frontend and nginx need no changes.
- It reads and writes the **same LevelDB data directory**, so you can switch back and forth on one data volume.
- The Docker image is about 26 MB, against several hundred MB for Node, and it starts in milliseconds.

The full contract and the list of known deviations are in [docs/SPEC-rust-backend.md](../docs/SPEC-rust-backend.md).

## Tech stack

| Concern | Crate |
|---|---|
| HTTP / routing | axum 0.8, tower-http |
| Async runtime | tokio |
| SSH / SFTP | russh, russh-sftp |
| Storage | rusty-leveldb (on-disk format compatible with Node `classic-level`) |
| Auth | jsonwebtoken (HS256), bcrypt (12 rounds) |
| Credential encryption | aes-gcm + hkdf/sha2 (AES-256-GCM, HKDF-SHA256 per-user keys) |
| Logging | tracing (JSON in production) |

## Layout

```
backend-rs/
├── src/
│   ├── main.rs          # entry: logging, DB open, graceful shutdown
│   ├── app.rs           # router, security headers, CORS, body limit, 404 fallback
│   ├── config.rs        # environment variables
│   ├── error.rs         # ApiError -> JSON response
│   ├── extract.rs       # AuthUser (Bearer header or ?token=), JSON/query extractors
│   ├── validate.rs      # zod-compatible validation issues
│   ├── models.rs        # User / Connection / history records
│   ├── routes/          # auth, connections, history, terminal (SSE), sftp
│   └── services/        # auth, crypto, db, ssh, terminal, sftp
├── tests/
│   ├── api.rs           # router-level tests (no network)
│   ├── compat.rs        # reads LevelDB / bcrypt / JWT / AES-GCM produced by Node
│   ├── fixtures/        # Node-generated fixtures (see scripts/gen-fixtures.mjs)
│   └── e2e/             # differential TS-vs-Rust E2E with a real OpenSSH server
├── scripts/gen-fixtures.mjs
└── Dockerfile
```

## Running locally

Requires a recent stable Rust toolchain (edition 2024).

```bash
cd backend-rs
cargo run                    # listens on :3000; the Vite dev proxy works unchanged
```

Data goes to `./data/rocksdb` by default. Point `ROCKSDB_PATH` at an existing
directory to reuse data written by the Node backend. Stop the Node backend first,
because LevelDB allows only one process at a time.

## Configuration

| Variable | Default | Description |
|---|---|---|
| `PORT` | `3000` | Listen port |
| `NODE_ENV` | `development` | `production` switches to JSON logs at `info` level. A warning is logged whenever the built-in dev secrets are in use |
| `MASTER_SECRET` | dev default | Master key for credential encryption (≥ 32 chars). **Must match the value used by the Node backend** to decrypt existing data |
| `JWT_SECRET` | dev default | JWT signing secret. Keeping the same value keeps issued tokens valid |
| `JWT_EXPIRES_IN` | `24h` | `ms` format: `30m`, `12h`, `7d`, …; a bare number means milliseconds |
| `ROCKSDB_PATH` | `./data/rocksdb` | LevelDB directory (`/app/data/rocksdb` in Docker) |
| `MAX_SESSIONS_PER_USER` | `5` | Concurrent terminal sessions per user |
| `SESSION_TIMEOUT_MINUTES` | `30` | Idle timeout for terminal sessions |
| `CORS_ORIGIN` | `*` | Value of `Access-Control-Allow-Origin`, as in the Node backend |
| `RUST_LOG` | – | Optional tracing filter, e.g. `webterm_backend=debug` |

## Docker

```bash
docker build -t webterm-backend-rs backend-rs
```

The root `docker-compose.yml` builds this image as the `backend` service.

On networks that intercept TLS, pass the corporate CA bundle as an optional
BuildKit secret so that cargo can download crates:

```bash
docker build --secret id=cacert,src=/etc/ssl/certs/ca-certificates.crt -t webterm-backend-rs backend-rs
```

## Migrating from / rolling back to the Node backend

1. Keep `MASTER_SECRET` and `JWT_SECRET` unchanged.
2. In `docker-compose.yml`, set `backend.build` to `./backend-rs` (the default now), then run `docker compose up -d --build backend`.
3. To roll back, set it to `./backend` and rebuild. Both backends share the `webterm-data` volume, and data written by either one can be read by the other.

## Tests

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test                       # unit + API + Node-compatibility tests
tests/e2e/run-e2e.sh             # needs Docker; builds both backends
```

`run-e2e.sh` does the following:

1. Starts an OpenSSH container.
2. Runs [`tests/e2e/scenario.mjs`](tests/e2e/scenario.mjs) against the TypeScript backend and then against the Rust backend. The scenario covers every endpoint: auth, connections, history, terminal SSE/input/resize, and every SFTP operation.
3. Diffs the normalized transcripts, which must be identical.
4. Checks TS → Rust → TS data migration on one volume.

Useful environment variables for the script:

- `SKIP_BUILD=1`, `RS_IMAGE` and `TS_IMAGE` reuse prebuilt images.
- `DOCKER_BUILD_ARGS` passes extra build flags, such as the `--secret` above.
- Results are written to `tests/e2e/out/`.

To regenerate the Node fixtures, which only needs Docker, run this from the repository root:

```bash
docker run --rm -v "$PWD/backend-rs:/work" -w /work/scripts node:20 \
  sh -c "npm i --no-save --no-package-lock --silent level@8 bcrypt@5 jsonwebtoken@9 && node gen-fixtures.mjs; rm -rf node_modules"
```
