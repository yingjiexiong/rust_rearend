# 构建阶段：安装构建依赖并生成 Linux release 二进制。
FROM rust:1-bookworm AS builder
RUN apt-get update && apt-get install -y --no-install-recommends cmake \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --release --locked --bin rust_rearend

# 运行阶段：只复制可执行文件，使用非 root 用户运行。
FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --no-create-home app
COPY --from=builder /app/target/release/rust_rearend /usr/local/bin/rust_rearend
USER app
ENV APP_HOST=0.0.0.0 APP_PORT=8080
EXPOSE 8080
CMD ["rust_rearend"]
