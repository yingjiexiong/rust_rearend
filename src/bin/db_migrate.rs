//! 数据库迁移辅助工具。默认只查看数据库信息，必须显式指定 apply 才会修改数据库。

use std::{env, error::Error, path::Path, time::Duration};

use sqlx::{Row, migrate::Migrator, postgres::PgPoolOptions};

#[derive(Debug, PartialEq)]
enum Mode {
    Status,
    Apply,
}

fn parse_mode(args: &[String]) -> Result<Mode, &'static str> {
    match args {
        [] => Ok(Mode::Status),
        [mode] if mode == "status" => Ok(Mode::Status),
        [mode] if mode == "apply" => Ok(Mode::Apply),
        _ => Err("用法：cargo run --bin db_migrate -- [status|apply]"),
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let mode = parse_mode(&env::args().skip(1).collect::<Vec<_>>())?;
    let database_url = env::var("DATABASE_URL").map_err(|_| "请在当前终端设置 DATABASE_URL")?;
    // 不输出连接串或原始连接错误，以免意外暴露数据库凭据。
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(5))
        .connect(&database_url)
        .await
        .map_err(|_| "无法连接数据库，请检查 DATABASE_URL、网络和账号权限")?;

    let row = sqlx::query("SELECT current_database() AS name, current_schema() AS schema")
        .fetch_one(&pool)
        .await?;
    let name: String = row.try_get("name")?;
    let schema: Option<String> = row.try_get("schema")?;
    println!(
        "目标数据库：{name}；当前 schema：{}",
        schema.as_deref().unwrap_or("无")
    );

    match mode {
        Mode::Status => {
            // 仅读取系统目录，不创建迁移记录表或更改业务数据。
            let tables = sqlx::query_scalar::<_, String>(
                "SELECT tablename FROM pg_catalog.pg_tables WHERE schemaname = current_schema() ORDER BY tablename",
            )
            .fetch_all(&pool)
            .await?;
            if tables.is_empty() {
                println!("当前 schema 中没有表。");
            } else {
                println!("当前 schema 的表：");
                for table in tables {
                    println!("  {table}");
                }
            }
            println!("本次只读检查，没有执行迁移。");
        }
        Mode::Apply => {
            // SQLx 在数据库记录已应用迁移，并校验迁移文件的版本与校验和。
            let migrator = Migrator::new(Path::new("migrations")).await?;
            migrator.run(&pool).await?;
            println!("数据库迁移执行完成。");
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migration_requires_explicit_apply() {
        assert_eq!(parse_mode(&[]), Ok(Mode::Status));
        assert_eq!(parse_mode(&["status".into()]), Ok(Mode::Status));
        assert_eq!(parse_mode(&["apply".into()]), Ok(Mode::Apply));
        assert!(parse_mode(&["unexpected".into()]).is_err());
    }
}
