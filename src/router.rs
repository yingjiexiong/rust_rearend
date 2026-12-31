//! 定义健康检查、就绪检查、API 文档及 HTTP 中间件。

use std::time::Duration;

use axum::{
    Json, Router,
    extract::State,
    http::{HeaderName, Request, StatusCode},
    routing::{get, post},
};
use serde::Serialize;
use tokio::time::timeout;
use tower_http::{
    request_id::{MakeRequestUuid, PropagateRequestIdLayer, SetRequestIdLayer},
    trace::{DefaultOnResponse, TraceLayer},
};
use tracing::Level;
use utoipa::{OpenApi, ToSchema};
use utoipa_swagger_ui::SwaggerUi;

use crate::{
    admin_dashboard, admin_users, auth, error::ApiError, file_logs, files, login_guard,
    object_files, state::AppState,
};

// 每个外部依赖的检查最多等待 3 秒，避免健康检查长期占用请求。
const CHECK_TIMEOUT: Duration = Duration::from_secs(3);

/// 存活检查返回的数据；ToSchema 同时用于生成 OpenAPI 文档。
#[derive(Serialize, ToSchema)]
struct Health {
    status: &'static str,
}

#[utoipa::path(get, path = "/api/v1/health", responses((status = 200, description = "进程存活", body = Health)))]
async fn health() -> Json<Health> {
    // 只表示 HTTP 进程能够响应，不代表数据库和 MinIO 可用。
    Json(Health { status: "ok" })
}

/// 就绪检查的汇总结果：总状态、数据库状态和 MinIO 状态。
#[derive(Serialize, ToSchema)]
struct Readiness {
    status: &'static str,
    database: &'static str,
    minio: &'static str,
}

#[utoipa::path(get, path = "/api/v1/ready", responses(
    (status = 200, description = "依赖就绪", body = Readiness),
    (status = 503, description = "依赖未配置或不可用", body = Readiness)
))]
/// 检查服务依赖是否就绪。State 是 Axum 从共享状态中提取应用依赖的方式。
async fn ready(State(state): State<AppState>) -> (StatusCode, Json<Readiness>) {
    // 这些 async 块先描述要执行的任务，在下面的 join! 中才会并发推进。
    let database_check = async {
        match state.database {
            None => "not_configured",
            Some(pool) => {
                // SELECT 1 是只读连通性检查；连接失败、查询失败和超时统一返回 unavailable。
                match timeout(CHECK_TIMEOUT, sqlx::query("SELECT 1").execute(&pool)).await {
                    Ok(Ok(_)) => "ok",
                    _ => "unavailable",
                }
            }
        }
    };
    let minio_check = async {
        match state.minio {
            None => "not_configured",
            Some(minio) => match timeout(
                CHECK_TIMEOUT,
                // HeadBucket 检查 bucket 是否可访问，不会上传、下载或删除对象。
                // 它不能证明账号拥有对象读写权限，也不能代替端到端文件传输测试。
                minio.client.head_bucket().bucket(minio.bucket).send(),
            )
            .await
            {
                Ok(Ok(_)) => "ok",
                _ => "unavailable",
            },
        }
    };
    // 并发等待两项检查，避免依次等待造成总耗时叠加。
    let (database, minio) = tokio::join!(database_check, minio_check);
    let is_ready = database == "ok" && minio == "ok";
    let response = Readiness {
        status: if is_ready { "ok" } else { "not_ready" },
        database,
        minio,
    };
    // 只有两项都成功才返回 200；未配置、无权限、连接失败或超时均返回 503。
    (
        if is_ready {
            StatusCode::OK
        } else {
            StatusCode::SERVICE_UNAVAILABLE
        },
        Json(response),
    )
}

async fn not_found() -> ApiError {
    ApiError::not_found()
}

async fn method_not_allowed() -> ApiError {
    ApiError::method_not_allowed()
}

#[derive(OpenApi)]
#[openapi(
    paths(
        health,
        ready,
        auth::login,
        auth::me,
        auth::refresh,
        auth::logout,
        login_guard::list,
        admin_users::create,
        admin_users::list,
        admin_users::status,
        admin_users::reset_password,
        admin_dashboard::summary,
        file_logs::list,
        object_files::upload,
        object_files::list,
        object_files::download,
        object_files::delete,
        object_files::move_object,
        object_files::create_directory,
        object_files::delete_directory,
        object_files::grant,
        object_files::list_permissions,
        files::download
    ),
    components(schemas(
        Health,
        Readiness,
        auth::LoginRequest,
        auth::LoginResponse,
        auth::CurrentUser,
        auth::RefreshRequest,
        auth::LoginResponse,
        login_guard::LoginAuditEntry,
        login_guard::LoginAuditPage,
        admin_users::CreateUserRequest,
        admin_users::UserStatusRequest,
        admin_users::ResetPasswordRequest,
        admin_users::ManagedUser,
        admin_users::UserPage,
        admin_dashboard::DashboardUserStats,
        admin_dashboard::DashboardActivityStats,
        admin_dashboard::DashboardRecentUser,
        admin_dashboard::DashboardRecentOperation,
        admin_dashboard::DashboardSummary,
        file_logs::LogEntry,
        file_logs::LogPage,
        object_files::ObjectInfo,
        object_files::ObjectListing,
        object_files::GrantRequest,
        object_files::PermissionInfo,
        object_files::DeleteRequest,
        object_files::MoveRequest,
        object_files::CreateDirectoryRequest,
        object_files::DirectoryResult,
        object_files::DeleteDirectoryRequest
    ))
)]
// 收集上述处理函数和响应结构，生成 OpenAPI 文档。
struct ApiDoc;

/// 创建 Axum 路由，并按配置决定是否开放 Swagger UI。
pub fn app(state: AppState, api_docs_enabled: bool) -> Router {
    let request_id = HeaderName::from_static("x-request-id");
    let mut router = Router::new()
        .route("/api/v1/health", get(health))
        .route("/api/v1/ready", get(ready))
        .route("/api/v1/auth/login", post(auth::login))
        .route("/api/v1/auth/me", get(auth::me))
        .route("/api/v1/auth/refresh", post(auth::refresh))
        .route("/api/v1/auth/logout", post(auth::logout))
        .route("/api/v1/auth/login-logs", get(login_guard::list))
        .route(
            "/api/v1/admin/users",
            get(admin_users::list).post(admin_users::create),
        )
        .route(
            "/api/v1/admin/users/{id}/status",
            axum::routing::patch(admin_users::status),
        )
        .route(
            "/api/v1/admin/users/{id}/password",
            post(admin_users::reset_password),
        )
        .route(
            "/api/v1/admin/dashboard/summary",
            get(admin_dashboard::summary),
        )
        .route("/api/v1/file-operation-logs", get(file_logs::list))
        .route(
            "/api/v1/files",
            post(object_files::upload)
                .get(object_files::list)
                .delete(object_files::delete),
        )
        .route("/api/v1/files/download", get(object_files::download))
        .route("/api/v1/files/move", post(object_files::move_object))
        .route(
            "/api/v1/directories",
            post(object_files::create_directory).delete(object_files::delete_directory),
        )
        .route(
            "/api/v1/file-permissions/{user_id}",
            axum::routing::put(object_files::grant),
        )
        .route(
            "/api/v1/admin/users/{user_id}/permissions",
            get(object_files::list_permissions),
        )
        .route("/api/v1/files/{id}/download", get(files::download));
    // 文档默认关闭；启用时静态资源已打包在程序中。
    if api_docs_enabled {
        router = router
            .merge(SwaggerUi::new("/swagger-ui").url("/api/v1/openapi.json", ApiDoc::openapi()));
    }
    // Axum 的 layer 按添加顺序从外向内执行：最后添加的层先处理请求。
    // 因此先设置或保留请求 ID，再在响应中传播该 ID，最后记录访问日志。
    router
        .fallback(not_found)
        .method_not_allowed_fallback(method_not_allowed)
        .layer(
            TraceLayer::new_for_http()
                .make_span_with(|request: &Request<_>| {
                    // 只记录路径而不记录查询字符串，避免将 URL 参数写入访问日志。
                    tracing::info_span!(
                        "request",
                        method = %request.method(),
                        path = %request.uri().path(),
                        request_id = ?request.headers().get("x-request-id"),
                    )
                })
                .on_response(DefaultOnResponse::new().level(Level::INFO)),
        )
        .layer(PropagateRequestIdLayer::new(request_id.clone()))
        .layer(SetRequestIdLayer::new(request_id, MakeRequestUuid))
        // 把共享状态注入路由，供 State<AppState> 提取。
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn readiness_reports_missing_dependencies() {
        // 不连接外部服务，验证未配置数据库和 MinIO 时的响应。
        let (status, Json(result)) = ready(State(AppState {
            database: None,
            minio: None,
            jwt_secret: None,
            password_slots: std::sync::Arc::new(tokio::sync::Semaphore::new(4)),
        }))
        .await;

        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(result.status, "not_ready");
        assert_eq!(result.database, "not_configured");
        assert_eq!(result.minio, "not_configured");
    }
}
