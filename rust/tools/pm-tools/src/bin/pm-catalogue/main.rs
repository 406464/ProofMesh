//! Catalogue maintenance. SELECT-only by default. See docs/CATALOGUE_AUDIT.md.
mod db;
mod graph;
mod mirrors;

#[cfg(test)]
mod tests;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{Connection, PgConnection};
use std::collections::{BTreeMap, BTreeSet};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const USAGE: &str = "pm-catalogue [--dry-run | --apply PLAN_SHA256] [--csv]
    [--backfill] [--mirrors] [--archive-hole TASK_ID ...]
Reads PROOFMESH_DATABASE_URL. Default: read-only JSON on stdout.
Review the dry-run digest before applying exactly the same options.
Repeat --archive-hole for each independently reviewed dead end.
Never executes Lean, signs, deletes or credits proofs.";

#[derive(Default, Debug)]
struct Options {
    backfill: bool,
    mirrors: bool,
    archive_holes: BTreeSet<String>,
    apply: Option<String>,
    csv: bool,
}

impl Options {
    fn parse(mut args: impl Iterator<Item = String>) -> Result<Self> {
        let mut options = Self::default();
        let mut mode = false;
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--dry-run" if !mode => mode = true,
                "--apply" if !mode => {
                    let digest = args.next().ok_or("missing plan digest")?;
                    if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
                        return Err("expected dry-run SHA256".into());
                    }
                    options.apply = Some(digest);
                    mode = true;
                }
                "--archive-hole" => {
                    let id = args.next().ok_or("missing hole task ID")?;
                    if !id.starts_with("task_") || !options.archive_holes.insert(id) {
                        return Err("expected one unique task_* ID per --archive-hole".into());
                    }
                }
                "--backfill" => options.backfill = true,
                "--mirrors" => options.mirrors = true,
                "--csv" => options.csv = true,
                _ => return Err(USAGE.into()),
            }
        }
        Ok(options)
    }
}

#[derive(Deserialize, Serialize, Clone, Debug, Default)]
struct Task {
    task_id: String,
    module_name: String,
    status: String,
    parent_task_id: Option<String>,
    pause_reason: Option<String>,
    enabled: bool,
    archived: bool,
    tags: Vec<String>,
    busy: bool,
    nodes: i64,
    open_root: bool,
    verified: i64,
    suspect: bool,
    source_sha256: String,
    // Never export statements, notes, member IDs or proof contents.
    #[serde(skip_serializing)]
    notes: Vec<String>,
}

#[derive(Serialize, Debug, Default)]
struct Entry {
    before: Task,
    category: &'static str,
    parent: Option<String>,
    evidence: &'static str,
    action: &'static str,
    backfill: bool,
    children: usize,
    height: usize,
    planner_review: bool,
}

#[derive(Serialize)]
struct Plan {
    tasks: BTreeMap<String, Entry>,
    // Ordered bottom-up, advisory only. No proof is synthesized from notes.
    planner_queue: Vec<String>,
    research: Vec<mirrors::Record>,
}

impl Plan {
    fn digest(&self) -> Result<String> {
        let bytes = serde_json::to_vec(&("pm-catalogue/v1", self))?;
        Ok(hex::encode(Sha256::digest(bytes)))
    }

    fn csv(&self, digest: &str) -> String {
        use std::fmt::Write;
        fn quoted(s: &str) -> String {
            let prefix = if s.trim_start().starts_with(['=', '+', '-', '@']) {
                "'"
            } else {
                ""
            };
            format!("\"{}{}\"", prefix, s.replace('"', "\"\""))
        }
        let mut out = String::from("kind,id,project_id,category,status,action,parent,evidence,backfill,children,height,planner_review,sha256\n");
        for (id, t) in &self.tasks {
            writeln!(
                out,
                "task,{},,{},{},{},{},{},{},{},{},{},{}",
                quoted(id),
                t.category,
                quoted(&t.before.status),
                t.action,
                quoted(t.parent.as_deref().unwrap_or("")),
                t.evidence,
                t.backfill,
                t.children,
                t.height,
                t.planner_review,
                digest
            )
            .unwrap();
        }
        for w in &self.research {
            writeln!(
                out,
                "{},{},{},{},{},{},,,,,,,{}",
                if w.work_id.is_some() {
                    "work"
                } else {
                    "project"
                },
                quoted(w.work_id.as_deref().unwrap_or("")),
                quoted(&w.project_id),
                w.category,
                quoted(&w.status),
                if w.archive { "hide" } else { "keep" },
                digest
            )
            .unwrap();
        }
        out
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    if matches!(std::env::args().nth(1).as_deref(), Some("-h" | "--help")) {
        println!("{USAGE}");
        return Ok(());
    }
    let options = Options::parse(std::env::args().skip(1))?;
    let url = std::env::var("PROOFMESH_DATABASE_URL")?;
    let mut conn = PgConnection::connect(&url)
        .await
        .map_err(|_| "database connection failed")?;
    let (digest, plan) = db::run(&mut conn, &options).await?;
    if options.csv {
        print!("{}", plan.csv(&digest));
    } else {
        #[derive(Serialize)]
        struct Report {
            applied: bool,
            sha256: String,
            plan: Plan,
        }
        serde_json::to_writer_pretty(
            std::io::stdout().lock(),
            &Report {
                applied: options.apply.is_some(),
                sha256: digest,
                plan,
            },
        )?;
        println!();
    }
    Ok(())
}
