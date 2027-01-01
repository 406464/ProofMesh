use super::{read, save, sha256_hex, Module};
use flate2::{Compression, GzBuilder};
use serde_json::{json, Value};
use std::path::Path;
use tar::{Builder, Header};

fn encode(build: &Path, modules: &[Module]) -> Result<Vec<u8>, String> {
    let gzip = GzBuilder::new()
        .mtime(0)
        .operating_system(255)
        .write(Vec::new(), Compression::default());
    let mut archive = Builder::new(gzip);
    for m in modules {
        let bytes = read(build, &m.path)?;
        if bytes.len() as u64 != m.size_bytes || sha256_hex(&bytes) != m.olean_sha256 {
            return Err(format!("changed during export: {}", m.path));
        }
        let mut header = Header::new_gnu();
        header.set_mode(0o644);
        header.set_uid(0);
        header.set_gid(0);
        header.set_mtime(0);
        header.set_size(m.size_bytes);
        header.set_entry_type(tar::EntryType::Regular);
        archive
            .append_data(&mut header, &m.path, &bytes[..])
            .map_err(|e| e.to_string())?;
    }
    archive
        .into_inner()
        .and_then(|g| g.finish())
        .map_err(|e| e.to_string())
}

/// Group by raw size first, then enforce the actual compressed cap (including headers).
pub(super) fn write(
    build: &Path,
    dest: &Path,
    mut modules: &mut [Module],
    cap: usize,
) -> Result<Vec<Value>, String> {
    let mut assets = Vec::new();
    while !modules.is_empty() {
        if assets.len() >= 63 {
            return Err("too many shards; narrow the selection".into());
        }
        let mut size = 0;
        let mut count = 0;
        for m in modules.iter() {
            size += m.size_bytes;
            if count > 0 && size > cap as u64 {
                break;
            }
            count += 1;
        }
        let bytes = loop {
            let data = encode(build, &modules[..count])?;
            if data.len() <= cap {
                break data;
            }
            if count == 1 {
                return Err(format!("{} exceeds shard cap", modules[0].path));
            }
            count /= 2;
        };
        let name = format!("part-{:04}.olean.tar.gz", assets.len() + 1);
        save(dest, &name, &bytes)?;
        // Record the final boundary, including retries after gzip/header expansion.
        let (packed, rest) = modules.split_at_mut(count);
        for module in packed {
            module.shard_asset.clone_from(&name);
        }
        assets
            .push(json!({"asset_name":name,"size_bytes":bytes.len(),"sha256":sha256_hex(&bytes)}));
        modules = rest;
    }
    Ok(assets)
}
