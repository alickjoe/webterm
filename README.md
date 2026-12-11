# WebTerm

English | [简体中文](./README.zh-CN.md)

WebTerm is an SSH terminal that runs in the browser. It offers real-time terminal sessions, SFTP file management and an online code editor.

The backend is written in **Rust** (axum + russh) and lives in [`backend-rs/`](./backend-rs). The original Node.js/Express backend in [`backend/`](./backend) is kept as a drop-in fallback. Both backends expose the same API and share the same data format. See [docs/SPEC-rust-backend.md](./docs/SPEC-rust-backend.md) for details.

---

## Features

### Multi-Host Connection
- Connect to several SSH hosts at the same time.
- Switch between hosts with browser-style tabs.
- Switching hosts does not interrupt existing sessions.
- Each host has its own terminal and SFTP workspace.
- Add a new connection from the dashboard and switch straight to its workspace.

### Command History
- Executed commands are saved automatically (up to 15).
- History persists across sessions and is shared by all connected hosts.
- Duplicates are removed: only the most recent occurrence of each command is kept.
- The history button gives quick access to the list.
- A selected command is filled into the terminal, ready to run.
- History is isolated per user for privacy.

### SSH Connection Management
- Save multiple SSH connection profiles.
- Authenticate with a password or an SSH private key.
- Test a connection before using it (10 s timeout).
- Credentials are stored encrypted with AES-256-GCM.

### SFTP File Management
- Browse and navigate remote directories.
- Upload (up to 100 MB) and download files.
- Create, delete and rename files and directories.
- See each file's permissions, size and modification time.

### Online File Editor
- Code editor built on CodeMirror 6.
- Syntax highlighting for 20+ file types:
  - Config files: JSON, YAML, TOML, XML, INI, Nginx, Dockerfile, Shell, .env
  - Programming languages: JavaScript, TypeScript, Python, Go, SQL, HTML, CSS, Markdown
- Prettier formatting for JSON, YAML, JS/TS, HTML, CSS, Markdown and more.
- Line numbers, code folding, bracket matching and auto-completion.
- Keyboard shortcuts: `Ctrl+S` to save, `Ctrl+Shift+F` to format, `Esc` to close.
- Files are limited to 1 MB, and binary files are detected and rejected.
- Warns you about unsaved changes.

### Unicode & UTF-8 Support
- Full support for CJK characters (Chinese, Japanese, Korean).
- Emoji support.
- Special symbols and international characters work.
- Reliable encoding and decoding via TextEncoder/TextDecoder.

### User Authentication
- User registration and login.
- JWT token authentication (24 h expiry by default).
- Passwords are hashed with bcrypt (12 rounds).

### Session Management
- Up to 5 concurrent sessions per user (configurable).
- Sessions time out after 30 minutes of inactivity (configurable).
- Sessions are managed in memory, and their resources are cleaned up automatically.

## Tech Stack

| Layer | Technology |
|------|------|
| Frontend | Vue 3 + TypeScript |
| State | Pinia |
| Routing | Vue Router 4 |
| Build | Vite 5 |
| Terminal | XTerm.js |
| Editor | CodeMirror 6 |
| Formatter | Prettier |
| HTTP Client | Axios |
| Backend | Rust: axum 0.8 + tokio |
| SSH / SFTP | russh + russh-sftp |
| Database | LevelDB (rusty-leveldb, compatible with Node `classic-level`) |
| Validation | zod-compatible validation in Rust |
| Logging | tracing |
| Security | Security headers, JWT (HS256), bcrypt, AES-256-GCM + HKDF |
| Deployment | Docker Compose + Nginx |

The legacy backend (`backend/`) uses Express.js, ssh2, classic-level, Zod, Pino and Helmet.

## Project Structure

```
webterm/
├── backend-rs/                 # Rust backend (default), see backend-rs/README.md
│   ├── src/
│   │   ├── main.rs             # entry point, graceful shutdown
│   │   ├── app.rs              # router, middleware (security headers, CORS, body limit)
│   │   ├── config.rs           # environment config
│   │   ├── routes/             # auth, connections, history, terminal (SSE), sftp
│   │   └── services/           # auth, crypto, db, ssh, terminal, sftp
│   ├── tests/                  # API, Node-compatibility and differential E2E tests
│   └── Dockerfile
├── backend/                    # Legacy Node.js/Express backend (fallback / reference)
├── frontend/                   # Vue 3 frontend app
│   └── src/
│       ├── views/              # Login, Dashboard, Workspace, ConnectionPanel, FileEditorModal
│       ├── composables/        # useTerminal, useSftp, useFileEditor, useSSE
│       ├── api/                # API client
│       ├── stores/             # Pinia stores
│       ├── utils/              # utilities
│       └── router/             # routing
├── desktop/                    # Electron desktop shell (@alickjoe/webterm)
├── nginx/                      # Nginx reverse proxy config
├── docs/                       # Architecture analysis and Rust backend spec
└── docker-compose.yml
```

## Quick Start

### Docker Deployment (Recommended)

1. Clone the repository and set up the environment:

```bash
git clone <repo-url> webterm
cd webterm
cp .env.example .env
```

2. Edit `.env`. **You must change the security settings**:

```bash
MASTER_SECRET=<random string, at least 32 chars>
JWT_SECRET=<JWT signing secret>
```

3. Start the services:

```bash
docker compose up -d
```

4. Visit `http://localhost:11112`.

> On networks that intercept TLS, cargo may fail to download crates during the image build. See [backend-rs/README.md](./backend-rs/README.md#docker) for the optional `cacert` build secret.

### Local Development

**Prerequisites:** Rust (stable, edition 2024) for the backend, and Node.js 20+ for the frontend.

```bash
# Backend
cd backend-rs
cargo run

# Frontend (in a new terminal)
cd frontend
npm install
npm run dev
```

The frontend dev server runs at `http://localhost:5173` and proxies `/api` to the backend at `http://localhost:3000`.

To use the legacy Node.js backend instead, run `cd backend && npm install && npm run dev`.

### Switching / Rolling Back the Backend

`docker-compose.yml` builds `./backend-rs` by default. To roll back, change `backend.build` to `./backend` and run `docker compose up -d --build backend`. Both backends use the `webterm-data` volume and the same on-disk format, so no data migration is needed. Keep `MASTER_SECRET` and `JWT_SECRET` unchanged.

## Environment Variables

| Variable | Default | Description |
|------|--------|------|
| `MASTER_SECRET` | dev default | Master encryption key, min 32 chars |
| `JWT_SECRET` | dev default | JWT signing secret |
| `JWT_EXPIRES_IN` | `24h` | JWT token expiry (`30m`, `12h`, `7d`, …; a bare number means milliseconds) |
| `MAX_SESSIONS_PER_USER` | `5` | Max concurrent sessions per user |
| `SESSION_TIMEOUT_MINUTES` | `30` | Session inactivity timeout (minutes) |
| `CORS_ORIGIN` | `*` | Allowed CORS origin |
| `PORT` | `3000` | Backend service port |
| `NODE_ENV` | `development` | Runtime environment (`production` / `development`); `production` enables JSON logs |
| `ROCKSDB_PATH` | `./data/rocksdb` (`/app/data/rocksdb` in Docker) | Database storage path |
| `RUST_LOG` | – | Optional log filter for the Rust backend, e.g. `webterm_backend=debug` |

## Architecture Overview

```
Browser
  │
  ├── Vue 3 SPA ──── XTerm.js (terminal) x N
  │                   CodeMirror 6 (editor)
  │                   Multi-host tab management (Pinia)
  │
  ▼
Nginx (reverse proxy, :80, published as :11112)
  │
  ├── /          → static files (frontend build)
  ├── /api       → proxy to backend (:3000)
  └── /api/terminal/sessions/*/stream → SSE long-lived connection (24h timeout)
  │
  ▼
Rust backend: axum + tokio (:3000)
  │
  ├── JWT auth extractor
  ├── SSH/SFTP session management (in-memory)
  ├── LevelDB persistent storage (users, connections, history)
  └── russh → remote SSH servers
```

For details, see [docs/ARCHITECTURE_ANALYSIS.md](./docs/ARCHITECTURE_ANALYSIS.md).

## API Reference

### Authentication

| Method | Path | Description |
|------|------|------|
| POST | `/api/auth/register` | Register |
| POST | `/api/auth/login` | Login |
| GET | `/api/auth/me` | Get current user |

### Connection Management

| Method | Path | Description |
|------|------|------|
| GET | `/api/connections` | List all connections |
| GET | `/api/connections/:id` | Get a connection |
| POST | `/api/connections` | Create connection |
| PUT | `/api/connections/:id` | Update connection |
| DELETE | `/api/connections/:id` | Delete connection |
| POST | `/api/connections/:id/test` | Test connection |

### Terminal

| Method | Path | Description |
|------|------|------|
| POST | `/api/terminal/sessions` | Create terminal session |
| GET | `/api/terminal/sessions` | List terminal sessions |
| GET | `/api/terminal/sessions/:id/stream` | SSE terminal output stream |
| POST | `/api/terminal/sessions/:id/input` | Send terminal input |
| POST | `/api/terminal/sessions/:id/resize` | Resize terminal |
| DELETE | `/api/terminal/sessions/:id` | Close terminal session |

### SFTP

| Method | Path | Description |
|------|------|------|
| POST | `/api/sftp/sessions` | Create SFTP session |
| GET | `/api/sftp/sessions/:id/list` | List directory |
| GET | `/api/sftp/sessions/:id/stat` | Stat a path |
| GET | `/api/sftp/sessions/:id/download` | Download file |
| POST | `/api/sftp/sessions/:id/upload` | Upload file |
| DELETE | `/api/sftp/sessions/:id/file` | Delete file/directory |
| POST | `/api/sftp/sessions/:id/mkdir` | Create directory |
| POST | `/api/sftp/sessions/:id/rename` | Rename |
| GET | `/api/sftp/sessions/:id/file/content` | Read file content (editor) |
| PUT | `/api/sftp/sessions/:id/file/content` | Write file content (editor) |
| DELETE | `/api/sftp/sessions/:id` | Close SFTP session |

### Command History

| Method | Path | Description |
|------|------|------|
| GET | `/api/history` | Get command history list |
| POST | `/api/history` | Add command to history |
| DELETE | `/api/history` | Clear command history |

### Other

| Method | Path | Description |
|------|------|------|
| GET | `/api/health` | Health check |

The full request/response contract is in [docs/SPEC-rust-backend.md](./docs/SPEC-rust-backend.md).

## Testing

```bash
cd backend-rs
cargo fmt --check && cargo clippy --all-targets -- -D warnings
cargo test                 # unit, API and Node-compatibility tests
tests/e2e/run-e2e.sh       # differential E2E: TS vs Rust against a real OpenSSH server (Docker)
```

CI ([`.github/workflows/backend-rs.yml`](./.github/workflows/backend-rs.yml)) runs all of the above.

## Security

- User passwords are hashed with bcrypt (12 rounds).
- SSH passwords and private keys are encrypted with AES-256-GCM. The key for each user is derived from the master secret with HKDF-SHA256.
- All API requests are authenticated with a JWT Bearer token.
- Resources are isolated per session: users can only access their own connections and sessions.
- Security headers equivalent to Helmet's defaults are sent.
- The file editor rejects binary files and is limited to 1 MB.
- File uploads are limited to 100 MB.

## License

MIT
