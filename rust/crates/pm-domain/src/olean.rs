//! Immutable release metadata. Binary data and signed URLs never enter the database.
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub snapshot_id: String,
    pub scope_kind: String,
    pub task_id: Option<String>,
    pub project_id: Option<String>,
    pub merge_version: i32,
    pub toolchain: String,
    pub lake_manifest_sha256: String,
    pub env_fingerprint_sha256: String,
    pub slice: String,
    pub module_count: i32,
    pub total_bytes: i64,
    pub visibility: String,
    #[serde(default = "private_policy")]
    pub access_policy: String,
}

fn private_policy() -> String {
    "planners_only".into()
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Asset {
    pub asset_id: i64,
    pub asset_name: String,
    pub size_bytes: i64,
    pub sha256: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Registration {
    #[serde(flatten)]
    pub snapshot: Snapshot,
    pub github_repo: String,
    pub release_tag: String,
    pub assets: Vec<Asset>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Filter {
    pub task_id: Option<String>,
    pub project_id: Option<String>,
}

pub fn valid_id(value: &str, max: usize) -> bool {
    value.len() <= max
        && value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
}

fn digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

impl Registration {
    pub fn valid(&self) -> bool {
        let s = &self.snapshot;
        let public = s.scope_kind == "base";
        let scope_ok = match s.scope_kind.as_str() {
            "base" => {
                s.slice == "base"
                    && s.task_id.is_none()
                    && s.project_id.is_none()
                    && s.visibility == "public"
                    && s.access_policy == "planners_only"
            }
            "task" => s.task_id.is_some() && s.visibility == "private",
            "project" => s.project_id.is_some() && s.task_id.is_none() && s.visibility == "private",
            _ => false,
        };
        let policy_ok = match s.access_policy.as_str() {
            "planners_only" => true,
            "project_members" => s.project_id.is_some(),
            "active_claimers" => s.task_id.is_some(),
            _ => false,
        };
        if !scope_ok
            || !policy_ok
            || !valid_id(&s.snapshot_id, 128)
            || !s
                .task_id
                .iter()
                .chain(&s.project_id)
                .all(|id| !id.is_empty() && id.len() <= 512 && !id.chars().any(char::is_control))
            || s.merge_version < 0
            || !(1..=100_000).contains(&s.module_count)
            || !(1..=8 * 1024_i64.pow(3)).contains(&s.total_bytes)
            || !matches!(s.slice.as_str(), "base" | "allowlist" | "frozen-ancestors")
            || !digest(&s.lake_manifest_sha256)
            || !digest(&s.env_fingerprint_sha256)
            || s.toolchain.is_empty()
            || s.toolchain.len() > 256
            || !s
                .toolchain
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/:._+-".contains(&b))
            || !valid_id(&self.release_tag, 128)
            || !(2..=64).contains(&self.assets.len())
            || self.github_repo
                != if public {
                    "ProofMesh-org/pmev-packs-pilot"
                } else {
                    "ProofMesh-org/proofmesh-olean-cache"
                }
        {
            return false;
        }
        let mut ids = HashSet::new();
        let mut names = HashSet::new();
        let mut bytes = 0;
        for a in &self.assets {
            if a.asset_id <= 0
                || !ids.insert(a.asset_id)
                || !valid_id(&a.asset_name, 255)
                || !names.insert(a.asset_name.as_str())
                || !digest(&a.sha256)
                || !(1..=180 * 1024 * 1024).contains(&a.size_bytes)
            {
                return false;
            }
            bytes += a.size_bytes;
        }
        // v1 requires one manifest plus the contiguous shards emitted by
        // pm-lake-merge. Registration order is immaterial.
        bytes == s.total_bytes
            && names.contains("olean-manifest.v1.json")
            && (1..self.assets.len())
                .all(|i| names.contains(format!("part-{i:04}.olean.tar.gz").as_str()))
    }
}
