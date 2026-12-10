use std::str::FromStr;

use intersect_domain::{
    SandboxExerciseArtifact, SandboxLanguage, SandboxRunResult, TestSpec, validate_sandbox_artifact,
};

fn valid_sql_artifact() -> SandboxExerciseArtifact {
    SandboxExerciseArtifact {
        language: SandboxLanguage::Sql,
        starter_artifact: "SELECT 0;".into(),
        exercise_prompt: "Return the count of active sessions.".into(),
        test_specs: vec![TestSpec {
            name: "counts_active".into(),
            description: "Counts rows where active = 1.".into(),
        }],
        test_code: "{\"setup\":\"CREATE TABLE s(active INT); INSERT INTO s VALUES (1),(0),(1);\",\"expected\":[[2]]}".into(),
        reference_solution: "SELECT COUNT(*) FROM s WHERE active = 1;".into(),
    }
}

#[test]
fn sandbox_language_round_trips_and_parses_aliases() {
    for (lang, text) in [
        (SandboxLanguage::Rust, "rust"),
        (SandboxLanguage::Python, "python"),
        (SandboxLanguage::Sql, "sql"),
        (SandboxLanguage::Math, "math"),
    ] {
        assert_eq!(lang.as_str(), text);
        assert_eq!(lang.to_string(), text);
        let json = serde_json::to_string(&lang).unwrap();
        assert_eq!(json, format!("\"{text}\""));
        assert_eq!(
            serde_json::from_str::<SandboxLanguage>(&json).unwrap(),
            lang
        );
        assert_eq!(SandboxLanguage::from_str(text).unwrap(), lang);
    }
    assert_eq!(
        SandboxLanguage::from_str("RS").unwrap(),
        SandboxLanguage::Rust
    );
    assert_eq!(
        SandboxLanguage::from_str("py").unwrap(),
        SandboxLanguage::Python
    );
    assert_eq!(
        SandboxLanguage::from_str("sqlite").unwrap(),
        SandboxLanguage::Sql
    );
    assert!(SandboxLanguage::from_str("haskell").is_err());
}

#[test]
fn sandbox_artifact_and_run_result_round_trip() {
    let artifact = valid_sql_artifact();
    let json = serde_json::to_string(&artifact).unwrap();
    let back: SandboxExerciseArtifact = serde_json::from_str(&json).unwrap();
    assert_eq!(back, artifact);

    let run = SandboxRunResult {
        passed: false,
        exit_code: Some(1),
        timed_out: false,
        stdout: "got [[0]]".into(),
        stderr: "expected [[2]]".into(),
        summary: "FAIL: expected [[2]], got [[0]]".into(),
    };
    let run_json = serde_json::to_string(&run).unwrap();
    let run_back: SandboxRunResult = serde_json::from_str(&run_json).unwrap();
    assert_eq!(run_back, run);

    let timed_out = SandboxRunResult {
        passed: false,
        exit_code: None,
        timed_out: true,
        stdout: String::new(),
        stderr: "timed out".into(),
        summary: "TIMEOUT after 5s".into(),
    };
    let timeout_json = serde_json::to_string(&timed_out).unwrap();
    assert!(!timeout_json.contains("exit_code"));
    assert_eq!(
        serde_json::from_str::<SandboxRunResult>(&timeout_json).unwrap(),
        timed_out
    );
}

#[test]
fn validate_sandbox_artifact_rejects_empty_required_fields() {
    assert!(validate_sandbox_artifact(&valid_sql_artifact()).is_ok());

    let mut bad = valid_sql_artifact();
    bad.starter_artifact = "   ".into();
    assert!(validate_sandbox_artifact(&bad).is_err());

    let mut bad = valid_sql_artifact();
    bad.exercise_prompt = "\n".into();
    assert!(validate_sandbox_artifact(&bad).is_err());

    let mut bad = valid_sql_artifact();
    bad.test_specs.clear();
    assert!(validate_sandbox_artifact(&bad).is_err());

    let mut bad = valid_sql_artifact();
    bad.test_specs[0].name = " ".into();
    assert!(validate_sandbox_artifact(&bad).is_err());

    let mut bad = valid_sql_artifact();
    bad.test_specs[0].description = "".into();
    assert!(validate_sandbox_artifact(&bad).is_err());

    let mut bad = valid_sql_artifact();
    bad.test_code = "".into();
    assert!(validate_sandbox_artifact(&bad).is_err());

    let mut bad = valid_sql_artifact();
    bad.reference_solution = " \t ".into();
    assert!(validate_sandbox_artifact(&bad).is_err());
}
