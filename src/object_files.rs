//! MinIO 真实对象目录、目录授权与文件访问。
use std::sync::{Arc, OnceLock};

use aws_sdk_s3::primitives::ByteStream;
use axum::{
    Json,
    body::{Body, to_bytes},
    extract::{Path, Query, Request, State},
    http::{HeaderMap, StatusCode, header},
    response::Response,
};
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row};
use tokio::sync::Semaphore;
use tokio_util::io::ReaderStream;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{auth, error::ApiError, state::AppState};

const MAX_FILE_SIZE: usize = 10 * 1024 * 1024;
static UPLOAD_SLOTS: OnceLock<Arc<Semaphore>> = OnceLock::new();
// 每个进程最多保留两个锁连接，避免占满数据库连接池、阻塞业务日志。
static MUTATION_SLOTS: OnceLock<Arc<Semaphore>> = OnceLock::new();

struct ObjectLocks {
    _transaction: sqlx::Transaction<'static, sqlx::Postgres>,
    _slot: tokio::sync::OwnedSemaphorePermit,
}

// 为对象及其每层父目录加锁，使本后端创建目录与向该目录上传等操作互斥。
fn mutation_lock_keys<'a>(keys: &[&'a str]) -> Vec<&'a str> {
    let mut result = Vec::new();
    for &key in keys {
        for (index, _) in key.match_indices('/') {
            result.push(&key[..=index]);
        }
        result.push(key);
    }
    result.sort_unstable();
    result.dedup();
    result
}

// 所有后端实例对同一个 bucket/key 使用相同的 PostgreSQL 事务锁。
// 非阻塞获取可避免锁等待占满连接池；按路径排序避免交叉移动时互相等待。
async fn lock_objects(pool: &PgPool, bucket: &str, keys: &[&str]) -> Result<ObjectLocks, ApiError> {
    let slot = MUTATION_SLOTS
        .get_or_init(|| Arc::new(Semaphore::new(2)))
        .clone()
        .try_acquire_owned()
        .map_err(|_| {
            api_error(
                StatusCode::CONFLICT,
                "FILE_BUSY",
                "File operation is busy; retry later",
            )
        })?;
    let mut tx = pool.begin().await.map_err(|_| unavailable())?;
    let ordered = mutation_lock_keys(keys);
    for key in ordered {
        // 长度前缀区分 bucket/key 的组合；使用固定种子的哈希映射到 advisory lock。
        let lock_name = format!("file-object:{}:{}:{}", bucket.len(), bucket, key);
        let locked: bool =
            sqlx::query_scalar("SELECT pg_try_advisory_xact_lock(hashtextextended($1::text, 0))")
                .bind(lock_name)
                .fetch_one(&mut *tx)
                .await
                .map_err(|_| unavailable())?;
        if !locked {
            return Err(api_error(
                StatusCode::CONFLICT,
                "FILE_BUSY",
                "File operation is busy; retry later",
            ));
        }
    }
    Ok(ObjectLocks {
        _transaction: tx,
        _slot: slot,
    })
}

#[derive(Deserialize)]
pub struct UploadQuery {
    filename: String,
    #[serde(default)]
    directory: String,
}
#[derive(Deserialize)]
pub struct ListQuery {
    #[serde(default)]
    directory: String,
    continuation_token: Option<String>,
}
#[derive(Deserialize)]
pub struct DownloadQuery {
    key: String,
}
#[derive(Deserialize, ToSchema)]
pub struct GrantRequest {
    prefix: String,
    can_read: bool,
    can_write: bool,
    #[serde(default)]
    can_delete: Option<bool>,
}
#[derive(Serialize, ToSchema)]
pub struct PermissionInfo {
    prefix: String,
    can_read: bool,
    can_write: bool,
    can_delete: bool,
}
#[derive(Serialize, ToSchema)]
pub struct ObjectInfo {
    key: String,
    filename: String,
    size_bytes: i64,
}
#[derive(Serialize, ToSchema)]
pub struct ObjectListing {
    directory: String,
    directories: Vec<String>,
    files: Vec<ObjectInfo>,
    next_continuation_token: Option<String>,
}

#[derive(Debug)]
struct Permission {
    prefix: String,
    can_read: bool,
    can_write: bool,
    can_delete: bool,
}
struct Access {
    admin: bool,
    permissions: Vec<Permission>,
}

fn api_error(status: StatusCode, code: &'static str, message: &'static str) -> ApiError {
    ApiError::new(status, code, message)
}
fn unavailable() -> ApiError {
    api_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "FILE_SERVICE_UNAVAILABLE",
        "File service is unavailable",
    )
}
fn invalid() -> ApiError {
    api_error(
        StatusCode::BAD_REQUEST,
        "INVALID_FILE_REQUEST",
        "Invalid file request",
    )
}
fn forbidden() -> ApiError {
    api_error(StatusCode::FORBIDDEN, "FORBIDDEN", "Permission denied")
}

// 每个目录以 / 结束，使 photos/ 不会匹配 photos2/。
fn directory_path(input: &str) -> Result<String, ApiError> {
    let trimmed = input.trim_matches('/');
    if trimmed.len() > 500 || trimmed.contains('\\') || trimmed.chars().any(char::is_control) {
        return Err(invalid());
    }
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if trimmed
        .split('/')
        .any(|p| p.is_empty() || p == "." || p == "..")
    {
        return Err(invalid());
    }
    Ok(format!("{trimmed}/"))
}
fn valid_filename(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\'])
        && !name.chars().any(char::is_control)
}
impl Access {
    fn read(&self, key: &str) -> bool {
        self.admin
            || self
                .permissions
                .iter()
                .any(|p| p.can_read && key.starts_with(&p.prefix))
    }
    fn write(&self, key: &str) -> bool {
        self.admin
            || self
                .permissions
                .iter()
                .any(|p| p.can_write && key.starts_with(&p.prefix))
    }
    fn delete(&self, key: &str) -> bool {
        self.admin
            || self
                .permissions
                .iter()
                .any(|p| p.can_delete && key.starts_with(&p.prefix))
    }
    // 可进入授权目录的祖先目录，但只暴露通向授权目录的子目录名。
    fn browse(&self, dir: &str) -> bool {
        self.read(dir)
            || self
                .permissions
                .iter()
                .any(|p| p.can_read && p.prefix.starts_with(dir))
    }
}
async fn access(pool: &PgPool, user: &auth::CurrentUser) -> Result<Access, ApiError> {
    let admin = user.roles.iter().any(|role| role == "admin");
    let permissions = if admin {
        Vec::new()
    } else {
        sqlx::query("SELECT prefix, can_read, can_write, can_delete FROM file_permissions WHERE user_id = $1")
            .bind(user.id)
            .fetch_all(pool)
            .await
            .map_err(|_| unavailable())?
            .into_iter()
            .map(|row| Permission {
                prefix: row.get("prefix"),
                can_read: row.get("can_read"),
                can_write: row.get("can_write"),
                can_delete: row.get("can_delete"),
            })
            .collect()
    };
    Ok(Access { admin, permissions })
}

// 成功日志必须落库；失败日志在数据库故障时尽力记录。
/// 旧版文件仍须检查当前目录授权，撤销授权后不能通过旧 ID 绕过检查。
pub(crate) async fn can_read(
    pool: &PgPool,
    user: &auth::CurrentUser,
    key: &str,
) -> Result<bool, ApiError> {
    Ok(access(pool, user).await?.read(key))
}

async fn audit(
    pool: &PgPool,
    user: Uuid,
    key: Option<&str>,
    operation: &str,
    outcome: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("INSERT INTO file_operation_logs (id,user_id,object_key,operation,outcome) VALUES ($1,$2,$3,$4,$5)")
        .bind(Uuid::new_v4()).bind(user).bind(key).bind(operation).bind(outcome).execute(pool).await?;
    Ok(())
}
async fn audit_failure(pool: &PgPool, user: Uuid, key: Option<&str>, operation: &str) {
    if audit(pool, user, key, operation, "failed").await.is_err() {
        tracing::warn!(operation, "failed to write file operation log");
    }
}

#[derive(Deserialize, ToSchema)]
pub struct CreateDirectoryRequest {
    /// 相对 bucket 根目录的目录路径，支持中文和多级目录。
    directory: String,
}

#[derive(Serialize, ToSchema)]
pub struct DirectoryResult {
    directory: String,
}

#[derive(Deserialize, ToSchema)]
pub struct DeleteDirectoryRequest {
    directory: String,
    /// 需要客户端明确确认删除。
    confirm: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum DirectoryContents {
    Missing,
    EmptyMarker,
    NonEmpty,
}

// 前缀查询只需两项：目录标记之外只要有任一对象，就不能删除。
fn classify_directory<'a>(
    directory: &str,
    keys: impl Iterator<Item = &'a str>,
    truncated: bool,
) -> DirectoryContents {
    let mut marker = false;
    for key in keys {
        if key == directory {
            marker = true;
        } else {
            return DirectoryContents::NonEmpty;
        }
    }
    if truncated {
        DirectoryContents::NonEmpty
    } else if marker {
        DirectoryContents::EmptyMarker
    } else {
        DirectoryContents::Missing
    }
}

#[utoipa::path(delete, path = "/api/v1/directories",
    params(("Authorization" = String, Header, description = "Bearer 访问令牌")),
    request_body = DeleteDirectoryRequest,
    responses((status = 204, description = "空目录标记删除成功"), (status = 400, description = "路径无效或未确认"),
              (status = 403, description = "无删除权限"), (status = 404, description = "目录不存在"),
              (status = 409, description = "目录非空或文件操作繁忙"), (status = 503, description = "存储或数据库不可用")))]
pub async fn delete_directory(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<DeleteDirectoryRequest>,
) -> Result<StatusCode, ApiError> {
    let user = auth::me(State(state.clone()), headers).await?.0;
    let pool = state.database.as_ref().ok_or_else(unavailable)?;
    let directory = directory_path(&input.directory)?;
    if directory.is_empty() || !input.confirm {
        return Err(invalid());
    }
    if !access(pool, &user).await?.delete(&directory) {
        audit_failure(pool, user.id, Some(&directory), "delete_dir").await;
        return Err(forbidden());
    }
    let minio = state.minio.as_ref().ok_or_else(unavailable)?;
    let _locks = match lock_objects(pool, &minio.bucket, &[&directory]).await {
        Ok(locks) => locks,
        Err(err) => {
            audit_failure(pool, user.id, Some(&directory), "delete_dir").await;
            return Err(err);
        }
    };
    let log_id = Uuid::new_v4();
    sqlx::query("INSERT INTO file_operation_logs (id,user_id,object_key,operation,outcome) VALUES ($1,$2,$3,'delete_dir','pending')")
        .bind(log_id).bind(user.id).bind(&directory).execute(pool).await.map_err(|_| unavailable())?;
    let listing = match minio
        .client
        .list_objects_v2()
        .bucket(&minio.bucket)
        .prefix(&directory)
        .max_keys(2)
        .send()
        .await
    {
        Ok(value) => value,
        Err(_) => {
            finish_move_log(pool, log_id, "failed").await;
            return Err(unavailable());
        }
    };
    // 对异常返回的缺失 key 保守拒绝，不能把未知对象当成空目录。
    if listing
        .contents()
        .iter()
        .any(|object| object.key().is_none())
    {
        finish_move_log(pool, log_id, "failed").await;
        return Err(unavailable());
    }
    match classify_directory(
        &directory,
        listing.contents().iter().filter_map(|object| object.key()),
        listing.is_truncated().unwrap_or(true),
    ) {
        DirectoryContents::Missing => {
            finish_move_log(pool, log_id, "failed").await;
            return Err(api_error(
                StatusCode::NOT_FOUND,
                "DIRECTORY_NOT_FOUND",
                "Directory not found",
            ));
        }
        DirectoryContents::NonEmpty => {
            finish_move_log(pool, log_id, "failed").await;
            return Err(api_error(
                StatusCode::CONFLICT,
                "DIRECTORY_NOT_EMPTY",
                "Directory is not empty",
            ));
        }
        DirectoryContents::EmptyMarker => {}
    }
    let marker = &listing.contents()[0];
    // 不删除以 / 结尾但实际包含数据的对象；缺少 ETag 时同样保守拒绝。
    if marker.size() != Some(0) {
        finish_move_log(pool, log_id, "failed").await;
        return Err(api_error(
            StatusCode::CONFLICT,
            "DIRECTORY_MARKER_NOT_EMPTY",
            "Directory marker contains data or size is unavailable",
        ));
    }
    let etag = match marker.e_tag() {
        Some(value) if !value.is_empty() => value,
        _ => {
            finish_move_log(pool, log_id, "failed").await;
            return Err(unavailable());
        }
    };
    // 条件删除只针对标记，不删除其余文件；网络出错时结果不确定。
    if minio
        .client
        .delete_object()
        .bucket(&minio.bucket)
        .key(&directory)
        .if_match(etag)
        .send()
        .await
        .is_err()
    {
        return Err(api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "DIRECTORY_DELETE_UNKNOWN",
            "Check the directory before retrying",
        ));
    }
    finish_move_log(pool, log_id, "success").await;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(post, path = "/api/v1/directories",
    params(("Authorization" = String, Header, description = "Bearer 访问令牌")),
    request_body = CreateDirectoryRequest,
    responses((status = 201, description = "目录标记创建成功", body = DirectoryResult),
              (status = 400, description = "路径无效"), (status = 403, description = "无写入权限"),
              (status = 409, description = "目录已存在或文件操作繁忙"),
              (status = 503, description = "存储或数据库不可用")))]
pub async fn create_directory(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<CreateDirectoryRequest>,
) -> Result<(StatusCode, Json<DirectoryResult>), ApiError> {
    let user = auth::me(State(state.clone()), headers).await?.0;
    let pool = state.database.as_ref().ok_or_else(unavailable)?;
    let directory = directory_path(&input.directory)?;
    // bucket 根目录始终存在；不能创建根目录，也不能把它当作对象标记。
    if directory.is_empty() {
        return Err(invalid());
    }
    if !access(pool, &user).await?.write(&directory) {
        audit_failure(pool, user.id, Some(&directory), "create_dir").await;
        return Err(forbidden());
    }
    let minio = state.minio.as_ref().ok_or_else(unavailable)?;
    let _locks = match lock_objects(pool, &minio.bucket, &[&directory]).await {
        Ok(locks) => locks,
        Err(err) => {
            audit_failure(pool, user.id, Some(&directory), "create_dir").await;
            return Err(err);
        }
    };
    let log_id = Uuid::new_v4();
    // 写入 pending 后才操作 MinIO，发生未知结果时保留这条日志。
    sqlx::query("INSERT INTO file_operation_logs (id,user_id,object_key,operation,outcome) VALUES ($1,$2,$3,'create_dir','pending')")
        .bind(log_id).bind(user.id).bind(&directory).execute(pool).await.map_err(|_| unavailable())?;
    let existing = minio
        .client
        .list_objects_v2()
        .bucket(&minio.bucket)
        .prefix(&directory)
        .max_keys(1)
        .send()
        .await;
    match existing {
        Ok(result) if !result.contents().is_empty() => {
            finish_move_log(pool, log_id, "failed").await;
            return Err(api_error(
                StatusCode::CONFLICT,
                "DIRECTORY_EXISTS",
                "Directory already exists",
            ));
        }
        Ok(_) => {}
        Err(_) => {
            finish_move_log(pool, log_id, "failed").await;
            return Err(unavailable());
        }
    }
    // 空标记以 / 结尾；条件写避免同名标记被覆盖。
    let result = minio
        .client
        .put_object()
        .bucket(&minio.bucket)
        .key(&directory)
        .if_none_match("*")
        .body(ByteStream::from_static(b""))
        .send()
        .await;
    if let Err(e) = result {
        if e.raw_response()
            .is_some_and(|r| matches!(r.status().as_u16(), 409 | 412))
        {
            finish_move_log(pool, log_id, "failed").await;
            return Err(api_error(
                StatusCode::CONFLICT,
                "DIRECTORY_EXISTS",
                "Directory already exists",
            ));
        }
        return Err(api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "DIRECTORY_RESULT_UNKNOWN",
            "Check the directory before retrying",
        ));
    }
    finish_move_log(pool, log_id, "success").await;
    Ok((StatusCode::CREATED, Json(DirectoryResult { directory })))
}

#[utoipa::path(put, path = "/api/v1/file-permissions/{user_id}",
    params(("Authorization" = String, Header), ("user_id" = Uuid, Path)), request_body = GrantRequest,
    responses((status = 204, description = "设置或撤销目录授权"), (status = 403, description = "需要管理员权限")))]
pub async fn grant(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(user_id): Path<Uuid>,
    Json(input): Json<GrantRequest>,
) -> Result<StatusCode, ApiError> {
    let actor = auth::me(State(state.clone()), headers).await?.0;
    if !actor.roles.iter().any(|r| r == "admin") {
        return Err(forbidden());
    }
    let pool = state.database.as_ref().ok_or_else(unavailable)?;
    let prefix = directory_path(&input.prefix)?;
    // 兼容旧客户端：未提供 can_delete 时保留已有值，新授权默认为 false。
    let can_delete = match input.can_delete {
        Some(value) => value,
        None => sqlx::query_scalar::<_, bool>(
            "SELECT can_delete FROM file_permissions WHERE user_id=$1 AND prefix=$2",
        )
        .bind(user_id)
        .bind(&prefix)
        .fetch_optional(pool)
        .await
        .map_err(|_| unavailable())?
        .unwrap_or(false),
    };
    if !input.can_read && !input.can_write && !can_delete {
        sqlx::query("DELETE FROM file_permissions WHERE user_id=$1 AND prefix=$2")
            .bind(user_id)
            .bind(prefix)
            .execute(pool)
            .await
            .map_err(|_| unavailable())?;
    } else {
        let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM users WHERE id=$1)")
            .bind(user_id)
            .fetch_one(pool)
            .await
            .map_err(|_| unavailable())?;
        if !exists {
            return Err(api_error(
                StatusCode::NOT_FOUND,
                "USER_NOT_FOUND",
                "User not found",
            ));
        }
        sqlx::query("INSERT INTO file_permissions (user_id,prefix,can_read,can_write,can_delete) VALUES ($1,$2,$3,$4,$5) ON CONFLICT (user_id,prefix) DO UPDATE SET can_read=EXCLUDED.can_read, can_write=EXCLUDED.can_write, can_delete=EXCLUDED.can_delete")
            .bind(user_id).bind(prefix).bind(input.can_read).bind(input.can_write).bind(can_delete).execute(pool).await.map_err(|_| unavailable())?;
    }
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(get, path = "/api/v1/admin/users/{user_id}/permissions",
    params(("Authorization" = String, Header), ("user_id" = Uuid, Path)),
    responses((status = 200, description = "用户目录权限", body = [PermissionInfo]),
              (status = 403, description = "需要管理员权限"), (status = 404, description = "用户不存在")))]
pub async fn list_permissions(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(user_id): Path<Uuid>,
) -> Result<Json<Vec<PermissionInfo>>, ApiError> {
    let actor = auth::me(State(state.clone()), headers).await?.0;
    if !actor.roles.iter().any(|role| role == "admin") {
        return Err(forbidden());
    }
    let pool = state.database.as_ref().ok_or_else(unavailable)?;
    let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM users WHERE id=$1)")
        .bind(user_id)
        .fetch_one(pool)
        .await
        .map_err(|_| unavailable())?;
    if !exists {
        return Err(api_error(
            StatusCode::NOT_FOUND,
            "USER_NOT_FOUND",
            "User not found",
        ));
    }
    let rows = sqlx::query("SELECT prefix, can_read, can_write, can_delete FROM file_permissions WHERE user_id=$1 ORDER BY prefix")
        .bind(user_id).fetch_all(pool).await.map_err(|_| unavailable())?;
    Ok(Json(
        rows.into_iter()
            .map(|row| PermissionInfo {
                prefix: row.get("prefix"),
                can_read: row.get("can_read"),
                can_write: row.get("can_write"),
                can_delete: row.get("can_delete"),
            })
            .collect(),
    ))
}

#[derive(Deserialize, ToSchema)]
pub struct DeleteRequest {
    key: String,
    /// 客户端必须明确确认删除；界面应在提交前展示完整对象路径。
    confirm: bool,
}

#[derive(Deserialize, ToSchema)]
pub struct MoveRequest {
    source_key: String,
    destination_key: String,
    confirm: bool,
}

// 对象 key 是完整路径；禁止空文件名和目录标记，保留大小写和空格。
fn valid_move_key(key: &str) -> bool {
    if key.is_empty()
        || key.starts_with('/')
        || key.contains("//")
        || key.len() > 1024
        || key.chars().any(char::is_control)
    {
        return false;
    }
    let (directory, filename) = key.rsplit_once('/').unwrap_or(("", key));
    valid_filename(filename)
        && directory_path(directory).ok().is_some_and(|normalized| {
            if directory.is_empty() {
                normalized.is_empty()
            } else {
                normalized == format!("{directory}/")
            }
        })
}

#[utoipa::path(post, path = "/api/v1/files/move", params(("Authorization" = String, Header)), request_body = MoveRequest,
    responses((status = 204, description = "移动完成"), (status = 409, description = "目标冲突或源对象改变"),
    (status = 503, description = "结果不确定，请检查源和目标")))]
pub async fn move_object(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<MoveRequest>,
) -> Result<StatusCode, ApiError> {
    let user = auth::me(State(state.clone()), headers).await?.0;
    let pool = state.database.as_ref().ok_or_else(unavailable)?;
    if !input.confirm
        || !valid_move_key(&input.source_key)
        || !valid_move_key(&input.destination_key)
        || input.source_key == input.destination_key
    {
        return Err(invalid());
    }
    let log_id = Uuid::new_v4();
    sqlx::query("INSERT INTO file_operation_logs (id,user_id,object_key,destination_key,operation,outcome) VALUES ($1,$2,$3,$4,'move','pending')")
        .bind(log_id).bind(user.id).bind(&input.source_key).bind(&input.destination_key)
        .execute(pool).await.map_err(|_| unavailable())?;
    let rights = access(pool, &user).await?;
    if !rights.read(&input.source_key)
        || !rights.delete(&input.source_key)
        || !rights.write(&input.destination_key)
    {
        finish_move_log(pool, log_id, "failed").await;
        return Err(forbidden());
    }
    // 旧版 ID 下载依赖数据库中的固定 key；暂不移动这些对象，避免留下失效记录。
    let legacy: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM files WHERE object_key=$1)")
            .bind(&input.source_key)
            .fetch_one(pool)
            .await
            .map_err(|_| unavailable())?;
    if legacy {
        finish_move_log(pool, log_id, "failed").await;
        return Err(api_error(
            StatusCode::CONFLICT,
            "LEGACY_MOVE_UNSUPPORTED",
            "Legacy file cannot be moved yet",
        ));
    }
    let minio = match state.minio.as_ref() {
        Some(minio) => minio,
        None => {
            finish_move_log(pool, log_id, "failed").await;
            return Err(unavailable());
        }
    };
    let _locks = match lock_objects(
        pool,
        &minio.bucket,
        &[&input.source_key, &input.destination_key],
    )
    .await
    {
        Ok(locks) => locks,
        Err(err) => {
            finish_move_log(pool, log_id, "failed").await;
            return Err(err);
        }
    };
    // 读取源 ETag 并将其同时用于条件复制和条件删除；源文件变化时应停止。
    let source = match minio
        .client
        .head_object()
        .bucket(&minio.bucket)
        .key(&input.source_key)
        .send()
        .await
    {
        Ok(value) => value,
        Err(e) => {
            finish_move_log(pool, log_id, "failed").await;
            return Err(
                if e.raw_response().is_some_and(|r| r.status().as_u16() == 404) {
                    api_error(
                        StatusCode::NOT_FOUND,
                        "FILE_NOT_FOUND",
                        "Source file not found",
                    )
                } else {
                    unavailable()
                },
            );
        }
    };
    let etag = match source.e_tag() {
        Some(value) if !value.is_empty() => value,
        _ => {
            finish_move_log(pool, log_id, "failed").await;
            return Err(unavailable());
        }
    };
    // 先排除已存在的目标；并发写入仍由条件复制保证，不能依赖此预检。
    match minio
        .client
        .head_object()
        .bucket(&minio.bucket)
        .key(&input.destination_key)
        .send()
        .await
    {
        Ok(_) => {
            finish_move_log(pool, log_id, "failed").await;
            return Err(api_error(
                StatusCode::CONFLICT,
                "MOVE_CONFLICT",
                "Destination exists or source changed",
            ));
        }
        Err(e) if e.raw_response().is_some_and(|r| r.status().as_u16() == 404) => {}
        Err(_) => {
            finish_move_log(pool, log_id, "failed").await;
            return Err(unavailable());
        }
    }
    let encoded_key = input
        .source_key
        .split('/')
        .map(|segment| {
            percent_encoding::utf8_percent_encode(segment, percent_encoding::NON_ALPHANUMERIC)
                .to_string()
        })
        .collect::<Vec<_>>()
        .join("/");
    let encoded_source = format!("{}/{}", minio.bucket, encoded_key);
    let copy = minio
        .client
        .copy_object()
        .bucket(&minio.bucket)
        .key(&input.destination_key)
        .copy_source(encoded_source)
        .copy_source_if_match(etag)
        .if_none_match("*")
        .send()
        .await;
    if let Err(e) = copy {
        if e.raw_response()
            .is_some_and(|r| matches!(r.status().as_u16(), 409 | 412))
        {
            finish_move_log(pool, log_id, "failed").await;
            return Err(api_error(
                StatusCode::CONFLICT,
                "MOVE_CONFLICT",
                "Destination exists or source changed",
            ));
        }
        // 复制请求可能已完成但响应丢失；保持 pending，不删除源文件。
        return Err(api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "MOVE_RESULT_UNKNOWN",
            "Check both source and destination before retrying",
        ));
    }
    // 只有复制成功后才尝试删除源对象，且删除前检查其 ETag。
    if minio
        .client
        .delete_object()
        .bucket(&minio.bucket)
        .key(&input.source_key)
        .if_match(etag)
        .send()
        .await
        .is_err()
    {
        return Err(api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "MOVE_INCOMPLETE",
            "Destination copied; check both objects before retrying",
        ));
    }
    finish_move_log(pool, log_id, "success").await;
    Ok(StatusCode::NO_CONTENT)
}

async fn finish_move_log(pool: &PgPool, id: Uuid, outcome: &str) {
    if sqlx::query("UPDATE file_operation_logs SET outcome=$2 WHERE id=$1")
        .bind(id)
        .bind(outcome)
        .execute(pool)
        .await
        .is_err()
    {
        tracing::error!("failed to update move audit record");
    }
}

#[utoipa::path(delete, path = "/api/v1/files", params(("Authorization" = String, Header)), request_body = DeleteRequest,
    responses((status = 204, description = "删除请求已由 MinIO 接受"), (status = 400, description = "参数不合法或未确认"), (status = 403, description = "没有删除权限")))]
pub async fn delete(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<DeleteRequest>,
) -> Result<StatusCode, ApiError> {
    let user = auth::me(State(state.clone()), headers).await?.0;
    let pool = state.database.as_ref().ok_or_else(unavailable)?;
    let result = delete_inner(&state, pool, &user, &input).await;
    result
}

async fn delete_inner(
    state: &AppState,
    pool: &PgPool,
    user: &auth::CurrentUser,
    input: &DeleteRequest,
) -> Result<StatusCode, ApiError> {
    let key = &input.key;
    if !input.confirm
        || key.is_empty()
        || key.len() > 1024
        || key.ends_with('/')
        || key.chars().any(char::is_control)
    {
        audit_failure(pool, user.id, Some(key), "delete").await;
        return Err(invalid());
    }
    if !access(pool, user).await?.delete(key) {
        audit_failure(pool, user.id, Some(key), "delete").await;
        return Err(forbidden());
    }
    let minio = state.minio.as_ref().ok_or_else(unavailable)?;
    let _locks = match lock_objects(pool, &minio.bucket, &[key]).await {
        Ok(locks) => locks,
        Err(err) => {
            audit_failure(pool, user.id, Some(key), "delete").await;
            return Err(err);
        }
    };
    // 先写入尝试记录；无法审计时不发起删除。
    let log_id = Uuid::new_v4();
    sqlx::query("INSERT INTO file_operation_logs (id,user_id,object_key,operation,outcome) VALUES ($1,$2,$3,'delete','pending')")
        .bind(log_id).bind(user.id).bind(key).execute(pool).await.map_err(|_| unavailable())?;
    match minio
        .client
        .delete_object()
        .bucket(&minio.bucket)
        .key(key)
        .send()
        .await
    {
        Ok(_) => {
            // MinIO 已接受请求，即使日志写入失败也不能告诉客户端删除失败。
            if sqlx::query("UPDATE file_operation_logs SET outcome='success' WHERE id=$1")
                .bind(log_id)
                .execute(pool)
                .await
                .is_err()
            {
                tracing::error!("delete succeeded but final audit record failed");
            }
            Ok(StatusCode::NO_CONTENT)
        }
        Err(_) => {
            // 网络故障时服务端可能已经删除，返回状态未知，避免宣称一定失败。
            Err(api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "DELETE_RESULT_UNKNOWN",
                "Delete result is unknown; check the object before retrying",
            ))
        }
    }
}

#[utoipa::path(post, path = "/api/v1/files", params(("Authorization" = String, Header), ("filename" = String, Query), ("directory" = Option<String>, Query)),
    request_body(content = String, content_type = "application/octet-stream"),
    responses((status = 201, description = "上传成功", body = ObjectInfo), (status = 409, description = "对象已存在")))]
pub async fn upload(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<UploadQuery>,
    request: Request,
) -> Result<(StatusCode, Json<ObjectInfo>), ApiError> {
    let user = auth::me(State(state.clone()), headers).await?.0;
    let pool = state.database.as_ref().ok_or_else(unavailable)?;
    let attempted_key = directory_path(&query.directory).ok().and_then(|directory| {
        valid_filename(&query.filename).then(|| format!("{directory}{}", query.filename))
    });
    let result = upload_inner(&state, pool, &user, &query, request).await;
    if result.is_err() {
        audit_failure(pool, user.id, attempted_key.as_deref(), "upload").await;
    }
    result.map(|info| (StatusCode::CREATED, Json(info)))
}
async fn upload_inner(
    state: &AppState,
    pool: &PgPool,
    user: &auth::CurrentUser,
    query: &UploadQuery,
    request: Request,
) -> Result<ObjectInfo, ApiError> {
    let directory = directory_path(&query.directory)?;
    if !valid_filename(&query.filename) {
        return Err(invalid());
    }
    let key = format!("{directory}{}", query.filename);
    if !access(pool, user).await?.write(&key) {
        return Err(forbidden());
    }
    let minio = state.minio.as_ref().ok_or_else(unavailable)?;
    let _locks = lock_objects(pool, &minio.bucket, &[&key]).await?;
    let _slot = UPLOAD_SLOTS
        .get_or_init(|| Arc::new(Semaphore::new(4)))
        .clone()
        .try_acquire_owned()
        .map_err(|_| {
            api_error(
                StatusCode::TOO_MANY_REQUESTS,
                "UPLOAD_BUSY",
                "Please try again later",
            )
        })?;
    let bytes = to_bytes(request.into_body(), MAX_FILE_SIZE)
        .await
        .map_err(|_| {
            api_error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "FILE_TOO_LARGE",
                "File exceeds upload limit or request body is invalid",
            )
        })?;
    let size = bytes.len() as i64;
    // If-None-Match 是服务端原子条件写；不以先检查再上传代替，避免并发覆盖。
    minio
        .client
        .put_object()
        .bucket(&minio.bucket)
        .key(&key)
        .if_none_match("*")
        .body(ByteStream::from(bytes))
        .send()
        .await
        .map_err(|e| {
            if e.raw_response()
                .is_some_and(|r| matches!(r.status().as_u16(), 409 | 412))
            {
                api_error(StatusCode::CONFLICT, "FILE_EXISTS", "File already exists")
            } else {
                unavailable()
            }
        })?;
    // 不自动删除对象：其他客户端可能已更改对象；日志故障后结果需由管理员核对。
    audit(pool, user.id, Some(&key), "upload", "success")
        .await
        .map_err(|_| unavailable())?;
    Ok(ObjectInfo {
        key,
        filename: query.filename.clone(),
        size_bytes: size,
    })
}

#[utoipa::path(get, path = "/api/v1/files", params(("Authorization" = String, Header), ("directory" = Option<String>, Query), ("continuation_token" = Option<String>, Query)),
    responses((status = 200, description = "MinIO 目录内容", body = ObjectListing)))]
pub async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ListQuery>,
) -> Result<Json<ObjectListing>, ApiError> {
    let user = auth::me(State(state.clone()), headers).await?.0;
    let pool = state.database.as_ref().ok_or_else(unavailable)?;
    let access = access(pool, &user).await?;
    let directory = directory_path(&query.directory)?;
    if !access.browse(&directory) {
        return Err(forbidden());
    }
    // 在授权目录的祖先层级只展示授权路径，不能返回包含未授权对象信息的 S3 分页令牌。
    if !access.read(&directory) {
        if query.continuation_token.is_some() {
            return Err(invalid());
        }
        let mut directories: Vec<String> = access
            .permissions
            .iter()
            .filter(|p| p.can_read)
            .filter_map(|p| p.prefix.strip_prefix(&directory))
            .filter_map(|rest| rest.split('/').next())
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .collect();
        directories.sort();
        directories.dedup();
        return Ok(Json(ObjectListing {
            directory,
            directories,
            files: Vec::new(),
            next_continuation_token: None,
        }));
    }
    let minio = state.minio.as_ref().ok_or_else(unavailable)?;
    let output = minio
        .client
        .list_objects_v2()
        .bucket(&minio.bucket)
        .prefix(&directory)
        .delimiter("/")
        .max_keys(200)
        .set_continuation_token(query.continuation_token)
        .send()
        .await
        .map_err(|_| unavailable())?;
    let directories = output
        .common_prefixes()
        .iter()
        .filter_map(|item| item.prefix())
        .filter(|prefix| access.browse(prefix))
        .filter_map(|prefix| prefix.strip_prefix(&directory))
        .map(|name| name.trim_end_matches('/').to_string())
        .collect();
    let files = output
        .contents()
        .iter()
        .filter_map(|item| {
            let key = item.key()?;
            if key == directory || !access.read(key) {
                return None;
            }
            Some(ObjectInfo {
                key: key.to_string(),
                filename: key.strip_prefix(&directory)?.to_string(),
                size_bytes: item.size().unwrap_or(0),
            })
        })
        .collect();
    Ok(Json(ObjectListing {
        directory,
        directories,
        files,
        next_continuation_token: output.next_continuation_token().map(str::to_owned),
    }))
}

#[utoipa::path(get, path = "/api/v1/files/download", params(("Authorization" = String, Header), ("key" = String, Query)),
    responses((status = 200, description = "文件二进制流", content_type = "application/octet-stream")))]
pub async fn download(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<DownloadQuery>,
) -> Result<Response, ApiError> {
    let user = auth::me(State(state.clone()), headers).await?.0;
    let pool = state.database.as_ref().ok_or_else(unavailable)?;
    let result = download_inner(&state, pool, &user, &query.key).await;
    if result.is_err() {
        audit_failure(pool, user.id, Some(&query.key), "download").await;
    }
    result
}
async fn download_inner(
    state: &AppState,
    pool: &PgPool,
    user: &auth::CurrentUser,
    key: &str,
) -> Result<Response, ApiError> {
    if key.is_empty() || key.len() > 1024 || key.chars().any(char::is_control) {
        return Err(invalid());
    }
    if !access(pool, user).await?.read(key) {
        return Err(forbidden());
    }
    let minio = state.minio.as_ref().ok_or_else(unavailable)?;
    let object = minio
        .client
        .get_object()
        .bucket(&minio.bucket)
        .key(key)
        .send()
        .await
        .map_err(|e| {
            if e.raw_response().is_some_and(|r| r.status().as_u16() == 404) {
                api_error(StatusCode::NOT_FOUND, "FILE_NOT_FOUND", "File not found")
            } else {
                unavailable()
            }
        })?;
    audit(pool, user.id, Some(key), "download", "success")
        .await
        .map_err(|_| unavailable())?;
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CONTENT_DISPOSITION, "attachment")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .body(Body::from_stream(ReaderStream::new(
            object.body.into_async_read(),
        )))
        .map_err(|_| unavailable())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn empty_directory_requires_only_its_own_marker() {
        assert_eq!(
            classify_directory("a/", ["a/"].into_iter(), false),
            DirectoryContents::EmptyMarker
        );
        assert_eq!(
            classify_directory("a/", std::iter::empty(), false),
            DirectoryContents::Missing
        );
        assert_eq!(
            classify_directory("a/", ["a/", "a/file"].into_iter(), false),
            DirectoryContents::NonEmpty
        );
        assert_eq!(
            classify_directory("a/", ["a/sub/"].into_iter(), false),
            DirectoryContents::NonEmpty
        );
        assert_eq!(
            classify_directory("a/", ["a/"].into_iter(), true),
            DirectoryContents::NonEmpty
        );
    }
    #[test]
    fn mutation_locks_cover_parent_directories() {
        assert_eq!(
            mutation_lock_keys(&["photos/2026/a.jpg"]),
            vec!["photos/", "photos/2026/", "photos/2026/a.jpg"]
        );
        assert_eq!(
            mutation_lock_keys(&["photos/2026/", "photos/2026/b.jpg"]),
            vec!["photos/", "photos/2026/", "photos/2026/b.jpg"]
        );
    }
    #[test]
    fn permissions_respect_boundaries_and_ancestor_browsing() {
        let a = Access {
            admin: false,
            permissions: vec![Permission {
                prefix: "photos/2026/".into(),
                can_read: true,
                can_write: false,
                can_delete: false,
            }],
        };
        assert!(a.browse(""));
        assert!(a.browse("photos/"));
        assert!(a.browse("photos/2026/"));
        assert!(!a.browse("photos/2025/"));
        assert!(!a.read("photos/private.txt"));
        assert!(a.read("photos/2026/a.png"));
        assert!(!a.read("photos/20260/a.png"));
        assert!(!a.write("photos/2026/a.png"));
        assert!(!a.delete("photos/2026/a.png"));
    }
    #[test]
    fn valid_paths_and_separate_write() {
        assert_eq!(
            directory_path("/照片/2026/").ok().as_deref(),
            Some("照片/2026/")
        );
        for p in ["a/../b", "a//b", "a\\b", "a/./b"] {
            assert!(directory_path(p).is_err());
        }
        assert!(valid_filename("照片.png"));
        assert!(!valid_filename("../x"));
        let a = Access {
            admin: false,
            permissions: vec![Permission {
                prefix: "write/".into(),
                can_read: false,
                can_write: true,
                can_delete: false,
            }],
        };
        assert!(a.write("write/x"));
        assert!(!a.read("write/x"));
        assert!(!a.browse("write/"));
    }
    #[test]
    fn delete_requires_its_own_prefix_permission() {
        let a = Access {
            admin: false,
            permissions: vec![Permission {
                prefix: "photos/".into(),
                can_read: false,
                can_write: true,
                can_delete: true,
            }],
        };
        assert!(a.delete("photos/a.png"));
        assert!(!a.delete("photos2/a.png"));
        let admin = Access {
            admin: true,
            permissions: vec![],
        };
        assert!(admin.delete("any/file"));
    }
    #[test]
    fn move_keys_reject_ambiguous_paths() {
        assert!(valid_move_key("照片/2026/a.png"));
        assert!(valid_move_key("root.txt"));
        for key in ["", "/a", "a/", "a//b", "a/../b", "a\\b", "a/./b"] {
            assert!(!valid_move_key(key));
        }
    }
}
