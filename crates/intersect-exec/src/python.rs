//! Sandboxed Python evaluator running learner code against hidden tests inside an
//! ephemeral directory via [`IsolationBackend`].

use std::sync::Arc;

use intersect_domain::{SandboxExerciseArtifact, SandboxLanguage, SandboxRunResult};

use crate::{
    BoxFuture, Evaluator, ExecError, ExecutionLimits, IsolationBackend, RunSpec, truncate_str,
};

/// Runs both `unittest.TestCase` classes and plain `def test_*()` functions using only Python's
/// standard library so exercises execute cleanly offline even without `pytest` installed.
const STDLIB_RUNNER: &str = r#"import inspect, sys, traceback, unittest

sys.path.insert(0, ".")
import test_solution

suite = unittest.defaultTestLoader.loadTestsFromModule(test_solution)
for name, obj in inspect.getmembers(test_solution, inspect.isfunction):
    if name.startswith("test_"):
        suite.addTest(unittest.FunctionTestCase(obj))

if suite.countTestCases() == 0:
    print("no tests discovered in test_solution.py", file=sys.stderr)
    sys.exit(2)

runner = unittest.TextTestRunner(verbosity=2, stream=sys.stdout)
result = runner.run(suite)
sys.exit(0 if result.wasSuccessful() else 1)
"#;

pub struct PythonEvaluator {
    isolation: Arc<dyn IsolationBackend>,
    python_bin: String,
}

impl PythonEvaluator {
    pub fn new(isolation: Arc<dyn IsolationBackend>) -> Self {
        Self {
            isolation,
            python_bin: "python3".into(),
        }
    }

    pub fn with_binary(
        isolation: Arc<dyn IsolationBackend>,
        python_bin: impl Into<String>,
    ) -> Self {
        Self {
            isolation,
            python_bin: python_bin.into(),
        }
    }
}

impl Evaluator for PythonEvaluator {
    fn language(&self) -> SandboxLanguage {
        SandboxLanguage::Python
    }

    fn evaluate<'a>(
        &'a self,
        artifact: &'a SandboxExerciseArtifact,
        submitted: &'a str,
        limits: &'a ExecutionLimits,
    ) -> BoxFuture<'a, Result<SandboxRunResult, ExecError>> {
        Box::pin(async move {
            let dir = tempfile::tempdir()?;
            std::fs::write(dir.path().join("solution.py"), submitted)?;
            std::fs::write(dir.path().join("test_solution.py"), &artifact.test_code)?;
            std::fs::write(dir.path().join("_runner.py"), STDLIB_RUNNER)?;

            let spec = RunSpec {
                program: self.python_bin.clone(),
                args: vec!["-I".into(), "-B".into(), "_runner.py".into()],
                workdir: dir.path().to_path_buf(),
                denied_read_paths: limits.denied_read_paths.clone(),
                stdin: None,
                limits: limits.clone(),
            };

            let out = self.isolation.run(&spec).await?;
            let passed = !out.timed_out && out.exit_code == Some(0);
            let summary = if out.timed_out {
                format!(
                    "TIMEOUT: Python tests exceeded {}ms",
                    limits.timeout.as_millis()
                )
            } else if passed {
                "PASS: Python tests passed.".into()
            } else {
                let detail = if !out.stderr.trim().is_empty() {
                    &out.stderr
                } else {
                    &out.stdout
                };
                format!(
                    "FAIL: Python tests failed.\n{}",
                    truncate_str(detail.trim(), 1024)
                )
            };

            Ok(SandboxRunResult {
                passed,
                exit_code: out.exit_code,
                timed_out: out.timed_out,
                stdout: out.stdout,
                stderr: out.stderr,
                summary,
            })
        })
    }
}
