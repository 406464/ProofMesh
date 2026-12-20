use super::util::{new_schema_name, owned_schema_name_valid, redact_dsn};
use super::{truncate, Failure, Options, Result, EXIT_MIGRATE, EXIT_PREREQ};
use serde::{Deserialize, Serialize};
use sqlx::{Connection, PgConnection};
use std::{env, time::Duration};
use tokio::{
    process::Command,
    time::{sleep, timeout},
};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum PgCleanup {
    Dsn { dsn: String },
    Docker { container: String },
}

#[derive(Debug, Clone)]
pub(super) struct PgTarget {
    pub(super) dsn: String,
    pub(super) desc: String,
    pub(super) cleanup: PgCleanup,
}

pub(super) async fn docker_works() -> bool {
    matches!(
        Command::new("docker").arg("version").output().await,
        Ok(output) if output.status.success()
    )
}

pub(super) async fn docker_running(container: &str) -> bool {
    match Command::new("docker")
        .args(["inspect", "-f", "{{.State.Running}}", container])
        .output()
        .await
    {
        Ok(output) if output.status.success() => {
            String::from_utf8_lossy(&output.stdout).trim() == "true"
        }
        _ => false,
    }
}

pub(super) async fn docker_rm_force(container: &str) -> std::result::Result<(), String> {
    let output = Command::new("docker")
        .args(["rm", "-f", container])
        .output()
        .await
        .map_err(|error| format!("无法运行 docker：{error}"))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    if stderr.to_lowercase().contains("no such") {
        return Ok(());
    }
    Err(format!(
        "docker rm -f {container} 失败：{}",
        truncate(stderr.trim(), 400)
    ))
}

pub(super) fn valid_dsn(dsn: &str) -> Result<()> {
    if dsn.starts_with("postgres://") || dsn.starts_with("postgresql://") {
        Ok(())
    } else {
        Err(Failure::new(
            EXIT_PREREQ,
            format!(
                "DSN 必须使用 postgres:// 或 postgresql://：{}",
                redact_dsn(dsn)
            ),
        ))
    }
}

pub(super) async fn prepare_temp_container(container: &str) -> Result<u16> {
    let deadline = std::time::Instant::now() + Duration::from_secs(90);
    loop {
        if let Ok(output) = Command::new("docker")
            .args([
                "exec",
                container,
                "pg_isready",
                "-h",
                "127.0.0.1",
                "-U",
                "proofmesh",
            ])
            .output()
            .await
        {
            if output.status.success() {
                break;
            }
        }
        if std::time::Instant::now() >= deadline {
            return Err(Failure::new(
                EXIT_PREREQ,
                "临时 PostgreSQL 容器在 90 秒内未就绪",
            ));
        }
        sleep(Duration::from_millis(500)).await;
    }
    let output = Command::new("docker")
        .args(["port", container, "5432/tcp"])
        .output()
        .await
        .map_err(|error| Failure::new(EXIT_PREREQ, format!("docker port 失败：{error}")))?;
    if !output.status.success() {
        return Err(Failure::new(
            EXIT_PREREQ,
            format!(
                "docker port 失败：{}",
                truncate(String::from_utf8_lossy(&output.stderr).trim(), 400)
            ),
        ));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let port = text
        .lines()
        .find_map(|line| line.trim().rsplit(':').next()?.parse::<u16>().ok())
        .ok_or_else(|| {
            Failure::new(
                EXIT_PREREQ,
                format!("无法解析 docker port 输出：{}", text.trim()),
            )
        })?;
    let dsn = format!("postgresql://proofmesh@127.0.0.1:{port}/proofmesh");
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        if let Ok(Ok(conn)) = timeout(Duration::from_secs(3), PgConnection::connect(&dsn)).await {
            let _ = conn.close().await;
            return Ok(port);
        }
        if std::time::Instant::now() >= deadline {
            return Err(Failure::new(
                EXIT_PREREQ,
                format!("临时 PostgreSQL 宿主端口 127.0.0.1:{port} 未在 30 秒内接受连接"),
            ));
        }
        sleep(Duration::from_millis(250)).await;
    }
}

pub(super) async fn start_temp_container(opts: &Options) -> Result<PgTarget> {
    eprintln!("[pg] 启动临时 PostgreSQL 容器（{}）…", opts.image);
    let output = Command::new("docker")
        .args([
            "run",
            "--rm",
            "-d",
            "-p",
            "127.0.0.1::5432",
            "-e",
            "POSTGRES_HOST_AUTH_METHOD=trust",
            "-e",
            "POSTGRES_USER=proofmesh",
            "-e",
            "POSTGRES_DB=proofmesh",
            &opts.image,
        ])
        .output()
        .await
        .map_err(|error| Failure::new(EXIT_PREREQ, format!("无法运行 docker：{error}")))?;
    if !output.status.success() {
        return Err(Failure::new(
            EXIT_PREREQ,
            format!(
                "docker run 失败：{}",
                truncate(String::from_utf8_lossy(&output.stderr).trim(), 600)
            ),
        ));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let Some(container) = stdout
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .map(|line| line.trim().to_string())
    else {
        return Err(Failure::new(EXIT_PREREQ, "docker run 未返回容器 ID"));
    };
    match prepare_temp_container(&container).await {
        Ok(port) => {
            let dsn = format!("postgresql://proofmesh@127.0.0.1:{port}/proofmesh");
            let short: String = container.chars().take(12).collect();
            Ok(PgTarget {
                dsn,
                desc: format!("临时容器 {short}（{}，端口 {port}）", opts.image),
                cleanup: PgCleanup::Docker { container },
            })
        }
        Err(failure) => {
            let _ = docker_rm_force(&container).await;
            Err(failure)
        }
    }
}

pub(super) async fn choose_pg(opts: &Options) -> Result<PgTarget> {
    let env_dsn = opts.dsn.clone().or_else(|| {
        env::var("PROOFMESH_DATABASE_URL")
            .ok()
            .filter(|v| !v.trim().is_empty())
    });
    if opts.docker && env_dsn.is_some() {
        return Err(Failure::new(
            EXIT_PREREQ,
            "--docker 与 --dsn/PROOFMESH_DATABASE_URL 不能同时使用",
        ));
    }
    if opts.docker {
        return start_temp_container(opts).await;
    }
    if let Some(dsn) = env_dsn {
        valid_dsn(&dsn)?;
        return Ok(PgTarget {
            desc: format!("外部 PostgreSQL（{}）", redact_dsn(&dsn)),
            cleanup: PgCleanup::Dsn { dsn: dsn.clone() },
            dsn,
        });
    }
    let docker_ok = docker_works().await;
    if docker_ok && docker_running(&opts.container).await {
        let dsn = "postgresql://proofmesh:proofmesh@127.0.0.1:5432/proofmesh".to_string();
        return Ok(PgTarget {
            desc: format!("复用容器 {}（{}）", opts.container, redact_dsn(&dsn)),
            cleanup: PgCleanup::Dsn { dsn: dsn.clone() },
            dsn,
        });
    }
    if docker_ok {
        return start_temp_container(opts).await;
    }
    Err(Failure::new(
        EXIT_PREREQ,
        format!(
            "找不到可用的 PostgreSQL：设置 --dsn 或 PROOFMESH_DATABASE_URL，启动 docker 容器 {}，或安装 docker 以自动起临时容器。",
            opts.container
        ),
    ))
}

pub(super) async fn schema_exists(dsn: &str, schema: &str) -> std::result::Result<bool, String> {
    let future = async {
        let mut conn = PgConnection::connect(dsn)
            .await
            .map_err(|error| format!("连接 PostgreSQL 失败：{error}"))?;
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_namespace WHERE nspname = $1)")
                .bind(schema)
                .fetch_one(&mut conn)
                .await
                .map_err(|error| format!("查询 schema 失败：{error}"))?;
        let _ = conn.close().await;
        Ok::<bool, String>(exists)
    };
    match timeout(Duration::from_secs(10), future).await {
        Ok(result) => result,
        Err(_) => Err("查询 PostgreSQL schema 超时".to_string()),
    }
}

pub(super) async fn reserve_schema(dsn: &str) -> Result<String> {
    for _ in 0..4 {
        let schema = new_schema_name()?;
        match schema_exists(dsn, &schema).await {
            Ok(false) => return Ok(schema),
            Ok(true) => continue,
            Err(error) => return Err(Failure::new(EXIT_MIGRATE, error)),
        }
    }
    Err(Failure::new(
        EXIT_PREREQ,
        "无法生成一个当前不存在的随机 schema 名",
    ))
}

pub(super) async fn drop_owned_schema(dsn: &str, schema: &str) -> std::result::Result<(), String> {
    if !owned_schema_name_valid(schema) {
        return Err("拒绝清理非本工具生成的 schema".to_string());
    }
    let future = async {
        let mut conn = PgConnection::connect(dsn)
            .await
            .map_err(|error| format!("连接 PostgreSQL 失败：{error}"))?;
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_namespace WHERE nspname = $1)")
                .bind(schema)
                .fetch_one(&mut conn)
                .await
                .map_err(|error| format!("查询 schema 失败：{error}"))?;
        if exists {
            sqlx::query(&format!("DROP SCHEMA \"{schema}\" CASCADE"))
                .execute(&mut conn)
                .await
                .map_err(|error| format!("删除 schema {schema} 失败：{error}"))?;
        }
        let _ = conn.close().await;
        Ok::<(), String>(())
    };
    match timeout(Duration::from_secs(30), future).await {
        Ok(result) => result,
        Err(_) => Err(format!("清理 schema {schema} 超时")),
    }
}
