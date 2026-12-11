English | [简体中文](./ARCHITECTURE_ANALYSIS.zh-CN.md)

# WebTerm Architecture Analysis

## 1. Project Overview

**WebTerm** is a browser-based web SSH terminal management tool that supports real-time terminal interaction, SFTP file management and online code editing.

The default backend is now implemented in **Rust** ([`backend-rs/`](../backend-rs)). It is a strict 1:1 drop-in replacement for the original Express/TypeScript backend: routes, JSON shapes, status codes, error messages and the SSE event format are identical, and it reads and writes the same LevelDB data files. The legacy TypeScript backend is kept in [`backend/`](../backend) as a reference and rollback option; because the data format is shared, the two can be swapped on the same data volume.

### Tech Stack Overview

| Layer | Technology |
|------|----------|
| Frontend framework | Vue 3 + TypeScript |
| State management | Pinia |
| Routing | Vue Router 4 |
| Build tool | Vite 5 |
| Terminal emulation | XTerm.js |
| Code editing | CodeMirror 6 |
| Code formatting | Prettier |
| HTTP client | Axios |
| Backend language / runtime | Rust (edition 2024) + Tokio |
| Backend framework | axum 0.8 + tower-http |
| SSH / SFTP protocol | russh 0.66 + russh-sftp 4 |
| Database | LevelDB (rusty-leveldb 4, data files compatible with the old Node backend's classic-level) |
| Data validation | Hand-written zod-compatible validation (`validate.rs`) |
| Logging | tracing + tracing-subscriber (JSON output in production) |
| Security | Helmet-equivalent response headers, JWT (jsonwebtoken), bcrypt, AES-256-GCM + HKDF-SHA256 |
| Deployment | Docker Compose + Nginx (backend image: multi-stage rust:1-alpine → alpine:3, ~26 MB) |
| Legacy backend (rollback) | Express + ssh2 + classic-level + Zod + Pino (`backend/`) |

---

## 2. System Architecture Diagram

```mermaid
graph TB
    subgraph Browser["Browser"]
        Vue[Vue 3 SPA]
        Terminal[XTerm.js terminals x N]
        Editor[CodeMirror 6 editor]
        TabMgr[Multi-host tab management Pinia]
        SSE[SSE long-lived connection]
    end
    
    subgraph Nginx["Nginx reverse proxy :80"]
        Static[Static files]
        Proxy[API proxy]
        SSEProxy[SSE proxy 24h timeout]
    end
    
    subgraph Docker["Docker Compose"]
        subgraph Backend["Rust backend axum + Tokio :3000"]
            MW[Middleware: security headers / CORS / body parsing]
            JWT[AuthUser JWT extractor]
            Routes[Route handlers routes]
            Service[Service layer services]
            SSHM[Terminal/SFTP session management in-memory]
            DB[LevelDB dedicated thread]
        end
        
        subgraph Storage["Volumes"]
            Data[webterm-data]
            Frontend[frontend-dist]
        end
    end
    
    subgraph Remote["Remote SSH servers"]
        SSH1[SSH Server 1]
        SSH2[SSH Server 2]
        SSHN[SSH Server N]
    end
    
    Vue --> |HTTP| Nginx
    Vue --> |SSE| Nginx
    Nginx --> Static
    Nginx --> Proxy
    Nginx --> SSEProxy
    Proxy --> MW
    SSEProxy --> MW
    MW --> Routes
    Routes --> JWT
    Routes --> Service
    Service --> SSHM
    Service --> DB
    DB --> Data
    SSHM --> |russh| SSH1
    SSHM --> |russh| SSH2
    SSHM --> |russh| SSHN
```

---

## 3. Backend Architecture

### 3.1 Directory Structure

```
backend-rs/
├── src/
│   ├── main.rs                # Entry: config, logging, periodic sweep, graceful shutdown
│   ├── lib.rs                 # Builds the full HTTP service (with trailing-slash path normalization)
│   ├── app.rs                 # AppState, middleware (security headers, CORS), 404 fallback, router assembly
│   ├── config.rs              # Environment variable configuration
│   ├── error.rs               # ApiError -> JSON error responses
│   ├── extract.rs             # Body parsing, AuthUser (JWT), JsonBody, Query extractors
│   ├── validate.rs            # zod-compatible validation and issue objects
│   ├── models.rs              # Data models such as User / Connection
│   ├── util.rs                # Helpers: time formatting, base64, ms-style duration parsing
│   ├── routes/                # Request handling layer
│   │   ├── mod.rs             # Route table
│   │   ├── auth.rs
│   │   ├── connections.rs
│   │   ├── history.rs
│   │   ├── sftp.rs
│   │   └── terminal.rs
│   └── services/              # Business logic layer
│       ├── auth.rs            # User registration/login, JWT, bcrypt
│       ├── crypto.rs          # AES-256-GCM + HKDF-SHA256
│       ├── db.rs              # LevelDB access
│       ├── ssh.rs             # SSH connection setup and authentication (russh)
│       ├── terminal.rs        # Interactive terminal sessions and SSE broadcast
│       └── sftp.rs            # SFTP sessions and file operations (russh-sftp)
├── tests/
│   ├── api.rs                 # Router-level tests
│   ├── compat.rs              # Compatibility tests against Node-generated LevelDB / bcrypt / JWT / AES-GCM fixtures
│   ├── fixtures/              # Node-generated test fixtures
│   └── e2e/                   # Differential E2E: run-e2e.sh + scenario.mjs
├── scripts/
│   └── gen-fixtures.mjs       # Generates compatibility fixtures with the Node backend
├── Cargo.toml
└── Dockerfile
```

The legacy TypeScript backend (`backend/src/`: `controllers/`, `services/`, `middleware/`, `routes/`) is unchanged and kept only for reference and rollback.

### 3.2 Core Services

| Service | File | Description |
|------|------|----------|
| SSH service | [`ssh.rs`](../backend-rs/src/services/ssh.rs) | Establishes TCP/SSH connections with russh and authenticates (password / private key), 10 s ready timeout, error messages consistent with ssh2 |
| Terminal service | [`terminal.rs`](../backend-rs/src/services/terminal.rs) | In-memory terminal session map; opens PTY + shell and broadcasts output to all SSE clients through channels; per-user session limit and idle-timeout sweep |
| SFTP service | [`sftp.rs`](../backend-rs/src/services/sftp.rs) | SFTP session management and remote file operations: browse, stat, upload, download, delete, rename, read/write content |
| Database service | [`db.rs`](../backend-rs/src/services/db.rs) | rusty-leveldb wrapper running on a dedicated OS thread, accessed asynchronously via a command channel; persists users, connection configs and command history |
| Crypto service | [`crypto.rs`](../backend-rs/src/services/crypto.rs) | AES-256-GCM encryption with per-user keys derived via HKDF-SHA256, byte-compatible with the Node version |
| Auth service | [`auth.rs`](../backend-rs/src/services/auth.rs) | JWT (HS256) issuing and verification, bcrypt (12 rounds) password hashing |
| Logging | [`main.rs`](../backend-rs/src/main.rs) | tracing: text format in development, JSON output when `NODE_ENV=production` |

### 3.3 Key Design Decisions

1. **Strictly compatible replacement**: HTTP API, error messages, status codes and SSE event format match the old Express backend; the differential E2E test ([`run-e2e.sh`](../backend-rs/tests/e2e/run-e2e.sh)) runs the same scenario against both backends and compares the normalized transcripts, and also verifies TS → Rust → TS migration and rollback on one data volume
2. **Shared data format**: LevelDB keys (`user:*`, `connection:<userId>:<id>`, `history:<userId>`), JSON values, bcrypt hashes, JWTs and the encrypted credential format are all compatible with the Node version (see [`compat.rs`](../backend-rs/tests/compat.rs))
3. **In-memory session storage**: terminal/SFTP sessions are kept in memory (`Mutex<HashMap<..>>`); terminal sessions are limited by `MAX_SESSIONS_PER_USER`, and every 60 seconds sessions inactive for longer than `SESSION_TIMEOUT_MINUTES` (default 30 minutes) are closed; as in the old backend, SFTP sessions have no count limit and no idle timeout
4. **SSE long-lived connections**: terminal output (base64-encoded) is pushed via Server-Sent Events; each SSE client has its own `mpsc` channel, and a `ping` event is sent every 15 seconds
5. **Credential encryption**: SSH passwords and private keys are stored encrypted with AES-256-GCM, using a key derived from `MASTER_SECRET` and the user ID via HKDF-SHA256
6. **Dedicated LevelDB thread**: `rusty_leveldb::DB` is not `Send`, so it runs on its own thread and is accessed from Tokio tasks via a channel + oneshot replies
7. **Streaming file transfer**: downloads are streamed in 64 KB chunks; uploads are first written to a temporary file on disk (100 MB limit) and then copied to the remote host, instead of being buffered in memory as in the old backend (multer)
8. **Graceful shutdown**: on SIGINT/SIGTERM all terminal and SFTP sessions are closed (ending SSE streams) and the database is closed; the process is forcibly exited after 10 seconds

---

## 4. Frontend Architecture

### 4.1 Directory Structure

```
frontend/
├── src/
│   ├── main.ts                    # Application entry
│   ├── App.vue                    # Root component
│   ├── env.d.ts                   # Environment type declarations
│   ├── views/                     # Page components
│   │   ├── LoginView.vue          # Login/registration
│   │   ├── DashboardView.vue      # Connection management dashboard
│   │   ├── WorkspaceView.vue      # Multi-host workspace
│   │   ├── ConnectionPanel.vue    # Single-host connection panel
│   │   └── FileEditorModal.vue    # File editor
│   ├── composables/               # Composables
│   │   ├── useTerminal.ts         # Terminal logic
│   │   ├── useSftp.ts             # SFTP operations
│   │   ├── useFileEditor.ts       # File editor logic
│   │   └── useSSE.ts              # SSE connection management
│   ├── api/                       # API call layer
│   │   ├── auth.api.ts
│   │   ├── client.ts
│   │   ├── connections.api.ts
│   │   ├── history.api.ts
│   │   ├── sftp.api.ts
│   │   └── terminal.api.ts
│   ├── stores/                    # Pinia state management
│   │   ├── auth.store.ts
│   │   ├── connections.store.ts
│   │   └── workspace.store.ts
│   ├── router/                    # Router configuration
│   │   └── index.ts
│   ├── i18n/                      # Internationalization
│   │   ├── index.ts
│   │   ├── locales/en.ts
│   │   └── locales/zh.ts
│   ├── styles/                    # Styles
│   │   └── main.css
│   ├── utils/                     # Utilities
│   │   ├── editor-languages.ts
│   │   └── editor-theme.ts
│   └── types/                     # TypeScript type definitions
│       └── index.ts
├── package.json
├── vite.config.ts
└── tsconfig.json
```

### 4.2 State Management

| Store | File | Purpose |
|-------|------|------|
| Auth Store | [`auth.store.ts`](../frontend/src/stores/auth.store.ts) | User authentication state, JWT token management |
| Connections Store | [`connections.store.ts`](../frontend/src/stores/connections.store.ts) | SSH connection config management |
| Workspace Store | [`workspace.store.ts`](../frontend/src/stores/workspace.store.ts) | Multi-host workspace tab management |

### 4.3 Core Composables

| Composable | File | Purpose |
|------------|------|------|
| useTerminal | [`useTerminal.ts`](../frontend/src/composables/useTerminal.ts) | XTerm.js terminal initialization, connection, input handling |
| useSftp | [`useSftp.ts`](../frontend/src/composables/useSftp.ts) | SFTP file operation wrapper |
| useSSE | [`useSSE.ts`](../frontend/src/composables/useSSE.ts) | SSE connection management, automatic reconnection |
| useFileEditor | [`useFileEditor.ts`](../frontend/src/composables/useFileEditor.ts) | CodeMirror 6 editor integration |

### 4.4 Route Design

| Path | Component | Meta |
|------|------|--------|
| `/login` | LoginView | guest (accessible when not logged in) |
| `/` | DashboardView | requiresAuth (login required) |
| `/workspace` | WorkspaceView | requiresAuth (login required) |

---

## 5. Data Flow Diagrams

### 5.1 SSH Terminal Session Flow

```mermaid
sequenceDiagram
    participant U as User/Browser
    participant V as Vue Frontend
    participant E as Rust backend (axum)
    participant S as Terminals service
    participant R as Remote SSH

    U->>V: Click connect
    V->>V: createTerminalSession
    V->>E: POST /api/terminal/sessions
    E->>S: Terminals::create
    S->>R: SSH connect (russh)
    R-->>S: Authenticated
    S->>S: Request PTY + shell, spawn pump task
    S-->>E: Return sessionId
    E-->>V: 201 { sessionId }
    
    V->>V: Create SSE connection
    V->>E: GET /api/terminal/sessions/:id/stream
    E->>S: add_client (register mpsc channel)
    E-->>V: event: connected
    R-->>S: Shell output (ChannelMsg::Data)
    S->>S: base64 encode, broadcast
    S-->>E: SseEvent::Output
    E-->>V: event: output
    
    V->>V: base64 decode
    V->>U: Render terminal content
    
    U->>V: Keyboard input
    V->>E: POST /api/terminal/sessions/:id/input
    E->>S: send_input
    S->>R: Write to shell
```

### 5.2 SFTP File Operation Flow

```mermaid
sequenceDiagram
    participant U as User
    participant V as Vue Frontend
    participant E as Rust backend (axum)
    participant S as SftpSessions service
    participant R as Remote SSH

    U->>V: Click SFTP tab
    V->>E: POST /api/sftp/sessions
    E->>S: SftpSessions::create
    S->>R: Request sftp subsystem (russh-sftp)
    R-->>S: SFTP ready
    S-->>E: { sessionId }
    
    U->>V: Browse directory
    V->>E: GET /api/sftp/sessions/:id/list
    E->>S: list
    S->>R: readdir
    R-->>S: File list
    S-->>E: FileEntry[]
    E-->>V: Directory listing
    
    U->>V: Upload file
    V->>E: POST /api/sftp/sessions/:id/upload (multipart)
    E->>E: Write to temp file (≤100MB)
    E->>S: create_file + copy
    S->>R: Write file
    R-->>S: Success
```

---

## 6. API Overview

### 6.0 Health Check

| Method | Path | Description |
|------|------|------|
| GET | `/api/health` | Health check (used by the Docker healthcheck) |

### 6.1 Authentication

| Method | Path | Description |
|------|------|------|
| POST | `/api/auth/register` | Register user |
| POST | `/api/auth/login` | Log in |
| GET | `/api/auth/me` | Get current user |

### 6.2 Connection Management

| Method | Path | Description |
|------|------|------|
| GET | `/api/connections` | List all connections |
| POST | `/api/connections` | Create connection |
| GET | `/api/connections/:id` | Get a single connection |
| PUT | `/api/connections/:id` | Update connection |
| DELETE | `/api/connections/:id` | Delete connection |
| POST | `/api/connections/:id/test` | Test connection |

### 6.3 Terminal

| Method | Path | Description |
|------|------|------|
| GET | `/api/terminal/sessions` | List the current user's terminal sessions |
| POST | `/api/terminal/sessions` | Create terminal session |
| GET | `/api/terminal/sessions/:id/stream` | SSE terminal output stream |
| POST | `/api/terminal/sessions/:id/input` | Send terminal input |
| POST | `/api/terminal/sessions/:id/resize` | Resize terminal |
| DELETE | `/api/terminal/sessions/:id` | Close terminal session |

### 6.4 SFTP

| Method | Path | Description |
|------|------|------|
| POST | `/api/sftp/sessions` | Create SFTP session |
| GET | `/api/sftp/sessions/:id/list` | List directory |
| GET | `/api/sftp/sessions/:id/stat` | Get file info |
| GET | `/api/sftp/sessions/:id/download` | Download file |
| POST | `/api/sftp/sessions/:id/upload` | Upload file |
| DELETE | `/api/sftp/sessions/:id/file` | Delete file/directory |
| POST | `/api/sftp/sessions/:id/mkdir` | Create directory |
| POST | `/api/sftp/sessions/:id/rename` | Rename |
| GET | `/api/sftp/sessions/:id/file/content` | Read file content |
| PUT | `/api/sftp/sessions/:id/file/content` | Save file content |
| DELETE | `/api/sftp/sessions/:id` | Close SFTP session |

### 6.5 Command History

| Method | Path | Description |
|------|------|------|
| GET | `/api/history` | Get command history list (at most 15 entries) |
| POST | `/api/history` | Add command to history |
| DELETE | `/api/history` | Clear command history |

See [`routes/mod.rs`](../backend-rs/src/routes/mod.rs) for the complete route table.

---

## 7. Security Design

| Measure | Implementation | Location |
|----------|----------|------|
| Password hashing | bcrypt (12 rounds) | [`services/auth.rs`](../backend-rs/src/services/auth.rs) |
| Credential encryption | AES-256-GCM + HKDF-SHA256 | [`services/crypto.rs`](../backend-rs/src/services/crypto.rs) |
| API authentication | JWT Bearer token (or `?token=` query parameter, used by SSE) | [`extract.rs`](../backend-rs/src/extract.rs) |
| Security headers | Response headers equivalent to Helmet v8 defaults (except on the SSE path) | [`app.rs`](../backend-rs/src/app.rs) |
| CORS | Configurable origin (`CORS_ORIGIN`), credentials allowed | [`app.rs`](../backend-rs/src/app.rs) |
| Input validation | zod-compatible validation returning `Validation error` + `details` | [`validate.rs`](../backend-rs/src/validate.rs) |
| Session isolation | In-memory per-user isolation; accessing another user's session returns 403 | [`routes/terminal.rs`](../backend-rs/src/routes/terminal.rs), [`routes/sftp.rs`](../backend-rs/src/routes/sftp.rs) |
| Request limits | 2MB JSON body, 1MB editor, 100MB upload | [`extract.rs`](../backend-rs/src/extract.rs), [`routes/sftp.rs`](../backend-rs/src/routes/sftp.rs) |

---

## 8. Deployment Architecture

```mermaid
graph LR
    Client[Client] --> Port11112["Port 11112"]
    Port11112 --> Nginx[Nginx container]
    Nginx --> |:80| Static["Static files"]
    Nginx --> |:80/api/*| Backend["Rust backend container :3000"]
    Nginx --> |SSE| Backend
    Backend --> Volume["webterm-data volume"]
    Nginx --> Volume2["frontend-dist volume"]
```

### Docker Compose Services

| Service | Build | Port | Volume |
|------|------|------|------|
| nginx | `./nginx` | 11112:80 | frontend-dist (ro) |
| frontend | `./frontend` | - | frontend-dist |
| backend | `./backend-rs` | 3000 (internal) | webterm-data |

The backend image is built by the multi-stage [`backend-rs/Dockerfile`](../backend-rs/Dockerfile) (`rust:1-alpine` → `alpine:3`), producing the static binary `/usr/local/bin/webterm-backend`; the image is about 26 MB. The healthcheck in `docker-compose.yml` calls `/api/health`. To roll back to the legacy Node backend, just change the backend service's `build` to `./backend`; the data volume needs no migration.

---

## 9. Key Code Patterns

### 9.1 Backend: In-Memory Session Management and Timeout Sweep

```rust
// services/terminal.rs
pub struct Terminals {
    sessions: Mutex<HashMap<String, Arc<TerminalSession>>>,
    next_client: AtomicU64,
    max_per_user: usize,
    timeout: Duration,
}

/// Closes sessions idle for longer than the configured timeout.
pub async fn sweep(&self) {
    let now = Utc::now();
    let expired: Vec<String> = self
        .sessions
        .lock()
        .unwrap()
        .values()
        .filter(|s| {
            (now - s.last_activity())
                .to_std()
                .is_ok_and(|idle| idle > self.timeout)
        })
        .map(|s| s.id.clone())
        .collect();
    for id in expired {
        tracing::info!(session_id = %id, "Session timed out, closing");
        self.close(&id).await;
    }
}
```

```rust
// main.rs: run the sweep every 60 seconds
tokio::spawn(async move {
    let mut tick = tokio::time::interval(SWEEP_INTERVAL);
    tick.tick().await;
    loop {
        tick.tick().await;
        terminals.sweep().await;
    }
});
```

### 9.2 Backend: SSE Push Pattern

```rust
// services/terminal.rs: SSH output -> base64 -> broadcast to all SSE clients
msg = reader.wait() => match msg {
    Some(ChannelMsg::Data { data }) => {
        session.touch();
        session.broadcast(SseEvent::Output(STANDARD.encode(&data)));
    }
    // ...
},

pub fn render(&self) -> String {
    let (name, data) = match self {
        SseEvent::Output(b64) => ("output", json!({ "output": b64 })),
        SseEvent::Close(reason) => ("close", json!({ "reason": reason })),
        SseEvent::Error(msg) => ("error", json!({ "code": "SSH_ERROR", "message": msg })),
    };
    format!("event: {name}\ndata: {data}\n\n")
}
```

```rust
// routes/terminal.rs: each SSE response is an async stream with ping heartbeats
let body = async_stream::stream! {
    let _guard = guard;
    yield Ok::<Bytes, Infallible>(Bytes::from(padding));
    yield Ok(Bytes::from(connected));
    let mut ping = interval_at(Instant::now() + PING_INTERVAL, PING_INTERVAL);
    loop {
        tokio::select! {
            ev = rx.recv() => match ev {
                Some(ev) => {
                    yield Ok(Bytes::from(ev.render()));
                    if ev.is_terminal() {
                        break;
                    }
                }
                None => break,
            },
            _ = ping.tick() => yield Ok(Bytes::from_static(b"event: ping\ndata: {}\n\n")),
        }
    }
};
```

### 9.3 Backend: Node-Compatible Credential Encryption

```rust
// services/crypto.rs
fn cipher(&self, user_id: &str) -> Aes256Gcm {
    let hk = Hkdf::<Sha256>::new(Some(user_id.as_bytes()), self.master_secret.as_bytes());
    let mut key = [0u8; 32];
    hk.expand(b"webterm-encryption", &mut key)
        .expect("32 bytes is a valid HKDF-SHA256 output length");
    Aes256Gcm::new_from_slice(&key).expect("valid key length")
}
// Serialized format: base64(iv):base64(tag):base64(ciphertext)
```

### 9.4 Frontend: Unicode-Safe Encoding/Decoding

```typescript
// useTerminal.ts
function utf8ToBase64(str: string): string {
  const bytes = new TextEncoder().encode(str);
  const bin = Array.from(bytes, (b) => String.fromCharCode(b)).join('');
  return btoa(bin);
}

function base64ToUtf8(base64: string): string {
  const bin = atob(base64);
  const bytes = Uint8Array.from(bin, (c) => c.charCodeAt(0));
  return new TextDecoder().decode(bytes);
}
```

---

## 10. Summary

### Architectural Strengths

1. **Clear layering**: middleware/extractors → routes → services → storage
2. **Real-time communication**: SSE pushes terminal output in real time
3. **Multi-tenant support**: per-user resource isolation
4. **Security**: multiple layers of protection (encryption, JWT, security response headers)
5. **Internationalization**: Chinese/English switching
6. **Low resource footprint**: a single static binary, ~26 MB image, no Node runtime required
7. **Rollback-safe**: shares the API and data format with the legacy TS backend; differential E2E tests guarantee consistency

### Technical Highlights

1. **XTerm.js + SSE**: a real SSH terminal in the browser
2. **AES-256-GCM encryption**: secure credential storage, byte-compatible with the Node version
3. **CodeMirror 6 integration**: syntax highlighting for 20+ file types
4. **Multi-host tab management**: connect to multiple SSH servers at once
5. **Tokio async model**: one pump task per terminal session, SSE clients decoupled through `mpsc` channels

### Potential Improvements

1. **Session persistence**: sessions are held in memory and lost on restart
2. **Horizontal scaling**: multiple instances would require shared storage such as Redis
3. **Host key verification**: as in the old backend, any SSH host key is currently accepted (`check_server_key` returns `true`), which carries a man-in-the-middle risk
4. **SFTP session reclamation**: SFTP sessions have no idle timeout or count limit; they are released only on explicit close, connection error or shutdown
