//! 兼容旧版随机对象 key：原上传用户仍可通过文件 ID 下载。
use axum::{
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::Response,
};
use tokio_util::io::ReaderStream;
use uuid::Uuid;

use crate::{auth, error::ApiError, object_files, state::AppState};

fn unavailable() -> ApiError {
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "FILE_SERVICE_UNAVAILABLE",
        "File service is unavailable",
    )
}

#[utoipa::path(get, path = "/api/v1/files/{id}/download",
    params(("Authorization" = String, Header), ("id" = Uuid, Path)),
    responses((status = 200, description = "旧版文件二进制流", content_type = "application/octet-stream"),
              (status = 404, description = "文件不存在或不属于当前用户")))]
pub async fn download(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Response, ApiError> {
    let user = auth::me(State(state.clone()), headers).await?.0;
    let pool = state.database.as_ref().ok_or_else(unavailable)?;
    let result = async {
        let key: Option<String> = sqlx::query_scalar("SELECT object_key FROM files WHERE id = $1 AND owner_id = $2")
            .bind(id).bind(user.id).fetch_optional(pool).await.map_err(|_| unavailable())?;
        let key = key.ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "FILE_NOT_FOUND", "File not found"))?;
        if !object_files::can_read(pool, &user, &key).await? {
            return Err(ApiError::new(StatusCode::FORBIDDEN, "FORBIDDEN", "Permission denied"));
        }
        let minio = state.minio.as_ref().ok_or_else(unavailable)?;
        let object = minio.client.get_object().bucket(&minio.bucket).key(&key).send().await.map_err(|_| unavailable())?;
        sqlx::query("INSERT INTO file_operation_logs (id,user_id,file_id,object_key,operation,outcome) VALUES ($1,$2,$3,$4,'download','success')")
            .bind(Uuid::new_v4()).bind(user.id).bind(id).bind(&key).execute(pool).await.map_err(|_| unavailable())?;
        Response::builder().status(StatusCode::OK).header(header::CONTENT_TYPE, "application/octet-stream")
            .header(header::CONTENT_DISPOSITION, format!("attachment; filename=\"{id}\""))
            .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
            .body(Body::from_stream(ReaderStream::new(object.body.into_async_read()))).map_err(|_| unavailable())
    }.await;
    if result.is_err() && sqlx::query("INSERT INTO file_operation_logs (id,user_id,file_id,operation,outcome) VALUES ($1,$2,$3,'download','failed')")
        .bind(Uuid::new_v4()).bind(user.id).bind(id).execute(pool).await.is_err() {
        tracing::warn!("failed to write file operation log");
    }
    result
}
