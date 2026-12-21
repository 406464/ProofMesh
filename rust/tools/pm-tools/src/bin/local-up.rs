//! @author 署名：406464 — 大肥鱼 @ DeepSeek Harness
//!
//! `local-up` binary entry point. The implementation and its unit tests live in
//! `pm_tools::local_up`; run `local-up --help` for usage.
use std::process::ExitCode;

#[tokio::main]
async fn main() -> ExitCode {
    pm_tools::local_up::main_entry(std::env::args().skip(1).collect()).await
}
