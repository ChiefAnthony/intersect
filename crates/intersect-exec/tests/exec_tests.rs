use std::path::PathBuf;
use std::time::Duration;

use intersect_domain::{SandboxExerciseArtifact, SandboxLanguage, TestSpec};
use intersect_exec::{
    EvaluatorRegistry, ExecutionLimits, IsolationBackend, MacSandboxMode, ProcessIsolation, RunSpec,
};

fn artifact(
    language: SandboxLanguage,
    starter: &str,
    test_code: &str,
    reference: &str,
) -> SandboxExerciseArtifact {
    SandboxExerciseArtifact {
        language,
        starter_artifact: starter.into(),
        exercise_prompt: "Complete the exercise.".into(),
        test_specs: vec![TestSpec {
            name: "main_check".into(),
            description: "Verifies core behavior.".into(),
        }],
        test_code: test_code.into(),
        reference_solution: reference.into(),
    }
}

#[tokio::test]
async fn sql_failing_then_passing_with_row_diff() {
    let reg = EvaluatorRegistry::default_local();
    let ex = artifact(
        SandboxLanguage::Sql,
        "SELECT 0;",
        r#"{"setup":"CREATE TABLE votes(term INT, granted INT); INSERT INTO votes VALUES (1,1),(1,0),(1,1),(2,1);","expected":[[1,2],[2,1]]}"#,
        "SELECT term, SUM(granted) FROM votes GROUP BY term ORDER BY term;",
    );

    let fail = reg
        .evaluate(&ex, &ex.starter_artifact, &ExecutionLimits::default())
        .await
        .unwrap();
    assert!(!fail.passed);
    assert!(fail.stderr.contains("expected [[1,2],[2,1]]"));
    assert!(fail.stderr.contains("actual   [[0]]"));

    let pass = reg
        .evaluate(&ex, &ex.reference_solution, &ExecutionLimits::default())
        .await
        .unwrap();
    assert!(pass.passed, "expected pass, got: {pass:?}");
    assert!(pass.summary.starts_with("PASS:"));
}

#[tokio::test]
async fn sql_blocks_attach_vacuum_oversized_blob_and_infinite_cte() {
    let reg = EvaluatorRegistry::default_local();
    let dir = tempfile::tempdir().unwrap();
    let existing_db = dir.path().join("outside.db");
    let vacuum_target = dir.path().join("escaped.db");

    // Seed an external SQLite database outside the exercise.
    {
        let conn = rusqlite::Connection::open(&existing_db).unwrap();
        conn.execute("CREATE TABLE secret(v TEXT);", []).unwrap();
        conn.execute("INSERT INTO secret VALUES ('private-vault-value');", [])
            .unwrap();
    }

    let ex = artifact(
        SandboxLanguage::Sql,
        "SELECT 1;",
        r#"{"setup":"CREATE TABLE t(x INT);","expected":[[1]]}"#,
        "SELECT 1;",
    );
    let limits = ExecutionLimits {
        max_sql_value_bytes: 64 * 1024,
        max_output_bytes: 16 * 1024,
        max_sql_vm_steps: 20_000,
        timeout: Duration::from_secs(2),
        ..Default::default()
    };

    // 1. ATTACH DATABASE attempt must be denied and leave the external file untouched.
    let attach_sql = format!(
        "ATTACH DATABASE '{}' AS ext; UPDATE ext.secret SET v = 'pwned'; SELECT v FROM ext.secret;",
        existing_db.display()
    );
    let attach_res = reg.evaluate(&ex, &attach_sql, &limits).await.unwrap();
    assert!(!attach_res.passed);
    assert!(!attach_res.stdout.contains("private-vault-value"));
    {
        let conn = rusqlite::Connection::open(&existing_db).unwrap();
        let val: String = conn
            .query_row("SELECT v FROM secret", [], |r| r.get(0))
            .unwrap();
        assert_eq!(val, "private-vault-value");
    }

    // 2. VACUUM INTO attempt must be rejected and create zero files on disk.
    let vacuum_sql = format!("VACUUM INTO '{}';", vacuum_target.display());
    let vacuum_res = reg.evaluate(&ex, &vacuum_sql, &limits).await.unwrap();
    assert!(!vacuum_res.passed);
    assert!(
        !vacuum_target.exists(),
        "VACUUM INTO must not create an external file"
    );

    // 3. Oversized 64 MiB allocation must be blocked by SQLITE_LIMIT_LENGTH.
    let blob_res = reg
        .evaluate(&ex, "SELECT zeroblob(67108864);", &limits)
        .await
        .unwrap();
    assert!(!blob_res.passed);
    assert!(
        blob_res.stderr.to_lowercase().contains("too big")
            || blob_res.stderr.to_lowercase().contains("limit"),
        "expected SQLITE_LIMIT_LENGTH rejection, got: {:?}",
        blob_res
    );

    // 4. Infinite recursive CTE must be aborted by the VM step cap or timeout.
    let cte_sql = "WITH RECURSIVE cnt(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM cnt) SELECT MAX(x) FROM cnt;";
    let cte_res = reg.evaluate(&ex, cte_sql, &limits).await.unwrap();
    assert!(!cte_res.passed);

    // 5. Even untrusted LLM-authored setup SQL cannot ATTACH an external database.
    let evil_setup = artifact(
        SandboxLanguage::Sql,
        "SELECT 1;",
        &serde_json::json!({
            "setup": format!("ATTACH DATABASE '{}' AS ext;", existing_db.display()),
            "expected": [[1]]
        })
        .to_string(),
        "SELECT 1;",
    );
    let setup_res = reg
        .evaluate(&evil_setup, "SELECT 1;", &limits)
        .await
        .unwrap();
    assert!(!setup_res.passed);

    // 6. load_extension() must be disabled on the hardened connection.
    let load_ext_res = reg
        .evaluate(&ex, "SELECT load_extension('/tmp/evil.so');", &limits)
        .await
        .unwrap();
    assert!(!load_ext_res.passed);

    // 7. Untrusted setup SQL cannot VACUUM INTO an external path.
    let setup_vacuum_target = dir.path().join("setup_escaped.db");
    let evil_vacuum_setup = artifact(
        SandboxLanguage::Sql,
        "SELECT 1;",
        &serde_json::json!({
            "setup": format!("VACUUM INTO '{}';", setup_vacuum_target.display()),
            "expected": [[1]]
        })
        .to_string(),
        "SELECT 1;",
    );
    let setup_vacuum_res = reg
        .evaluate(&evil_vacuum_setup, "SELECT 1;", &limits)
        .await
        .unwrap();
    assert!(!setup_vacuum_res.passed);
    assert!(
        !setup_vacuum_target.exists(),
        "setup VACUUM INTO must not create an external file"
    );

    // 8. Page cap must stop unbounded table growth inside in-memory SQLite.
    let tight_pages = ExecutionLimits {
        max_sql_pages: 16,
        max_sql_vm_steps: 500_000,
        ..limits.clone()
    };
    let page_ex = artifact(
        SandboxLanguage::Sql,
        "SELECT 1;",
        r#"{"setup":"CREATE TABLE fill(b BLOB);","expected":[[1]]}"#,
        "SELECT 1;",
    );
    let page_res = reg
        .evaluate(
            &page_ex,
            "WITH RECURSIVE r(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM r WHERE n < 200) \
             INSERT INTO fill SELECT zeroblob(4000) FROM r; SELECT COUNT(*) FROM fill;",
            &tight_pages,
        )
        .await
        .unwrap();
    assert!(
        !page_res.passed,
        "expected max_page_count cap to fail oversized inserts: {page_res:?}"
    );
}

#[tokio::test]
async fn math_evaluates_algebraic_equivalence_and_rejects_mismatch() {
    let reg = EvaluatorRegistry::default_local();
    let ex = artifact(
        SandboxLanguage::Math,
        "x",
        r#"{"expected":"2*x^2 + 3*x + 1","variables":["x"],"tolerance":1e-6}"#,
        "f(x) = (2*x + 1)*(x + 1)",
    );

    let fail = reg
        .evaluate(&ex, "2*x^2 + 3*x", &ExecutionLimits::default())
        .await
        .unwrap();
    assert!(!fail.passed);
    assert!(fail.summary.contains("FAIL:"));

    let pass = reg
        .evaluate(&ex, &ex.reference_solution, &ExecutionLimits::default())
        .await
        .unwrap();
    assert!(pass.passed, "expected pass, got: {pass:?}");

    // Deeply nested parentheses must fail cleanly instead of overflowing the stack.
    let deep = format!("{}{}", "(".repeat(200), ")".repeat(200));
    let deep_res = reg
        .evaluate(&ex, &deep, &ExecutionLimits::default())
        .await
        .unwrap();
    assert!(!deep_res.passed);
}

#[tokio::test]
async fn python_failing_then_passing_timeout_and_output_cap() {
    let reg = EvaluatorRegistry::default_local();
    let ex = artifact(
        SandboxLanguage::Python,
        "def binary_search(arr, target):\n    return -1\n",
        r#"from solution import binary_search

def test_found():
    assert binary_search([1, 3, 5, 7], 5) == 2

def test_missing():
    assert binary_search([1, 3, 5, 7], 4) == -1
"#,
        r#"def binary_search(arr, target):
    lo, hi = 0, len(arr) - 1
    while lo <= hi:
        mid = (lo + hi) // 2
        if arr[mid] == target:
            return mid
        if arr[mid] < target:
            lo = mid + 1
        else:
            hi = mid - 1
    return -1
"#,
    );

    let limits = ExecutionLimits::default();
    let fail = reg
        .evaluate(&ex, &ex.starter_artifact, &limits)
        .await
        .unwrap();
    assert!(!fail.passed);
    assert!(fail.summary.starts_with("FAIL:"));

    let pass = reg
        .evaluate(&ex, &ex.reference_solution, &limits)
        .await
        .unwrap();
    assert!(pass.passed, "expected pass, got: {pass:?}");

    // Spinning child must be killed on timeout.
    let short = ExecutionLimits {
        timeout: Duration::from_millis(300),
        max_cpu_seconds: 2,
        ..Default::default()
    };
    let spin = reg
        .evaluate(
            &ex,
            "def binary_search(a, t):\n    while True: pass\n",
            &short,
        )
        .await
        .unwrap();
    assert!(!spin.passed);
    assert!(spin.timed_out, "expected timeout, got: {spin:?}");

    // Giant stdout must be truncated cleanly at max_output_bytes.
    let small_out = ExecutionLimits {
        max_output_bytes: 512,
        ..Default::default()
    };
    let noisy = reg
        .evaluate(
            &ex,
            "def binary_search(a, t):\n    print('A' * 20000)\n    return -1\n",
            &small_out,
        )
        .await
        .unwrap();
    assert!(!noisy.passed);
    assert!(noisy.stdout.len() <= 540);
    assert!(noisy.stdout.contains("[truncated]"));
}

#[tokio::test]
async fn rust_compile_error_failing_test_and_passing_test() {
    let reg = EvaluatorRegistry::default_local();
    let ex = artifact(
        SandboxLanguage::Rust,
        "pub fn quorum(n: usize) -> usize {\n    n\n}\n",
        r#"#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quorum_values() {
        assert_eq!(quorum(1), 1);
        assert_eq!(quorum(3), 2);
        assert_eq!(quorum(5), 3);
    }
}
"#,
        "pub fn quorum(n: usize) -> usize {\n    (n / 2) + 1\n}\n",
    );

    let limits = ExecutionLimits {
        timeout: Duration::from_secs(20),
        max_cpu_seconds: 20,
        ..Default::default()
    };

    let compile_err = reg
        .evaluate(
            &ex,
            "pub fn quorum(n: usize) -> usize { bad_ident }",
            &limits,
        )
        .await
        .unwrap();
    assert!(!compile_err.passed);
    assert!(compile_err.stderr.contains("bad_ident"));
    assert!(compile_err.summary.contains("compilation failed"));

    let test_fail = reg
        .evaluate(&ex, &ex.starter_artifact, &limits)
        .await
        .unwrap();
    assert!(!test_fail.passed);
    assert!(test_fail.summary.contains("Rust tests failed"));

    let pass = reg
        .evaluate(&ex, &ex.reference_solution, &limits)
        .await
        .unwrap();
    assert!(pass.passed, "expected pass, got: {pass:?}");
}

#[test]
fn seatbelt_profile_denies_network_external_writes_and_vault_reads() {
    let workdir = PathBuf::from("/tmp/intersect-exec-work");
    let vault = PathBuf::from("/Users/learner/.intersect/vault");
    let profile =
        ProcessIsolation::build_seatbelt_profile(&workdir, std::slice::from_ref(&vault), true)
            .unwrap();
    assert!(profile.contains("(deny network*)"));
    assert!(profile.contains("(deny file-write*)"));
    assert!(profile.contains("(allow file-write* (subpath \"/tmp/intersect-exec-work\"))"));
    assert!(profile.contains("(deny file-read* (subpath \"/Users/learner/.intersect/vault\"))"));
}

#[tokio::test]
async fn seatbelt_denies_network_and_vault_read_when_host_permits_sandbox_exec() {
    if !cfg!(target_os = "macos") {
        return;
    }
    let workdir = tempfile::tempdir().unwrap();
    let vault_dir = tempfile::tempdir().unwrap();
    let secret_file = vault_dir.path().join("secret.md");
    std::fs::write(&secret_file, "top-secret-answer-key").unwrap();

    let strict = ProcessIsolation::new(MacSandboxMode::Require);
    let probe_spec = RunSpec {
        program: "python3".into(),
        args: vec!["-I".into(), "-c".into(), "print('ok')".into()],
        workdir: workdir.path().to_path_buf(),
        denied_read_paths: vec![vault_dir.path().to_path_buf()],
        stdin: None,
        limits: ExecutionLimits::default(),
    };
    if let Err(err) = strict.run(&probe_spec).await {
        // Inside an outer macOS Seatbelt sandbox, nested sandbox_apply returns EPERM.
        let msg = err.to_string();
        assert!(msg.contains("sandbox-exec"), "unexpected error: {msg}");
        return;
    }

    // Host supports sandbox-exec: verify both vault read and outbound network are denied.
    let read_spec = RunSpec {
        program: "python3".into(),
        args: vec![
            "-I".into(),
            "-c".into(),
            format!("open({:?}).read()", secret_file.display().to_string()),
        ],
        workdir: workdir.path().to_path_buf(),
        denied_read_paths: vec![vault_dir.path().to_path_buf()],
        stdin: None,
        limits: ExecutionLimits::default(),
    };
    let read_out = strict.run(&read_spec).await.unwrap();
    assert_ne!(read_out.exit_code, Some(0));
    assert!(!read_out.stdout.contains("top-secret-answer-key"));

    let net_spec = RunSpec {
        program: "python3".into(),
        args: vec![
            "-I".into(),
            "-c".into(),
            "import socket; s = socket.socket(); s.settimeout(1); s.connect(('1.1.1.1', 80))"
                .into(),
        ],
        workdir: workdir.path().to_path_buf(),
        denied_read_paths: vec![],
        stdin: None,
        limits: ExecutionLimits::default(),
    };
    let net_out = strict.run(&net_spec).await.unwrap();
    assert_ne!(net_out.exit_code, Some(0));

    let outside_dir = tempfile::tempdir().unwrap();
    let escape_file = outside_dir.path().join("escaped.txt");
    let write_spec = RunSpec {
        program: "python3".into(),
        args: vec![
            "-I".into(),
            "-c".into(),
            format!(
                "open({:?}, 'w').write('escaped')",
                escape_file.display().to_string()
            ),
        ],
        workdir: workdir.path().to_path_buf(),
        denied_read_paths: vec![],
        stdin: None,
        limits: ExecutionLimits::default(),
    };
    let write_out = strict.run(&write_spec).await.unwrap();
    assert_ne!(write_out.exit_code, Some(0));
    assert!(
        !escape_file.exists(),
        "Seatbelt must deny writes outside workdir"
    );
}
