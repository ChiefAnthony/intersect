//! Mechanical workspace architecture guards.
//!
//! Enforces crate dependency boundaries, pure-domain I/O isolation, and per-connection
//! `sqlite-vec` isolation from `intersect-exec::SqlEvaluator`.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use intersect_domain::{HASH_EMBEDDING_DIMS, SandboxExerciseArtifact, SandboxLanguage, SourceId};
use intersect_exec::{EvaluatorRegistry, ExecutionLimits};
use intersect_memory::{SqliteIndex, VaultStore};

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

/// Extracts dependency crate names under `[dependencies]` (excluding `[dev-dependencies]` and
/// `[build-dependencies]`) from a Cargo.toml manifest.
fn runtime_dependencies(manifest: &Path) -> BTreeSet<String> {
    let content = fs::read_to_string(manifest).unwrap();
    let mut in_deps = false;
    let mut deps = BTreeSet::new();

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') {
            in_deps = trimmed == "[dependencies]";
            continue;
        }
        if in_deps && let Some((key, _)) = trimmed.split_once('=') {
            deps.insert(key.trim().to_owned());
        }
    }
    deps
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

fn assert_internal_deps(manifest: &Path, allowed_internal: &[&str]) {
    let deps = runtime_dependencies(manifest);
    let allowed: BTreeSet<&str> = allowed_internal.iter().copied().collect();
    for dep in deps.iter().filter(|d| d.starts_with("intersect-")) {
        assert!(
            allowed.contains(dep.as_str()),
            "{} must not depend on `{dep}` at runtime (allowed internal deps: {allowed:?})",
            manifest.display()
        );
    }
}

fn assert_no_forbidden_deps(manifest: &Path, forbidden: &[&str]) {
    let deps = runtime_dependencies(manifest);
    for bad in forbidden {
        assert!(
            !deps.contains(*bad),
            "{} must not depend on `{bad}` at runtime",
            manifest.display()
        );
    }
}

#[test]
fn workspace_crate_dependency_dag_is_enforced() {
    let root = workspace_root();
    let io_crates = ["tokio", "rusqlite", "reqwest", "fs4", "notify"];

    let domain = root.join("crates/intersect-domain/Cargo.toml");
    assert_internal_deps(&domain, &[]);
    assert_no_forbidden_deps(&domain, &io_crates);

    let engine = root.join("crates/intersect-engine/Cargo.toml");
    assert_internal_deps(&engine, &["intersect-domain"]);
    assert_no_forbidden_deps(&engine, &io_crates);

    let protocol = root.join("crates/intersect-protocol/Cargo.toml");
    assert_internal_deps(&protocol, &["intersect-domain"]);
    assert_no_forbidden_deps(&protocol, &io_crates);

    let memory = root.join("crates/intersect-memory/Cargo.toml");
    assert_internal_deps(&memory, &["intersect-domain"]);

    let exec = root.join("crates/intersect-exec/Cargo.toml");
    assert_internal_deps(&exec, &["intersect-domain"]);

    let agents = root.join("crates/intersect-agents/Cargo.toml");
    assert_internal_deps(&agents, &["intersect-domain", "intersect-memory"]);

    let cli = root.join("crates/intersect-cli/Cargo.toml");
    assert_internal_deps(
        &cli,
        &[
            "intersect-agents",
            "intersect-daemon",
            "intersect-domain",
            "intersect-memory",
            "intersect-protocol",
        ],
    );

    let ui = root.join("apps/intersect-ui-rune/Cargo.toml");
    assert_internal_deps(&ui, &["intersect-domain", "intersect-protocol"]);
}

#[test]
fn intersect_domain_contains_no_filesystem_or_network_io() {
    let domain_src = workspace_root().join("crates/intersect-domain/src");
    let mut files = Vec::new();
    collect_rs_files(&domain_src, &mut files);
    for path in files {
        let src = fs::read_to_string(&path).unwrap();
        let prod = src.split("#[cfg(test)]").next().unwrap_or(&src);
        assert!(
            !prod.contains("std::fs") && !prod.contains("std::net"),
            "{} must remain pure (no std::fs or std::net)",
            path.display()
        );
    }
}

#[test]
fn no_crate_uses_sqlite3_auto_extension() {
    let crates_dir = workspace_root().join("crates");
    let mut files = Vec::new();
    for entry in fs::read_dir(&crates_dir).unwrap() {
        let src = entry.unwrap().path().join("src");
        if src.is_dir() {
            collect_rs_files(&src, &mut files);
        }
    }
    for path in files {
        let src = fs::read_to_string(&path).unwrap();
        let prod = src.split("#[cfg(test)]").next().unwrap_or(&src);
        for (idx, line) in prod.lines().enumerate() {
            let code = line.split("//").next().unwrap_or("");
            assert!(
                !code.contains("sqlite3_auto_extension"),
                "{}:{}: global sqlite3_auto_extension is forbidden; register vec0 per connection",
                path.display(),
                idx + 1
            );
        }
    }
}

#[tokio::test]
async fn sqlite_vec_loaded_on_index_is_unreachable_from_sql_evaluator() {
    let tmp = tempfile::tempdir().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    let index = SqliteIndex::open_or_rebuild(&vault).unwrap();

    // Exercise the vector-enabled index connection so vec0 is definitively loaded in-process.
    let probe_source = SourceId::new("src-probe").unwrap();
    let probe_vec = vec![0.0_f32; HASH_EMBEDDING_DIMS];
    let hits = index
        .search_source_chunks_vec(&probe_vec, &[probe_source], 5)
        .unwrap();
    assert!(hits.is_empty());

    let reg = EvaluatorRegistry::default_local();
    let ex = SandboxExerciseArtifact {
        language: SandboxLanguage::Sql,
        exercise_prompt: "probe".into(),
        starter_artifact: "SELECT 1;".into(),
        test_specs: Vec::new(),
        test_code: r#"{"setup":"CREATE TABLE t(x INT);","expected":[[1]]}"#.into(),
        reference_solution: "SELECT 1;".into(),
    };
    let limits = ExecutionLimits {
        timeout: Duration::from_secs(2),
        ..Default::default()
    };

    let vec_ver = reg
        .evaluate(&ex, "SELECT vec_version();", &limits)
        .await
        .unwrap();
    assert!(
        !vec_ver.passed,
        "SqlEvaluator must not expose vec_version() after SqliteIndex loads vec0: {vec_ver:?}"
    );

    let vec_vtab = reg
        .evaluate(
            &ex,
            "CREATE VIRTUAL TABLE leak USING vec0(x INTEGER PRIMARY KEY); SELECT 1;",
            &limits,
        )
        .await
        .unwrap();
    assert!(
        !vec_vtab.passed,
        "SqlEvaluator must not allow creating vec0 virtual tables: {vec_vtab:?}"
    );
}
