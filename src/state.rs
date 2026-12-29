//! 构造 HTTP 处理函数共享的数据库连接池和 MinIO 客户端。

use std::error::Error;
use std::sync::Arc;

use aws_sdk_s3::config::{BehaviorVersion, Credentials, Region};
use sqlx::{PgPool, postgres::PgPoolOptions};

use crate::config::Config;

/// 应用共享状态。克隆连接池和 SDK 客户端的句柄，不会复制数据库或文件数据。
#[derive(Clone)]
pub struct AppState {
    /// 未配置 DATABASE_URL 时为 None。
    pub database: Option<PgPool>,
    /// 未配置 MinIO 必填参数时为 None。
    pub minio: Option<MinioState>,
    /// JWT 密钥与密码校验并发限制；不输出密钥到日志。
    pub jwt_secret: Option<Arc<str>>,
    pub password_slots: Arc<tokio::sync::Semaphore>,
}

/// MinIO 客户端及其默认操作的 bucket。
#[derive(Clone)]
pub struct MinioState {
    pub client: aws_sdk_s3::Client,
    pub bucket: String,
}

impl AppState {
    /// 根据启动配置创建客户端；此处不主动连接 PostgreSQL 或请求 MinIO。
    pub fn new(config: &Config) -> Result<Self, Box<dyn Error>> {
        // connect_lazy 只解析连接串并构造连接池，真正的连接在首次查询时建立。
        // 限制最多 5 个连接是当前阶段的初始值，后续可按实际负载调整。
        let database = config
            .database_url
            .as_ref()
            .map(|url| PgPoolOptions::new().max_connections(5).connect_lazy(url))
            .transpose()
            // 不向外暴露 SQLx 原始解析错误，避免意外打印包含密码的连接串。
            .map_err(|_| "DATABASE_URL is invalid")?;

        let minio = config.minio.as_ref().map(|config| {
            // 使用 S3 兼容客户端连接已有 MinIO；密钥仅供 SDK 签名请求使用。
            let sdk_config = aws_sdk_s3::config::Builder::new()
                .behavior_version(BehaviorVersion::latest())
                .endpoint_url(&config.endpoint)
                .region(Region::new(config.region.clone()))
                .credentials_provider(Credentials::new(
                    &config.access_key,
                    &config.secret_key,
                    None,
                    None,
                    "application-config",
                ))
                // 使用 endpoint/bucket/key 路径格式，适合常见的 MinIO 部署。
                .force_path_style(true)
                .build();
            MinioState {
                client: aws_sdk_s3::Client::from_conf(sdk_config),
                bucket: config.bucket.clone(),
            }
        });

        Ok(Self {
            database,
            minio,
            jwt_secret: config.jwt_secret.as_deref().map(Arc::from),
            password_slots: Arc::new(tokio::sync::Semaphore::new(4)),
        })
    }
}
