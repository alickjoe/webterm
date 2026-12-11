# WebTerm 后端（Rust）

[English](./README.md) | 简体中文

WebTerm 后端的 Rust 实现，基于 axum + tokio + russh，可以**直接替换** [`../backend`](../backend) 中旧的 Node.js 后端：

- HTTP API 保持一致，包括路由、状态码、JSON 结构、zod 风格的校验错误和 SSE 事件格式。前端和 nginx 都不需要改动。
- 读写**同一个 LevelDB 数据目录**，可以在同一个数据卷上来回切换两个后端。
- Docker 镜像约 26 MB，Node 版则有数百 MB；启动只需毫秒级时间。

完整的接口约定和已知差异见 [docs/SPEC-rust-backend.zh-CN.md](../docs/SPEC-rust-backend.zh-CN.md)。

## 技术栈

| 关注点 | Crate |
|---|---|
| HTTP / 路由 | axum 0.8、tower-http |
| 异步运行时 | tokio |
| SSH / SFTP | russh、russh-sftp |
| 存储 | rusty-leveldb（磁盘格式与 Node `classic-level` 兼容） |
| 认证 | jsonwebtoken（HS256）、bcrypt（12 轮） |
| 凭据加密 | aes-gcm + hkdf/sha2（AES-256-GCM，按用户以 HKDF-SHA256 派生密钥） |
| 日志 | tracing（生产环境输出 JSON） |

## 目录结构

```
backend-rs/
├── src/
│   ├── main.rs          # 入口：日志、打开数据库、优雅退出
│   ├── app.rs           # 路由、安全响应头、CORS、请求体限制、404 兜底
│   ├── config.rs        # 环境变量
│   ├── error.rs         # ApiError -> JSON 响应
│   ├── extract.rs       # AuthUser（Bearer 头或 ?token=）、JSON/查询参数提取器
│   ├── validate.rs      # 与 zod 兼容的校验错误
│   ├── models.rs        # User / Connection / 历史记录
│   ├── routes/          # auth、connections、history、terminal（SSE）、sftp
│   └── services/        # auth、crypto、db、ssh、terminal、sftp
├── tests/
│   ├── api.rs           # 路由级测试（不依赖网络）
│   ├── compat.rs        # 读取 Node 生成的 LevelDB / bcrypt / JWT / AES-GCM 数据
│   ├── fixtures/        # Node 生成的测试夹具（见 scripts/gen-fixtures.mjs）
│   └── e2e/             # 用真实 OpenSSH 服务器做 TS 与 Rust 的差分端到端测试
├── scripts/gen-fixtures.mjs
└── Dockerfile
```

## 本地运行

需要较新的 stable Rust 工具链（edition 2024）。

```bash
cd backend-rs
cargo run                    # 监听 :3000，Vite 开发代理无需修改
```

数据默认写入 `./data/rocksdb`。把 `ROCKSDB_PATH` 指向已有目录，就可以复用 Node 后端写入的数据。LevelDB 只允许单进程访问，所以要先停掉 Node 后端。

## 配置

| 变量 | 默认值 | 说明 |
|---|---|---|
| `PORT` | `3000` | 监听端口 |
| `NODE_ENV` | `development` | 设为 `production` 时输出 `info` 级别的 JSON 日志。使用内置开发密钥时会记录警告 |
| `MASTER_SECRET` | 开发默认值 | 凭据加密主密钥（≥ 32 字符）。要解密已有数据，**必须与 Node 后端使用的值一致** |
| `JWT_SECRET` | 开发默认值 | JWT 签名密钥。值不变，已签发的 token 就继续有效 |
| `JWT_EXPIRES_IN` | `24h` | `ms` 格式，如 `30m`、`12h`、`7d`；纯数字按毫秒计算 |
| `ROCKSDB_PATH` | `./data/rocksdb` | LevelDB 目录（Docker 中为 `/app/data/rocksdb`） |
| `MAX_SESSIONS_PER_USER` | `5` | 每个用户可同时打开的终端会话数 |
| `SESSION_TIMEOUT_MINUTES` | `30` | 终端会话的空闲超时时间 |
| `CORS_ORIGIN` | `*` | `Access-Control-Allow-Origin` 的值，与 Node 后端相同 |
| `RUST_LOG` | – | 可选的 tracing 过滤器，如 `webterm_backend=debug` |

## Docker

```bash
docker build -t webterm-backend-rs backend-rs
```

根目录的 `docker-compose.yml` 已用这个镜像构建 `backend` 服务。

在做 TLS 拦截的公司网络中，cargo 下载 crate 需要公司 CA 证书。可以把它作为可选的 BuildKit secret 传入：

```bash
docker build --secret id=cacert,src=/etc/ssl/certs/ca-certificates.crt -t webterm-backend-rs backend-rs
```

## 从 Node 后端迁移 / 回滚

1. 保持 `MASTER_SECRET` 和 `JWT_SECRET` 不变。
2. 在 `docker-compose.yml` 中把 `backend.build` 设为 `./backend-rs`（现在的默认值），然后执行 `docker compose up -d --build backend`。
3. 回滚时改为 `./backend` 后重新构建。两个后端共用 `webterm-data` 卷，任何一方写入的数据另一方都能读取。

## 测试

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test                       # 单元测试 + API 测试 + Node 兼容性测试
tests/e2e/run-e2e.sh             # 需要 Docker，会构建两个后端
```

`run-e2e.sh` 依次执行以下步骤：

1. 启动一个 OpenSSH 容器。
2. 先后对 TypeScript 后端和 Rust 后端运行 [`tests/e2e/scenario.mjs`](tests/e2e/scenario.mjs)。场景覆盖全部接口：认证、连接、历史、终端 SSE/输入/调整尺寸，以及所有 SFTP 操作。
3. 对比两份规范化后的记录，要求完全一致。
4. 在同一个卷上验证 TS → Rust → TS 的数据迁移。

脚本常用的环境变量：

- `SKIP_BUILD=1`、`RS_IMAGE`、`TS_IMAGE`：复用已构建的镜像。
- `DOCKER_BUILD_ARGS`：传入额外的构建参数，例如上面的 `--secret`。
- 结果写入 `tests/e2e/out/`。

重新生成 Node 测试夹具只需要 Docker，在仓库根目录执行：

```bash
docker run --rm -v "$PWD/backend-rs:/work" -w /work/scripts node:20 \
  sh -c "npm i --no-save --no-package-lock --silent level@8 bcrypt@5 jsonwebtoken@9 && node gen-fixtures.mjs; rm -rf node_modules"
```
