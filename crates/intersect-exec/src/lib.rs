//! Sandboxed technical exercise evaluators for Rust, Python, SQLite SQL, and math.
//!
//! Each evaluator returns a deterministic [`SandboxRunResult`] with bounded output so
//! `intersect-daemon` can feed real compiler errors, test diffs, or query mismatches
//! into `LiveSocraticTutor` without trusting learner or LLM-authored code.

pub mod isolation;
pub mod math;
pub mod python;
pub mod rust_eval;
pub mod sql;

use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use intersect_domain::{SandboxExerciseArtifact, SandboxLanguage, SandboxRunResult};
use thiserror::Error;

pub use isolation::{
    IsolationBackend, MacSandboxMode, ProcessIsolation, RawProcessOutput, RunSpec,
};
pub use math::MathEvaluator;
pub use python::PythonEvaluator;
pub use rust_eval::RustEvaluator;
pub use sql::SqlEvaluator;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, Error)]
pub enum ExecError {
    #[error("unsupported sandbox language `{0}`")]
    UnsupportedLanguage(SandboxLanguage),
    #[error("invalid sandbox artifact: {0}")]
    InvalidArtifact(String),
    #[error("invalid test specification: {0}")]
    InvalidTestSpec(String),
    #[error("isolation error: {0}")]
    Isolation(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("math evaluation error: {0}")]
    Math(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionLimits {
    pub timeout: Duration,
    pub max_memory_bytes: u64,
    pub max_cpu_seconds: u64,
    pub max_output_bytes: usize,
    pub max_sql_value_bytes: usize,
    pub max_sql_pages: u32,
    pub max_sql_rows: usize,
    pub max_sql_vm_steps: u64,
    pub deny_network: bool,
    pub denied_read_paths: Vec<PathBuf>,
}

impl Default for ExecutionLimits {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(10),
            max_memory_bytes: 256 * 1024 * 1024,
            max_cpu_seconds: 10,
            max_output_bytes: 64 * 1024,
            max_sql_value_bytes: 1024 * 1024,
            max_sql_pages: 256,
            max_sql_rows: 1000,
            max_sql_vm_steps: 200_000,
            deny_network: true,
            denied_read_paths: Vec::new(),
        }
    }
}

pub trait Evaluator: Send + Sync {
    fn language(&self) -> SandboxLanguage;

    fn evaluate<'a>(
        &'a self,
        artifact: &'a SandboxExerciseArtifact,
        submitted: &'a str,
        limits: &'a ExecutionLimits,
    ) -> BoxFuture<'a, Result<SandboxRunResult, ExecError>>;
}

pub struct EvaluatorRegistry {
    evaluators: HashMap<SandboxLanguage, Arc<dyn Evaluator>>,
}

impl EvaluatorRegistry {
    pub fn new() -> Self {
        Self {
            evaluators: HashMap::new(),
        }
    }

    pub fn register(&mut self, evaluator: Arc<dyn Evaluator>) {
        self.evaluators.insert(evaluator.language(), evaluator);
    }

    pub fn default_local() -> Self {
        Self::with_isolation(Arc::new(ProcessIsolation::default()))
    }

    pub fn with_isolation(isolation: Arc<dyn IsolationBackend>) -> Self {
        let mut reg = Self::new();
        reg.register(Arc::new(SqlEvaluator::new()));
        reg.register(Arc::new(MathEvaluator::new()));
        reg.register(Arc::new(PythonEvaluator::new(Arc::clone(&isolation))));
        reg.register(Arc::new(RustEvaluator::new(isolation)));
        reg
    }

    pub async fn evaluate(
        &self,
        artifact: &SandboxExerciseArtifact,
        submitted: &str,
        limits: &ExecutionLimits,
    ) -> Result<SandboxRunResult, ExecError> {
        let evaluator = self
            .evaluators
            .get(&artifact.language)
            .ok_or(ExecError::UnsupportedLanguage(artifact.language))?;
        evaluator.evaluate(artifact, submitted, limits).await
    }
}

impl Default for EvaluatorRegistry {
    fn default() -> Self {
        Self::default_local()
    }
}

pub(crate) fn truncate_utf8(bytes: &[u8], cap: usize) -> (String, bool) {
    if bytes.len() <= cap {
        return (String::from_utf8_lossy(bytes).into_owned(), false);
    }
    let slice = &bytes[..cap];
    let mut text = String::from_utf8_lossy(slice).into_owned();
    text.push_str("\n...[truncated]");
    (text, true)
}

pub(crate) fn truncate_str(text: &str, cap: usize) -> String {
    if text.len() <= cap {
        return text.to_owned();
    }
    let mut end = cap;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = text[..end].to_owned();
    out.push_str("\n...[truncated]");
    out
}
