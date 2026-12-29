# rust_rearend

Rust 后端工程。当前提供进程和依赖检查、首个管理员初始化、用户名密码登录和当前用户查询；文件业务将在后续接入。

## Windows 本地运行

安装 Rust stable 和 Visual Studio C++ 构建工具后，在 PowerShell 中执行：

```powershell
cargo run
```

另开终端检查：

```powershell
curl.exe http://127.0.0.1:8080/api/v1/health
```

返回 `{"status":"ok"}` 表示服务进程可访问；该接口不检查数据库或 MinIO。使用 `Ctrl+C` 停止服务。默认只监听本机；可通过环境变量 `APP_HOST` 和 `APP_PORT` 修改。`.env.example` 仅供参考，程序不会自动加载 `.env`。

## 服务配置和就绪检查

可以不配置外部服务直接启动，此时 `/api/v1/ready` 返回 HTTP 503，并将未配置的依赖标记为 `not_configured`。要检查真实服务，在启动前设置以下环境变量：

```text
DATABASE_URL=postgres://用户名:密码@192.168.1.73:5432/数据库名
MINIO_ENDPOINT=http://192.168.1.73:9000
MINIO_BUCKET=开发bucket
MINIO_REGION=us-east-1
MINIO_ACCESS_KEY=开发账号
MINIO_SECRET_KEY=开发密钥
```

例如，Windows PowerShell 中可以使用 `$env:DATABASE_URL = '<连接串>'` 和 `$env:MINIO_ENDPOINT = 'http://192.168.1.73:9000'` 设置当前终端的环境变量，再运行 `cargo run`；其他 MinIO 参数也以相同方式设置。请使用独立开发账号，并避免将真实连接串和密钥写入源码或聊天记录。

MinIO 的 endpoint、bucket、access key 和 secret key 必须一起配置；region 可省略，默认 `us-east-1`。`/api/v1/ready` 分别执行 PostgreSQL `SELECT 1` 和 MinIO `HeadBucket`，每项超时为 3 秒。两项都成功返回 HTTP 200，否则返回 503 和各项状态；`HeadBucket` 需要相应的 bucket 访问权限。就绪响应不会返回连接串或密钥。

数据库连接采用惰性连接，启动时不会连接数据库；MinIO 客户端也只在检查时访问。`migrations/` 是后续 SQLx 迁移的预留目录，本阶段不会修改数据库。请求日志为 JSON，包含方法、路径、状态和 `x-request-id`，不记录查询字符串或凭据。可以通过 `RUST_LOG` 调整日志级别。

设置 `API_DOCS_ENABLED=true` 可启用 `/swagger-ui/` 和 `/api/v1/openapi.json`；默认关闭。Swagger UI 的静态资源随程序打包，运行时不需要联网。

## 初始化开发用户

以下操作会修改 `DATABASE_URL` 指向的数据库。请先确认使用的是独立开发数据库，检查并备份后再自行执行；应用启动时不会自动迁移或创建用户。

1. 在当前终端设置开发数据库的 `DATABASE_URL`。密码留在本机环境变量中，不需要发送给其他人。
2. 执行 `cargo run --bin db_migrate -- status`，只读查看目标数据库名和已有表；确认它是专用开发数据库。
3. 检查 `migrations/202612290001_users.sql`，确认后执行 `cargo run --bin db_migrate -- apply` 创建用户和角色表。迁移由 SQLx 记录版本，不需要安装单独的 `sqlx-cli`。
4. 设置 `JWT_SECRET` 为至少 32 字节的随机密钥，不要提交到仓库或发送到聊天中。更换密钥会使已有访问令牌失效。
5. 运行 `cargo run --bin bootstrap_admin`。按照提示输入用户名和密码；密码支持粘贴且会在终端显示，不作为命令行参数。注意避免他人看到终端或终端记录中的密码。该命令只允许在用户表为空时初始化首个管理员。
6. 运行 `cargo run` 启动服务。通过 `POST /api/v1/auth/login` 提交 `{"username":"用户名","password":"密码"}`，返回 15 分钟访问令牌。随后在 `GET /api/v1/auth/me` 请求头中填写 `Authorization: Bearer <access_token>`。

用户名或密码不正确、用户被禁用时，登录返回相同的 401 错误；认证服务未配置数据库或 JWT 密钥时返回 503。密码使用 Argon2 哈希保存，认证过程不记录密码或令牌。

当前版本尚未实现 refresh token、退出时令牌撤销、用户管理 API、基于 IP 的登录限流或登录审计；请在补齐这些能力并验证权限策略前，不要将登录接口用于公网生产环境。

## Linux Docker Compose

将源码（包括 `Cargo.lock`）同步到服务器的独立开发目录后执行：

```bash
docker compose up -d --build
docker compose logs -f backend
```

默认将服务映射到服务器的 `127.0.0.1:8080`，供服务器本机或 SSH 隧道访问。正式接入反向代理或内网穿透时，再根据部署拓扑配置绑定地址。此 Compose 只管理后端，不创建或修改现有 PostgreSQL、MinIO 服务。

Compose 会读取项目目录的 `.env` 并将上面的配置传给后端；可复制 `.env.example` 后填写开发凭据，勿提交 `.env`。容器中的 `127.0.0.1` 指容器自己，应使用容器可以访问的服务器地址或现有 Docker 网络别名，实际连接方式需根据服务器网络配置确认。
