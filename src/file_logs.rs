//! 查询文件操作日志。普通用户始终只能看到自己的记录。
use axum::{
    Json,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{auth, error::ApiError, state::AppState};

const DEFAULT_LIMIT: u32 = 20;
const MAX_LIMIT: u32 = 100;
const MAX_OFFSET: u32 = 100_000;

#[derive(Deserialize, Default)]
pub struct LogQuery {
    username: Option<String>,
    operation: Option<String>,
    outcome: Option<String>,
    start: Option<String>,
    end: Option<String>,
    limit: Option<u32>,
    offset: Option<u32>,
}

#[derive(Serialize, ToSchema)]
pub struct LogEntry {
    id: Uuid,
    user_id: Uuid,
    username: String,
    file_id: Option<Uuid>,
    object_key: Option<String>,
    destination_key: Option<String>,
    operation: String,
    outcome: String,
    created_at: String,
}

#[derive(Serialize, ToSchema)]
pub struct LogPage {
    items: Vec<LogEntry>,
    limit: u32,
    offset: u32,
    next_offset: Option<u32>,
}

fn invalid_query() -> ApiError {
    ApiError::new(
        StatusCode::BAD_REQUEST,
        "INVALID_LOG_QUERY",
        "Invalid log query parameters",
    )
}

// 明确要求时区，避免 Windows、Linux 和 PostgreSQL 的本地时区导致筛选结果不同。
fn parse_time(input: Option<&str>) -> Result<Option<OffsetDateTime>, ApiError> {
    input
        .map(|value| OffsetDateTime::parse(value, &Rfc3339).map_err(|_| invalid_query()))
        .transpose()
}

fn validate(query: &LogQuery) -> Result<(u32, u32), ApiError> {
    if query
        .username
        .as_ref()
        .is_some_and(|v| v.is_empty() || v.len() > 64)
        || query.operation.as_deref().is_some_and(|v| {
            !matches!(
                v,
                "upload" | "download" | "delete" | "move" | "create_dir" | "delete_dir"
            )
        })
        || query
            .outcome
            .as_deref()
            .is_some_and(|v| !matches!(v, "pending" | "success" | "failed"))
    {
        return Err(invalid_query());
    }
    let start = parse_time(query.start.as_deref())?;
    let end = parse_time(query.end.as_deref())?;
    if matches!((start, end), (Some(start), Some(end)) if start >= end) {
        return Err(invalid_query());
    }
    let limit = query.limit.unwrap_or(DEFAULT_LIMIT);
    let offset = query.offset.unwrap_or(0);
    if !(1..=MAX_LIMIT).contains(&limit) || offset > MAX_OFFSET {
        return Err(invalid_query());
    }
    Ok((limit, offset))
}

#[utoipa::path(get, path = "/api/v1/file-operation-logs",
    params(
        ("Authorization" = String, Header, description = "Bearer 访问令牌"),
        ("username" = Option<String>, Query, description = "精确用户名"),
        ("operation" = Option<String>, Query, description = "upload、download、delete、move、create_dir 或 delete_dir"),
        ("outcome" = Option<String>, Query, description = "pending、success 或 failed"),
        ("start" = Option<String>, Query, description = "开始时间（含），RFC 3339"),
        ("end" = Option<String>, Query, description = "结束时间（不含），RFC 3339"),
        ("limit" = Option<u32>, Query, description = "每页 1-100，默认 20"),
        ("offset" = Option<u32>, Query, description = "偏移量，默认 0，最大 100000")
    ),
    responses((status = 200, description = "文件操作日志", body = LogPage),
              (status = 400, description = "筛选参数不合法"),
              (status = 401, description = "未登录或令牌失效"),
              (status = 503, description = "数据库不可用")))]
pub async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<LogQuery>,
) -> Result<Json<LogPage>, ApiError> {
    let user = auth::me(State(state.clone()), headers).await?.0;
    let (limit, offset) = validate(&query)?;
    let pool = state.database.as_ref().ok_or_else(|| {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "LOG_SERVICE_UNAVAILABLE",
            "Log service is unavailable",
        )
    })?;
    let admin = user.roles.iter().any(|role| role == "admin");
    // 用户范围在 SQL 中强制限定，不依赖客户端传入用户名。参数均通过绑定传递。
    // 旧日志可能只保存 file_id；仍有对应元数据时从 files 表补充对象 key。
    let rows = sqlx::query(
        r#"SELECT l.id, l.user_id, u.username, l.file_id,
                  COALESCE(l.object_key, f.object_key) AS object_key, l.destination_key,
                  l.operation, l.outcome,
                  to_char(l.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"') AS created_at
           FROM file_operation_logs l
           JOIN users u ON u.id = l.user_id
           LEFT JOIN files f ON f.id = l.file_id
           WHERE ($1::boolean OR l.user_id = $2)
             AND ($3::text IS NULL OR u.username = $3)
             AND ($4::text IS NULL OR l.operation = $4)
             AND ($5::text IS NULL OR l.outcome = $5)
             AND ($6::text IS NULL OR l.created_at >= $6::text::timestamptz)
             AND ($7::text IS NULL OR l.created_at < $7::text::timestamptz)
           ORDER BY l.created_at DESC, l.id DESC
           LIMIT $8 OFFSET $9"#,
    )
    .bind(admin).bind(user.id).bind(&query.username).bind(&query.operation).bind(&query.outcome)
    .bind(&query.start).bind(&query.end).bind(i64::from(limit) + 1).bind(i64::from(offset))
    .fetch_all(pool).await.map_err(|_| ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE, "LOG_SERVICE_UNAVAILABLE", "Log service is unavailable",
    ))?;
    let has_more = rows.len() > limit as usize;
    let next_offset =
        (has_more && offset.saturating_add(limit) <= MAX_OFFSET).then_some(offset + limit);
    let items = rows
        .into_iter()
        .take(limit as usize)
        .map(|row| LogEntry {
            id: row.get("id"),
            user_id: row.get("user_id"),
            username: row.get("username"),
            file_id: row.get("file_id"),
            object_key: row.get("object_key"),
            destination_key: row.get("destination_key"),
            operation: row.get("operation"),
            outcome: row.get("outcome"),
            created_at: row.get("created_at"),
        })
        .collect();
    Ok(Json(LogPage {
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
    fn accepts_valid_filters_and_defaults() {
        assert_eq!(validate(&LogQuery::default()).ok(), Some((20, 0)));
        let query = LogQuery {
            operation: Some("upload".into()),
            outcome: Some("failed".into()),
            start: Some("2026-01-01T00:00:00+08:00".into()),
            end: Some("2026-01-01T00:00:00Z".into()),
            limit: Some(100),
            offset: Some(40),
            ..Default::default()
        };
        assert_eq!(validate(&query).ok(), Some((100, 40)));
    }

    #[test]
    fn rejects_invalid_filters_ranges_and_pages() {
        for query in [
            LogQuery {
                operation: Some("rename".into()),
                ..Default::default()
            },
            LogQuery {
                outcome: Some("ok".into()),
                ..Default::default()
            },
            LogQuery {
                start: Some("2026-01-01".into()),
                ..Default::default()
            },
            LogQuery {
                start: Some("2026-01-01T00:00:00Z".into()),
                end: Some("2025-12-31T16:00:00-08:00".into()),
                ..Default::default()
            },
            LogQuery {
                limit: Some(0),
                ..Default::default()
            },
            LogQuery {
                limit: Some(101),
                ..Default::default()
            },
            LogQuery {
                offset: Some(100_001),
                ..Default::default()
            },
        ] {
            assert!(validate(&query).is_err());
        }
    }
}
