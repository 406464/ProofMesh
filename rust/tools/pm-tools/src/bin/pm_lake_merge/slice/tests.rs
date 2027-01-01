use super::*;
use crate::cache::CacheConfig;

#[test]
fn only_unambiguous_module_paths() {
    for invalid in ["..", ".A", "A.", "A/B", "C:\\A", "Name..Leaf"] {
        assert!(!plan::valid_name(invalid));
    }
    assert!(plan::valid_name("ProofMeshTask.Node_n7"));
}

#[test]
fn metadata_and_bytes_are_both_required() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = OleanCache::open(CacheConfig {
        dir: tmp.path().to_owned(),
        max_bytes: 1024,
    })
    .unwrap();
    let path = tmp.path().join("Test.olean");
    let key = sha256_hex(b"key");
    fs::write(&path, b"abc").unwrap();
    cache
        .store(&key, "Test", &path, &sha256_hex(b"abc"))
        .unwrap();
    assert_eq!(
        OleanCache::read_export(tmp.path(), &key, "Test").unwrap(),
        b"abc"
    );
    assert!(OleanCache::read_export(tmp.path(), &key, "Other").is_err());
    let cached = tmp
        .path()
        .join("v2")
        .join(&key[..2])
        .join(format!("{key}.olean"));
    fs::write(cached, b"abd").unwrap();
    assert!(OleanCache::read_export(tmp.path(), &key, "Test").is_err());
}

#[test]
fn stable_shards_with_hard_limit() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let mut modules = Vec::new();
    for name in ["A", "B"] {
        let path = format!("{name}.olean");
        let data = name.repeat(2048);
        save(root, &path, data.as_bytes()).unwrap();
        modules.push(Module {
            module_name: name.into(),
            approval_kind: "L1".into(),
            rel_path: path.clone(),
            path,
            shard_asset: String::new(),
            size_bytes: data.len() as u64,
            source_sha256: sha256_hex(b"source"),
            olean_sha256: sha256_hex(data.as_bytes()),
            deps_merkle_sha256: sha256_hex(b"[]"),
            cache_key: sha256_hex(name.as_bytes()),
        });
    }
    let a = pack::write(root, &root.join("first"), &mut modules, 512).unwrap();
    let b = pack::write(root, &root.join("second"), &mut modules, 512).unwrap();
    assert_eq!(a, b);
    assert_eq!(a.len(), 2);
    for (module, shard) in modules.iter().zip(&a) {
        assert_eq!(module.rel_path, module.path);
        assert_eq!(module.shard_asset, shard["asset_name"]);
    }
    let joined = pack::write(root, &root.join("joined"), &mut modules, 4096).unwrap();
    assert_eq!(joined.len(), 1);
    assert!(modules
        .iter()
        .all(|m| m.shard_asset == "part-0001.olean.tar.gz"));
    assert!(pack::write(root, &root.join("bad"), &mut modules, 1).is_err());
    save(root, "A.olean", b"stale").unwrap();
    assert!(pack::write(root, &root.join("other"), &mut modules, 512).is_err());
}
