//! 管理员用户管理：创建普通用户、查看用户、启用禁用和重置密码。
use crate::{auth, error::ApiError, state::AppState};
use argon2::{
    Argon2, PasswordHasher,
    password_hash::{SaltString, rand_core::OsRng},
};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use tokio::task::spawn_blocking;
use utoipa::ToSchema;
use uuid::Uuid;

fn unavailable() -> ApiError {
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "USER_SERVICE_UNAVAILABLE",
        "User service is unavailable",
    )
}
fn forbidden() -> ApiError {
    ApiError::new(StatusCode::FORBIDDEN, "FORBIDDEN", "Permission denied")
}
fn valid_username(value: &str) -> bool {
    (3..=64).contains(&value.len())
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
}
fn valid_password(value: &str) -> bool {
    (12..=128).contains(&value.len())
}
async fn admin(state: &AppState, headers: HeaderMap) -> Result<auth::CurrentUser, ApiError> {
    let user = auth::me(State(state.clone()), headers).await?;
    if user.0.roles.iter().any(|r| r == "admin") {
        Ok(user.0)
    } else {
        Err(forbidden())
    }
}
async fn hash_password(password: String) -> Result<String, ApiError> {
    spawn_blocking(move || {
        Argon2::default()
            .hash_password(password.as_bytes(), &SaltString::generate(&mut OsRng))
            .map(|h| h.to_string())
            .map_err(|_| unavailable())
    })
    .await
    .map_err(|_| unavailable())?
}
async fn audit(
    pool: &sqlx::PgPool,
    operator: Uuid,
    target: Option<Uuid>,
    operation: &str,
    outcome: &str,
) {
    if sqlx::query("INSERT INTO admin_user_operation_logs (id,operator_id,target_user_id,operation,outcome) VALUES ($1,$2,$3,$4,$5)").bind(Uuid::new_v4()).bind(operator).bind(target).bind(operation).bind(outcome).execute(pool).await.is_err() { tracing::warn!(operation, "failed to write admin user audit"); }
}

#[derive(Deserialize, ToSchema)]
pub struct CreateUserRequest {
    username: String,
    password: String,
    nickname: Option<String>,
}
#[derive(Deserialize, ToSchema)]
pub struct UserStatusRequest {
    status: String,
}
#[derive(Deserialize, ToSchema)]
pub struct ResetPasswordRequest {
    password: String,
}
#[derive(Deserialize)]
pub struct UserListQuery {
    status: Option<String>,
    limit: Option<u32>,
    offset: Option<u32>,
}
#[derive(Serialize, ToSchema)]
pub struct ManagedUser {
    id: Uuid,
    username: String,
    nickname: Option<String>,
    status: String,
    roles: Vec<String>,
    created_at: String,
}
#[derive(Serialize, ToSchema)]
pub struct UserPage {
    items: Vec<ManagedUser>,
    limit: u32,
    offset: u32,
    next_offset: Option<u32>,
}

#[utoipa::path(post, path="/api/v1/admin/users", request_body=CreateUserRequest, responses((status=201, body=ManagedUser),(status=409, description="用户名已存在")))]
pub async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<CreateUserRequest>,
) -> Result<(StatusCode, Json<ManagedUser>), ApiError> {
    let operator = admin(&state, headers).await?;
    if !valid_username(&input.username) || !valid_password(&input.password) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "INVALID_USER",
            "Invalid username or password",
        ));
    }
    let pool = state.database.as_ref().ok_or_else(unavailable)?;
    let hash = hash_password(input.password).await?;
    let id = Uuid::new_v4();
    let mut tx = pool.begin().await.map_err(|_| unavailable())?;
    let result =
        sqlx::query("INSERT INTO users (id,username,password_hash,nickname) VALUES ($1,$2,$3,$4)")
            .bind(id)
            .bind(&input.username)
            .bind(hash)
            .bind(&input.nickname)
            .execute(&mut *tx)
            .await;
    if result.is_err() {
        audit(pool, operator.id, Some(id), "create_user", "failed").await;
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "USERNAME_EXISTS",
            "Username already exists",
        ));
    }
    sqlx::query("INSERT INTO user_roles (user_id,role_name) VALUES ($1,'user')")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(|_| unavailable())?;
    tx.commit().await.map_err(|_| unavailable())?;
    audit(pool, operator.id, Some(id), "create_user", "success").await;
    Ok((
        StatusCode::CREATED,
        Json(ManagedUser {
            id,
            username: input.username,
            nickname: input.nickname,
            status: "active".into(),
            roles: vec!["user".into()],
            created_at: String::new(),
        }),
    ))
}

#[utoipa::path(get, path="/api/v1/admin/users", params(("Authorization"=String,Header)), responses((status=200,body=UserPage)))]
pub async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<UserListQuery>,
) -> Result<Json<UserPage>, ApiError> {
    admin(&state, headers).await?;
    let limit = query.limit.unwrap_or(20);
    let offset = query.offset.unwrap_or(0);
    if !(1..=100).contains(&limit) || offset > 100000 {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "INVALID_USER_QUERY",
            "Invalid user query",
        ));
    };
    let pool = state.database.as_ref().ok_or_else(unavailable)?;
    let rows=sqlx::query("SELECT id,username,nickname,status,to_char(created_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') created_at FROM users WHERE ($1::text IS NULL OR status=$1) ORDER BY created_at DESC,id DESC LIMIT $2 OFFSET $3").bind(&query.status).bind(i64::from(limit)+1).bind(i64::from(offset)).fetch_all(pool).await.map_err(|_|unavailable())?;
    let more = rows.len() > limit as usize;
    let mut items = Vec::new();
    for row in rows.into_iter().take(limit as usize) {
        let id: Uuid = row.get("id");
        let roles = sqlx::query_scalar(
            "SELECT role_name FROM user_roles WHERE user_id=$1 ORDER BY role_name",
        )
        .bind(id)
        .fetch_all(pool)
        .await
        .map_err(|_| unavailable())?;
        items.push(ManagedUser {
            id,
            username: row.get("username"),
            nickname: row.get("nickname"),
            status: row.get("status"),
            roles,
            created_at: row.get("created_at"),
        });
    }
    Ok(Json(UserPage {
        items,
        limit,
        offset,
        next_offset: (more && offset + limit <= 100000).then_some(offset + limit),
    }))
}

#[utoipa::path(patch,path="/api/v1/admin/users/{id}/status",request_body=UserStatusRequest,responses((status=204)))]
pub async fn status(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(input): Json<UserStatusRequest>,
) -> Result<StatusCode, ApiError> {
    let operator = admin(&state, headers).await?;
    if !matches!(input.status.as_str(), "active" | "disabled")
        || operator.id == id && input.status == "disabled"
    {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "INVALID_USER_STATUS",
            "Invalid status change",
        ));
    }
    let pool = state.database.as_ref().ok_or_else(unavailable)?;
    let result = sqlx::query("UPDATE users SET status=$2,updated_at=now() WHERE id=$1")
        .bind(id)
        .bind(&input.status)
        .execute(pool)
        .await
        .map_err(|_| unavailable())?;
    if result.rows_affected() != 1 {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "USER_NOT_FOUND",
            "User not found",
        ));
    }
    if input.status == "disabled" {
        sqlx::query("UPDATE refresh_tokens SET revoked_at=COALESCE(revoked_at,now()) WHERE user_id=$1 AND revoked_at IS NULL").bind(id).execute(pool).await.map_err(|_| unavailable())?;
    }
    audit(
        pool,
        operator.id,
        Some(id),
        if input.status == "active" {
            "enable_user"
        } else {
            "disable_user"
        },
        "success",
    )
    .await;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(post,path="/api/v1/admin/users/{id}/password",request_body=ResetPasswordRequest,responses((status=204)))]
pub async fn reset_password(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(input): Json<ResetPasswordRequest>,
) -> Result<StatusCode, ApiError> {
    let operator = admin(&state, headers).await?;
    if !valid_password(&input.password) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "INVALID_PASSWORD",
            "Invalid password",
        ));
    }
    let pool = state.database.as_ref().ok_or_else(unavailable)?;
    let hash = hash_password(input.password).await?;
    let result = sqlx::query("UPDATE users SET password_hash=$2,updated_at=now() WHERE id=$1")
        .bind(id)
        .bind(hash)
        .execute(pool)
        .await
        .map_err(|_| unavailable())?;
    if result.rows_affected() != 1 {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "USER_NOT_FOUND",
            "User not found",
        ));
    }
    sqlx::query("UPDATE refresh_tokens SET revoked_at=COALESCE(revoked_at,now()) WHERE user_id=$1 AND revoked_at IS NULL").bind(id).execute(pool).await.map_err(|_| unavailable())?;
    audit(pool, operator.id, Some(id), "reset_password", "success").await;
    Ok(StatusCode::NO_CONTENT)
}
