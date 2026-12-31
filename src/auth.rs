//! 用户登录及当前用户查询；密码只用于验证，不写入日志。

use std::{
    net::SocketAddr,
    sync::OnceLock,
    time::{SystemTime, UNIX_EPOCH},
};

use argon2::{
    Argon2, PasswordHash, PasswordHasher, PasswordVerifier,
    password_hash::{SaltString, rand_core::OsRng},
};
use axum::{
    Json,
    extract::{ConnectInfo, State},
    http::{HeaderMap, StatusCode},
};
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, encode};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Row};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{error::ApiError, login_guard, state::AppState};

const ACCESS_TOKEN_SECONDS: u64 = 15 * 60;
static DUMMY_HASH: OnceLock<String> = OnceLock::new();

#[derive(Deserialize, ToSchema)]
pub struct LoginRequest {
    username: String,
    password: String,
}

#[derive(Serialize, ToSchema)]
pub struct LoginResponse {
    access_token: String,
    refresh_token: String,
    token_type: &'static str,
    expires_in: u64,
}

#[derive(Deserialize, ToSchema)]
pub struct RefreshRequest {
    refresh_token: String,
}

#[derive(Serialize, ToSchema)]
pub struct CurrentUser {
    pub(crate) id: Uuid,
    username: String,
    nickname: Option<String>,
    pub(crate) roles: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct Claims {
    sub: Uuid,
    iat: u64,
    exp: u64,
}

fn unavailable() -> ApiError {
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "AUTH_UNAVAILABLE",
        "Authentication is unavailable",
    )
}

fn unauthorized() -> ApiError {
    ApiError::new(
        StatusCode::UNAUTHORIZED,
        "UNAUTHORIZED",
        "Invalid credentials or token",
    )
}

fn internal_error() -> ApiError {
    ApiError::new(
        StatusCode::INTERNAL_SERVER_ERROR,
        "INTERNAL_ERROR",
        "Internal server error",
    )
}

/// 不存在的用户也进行一次密码验证，减少用户名存在与否造成的时间差。
fn verify_password(password: &str, stored_hash: Option<&str>) -> bool {
    let hash = stored_hash.unwrap_or_else(|| {
        DUMMY_HASH.get_or_init(|| {
            Argon2::default()
                .hash_password(
                    b"dummy-password-for-login",
                    &SaltString::generate(&mut OsRng),
                )
                .expect("valid Argon2 parameters")
                .to_string()
        })
    });
    PasswordHash::new(hash).ok().is_some_and(|parsed| {
        Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok()
    })
}

fn token_hash(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}
fn new_refresh_token() -> String {
    Uuid::new_v4().to_string() + &Uuid::new_v4().to_string()
}
async fn save_refresh_token(pool: &PgPool, user_id: Uuid, token: &str) -> Result<(), ApiError> {
    sqlx::query("INSERT INTO refresh_tokens (id,user_id,token_hash,expires_at) VALUES ($1,$2,$3,now()+interval '8 hours')")
        .bind(Uuid::new_v4()).bind(user_id).bind(token_hash(token)).execute(pool).await.map_err(|_| unavailable())?;
    Ok(())
}
fn access_token(secret: &str, user_id: Uuid) -> Result<String, ApiError> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| internal_error())?
        .as_secs();
    encode(
        &Header::new(Algorithm::HS256),
        &Claims {
            sub: user_id,
            iat: now,
            exp: now + ACCESS_TOKEN_SECONDS,
        },
        &EncodingKey::from_secret(secret.as_bytes()),
    )
    .map_err(|_| internal_error())
}

#[utoipa::path(post, path = "/api/v1/auth/login", request_body = LoginRequest, responses(
    (status = 200, description = "登录成功", body = LoginResponse),
    (status = 401, description = "用户名或密码无效"),
    (status = 429, description = "登录请求过于频繁"),
    (status = 503, description = "认证服务未配置或不可用")
))]
pub async fn login(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(input): Json<LoginRequest>,
) -> Result<Json<LoginResponse>, ApiError> {
    let pool = state.database.as_ref().ok_or_else(unavailable)?;
    let secret = state.jwt_secret.as_ref().ok_or_else(unavailable)?;
    // 只使用 TCP 对端地址，不采信客户端可以伪造的转发头。
    let attempt = login_guard::begin_attempt(
        pool,
        peer.ip(),
        login_guard::audit_username(&input.username),
    )
    .await?
    .ok_or_else(|| {
        ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "LOGIN_RATE_LIMITED",
            "Too many login attempts; try again later",
        )
    })?;
    let result: Result<Option<LoginResponse>, ApiError> = async {
        if input.username.len() > 64 || input.password.len() > 128 {
            return Ok(None);
        }
        // 限制昂贵密码验证的并发数量，避免阻塞异步运行时。
        let permit = state
            .password_slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| {
                ApiError::new(
                    StatusCode::TOO_MANY_REQUESTS,
                    "BUSY",
                    "Please try again later",
                )
            })?;
        let row = sqlx::query("SELECT id, password_hash, status FROM users WHERE username = $1")
            .bind(&input.username)
            .fetch_optional(pool)
            .await
            .map_err(|_| unavailable())?;
        let user = row.map(|row| {
            (
                row.get::<Uuid, _>("id"),
                row.get::<String, _>("password_hash"),
                row.get::<String, _>("status"),
            )
        });
        let hash = user.as_ref().map(|(_, hash, _)| hash.clone());
        let verified = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            verify_password(&input.password, hash.as_deref())
        })
        .await
        .map_err(|_| internal_error())?;
        let Some((id, _, _)) = user.filter(|(_, _, status)| verified && status == "active") else {
            return Ok(None);
        };
        let token = access_token(secret, id)?;
        let refresh_token = new_refresh_token();
        save_refresh_token(pool, id, &refresh_token).await?;
        Ok(Some(LoginResponse {
            access_token: token,
            refresh_token,
            token_type: "Bearer",
            expires_in: ACCESS_TOKEN_SECONDS,
        }))
    }
    .await;
    match result {
        Ok(Some(response)) => {
            login_guard::finish_attempt(pool, attempt, "success").await?;
            Ok(Json(response))
        }
        Ok(None) => {
            login_guard::finish_attempt(pool, attempt, "failed").await?;
            Err(unauthorized())
        }
        Err(error) => {
            if login_guard::finish_attempt(pool, attempt, "error")
                .await
                .is_err()
            {
                tracing::warn!("failed to record login error");
            }
            Err(error)
        }
    }
}

#[utoipa::path(post, path="/api/v1/auth/refresh", request_body=RefreshRequest, responses((status=200,body=LoginResponse),(status=401,description="Refresh token 无效或已撤销")))]
pub async fn refresh(
    State(state): State<AppState>,
    Json(input): Json<RefreshRequest>,
) -> Result<Json<LoginResponse>, ApiError> {
    let pool = state.database.as_ref().ok_or_else(unavailable)?;
    let secret = state.jwt_secret.as_ref().ok_or_else(unavailable)?;
    if input.refresh_token.len() > 256 {
        return Err(unauthorized());
    }
    let mut tx = pool.begin().await.map_err(|_| unavailable())?;
    let row=sqlx::query("SELECT r.id,r.user_id FROM refresh_tokens r JOIN users u ON u.id=r.user_id WHERE r.token_hash=$1 AND r.revoked_at IS NULL AND r.expires_at>now() AND u.status='active' FOR UPDATE")
        .bind(token_hash(&input.refresh_token)).fetch_optional(&mut *tx).await.map_err(|_|unavailable())?.ok_or_else(unauthorized)?;
    let old: Uuid = row.get("id");
    let user_id: Uuid = row.get("user_id");
    sqlx::query("UPDATE refresh_tokens SET revoked_at=now() WHERE id=$1")
        .bind(old)
        .execute(&mut *tx)
        .await
        .map_err(|_| unavailable())?;
    let new_token = new_refresh_token();
    sqlx::query("INSERT INTO refresh_tokens (id,user_id,token_hash,expires_at) VALUES ($1,$2,$3,now()+interval '8 hours')").bind(Uuid::new_v4()).bind(user_id).bind(token_hash(&new_token)).execute(&mut *tx).await.map_err(|_|unavailable())?;
    tx.commit().await.map_err(|_| unavailable())?;
    Ok(Json(LoginResponse {
        access_token: access_token(secret, user_id)?,
        refresh_token: new_token,
        token_type: "Bearer",
        expires_in: ACCESS_TOKEN_SECONDS,
    }))
}

#[utoipa::path(post, path="/api/v1/auth/logout", request_body=RefreshRequest, responses((status=204,description="退出成功")))]
pub async fn logout(
    State(state): State<AppState>,
    Json(input): Json<RefreshRequest>,
) -> Result<StatusCode, ApiError> {
    let pool = state.database.as_ref().ok_or_else(unavailable)?;
    if input.refresh_token.len() > 256 {
        return Ok(StatusCode::NO_CONTENT);
    }
    sqlx::query(
        "UPDATE refresh_tokens SET revoked_at=COALESCE(revoked_at,now()) WHERE token_hash=$1",
    )
    .bind(token_hash(&input.refresh_token))
    .execute(pool)
    .await
    .map_err(|_| unavailable())?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(get, path = "/api/v1/auth/me", params(
    ("Authorization" = String, Header, description = "Bearer 访问令牌")
), responses(
    (status = 200, description = "当前用户信息", body = CurrentUser),
    (status = 401, description = "令牌无效或用户已禁用")
))]
pub async fn me(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<CurrentUser>, ApiError> {
    let pool = state.database.as_ref().ok_or_else(unavailable)?;
    let secret = state.jwt_secret.as_ref().ok_or_else(unavailable)?;
    let token = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "))
        .ok_or_else(unauthorized)?;
    let mut validation = Validation::new(Algorithm::HS256);
    validation.leeway = 0;
    let claims = decode::<Claims>(
        token,
        &DecodingKey::from_secret(secret.as_bytes()),
        &validation,
    )
    .map_err(|_| unauthorized())?
    .claims;
    // 每次查询用户状态；禁用后即使旧令牌未过期，也不能继续使用。
    let row =
        sqlx::query("SELECT id, username, nickname FROM users WHERE id = $1 AND status = 'active'")
            .bind(claims.sub)
            .fetch_optional(pool)
            .await
            .map_err(|_| unavailable())?
            .ok_or_else(unauthorized)?;
    let roles = sqlx::query_scalar::<_, String>(
        "SELECT role_name FROM user_roles WHERE user_id = $1 ORDER BY role_name",
    )
    .bind(claims.sub)
    .fetch_all(pool)
    .await
    .map_err(|_| unavailable())?;
    Ok(Json(CurrentUser {
        id: row.get("id"),
        username: row.get("username"),
        nickname: row.get("nickname"),
        roles,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifies_valid_password_and_rejects_wrong_or_missing_user() {
        let hash = Argon2::default()
            .hash_password(b"correct-password", &SaltString::generate(&mut OsRng))
            .unwrap()
            .to_string();
        assert!(verify_password("correct-password", Some(&hash)));
        assert!(!verify_password("wrong-password", Some(&hash)));
        assert!(!verify_password("correct-password", None));
    }

    #[test]
    fn access_token_is_rejected_with_a_different_key() {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let claims = Claims {
            sub: Uuid::new_v4(),
            iat: now,
            exp: now + 60,
        };
        let token = encode(
            &Header::new(Algorithm::HS256),
            &claims,
            &EncodingKey::from_secret(b"test-secret"),
        )
        .unwrap();
        assert!(
            decode::<Claims>(
                &token,
                &DecodingKey::from_secret(b"test-secret"),
                &Validation::new(Algorithm::HS256)
            )
            .is_ok()
        );
        assert!(
            decode::<Claims>(
                &token,
                &DecodingKey::from_secret(b"different-secret"),
                &Validation::new(Algorithm::HS256)
            )
            .is_err()
        );
    }
}
