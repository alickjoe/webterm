# WebTerm

[English](./README.md) | 简体中文

WebTerm 是一个在浏览器中使用的 SSH 终端，提供实时终端会话、SFTP 文件管理和在线代码编辑。

后端使用 **Rust**（axum + russh）实现，位于 [`backend-rs/`](./backend-rs)。原来的 Node.js/Express 后端保留在 [`backend/`](./backend)，可以直接切回使用。两个后端的 API 和数据格式完全相同，详见 [docs/SPEC-rust-backend.zh-CN.md](./docs/SPEC-rust-backend.zh-CN.md)。

---

## 功能特性

### 多主机连接
- 可以同时连接多个 SSH 主机。
- 用浏览器标签页风格切换主机。
- 切换主机时，现有会话不会中断。
- 每个主机都有独立的终端和 SFTP 工作区。
- 在仪表板添加新连接后，直接切换到它的工作区。

### 命令历史
- 自动保存执行过的命令（最多 15 条）。
- 历史跨会话保存，所有已连接的主机共用。
- 自动去重：同一条命令只保留最近一次。
- 通过历史按钮快速查看。
- 选中的命令会填入终端，等待执行。
- 每个用户的历史相互隔离，保护隐私。

### SSH 连接管理
- 可保存多个 SSH 连接配置。
- 支持密码和 SSH 私钥两种认证方式。
- 使用前可以测试连接（超时 10 秒）。
- 凭据以 AES-256-GCM 加密存储。

### SFTP 文件管理
- 浏览远程目录。
- 上传（最大 100MB）和下载文件。
- 创建、删除、重命名文件和目录。
- 显示文件的权限、大小和修改时间。

### 在线文件编辑器
- 基于 CodeMirror 6 的代码编辑器。
- 支持 20 多种文件类型的语法高亮：
  - 配置文件：JSON、YAML、TOML、XML、INI、Nginx、Dockerfile、Shell、.env
  - 编程语言：JavaScript、TypeScript、Python、Go、SQL、HTML、CSS、Markdown
- 使用 Prettier 格式化代码，支持 JSON、YAML、JS/TS、HTML、CSS、Markdown 等。
- 支持行号、代码折叠、括号匹配和自动补全。
- 快捷键：`Ctrl+S` 保存，`Ctrl+Shift+F` 格式化，`Esc` 关闭。
- 文件大小上限 1MB，会自动识别并拒绝二进制文件。
- 关闭前会提示有未保存的修改。

### Unicode 与 UTF-8 支持
- 完整支持中文、日文、韩文等 CJK 字符。
- 支持显示 Emoji。
- 支持各类特殊符号和国际化字符。
- 基于 TextEncoder/TextDecoder 编解码，结果可靠。

### 用户认证
- 用户注册与登录。
- 使用 JWT 令牌认证，默认有效期 24 小时。
- 密码以 bcrypt（12 轮）哈希存储。

### 会话管理
- 每个用户最多 5 个并发会话（可配置）。
- 会话不活动 30 分钟后自动超时（可配置）。
- 会话在内存中管理，相关资源会自动清理。

## 技术栈

| 层级 | 技术 |
|------|------|
| 前端框架 | Vue 3 + TypeScript |
| 状态管理 | Pinia |
| 路由 | Vue Router 4 |
| 构建工具 | Vite 5 |
| 终端仿真 | XTerm.js |
| 代码编辑 | CodeMirror 6 |
| 代码格式化 | Prettier |
| HTTP 客户端 | Axios |
| 后端框架 | Rust：axum 0.8 + tokio |
| SSH / SFTP | russh + russh-sftp |
| 数据库 | LevelDB（rusty-leveldb，与 Node `classic-level` 兼容） |
| 数据验证 | Rust 实现的 zod 兼容校验 |
| 日志 | tracing |
| 安全 | 安全响应头、JWT（HS256）、bcrypt、AES-256-GCM + HKDF |
| 部署 | Docker Compose + Nginx |

旧后端（`backend/`）使用 Express.js、ssh2、classic-level、Zod、Pino 和 Helmet。

## 项目结构

```
webterm/
├── backend-rs/                 # Rust 后端（默认），见 backend-rs/README.zh-CN.md
│   ├── src/
│   │   ├── main.rs             # 入口、优雅退出
│   │   ├── app.rs              # 路由、中间件（安全头、CORS、请求体限制）
│   │   ├── config.rs           # 环境变量配置
│   │   ├── routes/             # auth、connections、history、terminal（SSE）、sftp
│   │   └── services/           # auth、crypto、db、ssh、terminal、sftp
│   ├── tests/                  # API、Node 兼容性与差分 E2E 测试
│   └── Dockerfile
├── backend/                    # 旧 Node.js/Express 后端（回滚 / 参考）
├── frontend/                   # Vue 3 前端应用
│   └── src/
│       ├── views/              # 登录、仪表板、工作区、连接面板、文件编辑器
│       ├── composables/        # useTerminal、useSftp、useFileEditor、useSSE
│       ├── api/                # API 调用层
│       ├── stores/             # Pinia 状态管理
│       ├── utils/              # 工具函数
│       └── router/             # 路由配置
├── desktop/                    # Electron 桌面外壳（@alickjoe/webterm）
├── nginx/                      # Nginx 反向代理配置
├── docs/                       # 架构分析与 Rust 后端规格说明
└── docker-compose.yml
```

## 快速开始

### Docker 部署（推荐）

1. 克隆项目并准备环境变量文件：

```bash
git clone <repo-url> webterm
cd webterm
cp .env.example .env
```

2. 编辑 `.env`，**必须修改安全相关配置**：

```bash
MASTER_SECRET=<至少 32 位的随机字符串>
JWT_SECRET=<JWT 签名密钥>
```

3. 启动服务：

```bash
docker compose up -d
```

4. 访问 `http://localhost:11112`。

> 在做 TLS 拦截的公司网络中，构建镜像时 cargo 可能无法下载 crate。这种情况可以使用可选的 `cacert` 构建 secret，见 [backend-rs/README.zh-CN.md](./backend-rs/README.zh-CN.md#docker)。

### 本地开发

**前置要求：** 后端需要 Rust（stable，edition 2024），前端需要 Node.js 20+。

```bash
# 后端
cd backend-rs
cargo run

# 前端（另开一个终端）
cd frontend
npm install
npm run dev
```

前端开发服务器运行在 `http://localhost:5173`，会把 `/api` 代理到 `http://localhost:3000` 上的后端。

如果要使用旧的 Node.js 后端，执行 `cd backend && npm install && npm run dev`。

### 切换 / 回滚后端

`docker-compose.yml` 默认构建 `./backend-rs`。回滚时把 `backend.build` 改为 `./backend`，再执行 `docker compose up -d --build backend`。两个后端共用 `webterm-data` 卷，磁盘格式也相同，不需要迁移数据。注意保持 `MASTER_SECRET` 和 `JWT_SECRET` 不变。

## 环境变量

| 变量 | 默认值 | 说明 |
|------|--------|------|
| `MASTER_SECRET` | 开发默认值 | 凭据加密主密钥，至少 32 字符 |
| `JWT_SECRET` | 开发默认值 | JWT 签名密钥 |
| `JWT_EXPIRES_IN` | `24h` | JWT 有效期（如 `30m`、`12h`、`7d`；纯数字按毫秒计算） |
| `MAX_SESSIONS_PER_USER` | `5` | 每个用户的最大并发会话数 |
| `SESSION_TIMEOUT_MINUTES` | `30` | 会话不活动超时（分钟） |
| `CORS_ORIGIN` | `*` | CORS 允许的源 |
| `PORT` | `3000` | 后端服务端口 |
| `NODE_ENV` | `development` | 运行环境（`production` / `development`）；设为 `production` 时输出 JSON 日志 |
| `ROCKSDB_PATH` | `./data/rocksdb`（Docker 中为 `/app/data/rocksdb`） | 数据库存储路径 |
| `RUST_LOG` | – | Rust 后端可选的日志过滤器，如 `webterm_backend=debug` |

## 架构概览

```
浏览器
  │
  ├── Vue 3 SPA ──── XTerm.js（终端）x N
  │                   CodeMirror 6（编辑器）
  │                   多主机标签管理（Pinia）
  │
  ▼
Nginx（反向代理，:80，对外映射为 :11112）
  │
  ├── /          → 静态文件（前端构建产物）
  ├── /api       → 代理到后端（:3000）
  └── /api/terminal/sessions/*/stream → SSE 长连接（24 小时超时）
  │
  ▼
Rust 后端：axum + tokio（:3000）
  │
  ├── JWT 认证提取器
  ├── SSH/SFTP 会话管理（内存）
  ├── LevelDB 持久化存储（用户、连接、历史）
  └── russh → 远程 SSH 服务器
```

详见 [docs/ARCHITECTURE_ANALYSIS.zh-CN.md](./docs/ARCHITECTURE_ANALYSIS.zh-CN.md)。

## API 概览

### 认证

| 方法 | 路径 | 说明 |
|------|------|------|
| POST | `/api/auth/register` | 用户注册 |
| POST | `/api/auth/login` | 用户登录 |
| GET | `/api/auth/me` | 获取当前用户 |

### 连接管理

| 方法 | 路径 | 说明 |
|------|------|------|
| GET | `/api/connections` | 列出所有连接 |
| GET | `/api/connections/:id` | 获取单个连接 |
| POST | `/api/connections` | 创建连接 |
| PUT | `/api/connections/:id` | 更新连接 |
| DELETE | `/api/connections/:id` | 删除连接 |
| POST | `/api/connections/:id/test` | 测试连接 |

### 终端

| 方法 | 路径 | 说明 |
|------|------|------|
| POST | `/api/terminal/sessions` | 创建终端会话 |
| GET | `/api/terminal/sessions` | 列出终端会话 |
| GET | `/api/terminal/sessions/:id/stream` | SSE 终端输出流 |
| POST | `/api/terminal/sessions/:id/input` | 发送终端输入 |
| POST | `/api/terminal/sessions/:id/resize` | 调整终端大小 |
| DELETE | `/api/terminal/sessions/:id` | 关闭终端会话 |

### SFTP

| 方法 | 路径 | 说明 |
|------|------|------|
| POST | `/api/sftp/sessions` | 创建 SFTP 会话 |
| GET | `/api/sftp/sessions/:id/list` | 列出目录 |
| GET | `/api/sftp/sessions/:id/stat` | 获取路径信息 |
| GET | `/api/sftp/sessions/:id/download` | 下载文件 |
| POST | `/api/sftp/sessions/:id/upload` | 上传文件 |
| DELETE | `/api/sftp/sessions/:id/file` | 删除文件/目录 |
| POST | `/api/sftp/sessions/:id/mkdir` | 创建目录 |
| POST | `/api/sftp/sessions/:id/rename` | 重命名 |
| GET | `/api/sftp/sessions/:id/file/content` | 读取文件内容（编辑器） |
| PUT | `/api/sftp/sessions/:id/file/content` | 保存文件内容（编辑器） |
| DELETE | `/api/sftp/sessions/:id` | 关闭 SFTP 会话 |

### 命令历史

| 方法 | 路径 | 说明 |
|------|------|------|
| GET | `/api/history` | 获取命令历史列表 |
| POST | `/api/history` | 添加命令到历史 |
| DELETE | `/api/history` | 清空命令历史 |

### 其他

| 方法 | 路径 | 说明 |
|------|------|------|
| GET | `/api/health` | 健康检查 |

完整的请求与响应约定见 [docs/SPEC-rust-backend.zh-CN.md](./docs/SPEC-rust-backend.zh-CN.md)。

## 测试

```bash
cd backend-rs
cargo fmt --check && cargo clippy --all-targets -- -D warnings
cargo test                 # 单元、API 与 Node 兼容性测试
tests/e2e/run-e2e.sh       # 差分 E2E：用真实 OpenSSH 服务器对比 TS 与 Rust（需要 Docker）
```

CI（[`.github/workflows/backend-rs.yml`](./.github/workflows/backend-rs.yml)）会运行以上全部测试。

## 安全说明

- 用户密码以 bcrypt（12 轮）哈希存储。
- SSH 密码和私钥使用 AES-256-GCM 加密，每个用户的密钥由主密钥经 HKDF-SHA256 派生。
- 所有 API 请求都通过 JWT Bearer Token 认证。
- 资源按会话隔离，用户只能访问自己的连接和会话。
- 返回与 Helmet 默认配置等效的安全响应头。
- 文件编辑器拒绝二进制文件，文件大小上限为 1MB。
- 文件上传上限为 100MB。

## License

MIT
