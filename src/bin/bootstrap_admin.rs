//! 仅用于初始化全新数据库的首个管理员。密码交互输入，不作为命令行参数。

use std::{
    env,
    error::Error,
    io::{self, Write},
};

use argon2::{
    Argon2, PasswordHasher,
    password_hash::{SaltString, rand_core::OsRng},
};
use sqlx::postgres::PgPoolOptions;
use uuid::Uuid;

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let database_url = env::var("DATABASE_URL").map_err(|_| "请先设置 DATABASE_URL")?;
    print!("管理员用户名（3-64 位字母、数字、下划线、点或连字符）：");
    io::stdout().flush()?;
    let mut username = String::new();
    io::stdin().read_line(&mut username)?;
    let username = username.trim();
    if !(3..=64).contains(&username.len())
        || !username
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
    {
        return Err("用户名格式不合法".into());
    }
    // 普通终端输入允许粘贴并显示密码；只去掉换行，保留密码中的空格。
    let password = read_visible_password("管理员密码（12-128 字节，输入可见）：")?;
    let confirm = read_visible_password("再次输入密码（输入可见）：")?;
    if password != confirm || !(12..=128).contains(&password.len()) {
        return Err("密码不一致或长度不符合要求".into());
    }
    let hash = Argon2::default()
        .hash_password(password.as_bytes(), &SaltString::generate(&mut OsRng))
        .map_err(|_| "密码哈希失败")?
        .to_string();
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&database_url)
        .await?;
    let mut tx = pool.begin().await?;
    // 事务锁避免两个初始化进程同时创建首个管理员。
    sqlx::query("SELECT pg_advisory_xact_lock(783421905)")
        .execute(&mut *tx)
        .await?;
    let has_users: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM users)")
        .fetch_one(&mut *tx)
        .await?;
    if has_users {
        return Err("数据库已有用户，拒绝执行首次管理员初始化".into());
    }
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO users (id, username, password_hash) VALUES ($1, $2, $3)")
        .bind(id)
        .bind(username)
        .bind(hash)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO user_roles (user_id, role_name) VALUES ($1, 'admin')")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    println!("首个管理员已创建。");
    Ok(())
}

fn read_visible_password(prompt: &str) -> io::Result<String> {
    print!("{prompt}");
    io::stdout().flush()?;
    let mut password = String::new();
    io::stdin().read_line(&mut password)?;
    if password.ends_with('\n') {
        password.pop();
        if password.ends_with('\r') {
            password.pop();
        }
    }
    Ok(password)
}
