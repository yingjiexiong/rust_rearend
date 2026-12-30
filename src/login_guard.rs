//! 按真实连接来源进行共享限流，并记录不含密码的登录审计。
use std::net::IpAddr;

use axum::{
    Json,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
};
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{auth, error::ApiError, state::AppState};

const IP_LIMIT: i64 = 20;
const USER_IP_LIMIT: i64 = 5;

fn is_limited(ip_count: i64, user_count: i64, has_username: bool) -> bool {
    ip_count >= IP_LIMIT || (has_username && user_count >= USER_IP_LIMIT)
}

fn unavailable() -> ApiError {
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "AUTH_UNAVAILABLE",
        "Authentication is unavailable",
    )
}

/// 只保存符合用户名规则的输入，避免将其他意外输入作为用户名记录。
pub fn audit_username(username: &str) -> Option<&str> {
    ((3..=64).contains(&username.len())
        && username
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c)))
    .then_some(username)
}

/// 用来源 IP 的事务锁串行化检查与插入，多个后端实例不能同时绕过限额。
pub async fn begin_attempt(
    pool: &PgPool,
    ip: IpAddr,
    username: Option<&str>,
) -> Result<Option<Uuid>, ApiError> {
    let ip = ip.to_canonical().to_string();
    let mut tx = pool.begin().await.map_err(|_| unavailable())?;
    let locked: bool = sqlx::query_scalar(
        "SELECT pg_try_advisory_xact_lock(hashtextextended('login-rate:' || $1::text, 0))",
    )
    .bind(&ip)
    .fetch_one(&mut *tx)
    .await
    .map_err(|_| unavailable())?;
    // 检查正被同一来源的其他请求占用时直接限流，不占用连接等待。
    if !locked {
        return Ok(None);
    }
    let row = sqlx::query("SELECT COUNT(*) FILTER (WHERE created_at >= now() - interval '1 minute') AS ip_count, COUNT(*) FILTER (WHERE username = $2::text) AS user_count FROM login_attempts WHERE source_ip = $1::text::inet AND created_at >= now() - interval '5 minutes' AND outcome <> 'limited'")
        .bind(&ip).bind(username).fetch_one(&mut *tx).await.map_err(|_| unavailable())?;
    let limited = is_limited(
        row.get("ip_count"),
        row.get("user_count"),
        username.is_some(),
    );
    if limited {
        // 同一来源每分钟最多一条限流审计，避免被拒绝请求无限放大日志写入。
        sqlx::query("INSERT INTO login_attempts (id,source_ip,username,outcome) SELECT $1,$2::text::inet,$3,'limited' WHERE NOT EXISTS (SELECT 1 FROM login_attempts WHERE source_ip=$2::text::inet AND outcome='limited' AND created_at >= now() - interval '1 minute')")
            .bind(Uuid::new_v4()).bind(&ip).bind(username).execute(&mut *tx).await.map_err(|_| unavailable())?;
        tx.commit().await.map_err(|_| unavailable())?;
        return Ok(None);
    }
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO login_attempts (id,source_ip,username,outcome) VALUES ($1,$2::text::inet,$3,'pending')")
        .bind(id).bind(&ip).bind(username).execute(&mut *tx).await.map_err(|_| unavailable())?;
    tx.commit().await.map_err(|_| unavailable())?;
    Ok(Some(id))
}

/// 登录结果必须落库后才签发响应；中断的请求保留 pending。
pub async fn finish_attempt(
    pool: &PgPool,
    id: Uuid,
    outcome: &'static str,
) -> Result<(), ApiError> {
    let result = sqlx::query("UPDATE login_attempts SET outcome=$2 WHERE id=$1")
        .bind(id)
        .bind(outcome)
        .execute(pool)
        .await
        .map_err(|_| unavailable())?;
    if result.rows_affected() != 1 {
        return Err(unavailable());
    }
    Ok(())
}

#[derive(Deserialize)]
pub struct AuditQuery {
    limit: Option<u32>,
    offset: Option<u32>,
}
#[derive(Serialize, ToSchema)]
pub struct LoginAuditEntry {
    id: Uuid,
    source_ip: String,
    username: Option<String>,
    outcome: String,
    created_at: String,
}
#[derive(Serialize, ToSchema)]
pub struct LoginAuditPage {
    items: Vec<LoginAuditEntry>,
    limit: u32,
    offset: u32,
    next_offset: Option<u32>,
}

#[utoipa::path(get, path = "/api/v1/auth/login-logs", params(("Authorization" = String, Header), ("limit" = Option<u32>, Query), ("offset" = Option<u32>, Query)),
    responses((status = 200, description = "管理员查看登录审计", body = LoginAuditPage), (status = 403, description = "需要管理员权限")))]
pub async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<AuditQuery>,
) -> Result<Json<LoginAuditPage>, ApiError> {
    let user = auth::me(State(state.clone()), headers).await?.0;
    if !user.roles.iter().any(|r| r == "admin") {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "FORBIDDEN",
            "Permission denied",
        ));
    }
    let limit = query.limit.unwrap_or(20);
    let offset = query.offset.unwrap_or(0);
    if !(1..=100).contains(&limit) || offset > 100_000 {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "INVALID_LOG_QUERY",
            "Invalid log query parameters",
        ));
    }
    let pool = state.database.as_ref().ok_or_else(unavailable)?;
    let rows = sqlx::query("SELECT id, host(source_ip) AS source_ip, username, outcome, to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at FROM login_attempts ORDER BY created_at DESC, id DESC LIMIT $1 OFFSET $2")
        .bind(i64::from(limit) + 1).bind(i64::from(offset)).fetch_all(pool).await.map_err(|_| unavailable())?;
    let next_offset = (rows.len() > limit as usize && offset.saturating_add(limit) <= 100_000)
        .then_some(offset + limit);
    let items = rows
        .into_iter()
        .take(limit as usize)
        .map(|r| LoginAuditEntry {
            id: r.get("id"),
            source_ip: r.get("source_ip"),
            username: r.get("username"),
            outcome: r.get("outcome"),
            created_at: r.get("created_at"),
        })
        .collect();
    Ok(Json(LoginAuditPage {
        items,
        limit,
        offset,
        next_offset,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_valid_usernames_are_saved() {
        assert_eq!(audit_username("admin_1"), Some("admin_1"));
        for invalid in ["", "a", "bad user", "用户", "bad\nname"] {
            assert_eq!(audit_username(invalid), None);
        }
    }

    #[test]
    fn enforces_source_and_source_username_limits() {
        assert!(!is_limited(19, 4, true));
        assert!(is_limited(20, 0, true));
        assert!(is_limited(0, 5, true));
        assert!(!is_limited(0, 5, false));
    }
}
