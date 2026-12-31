# rust_rearend

Rust 后端工程。提供进程和依赖检查、用户登录，以及基于 PostgreSQL 和 MinIO 的文件上传、目录浏览、下载和操作日志。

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

数据库连接采用惰性连接，启动时不会连接数据库；MinIO 客户端在实际请求时访问。应用启动时不会自动执行 `migrations/` 中的迁移。请求日志为 JSON，包含方法、路径、状态和 `x-request-id`，不记录查询字符串或凭据。可以通过 `RUST_LOG` 调整日志级别。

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

当前版本尚未实现 refresh token、退出时令牌撤销或用户管理 API；公网使用前还需要完成反向代理来源地址和权限策略验证。

## 登录限流和审计

先在确认后的开发数据库应用 `202612290008_login_audit.sql`。登录接口按 TCP 实际连接来源限流：同一来源每 1 分钟最多 20 次，同一来源对同一用户名每 5 分钟最多 5 次，成功与失败均计入。超出时返回 `429 LOGIN_RATE_LIMITED`；同一来源的检查正在并发进行时也可能暂时返回 429。限流窗口由 PostgreSQL 记录，多个连接同一数据库的后端实例共享，不会因为重启后端而重置。超过窗口后自动恢复；这不是永久账户锁定，也不能阻止从不同来源发起的分布式尝试。

`login_attempts` 记录来源地址、符合规则的用户名、时间及 `success`、`failed`、`limited`、`error` 或 `pending` 状态，不保存密码、密码哈希或令牌。为避免超限请求无限放大日志，同一来源的限流记录最多每分钟写一条；非阻塞锁竞争的 429 不单独记日志。JSON 格式错误、请求体过大、服务未配置等未进入登录处理的请求不受此处限流和审计。数据库或进程异常时日志可能停留 `pending`。仅管理员可通过 `GET /api/v1/auth/login-logs` 查询，支持 `limit`（1–100，默认 20）和 `offset` 分页；时间为 UTC。日志目前没有自动清理策略，部署时需要结合隐私和容量要求制定保留策略。

安全边界：只使用与后端建立 TCP 连接的地址，不信任 `X-Forwarded-For` 或 `X-Real-IP`。Docker 端口映射、反向代理或内网穿透可能让多个真实用户表现为同一个代理或网关地址，共用限额；实际来源地址以日志为准。接入公网代理前，必须先设计并验证可信代理链和入口限流，不要简单地信任客户端提供的转发头。若数据库不可用，登录失败关闭并返回 503，避免绕过限流和审计。

联调可运行 `node test_file/login_rate_test.cjs`：脚本先使用本地忽略的 `test_file/login.txt` 登录管理员，再用随机不存在的用户名依次尝试 6 次，预期为 5 次 401 和 1 次 429，并检查审计。测试会消耗当前来源的登录额度，可能影响同一来源的其他用户一分钟；若来源已经有限流记录，需等窗口过去再测试。只在隔离开发环境运行。

## 管理员用户管理

管理员可通过以下接口管理普通用户；这些接口需要 Bearer 管理员令牌，创建接口只赋予 `user` 角色，不能通过这里把用户提升为管理员：

- `POST /api/v1/admin/users`：创建用户，Body 为 `{"username":"user1","password":"至少12位密码","nickname":"昵称"}`，成功返回 201。
- `GET /api/v1/admin/users?status=active&limit=20&offset=0`：查询用户列表，返回角色和状态，不返回密码哈希。
- `PATCH /api/v1/admin/users/<用户UUID>/status`：启用或禁用用户，Body 为 `{"status":"active"}` 或 `{"status":"disabled"}`；不能禁用当前管理员自身。
- `POST /api/v1/admin/users/<用户UUID>/password`：重置密码，Body 为 `{"password":"至少12位新密码"}`。
- `GET /api/v1/admin/users/<用户UUID>/permissions`：查询用户的目录读、写、删除权限。

Dashboard 首页可调用 `GET /api/v1/admin/dashboard/summary`，返回用户总数和状态、近 24 小时登录与文件操作统计、最近用户、最近文件操作，以及 MinIO 状态。该接口只读且仅管理员可访问。

## Refresh Token 和退出登录

登录成功时会同时返回 15 分钟的 `access_token` 和 8 小时的 `refresh_token`。Refresh token 只以 SHA-256 哈希保存到数据库，不保存可直接使用的明文。使用 `POST /api/v1/auth/refresh`、Body `{"refresh_token":"..."}` 换取一组新的令牌；刷新会轮换并撤销旧 refresh token，旧 token 不能再次使用。使用 `POST /api/v1/auth/logout`、相同 Body 撤销当前 refresh token。禁用用户或管理员重置密码时，该用户的全部 refresh token 会立即撤销。迁移文件为 `202612290010_refresh_tokens.sql`；`202612290011_shorten_refresh_tokens.sql` 会收紧已经存在的未撤销 token。

这些操作写入 `admin_user_operation_logs`，不记录密码。创建用户后，再使用已有的 `PUT /api/v1/file-permissions/<用户UUID>` 为其授予目录读取、上传或删除权限。用户管理迁移为 `202612290009_admin_user_audit.sql`。

## 文件接口及 Postman 测试

文件功能需要配置数据库和 MinIO。在确认目标为开发数据库后运行 `cargo run --bin db_migrate -- apply`，应用尚未执行的迁移，包括 `202612290003_file_permissions.sql`；不要修改已经执行的迁移。启动后检查 `/api/v1/ready`，登录获得令牌。以下接口在 Postman 的 Authorization 中选择 Bearer Token 并填写令牌。

1. **浏览目录**：`GET http://127.0.0.1:8080/api/v1/files`。Params 中 `directory` 留空查看根目录，`directory=photos` 查看 `photos/`。`directories` 和 `files` 来自 MinIO，包含本服务部署前已有的对象。每次最多查询 200 项，响应的 `next_continuation_token` 非空时，将它作为下一次请求的 `continuation_token` 参数。对于只获子目录授权的用户，祖先层级只显示授权路径，不提供 S3 分页令牌；这些入口可能指向尚不存在的路径。
2. **上传**：`POST http://127.0.0.1:8080/api/v1/files`，Params 填 `filename=photo.png` 和 `directory=photos`，Body 选择 **binary** 并选择文件，上传后真实 MinIO key 为 `photos/photo.png`。单文件上限 10 MiB，最多同时处理 4 个上传。客户端不应修改对象 key 用来绕过授权。当前使用 S3 `If-None-Match: *` 条件写，同名对象应返回 409；依赖现有 MinIO 版本及代理正确支持该条件。首次使用前须在隔离测试目录验证，包括并发重复上传，确认现有对象内容不变；未验证前不要用于重要数据。
3. **下载**：`GET http://127.0.0.1:8080/api/v1/files/download`，Params 中 `key` 填列表返回的完整对象 key，如 `photos/photo.png`。Postman 使用 Send and Download 保存。文件流经后端，不暴露 MinIO 地址和凭据。

**创建空目录**：先应用 `202612290006_create_directory.sql` 迁移，再用有目录上传权限的用户调用 `POST /api/v1/directories`，JSON 示例 `{"directory":"photos/2026"}`。成功返回 201 及以 `/` 结尾的目录路径；目录标记或目录下已有对象时返回 `409 DIRECTORY_EXISTS`。根目录已存在，不能创建。目录使用 MinIO 的空对象标记；多级父目录由对象前缀自动呈现。登录后以 `operation=create_dir` 查询创建日志。若返回 `DIRECTORY_RESULT_UNKNOWN`，应先查看目录是否已经出现，再决定是否重试。

**删除空目录**：先应用 `202612290007_delete_empty_directory.sql`，再用管理员或有目录删除权限的用户调用 `DELETE /api/v1/directories`，JSON 示例 `{"directory":"photos/2026","confirm":true}`。后端检查目录前缀，只删除零字节的目录标记，不递归删除任何文件或子目录。成功返回 204，目录下有其他对象返回 `409 DIRECTORY_NOT_EMPTY`，目录不存在返回 `404 DIRECTORY_NOT_FOUND`，没有确认或指定根目录返回 400。以 `operation=delete_dir` 查询日志；若返回 `DIRECTORY_DELETE_UNKNOWN`，先查看目录再决定是否重试。只由子对象形成、没有独立标记的目录无法作为空目录删除：移走最后一个对象后它会自然消失。

删除前的空目录检查和标记删除不是 MinIO 跨对象事务。同一数据库的本后端操作使用目录锁，但直接操作 MinIO 的客户端不受约束，数据库连接中断时也有竞态。若其他客户端同时写入目录，该目录可能在删除标记后仍然存在；接口不会递归删除文件。条件删除的执行取决于 MinIO 部署，请先用独立测试目录验证。

通过本后端创建目录、上传、移动或删除时，涉及的上级目录也会加锁，减少创建目录与写入文件的竞态；同一上级目录的并发修改可能返回 `409 FILE_BUSY`。该保护不适用于直接访问 MinIO 的客户端或数据库连接中断。条件写入也依赖 MinIO 正确支持 `If-None-Match: *`，请先用独立测试目录验证。

管理员角色拥有整个 bucket 的读取、上传和删除权限；普通用户默认无权访问，需由管理员设置目录前缀的权限。管理员调用 `PUT /api/v1/file-permissions/<用户UUID>`，JSON 示例 `{"prefix":"photos/2026","can_read":true,"can_write":false,"can_delete":false}`。三个权限分别控制读取、上传和删除；全部设为 false 撤销该前缀授权。旧客户端省略 `can_delete` 时保留已有删除权限，新授权默认为 false。空前缀表示整个 bucket，多个授权取并集。当前尚无用户管理 API，需用已有用户 UUID。

**删除文件**：应用 `202612290004_file_delete.sql` 后，以管理员或已授权用户调用 `DELETE /api/v1/files`，Body 选择 JSON 并填写 `{"key":"test/delete-me.txt","confirm":true}`。客户端应在确认前展示完整 key；仅删除指定对象，不递归删除目录。成功返回 204；S3 删除不存在的对象也可能返回成功。请只用独立临时文件测试。删除后能否恢复取决于 MinIO 的版本控制和备份配置，本服务没有回收站。删除请求前会记录 `pending`，MinIO 接受后更新为 `success`；网络错误或结果日志写入失败时可能仍显示 `pending`，需检查对象状态。网络异常时接口返回 `DELETE_RESULT_UNKNOWN`，不应盲目重试。

**重命名和移动**：应用 `202612290005_file_move.sql` 后，调用 `POST /api/v1/files/move`，JSON 示例 `{"source_key":"test/old.txt","destination_key":"test/new.txt","confirm":true}`。源文件需要读取和删除权限，目标目录需要上传权限；两个路径必须不同。后端先按源 ETag 条件复制，并要求目标不存在；复制成功后按源 ETag 条件删除源对象。日志的 `operation=move`，`object_key` 是源路径，`destination_key` 是目标路径。原路径已由其他进程修改或目标已存在时，预期返回 409；部分服务端条件失败无法区分具体原因。旧版按 ID 管理的文件暂不支持移动，以免破坏已有下载链接。`MOVE_RESULT_UNKNOWN` 或 `MOVE_INCOMPLETE` 表示必须检查两个路径；后端不自动删除目标，也不会自动回滚。日志 `pending` 可能表示操作中断或日志更新失败。

重要：安全性依赖 MinIO 及中间代理正确执行 CopyObject 的目标 `If-None-Match: *` 和源 `CopySourceIfMatch`，以及 DeleteObject 的 `If-Match`；目前尚未针对现有部署验证。上线前必须使用独立测试目录和不重要的文件验证目标冲突不覆盖、源变化时不删除，并检查条件删除是否被执行。成功移动才返回 204；不支持或忽略条件的服务端不适合使用此接口。并发访问、网络故障及 ETag 无法区分内容相同但元数据不同的更新，不能提供跨对象事务；谨慎处理重要文件并保留备份。

同一个 PostgreSQL 数据库的后端实例会对文件上传、移动和删除使用事务级对象锁；对象正在被修改时返回 `409 FILE_BUSY`，需稍后重试。该锁不约束直接操作 MinIO 的客户端、使用其他数据库的后端或数据库连接中断后的操作，因此不能取代 MinIO 的条件操作和备份。每个后端实例最多同时执行两个受锁保护的修改请求。

早期版本保存在 `users/<用户ID>/<文件ID>` 的对象不会自动移动。旧的 `GET /api/v1/files/<文件ID>/download` 保留，但仍要求原文件所有者具备该对象的当前目录读取权限。MinIO 中包含 `.`、`..`、重复斜杠或反斜杠等非常规目录的对象暂不支持按目录浏览。

`file_operation_logs` 尽力记录已认证用户的上传和下载结果；下载成功表示开始发送，不代表客户端完整接收。数据库不可用或请求中途断开时无法保证失败日志落库。上传完成后若数据库日志写入失败，接口返回 503，但对象可能已经保存；不会自动删除对象，需检查 MinIO 后决定如何处理。网络故障导致请求结果不确定时也应先检查对象。

## 查询文件操作日志

使用登录令牌请求 `GET http://127.0.0.1:8080/api/v1/file-operation-logs`。管理员可查询全部用户，普通用户只能查询自己的记录，不能通过指定 `username` 查看其他用户。无须为此接口执行新的迁移；既有文件日志及目录权限迁移仍须已应用。

Postman 的 Authorization 选择 Bearer Token，Params 可按需填写：

| 参数 | 含义 | 示例 |
| --- | --- | --- |
| `username` | 精确匹配用户名 | `admin` |
| `operation` | 操作类型 | `upload`、`download`、`delete`、`move`、`create_dir` 或 `delete_dir` |
| `outcome` | 操作结果 | `pending`、`success` 或 `failed` |
| `start` | 开始时间，包含该时刻 | `2026-01-01T00:00:00Z` |
| `end` | 结束时间，不包含该时刻 | `2026-02-01T00:00:00Z` |
| `limit` | 每页条数，1–100，默认 20 | `20` |
| `offset` | 起始偏移，默认 0，最大 100000 | `0` |

时间使用带时区的 RFC 3339 格式；例如北京时间可写 `2026-01-01T00:00:00+08:00`，通过 Postman Params 输入以便正确编码 `+`。响应中的 `created_at` 统一为 UTC。`items` 包含操作人、对象 key、操作类型、结果和时间；早期或无效请求的 `object_key` 可能为 null，不包含密码、令牌或文件内容。如果 `next_offset` 不为 null，可将其作为下一次请求的 `offset`；达到最大偏移时不再提供下一页，数据变化也可能影响偏移分页结果。

测试时可先查询全部日志，再分别筛选 `operation=upload`、`outcome=failed` 等；同名冲突会记录为上传失败，具体失败原因当前未写入日志。下载成功表示开始发送，并不证明客户端完整接收。

## Linux Docker Compose

将源码（包括 `Cargo.lock`）同步到服务器的独立开发目录后执行：

```bash
docker compose up -d --build
docker compose logs -f backend
```

默认将服务映射到服务器的 `127.0.0.1:8080`，供服务器本机或 SSH 隧道访问。正式接入反向代理或内网穿透时，再根据部署拓扑配置绑定地址。此 Compose 只管理后端，不创建或修改现有 PostgreSQL、MinIO 服务。

Compose 会读取项目目录的 `.env` 并将上面的配置传给后端；可复制 `.env.example` 后填写开发凭据，勿提交 `.env`。容器中的 `127.0.0.1` 指容器自己，应使用容器可以访问的服务器地址或现有 Docker 网络别名，实际连接方式需根据服务器网络配置确认。
