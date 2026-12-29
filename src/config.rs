//! 从进程环境变量读取服务配置，并在启动时检查配置是否完整。
//!
//! 本模块不会自动读取 `.env` 文件；本地运行时需要自行设置环境变量，
//! Docker Compose 则可以从其 `.env` 文件插入变量。

use std::{env, error::Error, net::SocketAddr};

/// HTTP 监听地址及可选的外部服务配置。
pub struct Config {
    /// HTTP 服务实际绑定的 IP 地址和端口。
    pub address: SocketAddr,
    /// 是否开放 Swagger UI 和 OpenAPI JSON；默认关闭。
    pub api_docs_enabled: bool,
    /// 用于签发访问令牌的密钥；未配置时认证接口不可用。
    pub jwt_secret: Option<String>,
    /// PostgreSQL 连接串；未设置时应用仍可启动，但就绪检查不会通过。
    pub database_url: Option<String>,
    /// MinIO 配置；所有必填项都为空时表示暂不启用。
    pub minio: Option<MinioConfig>,
}

/// 创建 MinIO S3 客户端需要的连接信息。
///
/// `access_key` 和 `secret_key` 为敏感信息，不应输出到日志或提交到仓库。
pub struct MinioConfig {
    /// MinIO S3 API 地址，例如 `http://192.168.1.73:9000`，不是 Console 地址。
    pub endpoint: String,
    /// 本服务使用的 bucket 名称。
    pub bucket: String,
    /// S3 区域；未配置时使用 `us-east-1`。
    pub region: String,
    /// MinIO 访问账号标识。
    pub access_key: String,
    /// MinIO 访问密钥。
    pub secret_key: String,
}

/// 读取环境变量；未设置或只包含空白字符时视为不存在。
/// 非空值保持原样返回，不主动裁剪，以免意外改变凭据。
fn nonempty(name: &str) -> Option<String> {
    env::var(name).ok().filter(|value| !value.trim().is_empty())
}

impl Config {
    /// 读取并校验配置；只校验格式与完整性，不在此处连接外部服务。
    pub fn from_env() -> Result<Self, Box<dyn Error>> {
        // 本地默认监听回环地址，避免启动后直接暴露到局域网。
        let host = nonempty("APP_HOST").unwrap_or_else(|| "127.0.0.1".into());
        let port = nonempty("APP_PORT").unwrap_or_else(|| "8080".into());
        let address = format!("{host}:{port}")
            .parse()
            .map_err(|_| "APP_HOST and APP_PORT must form a valid IP address and port")?;
        let api_docs_enabled = nonempty("API_DOCS_ENABLED")
            .unwrap_or_else(|| "false".into())
            .parse()
            .map_err(|_| "API_DOCS_ENABLED must be true or false")?;

        // endpoint、bucket 和两项凭据必须全部设置，或者全部不设置。
        // 这样既允许离线启动，也能在配置不完整时尽早报错。
        let endpoint = nonempty("MINIO_ENDPOINT");
        let bucket = nonempty("MINIO_BUCKET");
        let access_key = nonempty("MINIO_ACCESS_KEY");
        let secret_key = nonempty("MINIO_SECRET_KEY");
        let minio = match (endpoint, bucket, access_key, secret_key) {
            (None, None, None, None) => None,
            (Some(endpoint), Some(bucket), Some(access_key), Some(secret_key)) => {
                // MinIO endpoint 必须包含 HTTP(S) 协议和主机，且不能包含查询参数。
                let valid_endpoint = endpoint.parse::<axum::http::Uri>().ok().is_some_and(|uri| {
                    matches!(uri.scheme_str(), Some("http" | "https"))
                        && uri.authority().is_some()
                        && uri.query().is_none()
                });
                if !valid_endpoint {
                    return Err("MINIO_ENDPOINT must be a valid HTTP(S) URL without a query".into());
                }
                Some(MinioConfig {
                    endpoint,
                    bucket,
                    region: nonempty("MINIO_REGION").unwrap_or_else(|| "us-east-1".into()),
                    access_key,
                    secret_key,
                })
            }
            _ => return Err("MINIO_ENDPOINT, MINIO_BUCKET, MINIO_ACCESS_KEY and MINIO_SECRET_KEY must all be set together".into()),
        };

        // 返回配置本身，不打印 DATABASE_URL 和 MinIO 凭据。
        let jwt_secret = nonempty("JWT_SECRET");
        if jwt_secret.as_ref().is_some_and(|secret| secret.len() < 32) {
            return Err("JWT_SECRET must be at least 32 bytes".into());
        }
        Ok(Self {
            address,
            api_docs_enabled,
            jwt_secret,
            database_url: nonempty("DATABASE_URL"),
            minio,
        })
    }
}
