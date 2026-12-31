//! 管理 Dashboard 首页只读汇总。
use crate::{auth, error::ApiError, state::AppState};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use serde::Serialize;
use sqlx::Row;
use tokio::time::{Duration, timeout};
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Serialize, ToSchema)]
pub struct DashboardUserStats {
    pub total: i64,
    pub active: i64,
    pub disabled: i64,
}
#[derive(Serialize, ToSchema)]
pub struct DashboardActivityStats {
    pub login_success: i64,
    pub login_failed: i64,
    pub login_limited: i64,
    pub uploads: i64,
    pub downloads: i64,
    pub moves: i64,
    pub deletes: i64,
}
#[derive(Serialize, ToSchema)]
pub struct DashboardRecentUser {
    pub id: Uuid,
    pub username: String,
    pub status: String,
    pub created_at: String,
}
#[derive(Serialize, ToSchema)]
pub struct DashboardRecentOperation {
    pub operation: String,
    pub outcome: String,
    pub username: String,
    pub object_key: Option<String>,
    pub created_at: String,
}
#[derive(Serialize, ToSchema)]
pub struct DashboardSummary {
    pub users: DashboardUserStats,
    pub last_24h: DashboardActivityStats,
    pub recent_users: Vec<DashboardRecentUser>,
    pub recent_operations: Vec<DashboardRecentOperation>,
    pub minio: String,
}

fn unavailable() -> ApiError {
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "DASHBOARD_UNAVAILABLE",
        "Dashboard data is unavailable",
    )
}

#[utoipa::path(get, path="/api/v1/admin/dashboard/summary", params(("Authorization"=String, Header)), responses((status=200,body=DashboardSummary),(status=403,description="需要管理员权限"),(status=503,description="依赖不可用")))]
pub async fn summary(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<DashboardSummary>, ApiError> {
    let user = auth::me(State(state.clone()), headers).await?.0;
    if !user.roles.iter().any(|r| r == "admin") {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "FORBIDDEN",
            "Permission denied",
        ));
    }
    let pool = state.database.as_ref().ok_or_else(unavailable)?;
    let user_row=sqlx::query("SELECT COUNT(*) total, COUNT(*) FILTER(WHERE status='active') active, COUNT(*) FILTER(WHERE status='disabled') disabled FROM users").fetch_one(pool).await.map_err(|_|unavailable())?;
    let login=sqlx::query("SELECT COUNT(*) FILTER(WHERE outcome='success') login_success, COUNT(*) FILTER(WHERE outcome='failed') login_failed, COUNT(*) FILTER(WHERE outcome='limited') login_limited FROM login_attempts WHERE created_at >= now()-interval '24 hours'").fetch_one(pool).await.map_err(|_|unavailable())?;
    let file=sqlx::query("SELECT COUNT(*) FILTER(WHERE operation='upload' AND outcome='success') uploads, COUNT(*) FILTER(WHERE operation='download' AND outcome='success') downloads, COUNT(*) FILTER(WHERE operation='move' AND outcome='success') moves, COUNT(*) FILTER(WHERE operation='delete' AND outcome='success') deletes FROM file_operation_logs WHERE created_at >= now()-interval '24 hours'").fetch_one(pool).await.map_err(|_|unavailable())?;
    let recent_users=sqlx::query("SELECT id,username,status,to_char(created_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') created_at FROM users ORDER BY created_at DESC,id DESC LIMIT 5").fetch_all(pool).await.map_err(|_|unavailable())?.into_iter().map(|r|DashboardRecentUser{id:r.get("id"),username:r.get("username"),status:r.get("status"),created_at:r.get("created_at")}).collect();
    let recent_operations=sqlx::query("SELECT l.operation,l.outcome,u.username,l.object_key,to_char(l.created_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') created_at FROM file_operation_logs l JOIN users u ON u.id=l.user_id ORDER BY l.created_at DESC,l.id DESC LIMIT 10").fetch_all(pool).await.map_err(|_|unavailable())?.into_iter().map(|r|DashboardRecentOperation{operation:r.get("operation"),outcome:r.get("outcome"),username:r.get("username"),object_key:r.get("object_key"),created_at:r.get("created_at")}).collect();
    let minio = match &state.minio {
        Some(m) => {
            if timeout(
                Duration::from_secs(3),
                m.client.head_bucket().bucket(&m.bucket).send(),
            )
            .await
            .is_ok_and(|r| r.is_ok())
            {
                "ok"
            } else {
                "unavailable"
            }
        }
        None => "not_configured",
    };
    Ok(Json(DashboardSummary {
        users: DashboardUserStats {
            total: user_row.get("total"),
            active: user_row.get("active"),
            disabled: user_row.get("disabled"),
        },
        last_24h: DashboardActivityStats {
            login_success: login.get("login_success"),
            login_failed: login.get("login_failed"),
            login_limited: login.get("login_limited"),
            uploads: file.get("uploads"),
            downloads: file.get("downloads"),
            moves: file.get("moves"),
            deletes: file.get("deletes"),
        },
        recent_users,
        recent_operations,
        minio: minio.into(),
    }))
}
