use super::http::probe_owned_host;
use super::pg::{docker_rm_force, drop_owned_schema, PgCleanup};
use super::process::{process_start_token, stop_pid};
use super::util::{
    owned_container_name_valid, owned_schema_name_valid, state_owned_schema, write_private_file,
};
use super::{Failure, Options, Result, EXIT_CLEANUP, EXIT_HOST, EXIT_PREREQ};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{net::TcpStream, process::Child, time::timeout};

#[derive(Default)]
pub(super) struct Resources {
    pub(super) pg_cleanup: Option<PgCleanup>,
    pub(super) dsn: Option<String>,
    pub(super) schema: Option<String>,
    pub(super) schema_owned: bool,
    pub(super) run_dir: Option<PathBuf>,
    pub(super) log_path: Option<PathBuf>,
    pub(super) tokens: Option<BTreeMap<String, String>>,
    pub(super) port: u16,
}

pub(super) async fn stop_own_child(child: &mut Option<Child>) -> std::result::Result<(), String> {
    let Some(mut child) = child.take() else {
        return Ok(());
    };
    match child.try_wait() {
        Ok(Some(_)) => return Ok(()),
        Ok(None) => {}
        Err(error) => return Err(format!("查询 host 进程状态失败：{error}")),
    }
    let _ = child.start_kill();
    match timeout(Duration::from_secs(5), child.wait()).await {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(error)) => Err(format!("结束 host 进程失败：{error}")),
        Err(_) => {
            let _ = child.start_kill();
            let _ = timeout(Duration::from_secs(3), child.wait()).await;
            Ok(())
        }
    }
}

pub(super) async fn cleanup_resources(
    resources: &mut Resources,
    child: &mut Option<Child>,
) -> Vec<String> {
    let mut errors = Vec::new();
    if let Err(error) = stop_own_child(child).await {
        errors.push(error);
    }
    if let Some(pg) = resources.pg_cleanup.clone() {
        match pg {
            PgCleanup::Docker { container } => {
                if let Err(error) = docker_rm_force(&container).await {
                    errors.push(error);
                }
            }
            PgCleanup::Dsn { dsn } => {
                if resources.schema_owned {
                    if let Some(schema) = resources.schema.as_deref() {
                        if owned_schema_name_valid(schema) {
                            if let Err(error) = drop_owned_schema(&dsn, schema).await {
                                errors.push(error);
                            }
                        } else {
                            errors.push("拒绝清理非本工具生成的 schema".to_string());
                        }
                    }
                }
            }
        }
    }
    if let Some(dir) = resources.run_dir.take() {
        let _ = fs::remove_dir_all(&dir);
    }
    errors
}

pub(super) async fn write_keep_state(
    opts: &Options,
    summary: &Value,
    resources: &Resources,
    child: Option<&Child>,
) -> Result<PathBuf> {
    let child = child.ok_or_else(|| Failure::new(EXIT_HOST, "host 进程不存在"))?;
    let pid = child
        .id()
        .ok_or_else(|| Failure::new(EXIT_HOST, "host 进程已退出"))?;
    let schema = resources
        .schema
        .clone()
        .ok_or_else(|| Failure::new(EXIT_HOST, "缺少 schema 记录"))?;
    if !resources.schema_owned || !owned_schema_name_valid(&schema) {
        return Err(Failure::new(EXIT_HOST, "schema 记录无效，拒绝写入 state"));
    }
    let pg_cleanup = resources
        .pg_cleanup
        .clone()
        .ok_or_else(|| Failure::new(EXIT_HOST, "缺少清理记录"))?;
    let dsn = resources
        .dsn
        .clone()
        .ok_or_else(|| Failure::new(EXIT_HOST, "缺少 DSN 记录"))?;
    let tokens = resources
        .tokens
        .clone()
        .ok_or_else(|| Failure::new(EXIT_HOST, "缺少令牌记录"))?;
    let run_dir = resources
        .run_dir
        .clone()
        .ok_or_else(|| Failure::new(EXIT_HOST, "缺少状态目录"))?;
    let log_path = resources
        .log_path
        .clone()
        .ok_or_else(|| Failure::new(EXIT_HOST, "缺少日志路径"))?;
    // --cleanup must be able to prove the PID still belongs to this Host; never
    // write a null identity that would make cleanup permanently refuse.
    let start_token = process_start_token(pid).await.ok_or_else(|| {
        Failure::new(
            EXIT_HOST,
            format!("无法读取 host 进程（pid={pid}）的启动身份，拒绝写入 --keep state"),
        )
    })?;
    let base_url = summary
        .get("host")
        .and_then(|host| host.get("base_url"))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| format!("http://127.0.0.1:{}/api/v4/projects", resources.port));
    let created_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    let state = json!({
        "version": 1,
        "created_unix": created_unix,
        "schema": schema,
        "schema_owned": true,
        "dsn": dsn,
        "pg_cleanup": pg_cleanup,
        "tokens": tokens,
        "host": {
            "pid": pid,
            "port": resources.port,
            "base_url": base_url,
            "log": log_path.display().to_string(),
            "binary": summary.get("host_binary").and_then(Value::as_str).unwrap_or(""),
            "start_token": start_token,
        },
        "project_id": opts.project,
        "bench_id": opts.bench,
    });
    let bytes = serde_json::to_vec_pretty(&state)
        .map_err(|error| Failure::new(EXIT_HOST, format!("序列化 state 失败：{error}")))?;
    let state_path = run_dir.join("state.json");
    write_private_file(&state_path, &bytes)?;
    Ok(state_path)
}

pub(super) fn state_host_pid_port(host: &Value) -> Result<(u32, u16)> {
    let pid_raw = host.get("pid").and_then(Value::as_u64).unwrap_or(0);
    let pid = u32::try_from(pid_raw).map_err(|_| {
        Failure::new(
            EXIT_PREREQ,
            format!("状态文件 host.pid 超出 u32 范围：{pid_raw}"),
        )
    })?;
    let port_raw = host.get("port").and_then(Value::as_u64).unwrap_or(0);
    let port = u16::try_from(port_raw).map_err(|_| {
        Failure::new(
            EXIT_PREREQ,
            format!("状态文件 host.port 超出 u16 范围：{port_raw}"),
        )
    })?;
    Ok((pid, port))
}

pub(super) async fn cleanup_state(state_path: &Path, timeout_secs: f64) -> Result<Value> {
    let metadata = fs::symlink_metadata(state_path).map_err(|error| {
        Failure::new(
            EXIT_CLEANUP,
            format!("无法读取状态文件 {}：{error}", state_path.display()),
        )
    })?;
    if !metadata.file_type().is_file() || metadata.file_type().is_symlink() {
        return Err(Failure::new(
            EXIT_PREREQ,
            format!("状态文件不是普通文件：{}", state_path.display()),
        ));
    }
    let raw = fs::read_to_string(state_path).map_err(|error| {
        Failure::new(
            EXIT_CLEANUP,
            format!("无法读取状态文件 {}：{error}", state_path.display()),
        )
    })?;
    let state: Value = serde_json::from_str(&raw)
        .map_err(|error| Failure::new(EXIT_PREREQ, format!("状态文件不是合法 JSON：{error}")))?;
    let schema = state_owned_schema(&state)?.to_string();
    let pg_cleanup: PgCleanup = serde_json::from_value(
        state
            .get("pg_cleanup")
            .cloned()
            .ok_or_else(|| Failure::new(EXIT_PREREQ, "状态文件缺少 pg_cleanup"))?,
    )
    .map_err(|error| Failure::new(EXIT_PREREQ, format!("状态文件 pg_cleanup 无效：{error}")))?;
    if let PgCleanup::Docker { container } = &pg_cleanup {
        if !owned_container_name_valid(container) {
            return Err(Failure::new(
                EXIT_PREREQ,
                format!(
                    "状态文件 pg_cleanup.container 不是本工具创建的一次性容器名（必须匹配 pm-localup-<16..32 位小写十六进制>）：{container:?}；拒绝清理"
                ),
            ));
        }
    }
    let tokens: BTreeMap<String, String> =
        serde_json::from_value(state.get("tokens").cloned().unwrap_or(Value::Null))
            .map_err(|error| Failure::new(EXIT_PREREQ, format!("状态文件 tokens 无效：{error}")))?;
    let host = state.get("host").cloned().unwrap_or(Value::Null);
    let (pid, port) = state_host_pid_port(&host)?;
    let start_token = host
        .get("start_token")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let log_path = host.get("log").and_then(Value::as_str).map(str::to_owned);

    let mut host_killed = false;
    let host_alive_owned = match (port, tokens.get("Plan")) {
        (port, Some(plan)) if port > 0 => probe_owned_host(port, plan, timeout_secs).await,
        _ => false,
    };
    let current_token = if pid > 0 {
        process_start_token(pid).await
    } else {
        None
    };
    let identity_matches = match (&start_token, &current_token) {
        (Some(stored), Some(current)) => stored == current,
        _ => false,
    };
    let port_open = if port > 0 {
        matches!(
            timeout(
                Duration::from_secs(1),
                TcpStream::connect(("127.0.0.1", port))
            )
            .await,
            Ok(Ok(_))
        )
    } else {
        false
    };
    if host_alive_owned {
        if !identity_matches {
            return Err(Failure::new(
                EXIT_CLEANUP,
                format!(
                    "端口 {port} 上的 Host 仍响应本会话令牌，但无法确认 pid={pid} 的启动身份（state.start_token={start_token:?}，当前={current_token:?}），拒绝结束进程；未清理 schema/容器，state 文件保留。"
                ),
            ));
        }
        let Some(expected) = start_token.as_deref().filter(|value| !value.is_empty()) else {
            return Err(Failure::new(
                EXIT_CLEANUP,
                format!("状态文件缺少 host.start_token，无法安全结束 pid={pid}；state 文件保留。"),
            ));
        };
        if stop_pid(pid, expected).await {
            host_killed = true;
        } else {
            return Err(Failure::new(
                EXIT_CLEANUP,
                format!("无法终止已确认归属的 host 进程 pid={pid}；state 文件保留。"),
            ));
        }
    } else if identity_matches {
        // The recorded process still exists with the same start identity, but no
        // owned Host answers on the recorded port: safe to stop our own process.
        let Some(expected) = start_token.as_deref().filter(|value| !value.is_empty()) else {
            return Err(Failure::new(
                EXIT_CLEANUP,
                format!("状态文件缺少 host.start_token，无法安全结束 pid={pid}；state 文件保留。"),
            ));
        };
        if stop_pid(pid, expected).await {
            host_killed = true;
        } else {
            return Err(Failure::new(
                EXIT_CLEANUP,
                format!("无法终止已确认归属的 host 进程 pid={pid}；state 文件保留。"),
            ));
        }
    } else if port_open {
        return Err(Failure::new(
            EXIT_CLEANUP,
            format!(
                "端口 {port} 仍可连接，但既无法用本会话令牌确认 Host 归属，也无法确认 pid={pid} 的启动身份；拒绝清理，state 文件保留。"
            ),
        ));
    }

    let mut errors = Vec::new();
    match pg_cleanup {
        PgCleanup::Docker { container } => {
            if let Err(error) = docker_rm_force(&container).await {
                errors.push(error);
            }
        }
        PgCleanup::Dsn { dsn } => {
            if let Err(error) = drop_owned_schema(&dsn, &schema).await {
                errors.push(error);
            }
        }
    }
    if !errors.is_empty() {
        return Err(Failure::new(
            EXIT_CLEANUP,
            format!(
                "{}；状态文件保留在 {}，修复后可重试 --cleanup。",
                errors.join("；"),
                state_path.display()
            ),
        ));
    }

    let mut state_removed = false;
    match fs::symlink_metadata(state_path) {
        Ok(meta) if meta.file_type().is_file() && !meta.file_type().is_symlink() => {
            if let Err(error) = fs::remove_file(state_path) {
                errors.push(format!("删除状态文件失败：{error}"));
            } else {
                state_removed = true;
            }
        }
        Ok(_) => errors.push("状态文件已不是普通文件，未删除".to_string()),
        Err(_) => {}
    }
    if !errors.is_empty() {
        return Err(Failure::new(EXIT_CLEANUP, errors.join("；")));
    }

    Ok(json!({
        "ok": true,
        "kind": "cleanup",
        "state_file": state_path.display().to_string(),
        "schema": schema,
        "host_killed": host_killed,
        "state_removed": state_removed,
        "log": log_path,
    }))
}
