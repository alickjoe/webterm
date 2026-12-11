[English](./ARCHITECTURE_ANALYSIS.md) | 简体中文

# WebTerm 项目架构分析报告

## 一、项目概览

**WebTerm** 是一个基于浏览器的 Web SSH 终端管理工具，支持实时终端交互、SFTP 文件管理和在线代码编辑。

后端目前默认使用 **Rust** 实现（[`backend-rs/`](../backend-rs)），它是原 Express/TypeScript 后端的严格 1:1 替代品：路由、JSON 结构、状态码、错误消息和 SSE 事件格式完全一致，并且直接读写同一份 LevelDB 数据文件。旧版 TypeScript 后端仍保留在 [`backend/`](../backend) 中作为参考和回滚方案；由于数据格式共享，两者可以在同一个数据卷上互相切换。

### 技术栈总览

| 层级 | 技术选型 |
|------|----------|
| 前端框架 | Vue 3 + TypeScript |
| 状态管理 | Pinia |
| 路由 | Vue Router 4 |
| 构建工具 | Vite 5 |
| 终端仿真 | XTerm.js |
| 代码编辑 | CodeMirror 6 |
| 代码格式化 | Prettier |
| HTTP 客户端 | Axios |
| 后端语言 / 运行时 | Rust (edition 2024) + Tokio |
| 后端框架 | axum 0.8 + tower-http |
| SSH / SFTP 协议 | russh 0.66 + russh-sftp 4 |
| 数据库 | LevelDB（rusty-leveldb 4，与旧 Node 后端 classic-level 的数据文件兼容） |
| 数据验证 | 手写的 zod 兼容校验（`validate.rs`） |
| 日志 | tracing + tracing-subscriber（生产环境输出 JSON） |
| 安全 | Helmet 等效响应头、JWT（jsonwebtoken）、bcrypt、AES-256-GCM + HKDF-SHA256 |
| 部署 | Docker Compose + Nginx（后端镜像：多阶段构建 rust:1-alpine → alpine:3，约 26 MB） |
| 旧版后端（回滚用） | Express + ssh2 + classic-level + Zod + Pino（`backend/`） |

---

## 二、系统架构图

```mermaid
graph TB
    subgraph Browser["浏览器端"]
        Vue[Vue 3 SPA]
        Terminal[XTerm.js 终端 x N]
        Editor[CodeMirror 6 编辑器]
        TabMgr[多主机 Tab 管理 Pinia]
        SSE[SSE 长连接]
    end
    
    subgraph Nginx["Nginx 反向代理 :80"]
        Static[静态文件]
        Proxy[API 代理]
        SSEProxy[SSE 代理 24h timeout]
    end
    
    subgraph Docker["Docker Compose"]
        subgraph Backend["Rust 后端 axum + Tokio :3000"]
            MW[中间件: 安全头 / CORS / 请求体解析]
            JWT[AuthUser JWT 提取器]
            Routes[路由处理层 routes]
            Service[服务层 services]
            SSHM[终端/SFTP 会话管理 内存]
            DB[LevelDB 专用线程]
        end
        
        subgraph Storage["存储卷"]
            Data[webterm-data]
            Frontend[frontend-dist]
        end
    end
    
    subgraph Remote["远程 SSH 服务器"]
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

## 三、后端架构分析

### 3.1 目录结构

```
backend-rs/
├── src/
│   ├── main.rs                # 入口：配置、日志、定时清理、优雅停机
│   ├── lib.rs                 # 构建完整 HTTP 服务（含去除尾部斜杠的路径规范化）
│   ├── app.rs                 # AppState、中间件（安全头、CORS）、404 回退、路由组装
│   ├── config.rs              # 环境变量配置
│   ├── error.rs               # ApiError -> JSON 错误响应
│   ├── extract.rs             # 请求体解析、AuthUser（JWT）、JsonBody、Query 提取器
│   ├── validate.rs            # zod 兼容的校验与错误 issue 对象
│   ├── models.rs              # User / Connection 等数据模型
│   ├── util.rs                # 时间格式、base64、ms 风格时长解析等工具
│   ├── routes/                # 请求处理层
│   │   ├── mod.rs             # 路由表
│   │   ├── auth.rs
│   │   ├── connections.rs
│   │   ├── history.rs
│   │   ├── sftp.rs
│   │   └── terminal.rs
│   └── services/              # 业务逻辑层
│       ├── auth.rs            # 用户注册/登录、JWT、bcrypt
│       ├── crypto.rs          # AES-256-GCM + HKDF-SHA256
│       ├── db.rs              # LevelDB 访问
│       ├── ssh.rs             # SSH 连接建立与认证（russh）
│       ├── terminal.rs        # 交互式终端会话与 SSE 广播
│       └── sftp.rs            # SFTP 会话与文件操作（russh-sftp）
├── tests/
│   ├── api.rs                 # 路由级测试
│   ├── compat.rs              # 与 Node 生成的 LevelDB / bcrypt / JWT / AES-GCM 夹具的兼容性测试
│   ├── fixtures/              # Node 生成的测试夹具
│   └── e2e/                   # 差分 E2E：run-e2e.sh + scenario.mjs
├── scripts/
│   └── gen-fixtures.mjs       # 使用 Node 后端生成兼容性夹具
├── Cargo.toml
└── Dockerfile
```

旧版 TypeScript 后端（`backend/src/`：`controllers/`、`services/`、`middleware/`、`routes/`）保持不变，仅用于参考和回滚。

### 3.2 核心服务层

| 服务 | 文件 | 功能描述 |
|------|------|----------|
| SSH 服务 | [`ssh.rs`](../backend-rs/src/services/ssh.rs) | 使用 russh 建立 TCP/SSH 连接并认证（密码 / 私钥），10 秒就绪超时，错误消息与 ssh2 保持一致 |
| 终端服务 | [`terminal.rs`](../backend-rs/src/services/terminal.rs) | 内存中的终端会话表，打开 PTY + shell，通过通道将输出广播给所有 SSE 客户端；每用户会话上限与空闲超时清理 |
| SFTP 服务 | [`sftp.rs`](../backend-rs/src/services/sftp.rs) | SFTP 会话管理与远程文件操作：浏览、stat、上传、下载、删除、重命名、读写内容 |
| 数据库服务 | [`db.rs`](../backend-rs/src/services/db.rs) | rusty-leveldb 封装，运行在专用 OS 线程上，通过命令通道异步访问；用户、连接配置、命令历史的持久化 |
| 加密服务 | [`crypto.rs`](../backend-rs/src/services/crypto.rs) | AES-256-GCM 加密，HKDF-SHA256 按用户派生密钥，与 Node 版本字节级兼容 |
| 认证服务 | [`auth.rs`](../backend-rs/src/services/auth.rs) | JWT（HS256）签发与验证，bcrypt（12 轮）密码哈希 |
| 日志 | [`main.rs`](../backend-rs/src/main.rs) | tracing：开发环境为文本格式，`NODE_ENV=production` 时输出 JSON |

### 3.3 关键设计决策

1. **严格兼容的替代实现**：HTTP API、错误消息、状态码、SSE 事件格式与旧 Express 后端一致；差分 E2E 测试（[`run-e2e.sh`](../backend-rs/tests/e2e/run-e2e.sh)）对两个后端运行同一场景并比较规范化后的记录，同时验证 TS → Rust → TS 在同一数据卷上的迁移与回滚
2. **共享数据格式**：LevelDB 键（`user:*`、`connection:<userId>:<id>`、`history:<userId>`）、JSON 值、bcrypt 哈希、JWT 和加密凭证格式均与 Node 版本兼容（见 [`compat.rs`](../backend-rs/tests/compat.rs)）
3. **内存会话存储**：终端/SFTP 会话存储在内存中（`Mutex<HashMap<..>>`）；终端会话受 `MAX_SESSIONS_PER_USER` 限制，每 60 秒清理一次超过 `SESSION_TIMEOUT_MINUTES`（默认 30 分钟）未活动的会话；SFTP 会话与旧后端一样没有数量上限和空闲超时
4. **SSE 长连接**：使用 Server-Sent Events 推送终端输出（base64 编码），每个 SSE 客户端拥有独立的 `mpsc` 通道，每 15 秒发送一次 `ping` 事件
5. **凭证加密**：SSH 密码和私钥使用 AES-256-GCM 加密存储，密钥由 `MASTER_SECRET` 和用户 ID 通过 HKDF-SHA256 派生
6. **LevelDB 专用线程**：`rusty_leveldb::DB` 不是 `Send`，因此运行在独立线程中，由 Tokio 任务通过通道 + oneshot 应答访问
7. **流式文件传输**：下载以 64 KB 块流式传输；上传先写入磁盘临时文件（上限 100 MB），再复制到远程，而不是像旧后端（multer）那样缓存在内存中
8. **优雅停机**：收到 SIGINT/SIGTERM 后关闭所有终端和 SFTP 会话（结束 SSE 流）并关闭数据库，10 秒后强制退出

---

## 四、前端架构分析

### 4.1 目录结构

```
frontend/
├── src/
│   ├── main.ts                    # 应用入口
│   ├── App.vue                    # 根组件
│   ├── env.d.ts                   # 环境类型声明
│   ├── views/                     # 页面组件
│   │   ├── LoginView.vue          # 登录/注册
│   │   ├── DashboardView.vue      # 连接管理仪表板
│   │   ├── WorkspaceView.vue      # 多主机工作区
│   │   ├── ConnectionPanel.vue    # 单主机连接面板
│   │   └── FileEditorModal.vue    # 文件编辑器
│   ├── composables/               # 组合式函数
│   │   ├── useTerminal.ts         # 终端逻辑
│   │   ├── useSftp.ts             # SFTP 操作
│   │   ├── useFileEditor.ts       # 文件编辑器逻辑
│   │   └── useSSE.ts              # SSE 连接管理
│   ├── api/                       # API 调用层
│   │   ├── auth.api.ts
│   │   ├── client.ts
│   │   ├── connections.api.ts
│   │   ├── history.api.ts
│   │   ├── sftp.api.ts
│   │   └── terminal.api.ts
│   ├── stores/                    # Pinia 状态管理
│   │   ├── auth.store.ts
│   │   ├── connections.store.ts
│   │   └── workspace.store.ts
│   ├── router/                    # 路由配置
│   │   └── index.ts
│   ├── i18n/                      # 国际化
│   │   ├── index.ts
│   │   ├── locales/en.ts
│   │   └── locales/zh.ts
│   ├── styles/                    # 样式
│   │   └── main.css
│   ├── utils/                     # 工具函数
│   │   ├── editor-languages.ts
│   │   └── editor-theme.ts
│   └── types/                     # TypeScript 类型定义
│       └── index.ts
├── package.json
├── vite.config.ts
└── tsconfig.json
```

### 4.2 状态管理

| Store | 文件 | 功能 |
|-------|------|------|
| Auth Store | [`auth.store.ts`](../frontend/src/stores/auth.store.ts) | 用户认证状态、JWT Token 管理 |
| Connections Store | [`connections.store.ts`](../frontend/src/stores/connections.store.ts) | SSH 连接配置管理 |
| Workspace Store | [`workspace.store.ts`](../frontend/src/stores/workspace.store.ts) | 多主机工作区 Tab 管理 |

### 4.3 核心 Composables

| Composable | 文件 | 功能 |
|------------|------|------|
| useTerminal | [`useTerminal.ts`](../frontend/src/composables/useTerminal.ts) | XTerm.js 终端初始化、连接、输入处理 |
| useSftp | [`useSftp.ts`](../frontend/src/composables/useSftp.ts) | SFTP 文件操作封装 |
| useSSE | [`useSSE.ts`](../frontend/src/composables/useSSE.ts) | SSE 连接管理、自动重连 |
| useFileEditor | [`useFileEditor.ts`](../frontend/src/composables/useFileEditor.ts) | CodeMirror 6 编辑器集成 |

### 4.4 路由设计

| 路径 | 组件 | 元信息 |
|------|------|--------|
| `/login` | LoginView | guest（未登录可访问） |
| `/` | DashboardView | requiresAuth（需要登录） |
| `/workspace` | WorkspaceView | requiresAuth（需要登录） |

---

## 五、数据流图

### 5.1 SSH 终端会话流程

```mermaid
sequenceDiagram
    participant U as 用户/浏览器
    participant V as Vue Frontend
    participant E as Rust 后端 (axum)
    participant S as Terminals 服务
    participant R as Remote SSH

    U->>V: 点击连接
    V->>V: createTerminalSession
    V->>E: POST /api/terminal/sessions
    E->>S: Terminals::create
    S->>R: SSH 连接 (russh)
    R-->>S: 认证成功
    S->>S: 请求 PTY + shell，启动 pump 任务
    S-->>E: 返回 sessionId
    E-->>V: 201 { sessionId }
    
    V->>V: 创建 SSE 连接
    V->>E: GET /api/terminal/sessions/:id/stream
    E->>S: add_client（注册 mpsc 通道）
    E-->>V: event: connected
    R-->>S: shell 输出 (ChannelMsg::Data)
    S->>S: base64 编码，broadcast
    S-->>E: SseEvent::Output
    E-->>V: event: output
    
    V->>V: base64 解码
    V->>U: 显示终端内容
    
    U->>V: 键盘输入
    V->>E: POST /api/terminal/sessions/:id/input
    E->>S: send_input
    S->>R: 写入 shell
```

### 5.2 SFTP 文件操作流程

```mermaid
sequenceDiagram
    participant U as 用户
    participant V as Vue Frontend
    participant E as Rust 后端 (axum)
    participant S as SftpSessions 服务
    participant R as Remote SSH

    U->>V: 点击 SFTP 标签
    V->>E: POST /api/sftp/sessions
    E->>S: SftpSessions::create
    S->>R: 请求 sftp 子系统 (russh-sftp)
    R-->>S: SFTP 就绪
    S-->>E: { sessionId }
    
    U->>V: 浏览目录
    V->>E: GET /api/sftp/sessions/:id/list
    E->>S: list
    S->>R: readdir
    R-->>S: 文件列表
    S-->>E: FileEntry[]
    E-->>V: 目录列表
    
    U->>V: 上传文件
    V->>E: POST /api/sftp/sessions/:id/upload (multipart)
    E->>E: 写入临时文件（≤100MB）
    E->>S: create_file + 复制
    S->>R: 写入文件
    R-->>S: 成功
```

---

## 六、API 接口概览

### 6.0 健康检查

| 方法 | 路径 | 描述 |
|------|------|------|
| GET | `/api/health` | 健康检查（Docker healthcheck 使用） |

### 6.1 认证接口

| 方法 | 路径 | 描述 |
|------|------|------|
| POST | `/api/auth/register` | 用户注册 |
| POST | `/api/auth/login` | 用户登录 |
| GET | `/api/auth/me` | 获取当前用户 |

### 6.2 连接管理接口

| 方法 | 路径 | 描述 |
|------|------|------|
| GET | `/api/connections` | 列出所有连接 |
| POST | `/api/connections` | 创建连接 |
| GET | `/api/connections/:id` | 获取单个连接 |
| PUT | `/api/connections/:id` | 更新连接 |
| DELETE | `/api/connections/:id` | 删除连接 |
| POST | `/api/connections/:id/test` | 测试连接 |

### 6.3 终端接口

| 方法 | 路径 | 描述 |
|------|------|------|
| GET | `/api/terminal/sessions` | 列出当前用户的终端会话 |
| POST | `/api/terminal/sessions` | 创建终端会话 |
| GET | `/api/terminal/sessions/:id/stream` | SSE 终端输出流 |
| POST | `/api/terminal/sessions/:id/input` | 发送终端输入 |
| POST | `/api/terminal/sessions/:id/resize` | 调整终端大小 |
| DELETE | `/api/terminal/sessions/:id` | 关闭终端会话 |

### 6.4 SFTP 接口

| 方法 | 路径 | 描述 |
|------|------|------|
| POST | `/api/sftp/sessions` | 创建 SFTP 会话 |
| GET | `/api/sftp/sessions/:id/list` | 列出目录 |
| GET | `/api/sftp/sessions/:id/stat` | 获取文件信息 |
| GET | `/api/sftp/sessions/:id/download` | 下载文件 |
| POST | `/api/sftp/sessions/:id/upload` | 上传文件 |
| DELETE | `/api/sftp/sessions/:id/file` | 删除文件/目录 |
| POST | `/api/sftp/sessions/:id/mkdir` | 创建目录 |
| POST | `/api/sftp/sessions/:id/rename` | 重命名 |
| GET | `/api/sftp/sessions/:id/file/content` | 读取文件内容 |
| PUT | `/api/sftp/sessions/:id/file/content` | 保存文件内容 |
| DELETE | `/api/sftp/sessions/:id` | 关闭 SFTP 会话 |

### 6.5 命令历史接口

| 方法 | 路径 | 描述 |
|------|------|------|
| GET | `/api/history` | 获取命令历史列表（最多 15 条） |
| POST | `/api/history` | 添加命令到历史 |
| DELETE | `/api/history` | 清空命令历史 |

完整路由表见 [`routes/mod.rs`](../backend-rs/src/routes/mod.rs)。

---

## 七、安全设计

| 安全措施 | 实现方式 | 位置 |
|----------|----------|------|
| 密码哈希 | bcrypt (12 轮) | [`services/auth.rs`](../backend-rs/src/services/auth.rs) |
| 凭证加密 | AES-256-GCM + HKDF-SHA256 | [`services/crypto.rs`](../backend-rs/src/services/crypto.rs) |
| API 认证 | JWT Bearer Token（或 `?token=` 查询参数，供 SSE 使用） | [`extract.rs`](../backend-rs/src/extract.rs) |
| 安全头部 | 与 Helmet v8 默认值等效的响应头（SSE 路径除外） | [`app.rs`](../backend-rs/src/app.rs) |
| CORS | 可配置源（`CORS_ORIGIN`），允许凭证 | [`app.rs`](../backend-rs/src/app.rs) |
| 输入校验 | zod 兼容的校验，返回 `Validation error` + `details` | [`validate.rs`](../backend-rs/src/validate.rs) |
| 会话隔离 | 内存级用户隔离，访问他人会话返回 403 | [`routes/terminal.rs`](../backend-rs/src/routes/terminal.rs)、[`routes/sftp.rs`](../backend-rs/src/routes/sftp.rs) |
| 请求限制 | JSON 请求体 2MB，编辑器 1MB，上传 100MB | [`extract.rs`](../backend-rs/src/extract.rs)、[`routes/sftp.rs`](../backend-rs/src/routes/sftp.rs) |

---

## 八、部署架构

```mermaid
graph LR
    Client[客户端] --> Port11112["端口 11112"]
    Port11112 --> Nginx[Nginx 容器]
    Nginx --> |:80| Static["静态文件"]
    Nginx --> |:80/api/*| Backend["Rust 后端容器 :3000"]
    Nginx --> |SSE| Backend
    Backend --> Volume["webterm-data 卷"]
    Nginx --> Volume2["frontend-dist 卷"]
```

### Docker Compose 服务

| 服务 | 构建 | 端口 | 卷 |
|------|------|------|------|
| nginx | `./nginx` | 11112:80 | frontend-dist (ro) |
| frontend | `./frontend` | - | frontend-dist |
| backend | `./backend-rs` | 3000 (内部) | webterm-data |

后端镜像由 [`backend-rs/Dockerfile`](../backend-rs/Dockerfile) 多阶段构建（`rust:1-alpine` → `alpine:3`），产出静态二进制 `/usr/local/bin/webterm-backend`，镜像约 26 MB。`docker-compose.yml` 中的健康检查访问 `/api/health`。如需回滚到旧版 Node 后端，只需将 backend 服务的 `build` 改为 `./backend`，数据卷无需迁移。

---

## 九、关键代码模式

### 9.1 后端：内存会话管理与超时清理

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
// main.rs：每 60 秒执行一次清理
tokio::spawn(async move {
    let mut tick = tokio::time::interval(SWEEP_INTERVAL);
    tick.tick().await;
    loop {
        tick.tick().await;
        terminals.sweep().await;
    }
});
```

### 9.2 后端：SSE 推送模式

```rust
// services/terminal.rs：SSH 输出 -> base64 -> 广播到所有 SSE 客户端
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
// routes/terminal.rs：每个 SSE 响应是一个异步流，附带 ping 心跳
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

### 9.3 后端：与 Node 兼容的凭证加密

```rust
// services/crypto.rs
fn cipher(&self, user_id: &str) -> Aes256Gcm {
    let hk = Hkdf::<Sha256>::new(Some(user_id.as_bytes()), self.master_secret.as_bytes());
    let mut key = [0u8; 32];
    hk.expand(b"webterm-encryption", &mut key)
        .expect("32 bytes is a valid HKDF-SHA256 output length");
    Aes256Gcm::new_from_slice(&key).expect("valid key length")
}
// 序列化格式：base64(iv):base64(tag):base64(ciphertext)
```

### 9.4 前端：Unicode 安全编解码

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

## 十、总结

### 架构优势

1. **清晰的分层架构**：中间件/提取器 → Routes → Services → Storage 分层
2. **实时通信**：SSE 实现终端输出实时推送
3. **多租户支持**：用户级资源隔离
4. **安全性**：多层安全防护（加密、JWT、安全响应头）
5. **国际化**：支持中英文切换
6. **低资源占用**：单个静态二进制，约 26 MB 镜像，无需 Node 运行时
7. **可回滚**：与旧 TS 后端共享 API 和数据格式，差分 E2E 测试保证一致性

### 技术亮点

1. **XTerm.js + SSE**：实现浏览器内真实 SSH 终端
2. **AES-256-GCM 加密**：凭证安全存储，且与 Node 版本字节级兼容
3. **CodeMirror 6 集成**：20+ 文件类型语法高亮
4. **多主机 Tab 管理**：同时连接多个 SSH 服务器
5. **Tokio 异步模型**：每个终端会话一个 pump 任务，SSE 客户端通过 `mpsc` 通道解耦

### 潜在改进点

1. **会话持久化**：当前会话存储在内存中，重启丢失
2. **水平扩展**：需要 Redis 等共享存储支持多实例
3. **主机密钥校验**：与旧后端一致，当前接受任意 SSH 主机密钥（`check_server_key` 返回 `true`），存在中间人风险
4. **SFTP 会话回收**：SFTP 会话没有空闲超时和数量上限，仅在显式关闭、连接错误或停机时释放
