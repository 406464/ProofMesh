use super::http::probe_host_ready;
use super::state::stop_own_child;
use super::util::{
    clear_std_handle_inheritance, host_binary_name, passthrough_env, repo_root, target_debug_dir,
    truncate_tail,
};
use super::{
    truncate, Failure, Options, Result, EXIT_BUILD, EXIT_HOST, EXIT_MIGRATE, HOST_READY_TIMEOUT,
    MIGRATE_TIMEOUT,
};
use std::{
    collections::BTreeMap,
    env, fs,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    net::TcpStream,
    process::{Child, Command},
    time::{sleep, timeout},
};

pub(super) async fn resolve_host(opts: &Options) -> Result<PathBuf> {
    if let Some(path) = &opts.host {
        let host = if path.is_absolute() {
            path.clone()
        } else {
            env::current_dir()
                .map_err(|error| Failure::new(EXIT_BUILD, format!("无法读取当前目录：{error}")))?
                .join(path)
        };
        if !host.is_file() {
            return Err(Failure::new(
                EXIT_BUILD,
                format!("指定的 pm-host 不存在：{}", path.display()),
            ));
        }
        return Ok(host.canonicalize().unwrap_or(host));
    }

    let host = target_debug_dir().join(host_binary_name());
    if host.is_file() {
        return Ok(host);
    }
    if opts.no_build {
        return Err(Failure::new(
            EXIT_BUILD,
            format!("pm-host 不存在（{}），且指定了 --no-build", host.display()),
        ));
    }
    eprintln!(
        "[build] 未找到 {}，执行 cargo build --locked -p pm-host --bin pm-host …",
        host.display()
    );
    let started = std::time::Instant::now();
    let mut build = Command::new("cargo");
    build
        .args([
            "build",
            "--locked",
            "--manifest-path",
            "rust/Cargo.toml",
            "-p",
            "pm-host",
            "--bin",
            "pm-host",
        ])
        .current_dir(repo_root())
        // stdout stays clean for --json; cargo progress is written to stderr.
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .kill_on_drop(true);
    let status = build
        .status()
        .await
        .map_err(|error| Failure::new(EXIT_BUILD, format!("无法运行 cargo：{error}")))?;
    if !status.success() {
        return Err(Failure::new(
            EXIT_BUILD,
            format!("cargo build 失败（{status}）"),
        ));
    }
    let host = target_debug_dir().join(host_binary_name());
    if !host.is_file() {
        return Err(Failure::new(
            EXIT_BUILD,
            format!(
                "构建完成但仍找不到 {}（检查 CARGO_TARGET_DIR）",
                host.display()
            ),
        ));
    }
    eprintln!(
        "[build] 完成，用时 {:.1}s：{}",
        started.elapsed().as_secs_f64(),
        host.display()
    );
    Ok(host)
}

pub(super) fn make_tokens(secret: &str) -> BTreeMap<String, String> {
    let mut tokens = BTreeMap::new();
    for name in ["Host", "Plan", "Author", "Ada", "Worker", "Admin"] {
        tokens.insert(name.to_string(), format!("{name}-{secret}"));
    }
    tokens
}

pub(super) fn host_env(
    dsn: &str,
    schema: &str,
    port: u16,
    tokens: &BTreeMap<String, String>,
) -> Vec<(&'static str, String)> {
    let member_tokens = format!(
        "Plan:{}:planner;Author:{}:planner;Ada:{}:prover;Worker:{}:trusted_verifier;Admin:{}:admin",
        tokens["Plan"], tokens["Author"], tokens["Ada"], tokens["Worker"], tokens["Admin"]
    );
    vec![
        ("PROOFMESH_DATABASE_URL", dsn.to_string()),
        ("PROOFMESH_RUST_PG_SCHEMA", schema.to_string()),
        ("PROOFMESH_RUST_BIND", format!("127.0.0.1:{port}")),
        ("PROOFMESH_CAPABILITIES", "health,projects".to_string()),
        ("PROOFMESH_RUST_BACKGROUND_TASKS", "0".to_string()),
        ("PROOFMESH_RUST_BACKEND", "mock".to_string()),
        (
            "PROOFMESH_RUST_PLANNER_CAN_CREATE_TASKS",
            "true".to_string(),
        ),
        ("PROOFMESH_RUST_HOST_TOKEN", tokens["Host"].clone()),
        ("PROOFMESH_RUST_MEMBER_TOKENS", member_tokens),
        ("RUST_LOG", "warn".to_string()),
    ]
}

pub(super) async fn run_migrate(host: &Path, dsn: &str, schema: &str) -> Result<String> {
    let mut cmd = Command::new(host);
    cmd.arg("--migrate")
        .env_clear()
        .env("PROOFMESH_DATABASE_URL", dsn)
        .env("PROOFMESH_RUST_PG_SCHEMA", schema)
        .kill_on_drop(true);
    passthrough_env(&mut cmd);
    let output = match timeout(MIGRATE_TIMEOUT, cmd.output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(error)) => {
            return Err(Failure::new(
                EXIT_MIGRATE,
                format!("无法运行 pm-host --migrate：{error}"),
            ))
        }
        Err(_) => {
            return Err(Failure::new(
                EXIT_MIGRATE,
                "pm-host --migrate 超过 180 秒未完成",
            ))
        }
    };
    if !output.status.success() {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = format!("{}\n{}", stdout.trim(), stderr.trim());
        return Err(Failure::new(
            EXIT_MIGRATE,
            format!(
                "pm-host --migrate 失败（exit {:?}）：\n{}",
                output.status.code(),
                truncate(detail.trim(), 1500)
            ),
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

/// Spawn pm-host and register the child in `child_slot` immediately after
/// `.spawn()` so a cancellation while waiting for readiness can still stop the
/// process (including `--keep`, where `kill_on_drop` is deliberately disabled).
///
/// Readiness requires: the child is still running, TCP accepts, anonymous
/// `/api/health` answers the ProofMesh 401 contract, and `/api/health` with the
/// per-run Plan token answers 200. The token is never sent to a service that
/// did not first answer like a ProofMesh Host.
#[allow(clippy::too_many_arguments)]
pub(super) async fn start_host(
    host: &Path,
    envs: &[(&str, String)],
    port: u16,
    log_path: &Path,
    keep: bool,
    plan_token: &str,
    child_slot: &mut Option<Child>,
) -> Result<u32> {
    let log = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(log_path)
        .map_err(|error| {
            Failure::new(
                EXIT_HOST,
                format!("无法创建 host 日志 {}：{error}", log_path.display()),
            )
        })?;
    let log_err = log
        .try_clone()
        .map_err(|error| Failure::new(EXIT_HOST, format!("复制 host 日志句柄失败：{error}")))?;
    let mut cmd = Command::new(host);
    cmd.env_clear();
    passthrough_env(&mut cmd);
    for (key, value) in envs {
        cmd.env(key, value);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log_err));
    cmd.kill_on_drop(!keep);
    clear_std_handle_inheritance();
    let child = cmd
        .spawn()
        .map_err(|error| Failure::new(EXIT_HOST, format!("无法启动 pm-host：{error}")))?;
    let pid = child
        .id()
        .ok_or_else(|| Failure::new(EXIT_HOST, "pm-host 启动后没有 pid"))?;
    // Ownership transfers to the caller here; any later return/await point is
    // covered by the outer cleanup path.
    *child_slot = Some(child);

    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let deadline = std::time::Instant::now() + HOST_READY_TIMEOUT;
    loop {
        let exited = match child_slot.as_mut() {
            Some(child) => match child.try_wait() {
                Ok(Some(status)) => Some(Ok(status)),
                Ok(None) => None,
                Err(error) => Some(Err(error.to_string())),
            },
            None => {
                return Err(Failure::new(EXIT_HOST, "pm-host 进程句柄丢失"));
            }
        };
        if let Some(result) = exited {
            let _ = stop_own_child(child_slot).await;
            return Err(match result {
                Ok(status) => Failure::new(
                    EXIT_HOST,
                    format!(
                        "pm-host 提前退出（{status}）。日志尾部：\n{}",
                        truncate_tail(log_path, 40)
                    ),
                ),
                Err(error) => Failure::new(EXIT_HOST, format!("等待 pm-host 失败：{error}")),
            });
        }
        if TcpStream::connect(addr).await.is_ok() && probe_host_ready(port, plan_token).await {
            // Confirm the process we spawned is still the one serving the port.
            match child_slot.as_mut().map(|child| child.try_wait()) {
                Some(Ok(None)) => return Ok(pid),
                Some(Ok(Some(status))) => {
                    let _ = stop_own_child(child_slot).await;
                    return Err(Failure::new(
                        EXIT_HOST,
                        format!(
                            "pm-host 在就绪前退出（{status}）。日志尾部：\n{}",
                            truncate_tail(log_path, 40)
                        ),
                    ));
                }
                Some(Err(error)) => {
                    let _ = stop_own_child(child_slot).await;
                    return Err(Failure::new(
                        EXIT_HOST,
                        format!("等待 pm-host 失败：{error}"),
                    ));
                }
                None => return Err(Failure::new(EXIT_HOST, "pm-host 进程句柄丢失")),
            }
        }
        if std::time::Instant::now() >= deadline {
            let _ = stop_own_child(child_slot).await;
            return Err(Failure::new(
                EXIT_HOST,
                format!(
                    "pm-host 未在 25 秒内就绪（127.0.0.1:{port}，要求匿名 /api/health 401 且本会话令牌 200）。日志尾部：\n{}",
                    truncate_tail(log_path, 40)
                ),
            ));
        }
        sleep(Duration::from_millis(75)).await;
    }
}

pub(super) async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {},
                    _ = term.recv() => {},
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
