//! Sandboxed single-file Rust evaluator compiling with `rustc --test` offline and executing
//! the resulting test binary inside an ephemeral directory via [`IsolationBackend`].

use std::sync::Arc;

use intersect_domain::{SandboxExerciseArtifact, SandboxLanguage, SandboxRunResult};

use crate::{
    BoxFuture, Evaluator, ExecError, ExecutionLimits, IsolationBackend, RunSpec, truncate_str,
};

pub struct RustEvaluator {
    isolation: Arc<dyn IsolationBackend>,
    rustc_bin: String,
}

impl RustEvaluator {
    pub fn new(isolation: Arc<dyn IsolationBackend>) -> Self {
        Self {
            isolation,
            rustc_bin: "rustc".into(),
        }
    }

    pub fn with_binary(isolation: Arc<dyn IsolationBackend>, rustc_bin: impl Into<String>) -> Self {
        Self {
            isolation,
            rustc_bin: rustc_bin.into(),
        }
    }
}

impl Evaluator for RustEvaluator {
    fn language(&self) -> SandboxLanguage {
        SandboxLanguage::Rust
    }

    fn evaluate<'a>(
        &'a self,
        artifact: &'a SandboxExerciseArtifact,
        submitted: &'a str,
        limits: &'a ExecutionLimits,
    ) -> BoxFuture<'a, Result<SandboxRunResult, ExecError>> {
        Box::pin(async move {
            let dir = tempfile::tempdir()?;
            let src_path = dir.path().join("solution.rs");
            let bin_path = dir.path().join("test_bin");

            let combined = format!("{submitted}\n\n{}\n", artifact.test_code);
            std::fs::write(&src_path, combined)?;

            // Step 1: compile offline via rustc --test.
            let compile_spec = RunSpec {
                program: self.rustc_bin.clone(),
                args: vec![
                    "--edition".into(),
                    "2024".into(),
                    "--test".into(),
                    src_path.display().to_string(),
                    "-o".into(),
                    bin_path.display().to_string(),
                ],
                workdir: dir.path().to_path_buf(),
                denied_read_paths: limits.denied_read_paths.clone(),
                stdin: None,
                limits: limits.clone(),
            };
            let compile_out = self.isolation.run(&compile_spec).await?;
            if compile_out.timed_out {
                return Ok(SandboxRunResult {
                    passed: false,
                    exit_code: None,
                    timed_out: true,
                    stdout: compile_out.stdout,
                    stderr: compile_out.stderr,
                    summary: format!(
                        "TIMEOUT: rustc compilation exceeded {}ms",
                        limits.timeout.as_millis()
                    ),
                });
            }
            if compile_out.exit_code != Some(0) {
                let diag = truncate_str(compile_out.stderr.trim(), 1024);
                return Ok(SandboxRunResult {
                    passed: false,
                    exit_code: compile_out.exit_code,
                    timed_out: false,
                    stdout: compile_out.stdout,
                    stderr: compile_out.stderr,
                    summary: format!("FAIL: Rust compilation failed.\n{diag}"),
                });
            }

            // Step 2: execute the compiled test binary inside the sandbox.
            let run_spec = RunSpec {
                program: bin_path.display().to_string(),
                args: vec!["--nocapture".into()],
                workdir: dir.path().to_path_buf(),
                denied_read_paths: limits.denied_read_paths.clone(),
                stdin: None,
                limits: limits.clone(),
            };
            let run_out = self.isolation.run(&run_spec).await?;
            let passed = !run_out.timed_out && run_out.exit_code == Some(0);
            let summary = if run_out.timed_out {
                format!(
                    "TIMEOUT: Rust tests exceeded {}ms",
                    limits.timeout.as_millis()
                )
            } else if passed {
                "PASS: Rust tests passed.".into()
            } else {
                let detail = if !run_out.stdout.trim().is_empty() {
                    &run_out.stdout
                } else {
                    &run_out.stderr
                };
                format!(
                    "FAIL: Rust tests failed.\n{}",
                    truncate_str(detail.trim(), 1024)
                )
            };

            Ok(SandboxRunResult {
                passed,
                exit_code: run_out.exit_code,
                timed_out: run_out.timed_out,
                stdout: run_out.stdout,
                stderr: run_out.stderr,
                summary,
            })
        })
    }
}
