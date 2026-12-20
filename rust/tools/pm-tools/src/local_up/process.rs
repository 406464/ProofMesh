#[cfg(target_os = "linux")]
use std::fs;
use std::time::Duration;
use tokio::{process::Command, time::sleep};

/// Stable per-process start identity: Linux /proc starttime, Windows process
/// creation FILETIME, or `ps -o lstart=` on other Unixes.
pub(super) async fn process_start_token(pid: u32) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let (_, rest) = stat.rsplit_once(')')?;
        let ticks = rest.split_whitespace().nth(19)?;
        if ticks.chars().all(|c| c.is_ascii_digit()) {
            Some(format!("linux-starttime:{ticks}"))
        } else {
            None
        }
    }
    #[cfg(windows)]
    {
        let script = format!("(Get-Process -Id {pid} -ErrorAction Stop).StartTime.ToFileTimeUtc()");
        let mut cmd = Command::new("powershell");
        cmd.args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .kill_on_drop(true);
        let output = cmd.output().await.ok()?;
        if !output.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if text.is_empty() || !text.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        Some(format!("windows-filetime:{text}"))
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        let mut cmd = Command::new("ps");
        cmd.args(["-o", "lstart=", "-p", &pid.to_string()])
            .kill_on_drop(true);
        let output = cmd.output().await.ok()?;
        if !output.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if text.is_empty() {
            None
        } else {
            Some(format!("ps-lstart:{text}"))
        }
    }
}

pub(super) async fn process_alive(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    {
        // /proc/<pid> also exists for zombies; treat Z/X/x as not running.
        let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
            return false;
        };
        let Some((_, rest)) = stat.rsplit_once(')') else {
            return false;
        };
        !matches!(rest.split_whitespace().next(), Some("Z" | "X" | "x"))
    }
    #[cfg(windows)]
    {
        process_start_token(pid).await.is_some()
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        Command::new("kill")
            .args(["-0", &pid.to_string()])
            .status()
            .await
            .map(|status| status.success())
            .unwrap_or(false)
    }
}

async fn still_same_process(pid: u32, expected: &str) -> bool {
    matches!(process_start_token(pid).await, Some(current) if current == expected)
}

/// Stop only the process whose start identity matches `expected`.
///
/// Returns true when the recorded process is gone (or the PID now belongs to a
/// different process). The identity is checked before the first signal and
/// again immediately before SIGKILL, closing the PID-reuse window.
pub(super) async fn stop_pid(pid: u32, expected: &str) -> bool {
    match process_start_token(pid).await {
        None => return true,
        Some(current) if current != expected => return true,
        Some(_) => {}
    }
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .output()
            .await;
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            if !process_alive(pid).await || !still_same_process(pid, expected).await {
                return true;
            }
            sleep(Duration::from_millis(150)).await;
        }
        !process_alive(pid).await || !still_same_process(pid, expected).await
    }
    #[cfg(unix)]
    {
        let _ = Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .status()
            .await;
        let deadline = std::time::Instant::now() + Duration::from_secs(4);
        while std::time::Instant::now() < deadline {
            if !process_alive(pid).await || !still_same_process(pid, expected).await {
                return true;
            }
            sleep(Duration::from_millis(100)).await;
        }
        // Re-verify immediately before escalating to SIGKILL.
        if still_same_process(pid, expected).await {
            let _ = Command::new("kill")
                .args(["-KILL", &pid.to_string()])
                .status()
                .await;
            sleep(Duration::from_millis(200)).await;
            if !still_same_process(pid, expected).await {
                return true;
            }
            !process_alive(pid).await
        } else {
            true
        }
    }
}
