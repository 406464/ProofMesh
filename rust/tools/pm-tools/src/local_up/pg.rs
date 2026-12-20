use super::state::Resources;
use super::util::{
    new_container_name, new_schema_name, owned_container_name_valid, owned_schema_name_valid,
    redact_dsn,
};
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
    let mut cmd = Command::new("docker");
    cmd.arg("version").kill_on_drop(true);
    matches!(cmd.output().await, Ok(output) if output.status.success())
}

pub(super) async fn docker_running(container: &str) -> bool {
    let mut cmd = Command::new("docker");
    cmd.args(["inspect", "-f", "{{.State.Running}}", container])
        .kill_on_drop(true);
    match cmd.output().await {
        Ok(output) if output.status.success() => {
            String::from_utf8_lossy(&output.stdout).trim() == "true"
        }
        _ => false,
    }
}

/// Remove a throwaway container created by this tool. The name is validated
/// strictly first: state files are untrusted input and must never be able to
/// delete a user's persistent container (for example `pm-pg16`).
pub(super) async fn docker_rm_force(container: &str) -> std::result::Result<(), String> {
    if !owned_container_name_valid(container) {
        return Err(format!(
            "拒绝删除非本工具创建的一次性容器 {container:?}（名字必须匹配 pm-localup-<16..32 位小写十六进制>）"
        ));
    }
    let mut cmd = Command::new("docker");
    cmd.args(["rm", "-f", container]).kill_on_drop(true);
    let output = cmd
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

async fn docker_output(args: &[&str]) -> Option<std::process::Output> {
    let mut cmd = Command::new("docker");
    cmd.args(args).kill_on_drop(true);
    cmd.output().await.ok()
}

pub(super) async fn prepare_temp_container(container: &str) -> Result<u16> {
    let deadline = std::time::Instant::now() + Duration::from_secs(90);
    loop {
        if let Some(output) = docker_output(&[
            "exec",
            container,
            "pg_isready",
            "-h",
            "127.0.0.1",
            "-U",
            "proofmesh",
        ])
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
    let Some(output) = docker_output(&["port", container, "5432/tcp"]).await else {
        return Err(Failure::new(EXIT_PREREQ, "docker port 执行失败"));
    };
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

pub(super) async fn start_temp_container(
    opts: &Options,
    pg_cleanup_slot: &mut Option<PgCleanup>,
) -> Result<PgTarget> {
    let container = new_container_name()?;
    // Register the throwaway container before `docker run` so cancellation during
    // creation/preparation still cleans it up by its owned name.
    *pg_cleanup_slot = Some(PgCleanup::Docker {
        container: container.clone(),
    });
    eprintln!(
        "[pg] 启动临时 PostgreSQL 容器（{}，名字 {container}）…",
        opts.image
    );
    let mut cmd = Command::new("docker");
    cmd.args([
        "run",
        "--rm",
        "-d",
        "--name",
        &container,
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
    .kill_on_drop(true);
    let output = match cmd.output().await {
        Ok(output) => output,
        Err(error) => {
            if docker_rm_force(&container).await.is_ok() {
                *pg_cleanup_slot = None;
            }
            return Err(Failure::new(
                EXIT_PREREQ,
                format!("无法运行 docker：{error}"),
            ));
        }
    };
    if !output.status.success() {
        let stderr = truncate(String::from_utf8_lossy(&output.stderr).trim(), 600);
        if docker_rm_force(&container).await.is_ok() {
            *pg_cleanup_slot = None;
        }
        return Err(Failure::new(
            EXIT_PREREQ,
            format!("docker run 失败：{stderr}"),
        ));
    }
    match prepare_temp_container(&container).await {
        Ok(port) => {
            let dsn = format!("postgresql://proofmesh@127.0.0.1:{port}/proofmesh");
            Ok(PgTarget {
                dsn,
                desc: format!("临时容器 {container}（{}，端口 {port}）", opts.image),
                cleanup: PgCleanup::Docker { container },
            })
        }
        Err(failure) => {
            if docker_rm_force(&container).await.is_ok() {
                *pg_cleanup_slot = None;
            }
            Err(failure)
        }
    }
}

pub(super) async fn choose_pg(
    opts: &Options,
    pg_cleanup_slot: &mut Option<PgCleanup>,
) -> Result<PgTarget> {
    if opts.docker {
        // Explicit --docker always wins over an ambient PROOFMESH_DATABASE_URL;
        // only an explicit --dsn is rejected together with --docker (validate_options).
        return start_temp_container(opts, pg_cleanup_slot).await;
    }
    let env_dsn = opts.dsn.clone().or_else(|| {
        env::var("PROOFMESH_DATABASE_URL")
            .ok()
            .filter(|v| !v.trim().is_empty())
    });
    if let Some(dsn) = env_dsn {
        valid_dsn(&dsn)?;
        let cleanup = PgCleanup::Dsn { dsn: dsn.clone() };
        *pg_cleanup_slot = Some(cleanup.clone());
        return Ok(PgTarget {
            desc: format!("外部 PostgreSQL（{}）", redact_dsn(&dsn)),
            cleanup,
            dsn,
        });
    }
    let docker_ok = docker_works().await;
    if docker_ok && docker_running(&opts.container).await {
        let dsn = "postgresql://proofmesh:proofmesh@127.0.0.1:5432/proofmesh".to_string();
        let cleanup = PgCleanup::Dsn { dsn: dsn.clone() };
        *pg_cleanup_slot = Some(cleanup.clone());
        return Ok(PgTarget {
            desc: format!("复用容器 {}（{}）", opts.container, redact_dsn(&dsn)),
            cleanup,
            dsn,
        });
    }
    if docker_ok {
        return start_temp_container(opts, pg_cleanup_slot).await;
    }
    Err(Failure::new(
        EXIT_PREREQ,
        format!(
            "找不到可用的 PostgreSQL：设置 --dsn 或 PROOFMESH_DATABASE_URL，启动 docker 容器 {}，或安装 docker 以自动起临时容器。",
            opts.container
        ),
    ))
}

/// Atomically create a fresh random schema and mark it as owned by this run.
///
/// The candidate name is recorded in `resources` *before* `CREATE SCHEMA` is
/// awaited: the name has 128 bits of randomness and only this process knows
/// it, so a cancellation between the server creating the schema and this future
/// resuming can still be cleaned up safely. A `42P06` (duplicate_schema) reply
/// means another session owns that name; the loop immediately replaces the
/// recorded candidate with a new random name before awaiting again.
pub(super) async fn reserve_schema(dsn: &str, resources: &mut Resources) -> Result<String> {
    let future = async {
        let mut conn = PgConnection::connect(dsn).await.map_err(|error| {
            Failure::new(EXIT_MIGRATE, format!("连接 PostgreSQL 失败：{error}"))
        })?;
        for _ in 0..8 {
            let schema = new_schema_name()?;
            resources.schema = Some(schema.clone());
            resources.schema_owned = true;
            match sqlx::query(&format!("CREATE SCHEMA \"{schema}\""))
                .execute(&mut conn)
                .await
            {
                Ok(_) => {
                    let _ = conn.close().await;
                    return Ok(schema);
                }
                Err(sqlx::Error::Database(db)) if db.code().as_deref() == Some("42P06") => continue,
                Err(error) => {
                    return Err(Failure::new(
                        EXIT_MIGRATE,
                        format!("创建临时 schema 失败：{error}"),
                    ))
                }
            }
        }
        Err(Failure::new(
            EXIT_MIGRATE,
            "无法生成一个未被占用的随机 schema 名",
        ))
    };
    match timeout(Duration::from_secs(30), future).await {
        Ok(result) => result,
        Err(_) => Err(Failure::new(EXIT_MIGRATE, "创建临时 schema 超时")),
    }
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
