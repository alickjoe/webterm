# SPEC：WebTerm 后端 Rust 重写

> [English](./SPEC-rust-backend.md) | 中文
>
> 分支：`feature/rust-backend`（基于 `main` @ `08e5e4c`）
> 状态：**已实现**（已评审通过；经验证的差异见 §6.5）

## 1. 目标

- 用 Rust 重新实现 `backend/`（Express + ssh2 + LevelDB）的全部功能，产出新 crate `backend-rs/`。
- **对外接口严格 1:1 兼容**：路径、HTTP 方法、状态码、JSON 字段名与结构、SSE 事件名与数据格式、鉴权方式完全不变，**前端、nginx 零改动**。
- **直接读写现有 LevelDB 数据目录**，零迁移：已注册用户、已保存连接（含加密凭据）、命令历史在切换后继续可用。
- `docker-compose.yml` 中 `backend` 服务切换为 Rust 实现；原 TS 后端代码保留在 `backend/`，可一行配置回退。
- 文档提供中英文两版（见 §9）。

## 2. 非目标

- 不改前端、不改 nginx、不改桌面端（`desktop/`）。
- 不新增业务功能（不做私钥口令、主机密钥校验、多因素认证等）。
- 不做数据格式升级或存储引擎更换。
- 不删除 `backend/` TS 代码（后续确认稳定后另行清理）。

## 3. 技术选型

| 关注点 | 选型 | 说明 |
|---|---|---|
| 异步运行时 | `tokio` | |
| Web 框架 | `axum` 0.8 + `tower-http` | 路由、CORS、请求体限制、Trace |
| SSH | `russh`（含 keys） | 纯 Rust、异步；支持 OpenSSH / PEM(PKCS#1/#8) 格式的 RSA、ECDSA、Ed25519 私钥 |
| SFTP | `russh-sftp` | |
| 存储 | `rusty-leveldb`（`asyncdb-tokio` 特性） | 纯 Rust 的 LevelDB 实现，兼容现有磁盘格式（含 snappy） |
| 密码哈希 | `bcrypt` | 兼容 Node `bcrypt` 生成的 `$2b$12$...` 哈希 |
| JWT | `jsonwebtoken` | HS256，载荷 `{sub, username, iat, exp}` |
| 凭据加密 | `aes-gcm` + `hkdf` + `sha2` | 与现有格式完全一致（见 §6.3） |
| 序列化 | `serde` / `serde_json` | 字段一律 camelCase |
| 其他 | `uuid`(v4)、`chrono`、`base64`、`rand` | |
| 日志 | `tracing` + `tracing-subscriber` | 生产 JSON、开发彩色文本 |

构建：`x86_64-unknown-linux-musl` 静态二进制；运行镜像 `alpine`（保留 `wget`，使 compose 健康检查不变）。

## 4. 目录结构

```
backend-rs/
├── Cargo.toml
├── Dockerfile               # 多阶段：rust:alpine 构建 → alpine 运行
├── .dockerignore
├── README.md / README.zh-CN.md
├── src/
│   ├── main.rs              # 启动、优雅停机
│   ├── config.rs            # 环境变量
│   ├── app.rs               # 路由装配、CORS、安全头
│   ├── error.rs             # 统一错误 → {error, details?}
│   ├── extract.rs           # Auth 提取器（Bearer / ?token=）、JSON 校验提取器
│   ├── models.rs            # User / Connection / FileEntry / JwtClaims
│   ├── services/
│   │   ├── db.rs            # LevelDB 封装：get/put/del/prefix scan
│   │   ├── auth.rs          # 注册、登录、JWT
│   │   ├── crypto.rs        # HKDF + AES-256-GCM
│   │   ├── ssh.rs           # 终端会话管理器 + SSE 广播
│   │   └── sftp.rs          # SFTP 会话管理器
│   └── routes/
│       ├── auth.rs  connections.rs  terminal.rs  sftp.rs  history.rs
└── tests/
    ├── compat_crypto.rs     # Node 生成的密文/哈希/JWT 在 Rust 侧可验证
    ├── compat_leveldb.rs    # 打开 Node `level` 生成的数据库夹具
    ├── fixtures/            # 由 scripts/gen-fixtures.mjs 生成
    └── e2e/                 # 基于 openssh 容器的 TS/Rust 差分测试
```

## 5. 配置（环境变量，名称与默认值不变）

| 变量 | 默认值 | 说明 |
|---|---|---|
| `PORT` | `3000` | |
| `NODE_ENV` | `development` | 沿用此名；`production` 时日志级别 info + JSON 格式（`RUST_LOG` 可覆盖） |
| `MASTER_SECRET` | `dev-master-secret-change-in-production-32chars!` | 凭据加密主密钥 |
| `JWT_SECRET` | `dev-jwt-secret-change-in-production` | |
| `JWT_EXPIRES_IN` | `24h` | 兼容 `ms` 格式（与 Node jsonwebtoken 一致）：`Ns/Nm/Nh/Nd/Nw/Ny`，也支持 `2 days` 这类长写法。环境变量是字符串，所以纯数字表示**毫秒** |
| `ROCKSDB_PATH` | `./data/rocksdb` | 名称保留（实际为 LevelDB 格式） |
| `MAX_SESSIONS_PER_USER` | `5` | 仅计终端会话（与现状一致） |
| `SESSION_TIMEOUT_MINUTES` | `30` | 终端会话空闲超时，每 60s 扫描 |
| `CORS_ORIGIN` | `*` | |

## 6. 兼容性契约

### 6.1 HTTP API（全部前缀 `/api`）

除 `/health`、`/auth/register`、`/auth/login` 外均需鉴权：`Authorization: Bearer <jwt>` 或查询参数 `?token=<jwt>`。
鉴权失败：缺失 → `401 {"error":"Authentication required"}`；无效/过期 → `401 {"error":"Invalid or expired token"}`。

| 方法 | 路径 | 成功响应 | 主要错误 |
|---|---|---|---|
| GET | `/health` | `{status:"ok", timestamp}` | |
| POST | `/auth/register` | `201 {user:{id,username,email}}` | 400 校验、409 `Username already exists` / `Email already exists` |
| POST | `/auth/login` | `{user:{...}, token}` | 400、401 `Invalid username or password` |
| GET | `/auth/me` | `{user:{...}}` | 404 `User not found` |
| GET | `/connections` | `[{...safe, hasPassword, hasPrivateKey}]` | |
| GET | `/connections/:id` | 同上单个对象 | 404 `Connection not found` |
| POST | `/connections` | `201` 安全对象（不含 `encrypted*`，**也不含** `has*`，与现状一致） | 400 |
| PUT | `/connections/:id` | 安全对象 | 400、404 |
| DELETE | `/connections/:id` | `{success:true}` | 404 |
| POST | `/connections/:id/test` | `{success, message}`（`Connection successful` / `Connection timeout` / 错误信息） | 404 |
| GET | `/terminal/sessions` | `[{id, connectionId, createdAt, lastActivityAt}]` | |
| POST | `/terminal/sessions` | `201 {sessionId}` | 400、404、500 `Maximum sessions (N) reached` 等 |
| GET | `/terminal/sessions/:id/stream` | SSE（见 6.2） | 404、403 `Access denied` |
| POST | `/terminal/sessions/:id/input` | `{success:true}`；body `{data:<base64>}` | 400、403、404 |
| POST | `/terminal/sessions/:id/resize` | `{success:true}`；`cols∈[1,500]`、`rows∈[1,200]` | 400、403、404 |
| DELETE | `/terminal/sessions/:id` | `{success:true}` | 403、404 |
| POST | `/sftp/sessions` | `201 {sessionId}` | 400、404 |
| GET | `/sftp/sessions/:id/list?path=` | `FileEntry[]`（目录优先，再按名称排序；`path` 默认 `/`） | 403、404、500 |
| GET | `/sftp/sessions/:id/download?path=` | 流式下载，`Content-Disposition: attachment; filename="<basename>"` | 400 `Path is required` |
| POST | `/sftp/sessions/:id/upload` | multipart：`file` + `path`（以 `/` 结尾则拼接原文件名）；上限 100MB；`{success:true, path}` | 400 `File and path are required` |
| DELETE | `/sftp/sessions/:id/file` | body `{path}`；目录用 rmdir，否则 unlink | 400、500 |
| POST | `/sftp/sessions/:id/mkdir` | body `{path}` | |
| POST | `/sftp/sessions/:id/rename` | body `{oldPath,newPath}` | |
| GET | `/sftp/sessions/:id/stat?path=` | `FileEntry` | |
| GET | `/sftp/sessions/:id/file/content?path=` | `{content, path, size}` | 400 目录、413 `{error,size,limit:1048576}`、422 `Binary file cannot be edited` |
| PUT | `/sftp/sessions/:id/file/content` | body `{path, content(≤1MiB)}` → `{success:true, path, size}` | 400 |
| DELETE | `/sftp/sessions/:id` | `{success:true}` | |
| GET | `/history` | `{commands: string[]}` | |
| POST | `/history` | body `{command(1..4096)}`，去重置顶、最多 15 条 → `{success:true}` | 400 |
| DELETE | `/history` | `{success:true}` | |

- 校验失败统一 `400 {"error":"Validation error","details":[...]}`；`details` 为 zod 风格的 issue 数组（`code`、`path`、`message`），尽力对齐，前端不依赖其内容。
- 注册校验：`username` 3–32 位 `[a-zA-Z0-9_-]`，`email` 合法邮箱，`password` 6–128；连接校验：`name` 1–128、`host` 1–256、`port` 1–65535（默认 22）、`username` 1–128、`authType ∈ {password, privateKey}`。
- 未捕获错误：`500 {"error":"Internal server error"}`；各接口的 500 文案与现状逐一对齐。
- `FileEntry`：`{name, path, type: file|directory|symlink, size, modifiedAt(ISO), permissions("rwxr-xr-x"), owner(uid), group(gid)}`。
- 时间戳格式统一为 JS `toISOString()` 格式：`YYYY-MM-DDTHH:mm:ss.sssZ`。
- 响应头：非 SSE 路由附加与 `helmet()` 默认一致的安全头；CORS 行为与 `cors({origin, credentials:true})` 一致。
- 请求体 JSON 上限 2MB。

### 6.2 SSE 协议（`/terminal/sessions/:id/stream`）

- 响应头：`Content-Type: text/event-stream`、`Cache-Control: no-cache, no-transform`、`Connection: keep-alive`、`X-Accel-Buffering: no`、`Content-Encoding: none`；不加 helmet 头。
- 首包：`:` + 2048 个空格 + `\n\n` 填充注释，随后 `event: connected` / `data: {"sessionId":"..."}`。
- `event: output` / `data: {"output":"<base64>"}`：stdout 与 stderr 均以此事件广播给该会话所有 SSE 客户端。
- `event: ping` / `data: {}`：每 15s 心跳。
- `event: close` / `data: {"reason": "stream_closed"|"ssh_disconnected"|"session_closed"}`，随后结束响应。
- `event: error` / `data: {"code":"SSH_ERROR","message":"..."}`。
- 同一会话支持多个 SSE 客户端；客户端断开仅移除自身，不关闭 SSH。

### 6.3 数据与加密兼容

LevelDB 键空间（值均为 UTF-8 字符串）：

| 键 | 值 |
|---|---|
| `user:<id>` | User JSON `{id, username, email, passwordHash, createdAt, updatedAt}` |
| `user:username:<username>` | userId |
| `user:email:<email>` | userId |
| `connection:<userId>:<connId>` | Connection JSON（`encryptedPassword` / `encryptedPrivateKey` 可选） |
| `history:<userId>` | JSON 字符串数组 |

- 前缀扫描范围：`[prefix, prefix + "\xFF"]`，与 Node 实现一致。
- 凭据加密：`key = HKDF-SHA256(ikm=MASTER_SECRET, salt=userId, info="webterm-encryption", L=32)`；AES-256-GCM，12 字节 IV、16 字节 tag；存储格式 `base64(iv):base64(tag):base64(ciphertext)`。
- 密码：bcrypt cost 12，新哈希使用 `$2b$` 前缀。
- JWT：HS256，`{sub: userId, username, iat, exp}`；Node 签发的未过期 token 在 Rust 侧继续有效，反之亦然。
- **约束**：同一数据目录不得同时被 TS 与 Rust 后端打开（LevelDB `LOCK` 文件互斥）。

### 6.4 SSH 行为

- 连接超时 10s；不校验主机密钥（与 ssh2 默认行为一致，文档中列为安全风险）。
- 终端：PTY `xterm-256color`，初始 80×24；resize 调用 window-change。
- 认证：`password` 或 `privateKey`（无口令）。
- 终端会话：每用户上限 `MAX_SESSIONS_PER_USER`；空闲超时清理；SSH 断开时向 SSE 客户端发送 `close` 并移除会话。
- SFTP 会话：不计入上限、无超时清理（与现状一致）。
- 文件内容读取：先 stat，>1MiB 返回 413；内容含 `0x00` 返回 422；否则按 UTF-8 返回（非法字节以替换字符处理，与 Node 一致）。
- 上传、下载均为**流式**处理（对外行为不变）。

### 6.5 已知不可避免的差异

- SSH/SFTP 错误信息：常见错误沿用 ssh2/Node 的措辞，例如 `All configured authentication methods failed`、`connect ECONNREFUSED <ip>:<port>`、`getaddrinfo ENOTFOUND <host>`、`Timed out while waiting for handshake`。SFTP 错误与 ssh2 一样，直接透传服务端返回的状态消息。较少见的底层错误来自 russh，措辞可能不同。
- 文件列表的名称排序：Node 使用 ICU `localeCompare`，Rust 使用"不区分大小写 + Unicode 码点"近似；ASCII 名称结果一致。
- 日志格式由 pino 变为 tracing（生产环境输出 JSON，可用 `RUST_LOG` 调整）。

实现过程中还发现以下细微差异，均不影响前端：

| 方面 | TS 后端 | Rust 后端 |
|---|---|---|
| 条件请求 | Express 自动加 `ETag`，可返回 `304` | 不加 `ETag`，不返回 `304`，始终 `200` |
| 路由匹配 | 不区分大小写 | 区分大小写（前端统一使用小写） |
| multipart 文件名编码 | multer 按 latin1 解码，非 ASCII 文件名会乱码 | 按 UTF-8 解码 |
| 下载非 latin1 文件名 | 设置 `Content-Disposition` 时抛异常，返回 `500` | 附加 RFC 5987 `filename*=UTF-8''…` 参数 |
| 对已关闭通道执行 `input` / `resize` | 写入错误只记日志 | 直接忽略，响应同样是 `{"success":true}` |
| SFTP 单次请求超时 | 无（可能无限挂起） | 每个请求 120 秒 |

差分 E2E 验证：142 条归一化后的请求/响应记录逐字节一致，包括状态码、响应头、zod 错误详情、SSE 事件和 SFTP 权限（新建文件与 ssh2 一样，以 `0666` 打开后再 fchmod）。

## 7. 部署

- `docker-compose.yml`：`backend.build` 由 `./backend` 改为 `./backend-rs`；环境变量、数据卷、端口、健康检查（`wget .../api/health`）不变。
- 回退：把 `build` 改回 `./backend` 后 `docker compose up -d --build backend` 即可，数据卷可共用。
- 本地开发：`cd backend-rs && cargo run`（监听 3000，前端 Vite 代理无需改动）。
- CI：新增 `.github/workflows/backend-rs.yml`，在 `backend-rs/**` 或 `backend/**` 变更时执行 `cargo fmt --check`、`cargo clippy -D warnings`、`cargo test` 以及差分 E2E（`tests/e2e/run-e2e.sh`）。
- 存在 TLS 解密网关的网络：`docker build --secret id=cacert,src=/etc/ssl/certs/ca-certificates.crt backend-rs`，让 cargo 能经代理拉取 crate。该 secret 是可选的。

## 8. 验证计划

1. **单元测试**：加解密往返、HKDF 向量、`JWT_EXPIRES_IN` 解析、权限字符串格式化、历史去重裁剪、输入校验。
2. **兼容性测试**：用 `scripts/gen-fixtures.mjs`（调用现有 Node 依赖）生成夹具：Node 加密的密文、bcrypt 哈希、JWT、`level` 写入的 LevelDB 目录；Rust 测试逐一验证可解密/可校验/可读取，并验证 Rust 写入后 Node 仍可读取。
3. **端到端**（差分）：`tests/e2e/run-e2e.sh` 启动 `openssh-server` 测试容器，先后对 TS 后端和 Rust 后端执行同一个 `scenario.mjs`，要求两份归一化记录完全一致。场景覆盖全部接口：注册→登录→连接 CRUD→test→终端（SSE 收到 `connected`/`output`，发送 `echo` 命令并读回）→resize→SFTP（mkdir、上传、list、stat、读写内容、413/422、rename、下载校验内容、删除）→历史→关闭会话。
4. **数据迁移演练**（已在 `run-e2e.sh` 中自动化）：在同一个数据卷上，TS 写入用户、连接和历史，Rust 负责校验，包括旧 JWT 以及用迁移过来的凭据做 SSH 测试。之后 Rust 再写入数据，由 TS 校验，以证明可以回退。
5. **前端回归**：完整 compose 启动，在浏览器中走一遍登录、开终端、SFTP 浏览/编辑/上传下载。

## 9. 文档交付（中英文两版）

约定：英文为 `X.md`，中文为 `X.zh-CN.md`，文件顶部互相链接。

| 文档 | 动作 |
|---|---|
| `README.md` | 改为纯英文版；技术栈、项目结构、本地开发、环境变量、架构图更新为 Rust 后端 |
| `README.zh-CN.md` | 新增，中文版，内容同上 |
| `docs/SPEC-rust-backend.md` / `.zh-CN.md` | 本 spec |
| `docs/ARCHITECTURE_ANALYSIS.md` | 改为英文版并更新后端部分 |
| `docs/ARCHITECTURE_ANALYSIS.zh-CN.md` | 现有中文内容迁移至此并更新后端部分 |
| `backend-rs/README.md` / `.zh-CN.md` | 构建、运行、测试、模块说明 |
| `docs/SPEC-electron-client.md` | 不改动 |

## 10. 里程碑

1. M1 骨架：配置、日志、LevelDB、crypto/auth、`/health`、`/auth/*`、`/history`、兼容性测试。
2. M2：`/connections/*`（含 test）。
3. M3：终端会话 + SSE。
4. M4：SFTP 全部接口。
5. M5：Dockerfile、compose 切换、CI、E2E 与浏览器回归。
6. M6：中英文文档更新。

每个里程碑一个提交（作者 `alickjoe`），全部完成后推送分支并按需创建 PR。

## 11. 风险

| 风险 | 应对 |
|---|---|
| `rusty-leveldb` 与 Node `classic-level`（LevelDB 1.23）格式存在边缘不兼容 | 兼容性测试优先完成（M1）；若失败，回到评审改用 `rocksdb` crate（可打开 LevelDB 数据） |
| russh 与某些老旧 SSH 服务器算法协商失败 | 启用 russh 支持的较宽算法集合；E2E 覆盖 RSA/Ed25519 |
| 私钥格式覆盖不全（如加密私钥、PuTTY ppk） | 与现状一致：不支持口令；返回明确错误 |
