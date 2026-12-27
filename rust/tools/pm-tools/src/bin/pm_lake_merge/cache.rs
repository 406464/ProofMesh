//! Content-addressed `.olean` incremental cache for `pm-lake-merge`.
//!
//! Security & soundness invariants:
//! - Never caches `Audit.lean` (`is_audit == true`); the kernel audit step
//!   always runs fresh through Lean to verify `frozen_statement` and axioms.
//! - Cache keys bind toolchain, `baseline_manifest_sha256`, `base_lean_path`
//!   digest, module name/path, verified source SHA-256, and the sorted list of
//!   direct dependency `(module_name, olean_sha256)` digests. Any upstream edit
//!   automatically cascades invalidation to downstream modules while untouched
//!   subtrees reuse verified `.olean` artifacts.
//! - Every cache read verifies the stored `.olean` SHA-256 and byte length
//!   before copying atomically into `build_dir`; missing or corrupted entries
//!   fall back cleanly to fresh compilation without failing verification.
//! - `cache_dir` is never mounted into `bwrap`: `pm-lake-merge` restores into
//!   `build_dir` before compilation and stores from `build_dir` after exit 0.

use pm_service::verifier::assembly::multi_file::sha256_hex;
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

const CACHE_FORMAT_VERSION: u32 = 1;
pub const DEFAULT_CACHE_MAX_MB: u64 = 4096;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone)]
pub struct CacheConfig {
    pub dir: PathBuf,
    /// Maximum total bytes retained across `.olean` and `.meta.json` files.
    /// `0` disables automatic LRU pruning.
    pub max_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct CacheKeyInput<'a> {
    pub toolchain: &'a str,
    pub baseline_manifest_sha256: &'a str,
    pub base_lean_path_sha256: &'a str,
    pub module_name: &'a str,
    pub rel_path: &'a str,
    pub source_sha256: &'a str,
    pub dep_olean_sha256s: &'a [(String, String)],
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CacheMeta {
    schema: u32,
    key: String,
    module_name: String,
    olean_sha256: String,
    size_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct OleanCache {
    root: PathBuf,
    max_bytes: u64,
}

impl OleanCache {
    pub fn open(config: CacheConfig) -> Result<Self, String> {
        let v1 = config.dir.join("v1");
        fs::create_dir_all(&v1)
            .map_err(|e| format!("create olean cache dir {}: {e}", v1.display()))?;
        Ok(Self {
            root: config.dir,
            max_bytes: config.max_bytes,
        })
    }

    pub fn open_checked(
        config: CacheConfig,
        project_canon: &Path,
        build_canon: &Path,
    ) -> Result<Self, String> {
        let cache = Self::open(config)?;
        let cache_canon = fs::canonicalize(cache.root())
            .map_err(|e| format!("canonicalize cache_dir {}: {e}", cache.root().display()))?;
        if cache_canon.starts_with(project_canon) || project_canon.starts_with(&cache_canon) {
            return Err(
                "cache_dir must be separate from project_dir so project sources remain strictly read-only"
                    .into(),
            );
        }
        if cache_canon.starts_with(build_canon) || build_canon.starts_with(&cache_canon) {
            return Err(
                "cache_dir must be separate from build_dir so sandboxed builds never access cache_dir"
                    .into(),
            );
        }
        Ok(cache)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn compute_key(input: &CacheKeyInput<'_>) -> String {
        let mut sorted_deps: Vec<(&str, &str)> = input
            .dep_olean_sha256s
            .iter()
            .map(|(name, hash)| (name.as_str(), hash.as_str()))
            .collect();
        sorted_deps.sort_unstable();
        let canonical = serde_json::json!({
            "schema": CACHE_FORMAT_VERSION,
            "toolchain": input.toolchain,
            "baseline_manifest_sha256": input.baseline_manifest_sha256,
            "base_lean_path_sha256": input.base_lean_path_sha256,
            "module_name": input.module_name,
            "rel_path": input.rel_path,
            "source_sha256": input.source_sha256,
            "deps": sorted_deps,
        });
        sha256_hex(canonical.to_string().as_bytes())
    }

    fn entry_paths(&self, key: &str) -> Option<(PathBuf, PathBuf)> {
        if !is_sha256_hex(key) {
            return None;
        }
        let shard = self.root.join("v1").join(&key[..2]);
        Some((
            shard.join(format!("{key}.olean")),
            shard.join(format!("{key}.meta.json")),
        ))
    }

    /// Attempts to restore a verified `.olean` from cache into `dest_olean`.
    /// Returns `Some(olean_sha256)` on a verified hit, or `None` on miss/corruption.
    pub fn restore(&self, key: &str, dest_olean: &Path) -> Option<String> {
        let (olean_path, meta_path) = self.entry_paths(key)?;
        let meta_bytes = fs::read(&meta_path).ok()?;
        let meta: CacheMeta = match serde_json::from_slice(&meta_bytes) {
            Ok(m) => m,
            Err(_) => {
                let _ = fs::remove_file(&meta_path);
                let _ = fs::remove_file(&olean_path);
                return None;
            }
        };
        if meta.schema != CACHE_FORMAT_VERSION
            || meta.key != key
            || meta.size_bytes == 0
            || !is_sha256_hex(&meta.olean_sha256)
        {
            let _ = fs::remove_file(&meta_path);
            let _ = fs::remove_file(&olean_path);
            return None;
        }
        let olean_bytes = match fs::read(&olean_path) {
            Ok(b) => b,
            Err(_) => {
                let _ = fs::remove_file(&meta_path);
                return None;
            }
        };
        if olean_bytes.len() as u64 != meta.size_bytes
            || sha256_hex(&olean_bytes) != meta.olean_sha256
        {
            let _ = fs::remove_file(&meta_path);
            let _ = fs::remove_file(&olean_path);
            return None;
        }
        if atomic_write_bytes(dest_olean, &olean_bytes).is_err() {
            return None;
        }
        touch_mtime(&meta_path);
        touch_mtime(&olean_path);
        Some(meta.olean_sha256)
    }

    /// Computes `olean_sha256` from `built_olean` and stores it atomically in
    /// the cache. Returns the computed `olean_sha256` on success.
    pub fn store(
        &self,
        key: &str,
        module_name: &str,
        built_olean: &Path,
    ) -> Result<String, String> {
        let bytes = fs::read(built_olean)
            .map_err(|e| format!("read built olean {}: {e}", built_olean.display()))?;
        if bytes.is_empty() {
            return Err(format!("built olean {} is empty", built_olean.display()));
        }
        let olean_sha256 = sha256_hex(&bytes);
        let Some((olean_path, meta_path)) = self.entry_paths(key) else {
            return Err(format!("invalid cache key {key:?}"));
        };
        if let Some(parent) = olean_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("create cache shard {}: {e}", parent.display()))?;
        }
        atomic_write_bytes(&olean_path, &bytes)?;
        let meta = CacheMeta {
            schema: CACHE_FORMAT_VERSION,
            key: key.to_owned(),
            module_name: module_name.to_owned(),
            olean_sha256: olean_sha256.clone(),
            size_bytes: bytes.len() as u64,
        };
        let meta_json = serde_json::to_vec(&meta).map_err(|e| e.to_string())?;
        atomic_write_bytes(&meta_path, &meta_json)?;
        Ok(olean_sha256)
    }

    /// Evicts oldest cache entries (by mtime) until total cache size is within
    /// `max_bytes`. Returns the number of evicted entries.
    pub fn prune_to_budget(&self) -> usize {
        if self.max_bytes == 0 {
            return 0;
        }
        let v1 = self.root.join("v1");
        let Ok(shards) = fs::read_dir(&v1) else {
            return 0;
        };
        struct Entry {
            olean: PathBuf,
            meta: PathBuf,
            bytes: u64,
            mtime: SystemTime,
        }
        let mut entries = Vec::new();
        let mut total_bytes: u64 = 0;

        for shard in shards.flatten() {
            let Ok(files) = fs::read_dir(shard.path()) else {
                continue;
            };
            for file in files.flatten() {
                let path = file.path();
                let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if let Some(stem) = name.strip_suffix(".meta.json") {
                    let olean = shard.path().join(format!("{stem}.olean"));
                    let meta_len = file.metadata().map(|m| m.len()).unwrap_or(0);
                    let olean_meta = fs::metadata(&olean).ok();
                    let olean_len = olean_meta.as_ref().map(|m| m.len()).unwrap_or(0);
                    let mtime = file
                        .metadata()
                        .and_then(|m| m.modified())
                        .or_else(|_| {
                            olean_meta
                                .as_ref()
                                .ok_or_else(|| std::io::Error::other("missing"))
                                .and_then(|m| m.modified())
                        })
                        .unwrap_or(SystemTime::UNIX_EPOCH);
                    let pair_bytes = meta_len.saturating_add(olean_len);
                    total_bytes = total_bytes.saturating_add(pair_bytes);
                    entries.push(Entry {
                        olean,
                        meta: path,
                        bytes: pair_bytes,
                        mtime,
                    });
                }
            }
        }

        if total_bytes <= self.max_bytes {
            return 0;
        }
        entries.sort_by_key(|e| e.mtime);
        let mut evicted = 0usize;
        for entry in entries {
            if total_bytes <= self.max_bytes {
                break;
            }
            let _ = fs::remove_file(&entry.meta);
            let _ = fs::remove_file(&entry.olean);
            total_bytes = total_bytes.saturating_sub(entry.bytes);
            evicted += 1;
        }
        evicted
    }
}

fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn atomic_write_bytes(dest: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    }
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(
        ".{}.tmp.{}.{seq}",
        dest.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("artifact"),
        std::process::id()
    );
    let tmp_path = dest.with_file_name(tmp_name);
    let write_res = (|| -> Result<(), String> {
        let mut f = File::create(&tmp_path)
            .map_err(|e| format!("create temp {}: {e}", tmp_path.display()))?;
        f.write_all(bytes)
            .map_err(|e| format!("write temp {}: {e}", tmp_path.display()))?;
        f.flush()
            .map_err(|e| format!("flush temp {}: {e}", tmp_path.display()))?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }
    if let Err(e) = fs::rename(&tmp_path, dest) {
        // On Windows, fs::rename may fail if destination exists concurrently.
        let _ = fs::remove_file(dest);
        if let Err(e2) = fs::rename(&tmp_path, dest) {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!("rename to {}: {e} / {e2}", dest.display()));
        }
    }
    Ok(())
}

fn touch_mtime(path: &Path) {
    if let Ok(file) = OpenOptions::new().write(true).open(path) {
        let _ = file.set_modified(SystemTime::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn sample_key(src_hash: &str, deps: &[(String, String)]) -> String {
        OleanCache::compute_key(&CacheKeyInput {
            toolchain: "leanprover/lean4:v4.36.0",
            baseline_manifest_sha256: &"a".repeat(64),
            base_lean_path_sha256: &"b".repeat(64),
            module_name: "ProofMeshTask.Node_n1",
            rel_path: "ProofMeshTask/Node_n1.lean",
            source_sha256: src_hash,
            dep_olean_sha256s: deps,
        })
    }

    #[test]
    fn key_is_order_independent_for_deps_and_invalidates_on_any_input_change() {
        let deps_a = vec![
            ("ProofMeshTask.Node_n2".into(), "2".repeat(64)),
            ("ProofMeshTask.Shared".into(), "1".repeat(64)),
        ];
        let deps_b = vec![
            ("ProofMeshTask.Shared".into(), "1".repeat(64)),
            ("ProofMeshTask.Node_n2".into(), "2".repeat(64)),
        ];
        let k1 = sample_key(&"c".repeat(64), &deps_a);
        let k2 = sample_key(&"c".repeat(64), &deps_b);
        assert_eq!(k1, k2);

        let k_src = sample_key(&"d".repeat(64), &deps_a);
        assert_ne!(k1, k_src);

        let deps_changed = vec![
            ("ProofMeshTask.Shared".into(), "9".repeat(64)),
            ("ProofMeshTask.Node_n2".into(), "2".repeat(64)),
        ];
        let k_dep = sample_key(&"c".repeat(64), &deps_changed);
        assert_ne!(k1, k_dep);
    }

    #[test]
    fn store_restore_corrupt_recovery_and_lru_prune() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = OleanCache::open(CacheConfig {
            dir: tmp.path().join("cache"),
            max_bytes: 512,
        })
        .unwrap();

        let build = tmp.path().join("build");
        fs::create_dir_all(&build).unwrap();
        let built1 = build.join("m1.olean");
        fs::write(&built1, b"olean-payload-1").unwrap();

        let key1 = sample_key(&"1".repeat(64), &[]);
        let h1 = cache
            .store(&key1, "ProofMeshTask.Node_n1", &built1)
            .unwrap();
        assert_eq!(h1, sha256_hex(b"olean-payload-1"));

        let restored1 = build.join("restored1.olean");
        assert_eq!(
            cache.restore(&key1, &restored1).as_deref(),
            Some(h1.as_str())
        );
        assert_eq!(fs::read(&restored1).unwrap(), b"olean-payload-1");

        // Corrupt cached olean -> restore must reject and clean up without panicking.
        let (cached_olean, _) = cache.entry_paths(&key1).unwrap();
        fs::write(&cached_olean, b"tampered-bytes!").unwrap();
        let restored_bad = build.join("restored_bad.olean");
        assert!(cache.restore(&key1, &restored_bad).is_none());
        assert!(!restored_bad.exists());
        assert!(!cached_olean.exists());

        // LRU pruning keeps newest entries within budget.
        let big = vec![b'x'; 260];
        let mut keys = Vec::new();
        for i in 0..3u8 {
            let k = sample_key(&format!("{i}").repeat(64), &[]);
            let p = build.join(format!("big_{i}.olean"));
            fs::write(&p, &big).unwrap();
            cache.store(&k, &format!("M{i}"), &p).unwrap();
            let (_, meta_path) = cache.entry_paths(&k).unwrap();
            let past = SystemTime::now() - Duration::from_secs(60 * (3 - u64::from(i)));
            let f = OpenOptions::new().write(true).open(&meta_path).unwrap();
            let _ = f.set_modified(past);
            keys.push(k);
        }
        let evicted = cache.prune_to_budget();
        assert!(
            evicted >= 2,
            "expected at least 2 oldest entries evicted, got {evicted}"
        );
        assert!(cache.restore(&keys[0], &build.join("out0.olean")).is_none());
        assert!(cache.restore(&keys[2], &build.join("out2.olean")).is_some());
    }
}
