//! Build the format-1 embedded schema bundle and release manifest directly from
//! `proofmesh/schema/sql/manifest.json` plus auto-discovered `migrations/*.sql`.
use pm_domain::{SchemaMigrationBaseline, SchemaMigrationBundle, SchemaMigrationDefinition};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    error::Error,
    fs, io,
    path::{Path, PathBuf},
};

/// Frozen checksums for all migrations already published through `0047`.
/// New migrations (`version > 47`, e.g. `26122801-my-change.sql`) need only a
/// single `.sql` file under `proofmesh/schema/sql/migrations/` — zero JSON edits.
const FROZEN_PUBLISHED_MIGRATIONS: &[(i32, &str, &str)] = &[
    (
        1,
        "verifier-hot-partial-indexes",
        "6ea1edd503333d8e8599af50e66f702c3c440377dc35ebd5927cc356e2f2c9d1",
    ),
    (
        2,
        "verifier-admission-tiers",
        "aaa7d883203e7eedccb98d3a3177defa535d5532aec86a8a3a3967aeed38467c",
    ),
    (
        3,
        "verifier-admission-challenges",
        "d3196203fb87b9825133d7c4f0b1a434a80b2fe84400778f13df78bd418959d8",
    ),
    (
        4,
        "runtime-settings",
        "a459d6d7cd83eaf5cc2a8d9a4ccb9ba4c7926925f94276d1bd3b129da8206cad",
    ),
    (
        5,
        "exploration-attribution",
        "aeaba6676f2f246a09ffd077d248e82a6f972f30dde34e975385d2bca45b8322",
    ),
    (
        6,
        "bootstrap-data-repair",
        "859c24958220e9e8ef47e95eaf693913b72077e2220ae9064b7e8a656a810e46",
    ),
    (
        7,
        "verifier-hardware",
        "ca87a649fbec7a96259fe1f92a17f478fd6ffc1d2a60bbef2616cdb01191e6d5",
    ),
    (
        8,
        "event-outbox",
        "bf1c26f485b4bfa1a8678858105453a813d65edd292a5ca3562c94202fa0f307",
    ),
    (
        9,
        "event-results",
        "7ac95a015d08e8822a8f64921d1c2d544c067b0274c3c68774cd0c83f6c2afa3",
    ),
    (
        10,
        "patrol-candidates",
        "d7e4784e8fe205bc6b46ea5245bde0ca8b804c97b59b18db212b5fab278ba37d",
    ),
    (
        11,
        "mcp-oauth",
        "696e32cc8bf383e6e8c66fc52e86e872750019016dfbd9c6ba7276c3360ba3b4",
    ),
    (
        12,
        "internal-score-ledger",
        "72b21f34e31109b1931c7a4e2d41ee7db9b12e39dd524d3bd451bc158adf06f8",
    ),
    (
        16,
        "project-workbenches",
        "c5e7f361037d7b339d2914795dbdfa3a9fe4fcc8c29e01d520e5b026464f653c",
    ),
    (
        17,
        "verifier-replay",
        "5d108cf80a012175e346b7bbc43eb3e785fadb3b8b246ff01c14279d7ae8d44e",
    ),
    (
        18,
        "project-visibility",
        "02e6454ee905eefd29aef59ffa9849628acc8952dd89e02cfee94d078050f83a",
    ),
    (
        19,
        "drop-clear-participant-budget-trigger",
        "405be2cc6f94c884266a8597e224889bf1fa57e8abd689792d2e909e445da33b",
    ),
    (
        20,
        "drop-summary-change-triggers",
        "b11e185f20448ce6c0e7b9ef86731142b84b4a8210bc6b669302ba2d617d9788",
    ),
    (
        21,
        "drop-worker-slot-triggers",
        "6b4acf6ecaa156598546ce36060500ff2c63905eac7183362fca3741330543df",
    ),
    (
        22,
        "drop-oauth-tables",
        "c1d52223a612eaa84b51526982145d966ba95c2a2518186ccf5c69c7e288b1d7",
    ),
    (
        23,
        "project-knowledge-entries",
        "fe69ef632308b912b4969b0719f1421c09b7043927b465ee9a0fb82d57b7fa0c",
    ),
    (
        24,
        "project-work-sources",
        "3aa7685fc65b0ba8d9ef423be702240997927903dc0275fa59f404b4ce9192d1",
    ),
    (
        25,
        "simplify-identity-tables",
        "6669266dbe167717efb890eba305cb1e267a39be83652f3d153edaf5f2d10918",
    ),
    (
        26,
        "drop-verifier-tables",
        "84f7661389d39757f8dfdb347515c1a4f09d9a772d13f1c4572acde5a8ff7c93",
    ),
    (
        27,
        "drop-patrol-tables",
        "bcae274517886207f5cc4198dc6e9f0351f3db0749740ede20b25bf41e880076",
    ),
    (
        28,
        "external-verifier-dispatches",
        "82d6def716065c2e069f2b9e6469ae3cac61a095b31cec2719978cd1e850b321",
    ),
    (
        29,
        "retire-gateway-receipt-capture",
        "98d300360c6a0e5175a97695278c5ffda369ad8b4a29e77626f2d3985a3e3c77",
    ),
    (
        30,
        "external-verifier-decomposition-ops",
        "dfb6d0145f21e9ced2e5c09f343b14342de0d4fa9e7d53b9238cbd1212732813",
    ),
    (
        31,
        "project-dispatch-guards",
        "673bd730256666f271c98cf0fc0d2dae2c2a1b3ef751038a222a08113c1fd683",
    ),
    (
        32,
        "node-contributor-changes",
        "cb54589b6ab7d42317a989b443111911340a0df6d0166c472cdddc773c968a6a",
    ),
    (
        33,
        "dispatch-guard-ttl",
        "50a0dc4d6039cce271056d28f443d62a4f16952ed30098ba5316779b784e5488",
    ),
    (
        34,
        "github-device-flows",
        "662c212abbd2a1fcdad56344169c82a5d9882556df897523bd7ecbd9057e7c10",
    ),
    (
        35,
        "task-merge-retries",
        "a0ecc76918ca2738b65f684d00cf9bbe6c68444bdd6887809da4a94742c16f27",
    ),
    (
        36,
        "drop-node-summary-changes",
        "ee0ce97946778dd144d43e11a887a9ef088df0474d1971ac1511e6d049b744f4",
    ),
    (
        37,
        "drop-retired-legacy-tables",
        "cf14bb687514a6c26c15da3606cec689c2acbbb44f1eff1ee654f518a736d105",
    ),
    (
        38,
        "drop-archived-outbox-and-exploration-tables",
        "bbc8c145acb145fc37133fd19e4a4f6adf1b8a3f4c31993b0d8ed4e0b8bdfe7f",
    ),
    (
        39,
        "task-pause-reason",
        "847fcbfbbef26a7332f8c65318de3f6ab72a37aad099789d00dce02626e80622",
    ),
    (
        40,
        "replan-verification-jobs",
        "c1edcef965e0debd1bdf08f5393dbe1a2e233b018a33e5c134114079db8ed51a",
    ),
    (
        41,
        "leased-nodes-index",
        "555b272ece19f45428b336e64cbe12bdb76fecc32d3a3b560b48c4015e4d0eb8",
    ),
    (
        42,
        "claim-parent-indexes",
        "10af622e889a00b5a7f475b92c858e4e7459a6e74d644cbf20773475b66fc7a4",
    ),
    (
        43,
        "leased-owner-index",
        "7ee883c89716d6db5f2c72086c73fd62538658bd2f9c8c5da0417577efb1e74e",
    ),
    (
        44,
        "hot-read-summary-indexes",
        "eb08d020905199db9e9c490d1a68dc3011b69295aee4156f0c324f41e4b79d21",
    ),
    (
        45,
        "task-multi-file-merge",
        "71c95c730289186cde373f78c8b4a6d294a88b7af527b6eb8138385e82cda715",
    ),
    (
        46,
        "lease-reclaim-cooldown",
        "18fd8bbcb0c3d261efd948bdcb5a497c2ad24cfe913a9b921069c5df4786ef7e",
    ),
    (
        47,
        "verifier-lease-extension",
        "e0d42c4de048b369d9ba7bfcf1479d17340251aca8d2f58e5cb296804d897588",
    ),
];

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ManifestHeader {
    pub format: u32,
    pub base_schema: Vec<PathBuf>,
    pub triggers: PathBuf,
    pub migration_table_sql: PathBuf,
    pub migration_table_upgrade_sql: PathBuf,
    pub baseline: SchemaMigrationBaseline,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PublishedManifest {
    pub format: u32,
    pub base_schema: Vec<String>,
    pub triggers: String,
    pub migration_table_sql: String,
    pub migration_table_upgrade_sql: String,
    pub baseline: SchemaMigrationBaseline,
    pub migrations: Vec<PublishedMigrationEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PublishedMigrationEntry {
    pub version: i32,
    pub name: String,
    pub sql: String,
    pub checksum: String,
}

pub struct LoadedSchemaSources {
    pub bundle: SchemaMigrationBundle,
    pub manifest: PublishedManifest,
    pub watched_paths: Vec<PathBuf>,
}

fn is_valid_migration_name(name: &str) -> bool {
    !name.is_empty()
        && name.split('-').all(|segment| {
            !segment.is_empty()
                && segment
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}

fn parse_migration_filename(file_name: &str) -> Result<(i32, String), String> {
    let Some(stem) = file_name.strip_suffix(".sql") else {
        return Err(format!(
            "unexpected non-SQL file in migrations/: {file_name}"
        ));
    };
    let Some((ver_raw, name)) = stem.split_once('-') else {
        return Err(format!(
            "migration filename must be <version>-<kebab-name>.sql: {file_name}"
        ));
    };
    if ver_raw.is_empty() || !ver_raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!(
            "migration version prefix must be ASCII digits: {file_name}"
        ));
    }
    let version: i32 = ver_raw
        .parse()
        .map_err(|e| format!("invalid i32 migration version in {file_name}: {e}"))?;
    if version <= 0 {
        return Err(format!("migration version must be > 0: {file_name}"));
    }
    if !is_valid_migration_name(name) {
        return Err(format!(
            "migration name must be lowercase kebab-case ([a-z0-9-]): {file_name}"
        ));
    }
    Ok((version, name.to_string()))
}

fn compute_checksum(name: &str, sql: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(name.as_bytes());
    digest.update([0]);
    digest.update(sql.as_bytes());
    format!("{:x}", digest.finalize())
}

fn rel_slash(path: &Path) -> Result<String, String> {
    let mut parts = Vec::new();
    for comp in path.components() {
        let s = comp
            .as_os_str()
            .to_str()
            .ok_or_else(|| format!("non-UTF-8 SQL path: {}", path.display()))?;
        parts.push(s);
    }
    Ok(parts.join("/"))
}

/// Load `manifest.json` plus all `migrations/*.sql` under `root`.
/// When `enforce_frozen_history` is true, verifies that published migrations
/// `1..=47` remain present and byte-identical.
pub fn load_from_dir(
    root: &Path,
    enforce_frozen_history: bool,
) -> Result<LoadedSchemaSources, Box<dyn Error>> {
    let manifest_path = root.join("manifest.json");
    let header: ManifestHeader = serde_json::from_slice(&fs::read(&manifest_path)?)?;
    if header.format != 1 {
        return Err(format!("unsupported SQL manifest format {}", header.format).into());
    }

    let mut watched_paths = vec![manifest_path, root.join("migrations")];
    let mut read_sql = |rel: &Path| -> io::Result<String> {
        let full = root.join(rel);
        let text = fs::read_to_string(&full)
            .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", full.display())))?;
        watched_paths.push(full);
        Ok(text)
    };

    let mut base_schema = String::new();
    let mut base_schema_paths = Vec::with_capacity(header.base_schema.len());
    for file in &header.base_schema {
        base_schema.push_str(&read_sql(file)?);
        base_schema_paths.push(rel_slash(file)?);
    }
    let triggers = read_sql(&header.triggers)?;
    let migration_table_sql = read_sql(&header.migration_table_sql)?;
    let migration_table_upgrade_sql = read_sql(&header.migration_table_upgrade_sql)?;

    let migrations_dir = root.join("migrations");
    let mut discovered: BTreeMap<i32, (String, String, PathBuf)> = BTreeMap::new();
    for entry in fs::read_dir(&migrations_dir)
        .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", migrations_dir.display())))?
    {
        let entry = entry?;
        let path = entry.path();
        if !entry.file_type()?.is_file() {
            return Err(format!(
                "unexpected non-file entry in migrations/: {}",
                path.display()
            )
            .into());
        }
        let file_name = entry
            .file_name()
            .into_string()
            .map_err(|_| format!("non-UTF-8 migration filename: {}", path.display()))?;
        let (version, name) = parse_migration_filename(&file_name)?;
        if let Some((_, existing_file, _)) =
            discovered.insert(version, (name, file_name.clone(), path))
        {
            return Err(format!(
                "duplicate migration version {version}: {existing_file} and {file_name}"
            )
            .into());
        }
    }

    let mut previous = header.baseline.version;
    let mut definitions = Vec::with_capacity(discovered.len());
    let mut published_entries = Vec::with_capacity(discovered.len());
    for (version, (name, file_name, full_path)) in discovered {
        if version <= previous {
            return Err(format!("migration {version} follows {previous}").into());
        }
        previous = version;
        let sql = fs::read_to_string(&full_path)
            .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", full_path.display())))?;
        watched_paths.push(full_path);
        let checksum = compute_checksum(&name, &sql);
        published_entries.push(PublishedMigrationEntry {
            version,
            name: name.clone(),
            sql: format!("migrations/{file_name}"),
            checksum: checksum.clone(),
        });
        definitions.push(SchemaMigrationDefinition {
            version,
            name,
            sql,
            checksum,
        });
    }

    if enforce_frozen_history {
        verify_frozen_history(&definitions)?;
    }

    let manifest = PublishedManifest {
        format: header.format,
        base_schema: base_schema_paths,
        triggers: rel_slash(&header.triggers)?,
        migration_table_sql: rel_slash(&header.migration_table_sql)?,
        migration_table_upgrade_sql: rel_slash(&header.migration_table_upgrade_sql)?,
        baseline: header.baseline.clone(),
        migrations: published_entries,
    };
    let bundle = SchemaMigrationBundle {
        format: header.format,
        base_schema,
        triggers,
        migration_table_sql,
        migration_table_upgrade_sql,
        baseline: header.baseline,
        migrations: definitions,
    };
    Ok(LoadedSchemaSources {
        bundle,
        manifest,
        watched_paths,
    })
}

fn verify_frozen_history(migrations: &[SchemaMigrationDefinition]) -> Result<(), String> {
    let by_version: BTreeMap<i32, &SchemaMigrationDefinition> =
        migrations.iter().map(|m| (m.version, m)).collect();
    let max_frozen = FROZEN_PUBLISHED_MIGRATIONS
        .last()
        .map(|(v, _, _)| *v)
        .unwrap_or(0);
    for &(version, expected_name, expected_checksum) in FROZEN_PUBLISHED_MIGRATIONS {
        let Some(actual) = by_version.get(&version) else {
            return Err(format!(
                "published migration {version} ({expected_name}) is missing"
            ));
        };
        if actual.name != expected_name || actual.checksum != expected_checksum {
            return Err(format!(
                "published migration {version} ({expected_name}) was modified: expected checksum {expected_checksum}, got {} (name={})",
                actual.checksum, actual.name
            ));
        }
    }
    for m in migrations {
        if m.version <= max_frozen
            && !FROZEN_PUBLISHED_MIGRATIONS
                .iter()
                .any(|(v, _, _)| *v == m.version)
        {
            return Err(format!(
                "unexpected historical migration version {} <= {max_frozen}; new migrations must use versions > {max_frozen} (e.g. YYMMDDNN)",
                m.version
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_fixture(root: &Path) {
        fs::create_dir_all(root.join("migrations")).unwrap();
        fs::write(root.join("base.sql"), "CREATE TABLE t(id INT);\n").unwrap();
        fs::write(root.join("triggers.sql"), "-- triggers\n").unwrap();
        fs::write(root.join("mig_table.sql"), "-- mig_table\n").unwrap();
        fs::write(root.join("mig_upgrade.sql"), "-- mig_upgrade\n").unwrap();
        fs::write(
            root.join("manifest.json"),
            r#"{
  "format": 1,
  "base_schema": ["base.sql"],
  "triggers": "triggers.sql",
  "migration_table_sql": "mig_table.sql",
  "migration_table_upgrade_sql": "mig_upgrade.sql",
  "baseline": { "version": 0, "name": "base-ddl", "checksum": "" }
}"#,
        )
        .unwrap();
    }

    #[test]
    fn discovers_sorted_gap_and_timestamp_versions() {
        let dir = std::env::temp_dir().join(format!(
            "pm-schema-bundle-test-{}-{}",
            std::process::id(),
            1
        ));
        let _ = fs::remove_dir_all(&dir);
        write_fixture(&dir);
        fs::write(
            dir.join("migrations/26122801-task-tree-pages.sql"),
            "SELECT 2;\n",
        )
        .unwrap();
        fs::write(dir.join("migrations/0048-model-tiers.sql"), "SELECT 1;\n").unwrap();

        let loaded = load_from_dir(&dir, false).unwrap();
        let versions: Vec<i32> = loaded.bundle.migrations.iter().map(|m| m.version).collect();
        assert_eq!(versions, vec![48, 26122801]);
        assert_eq!(
            loaded.manifest.migrations[0].sql,
            "migrations/0048-model-tiers.sql"
        );
        assert_eq!(
            loaded.manifest.migrations[1].sql,
            "migrations/26122801-task-tree-pages.sql"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_duplicate_versions_and_malformed_filenames() {
        let dir = std::env::temp_dir().join(format!(
            "pm-schema-bundle-test-{}-{}",
            std::process::id(),
            2
        ));
        let _ = fs::remove_dir_all(&dir);
        write_fixture(&dir);
        fs::write(dir.join("migrations/0048-alpha.sql"), "SELECT 1;\n").unwrap();
        fs::write(dir.join("migrations/48-beta.sql"), "SELECT 2;\n").unwrap();
        let err = load_from_dir(&dir, false).err().unwrap().to_string();
        assert!(err.contains("duplicate migration version 48"), "{err}");

        fs::remove_file(dir.join("migrations/48-beta.sql")).unwrap();
        fs::write(dir.join("migrations/README.txt"), "bad").unwrap();
        let err = load_from_dir(&dir, false).err().unwrap().to_string();
        assert!(err.contains("non-SQL file"), "{err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn repo_sql_tree_matches_frozen_published_history() {
        let repo_sql = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../proofmesh/schema/sql");
        let loaded = load_from_dir(&repo_sql, true).unwrap();
        assert!(loaded.bundle.migrations.len() >= FROZEN_PUBLISHED_MIGRATIONS.len());
    }
}
