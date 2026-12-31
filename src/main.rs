//! 程序入口：初始化日志和依赖，启动 HTTP 服务，并处理退出信号。

// 每个 mod 对应 src 目录下的同名 Rust 文件。
mod admin_dashboard;
mod admin_users;
mod auth;
mod config;
mod error;
mod file_logs;
mod files;
mod login_guard;
mod object_files;
mod router;
mod state;

use std::error::Error;

use tracing_subscriber::EnvFilter;

/// 等待系统发出退出信号，通知 Axum 停止接收新请求并等待正在处理的请求结束。
async fn shutdown_signal() {
    // Docker 在停止 Linux 容器时通常先发送 SIGTERM；同时支持终端的 Ctrl+C。
    #[cfg(unix)]
    {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut terminate) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {},
                    _ = terminate.recv() => {},
                }
            }
            Err(error) => {
                // 如果无法注册 SIGTERM，记录原因并退回到 Ctrl+C 处理。
                tracing::warn!(%error, "could not register SIGTERM handler");
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        // Windows 本地运行时使用 Ctrl+C，不编译 Unix 专用信号代码。
        let _ = tokio::signal::ctrl_c().await;
    }
    tracing::info!("shutdown requested");
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    // 初始化 JSON 结构化日志。RUST_LOG 控制过滤级别；未设置或格式无效时使用默认值。
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| "info,tower_http=info".into()),
        )
        .json()
        .init();
    // 按顺序读取和校验配置、创建共享状态、绑定监听地址。
    // `?` 表示遇到错误时提前结束程序并将错误返回给调用方。
    let config = config::Config::from_env()?;
    let state = state::AppState::new(&config)?;
    let listener = tokio::net::TcpListener::bind(config.address).await?;

    tracing::info!(address = %listener.local_addr()?, "server listening");
    // 将路由交给 Axum；收到退出信号后进入优雅关闭流程。
    axum::serve(
        listener,
        router::app(state, config.api_docs_enabled)
            .into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await?;

    Ok(())
}
