//! In-memory SQLite evaluator with strict SQLite authorizer, limits, step budget,
//! wall-clock interrupt deadline, and row/byte caps.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use intersect_domain::{SandboxExerciseArtifact, SandboxLanguage, SandboxRunResult};
use rusqlite::config::DbConfig;
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use rusqlite::limits::Limit;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, InterruptHandle};
use serde::Deserialize;
use serde_json::Value;

use crate::{BoxFuture, Evaluator, ExecError, ExecutionLimits, truncate_str};

#[derive(Debug, Deserialize)]
struct SqlTestSpec {
    #[serde(default)]
    setup: String,
    expected: Vec<Vec<Value>>,
    #[serde(default = "default_true")]
    order_sensitive: bool,
    #[serde(default)]
    query_override: Option<String>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Default)]
pub struct SqlEvaluator;

impl SqlEvaluator {
    pub fn new() -> Self {
        Self
    }
}

impl Evaluator for SqlEvaluator {
    fn language(&self) -> SandboxLanguage {
        SandboxLanguage::Sql
    }

    fn evaluate<'a>(
        &'a self,
        artifact: &'a SandboxExerciseArtifact,
        submitted: &'a str,
        limits: &'a ExecutionLimits,
    ) -> BoxFuture<'a, Result<SandboxRunResult, ExecError>> {
        Box::pin(async move {
            let spec: SqlTestSpec = serde_json::from_str(&artifact.test_code).map_err(|e| {
                ExecError::InvalidTestSpec(format!("invalid SQL test_code JSON: {e}"))
            })?;
            let submitted = submitted.to_owned();
            let limits = limits.clone();

            let (handle_tx, handle_rx) = tokio::sync::oneshot::channel::<InterruptHandle>();
            let timed_out_flag = Arc::new(AtomicBool::new(false));
            let worker_timed_out = Arc::clone(&timed_out_flag);
            let timeout = limits.timeout;

            let worker = tokio::task::spawn_blocking(move || {
                run_sql_blocking(spec, &submitted, &limits, handle_tx, worker_timed_out)
            });

            let interrupt_handle = handle_rx.await.ok();
            match tokio::time::timeout(timeout, worker).await {
                Ok(Ok(res)) => res,
                Ok(Err(join_err)) => Err(ExecError::Isolation(format!(
                    "SQL evaluator task panicked: {join_err}"
                ))),
                Err(_) => {
                    timed_out_flag.store(true, Ordering::SeqCst);
                    if let Some(handle) = interrupt_handle {
                        handle.interrupt();
                    }
                    Ok(SandboxRunResult {
                        passed: false,
                        exit_code: None,
                        timed_out: true,
                        stdout: String::new(),
                        stderr: format!("SQL evaluation timed out after {}ms", timeout.as_millis()),
                        summary: format!(
                            "TIMEOUT: SQL execution exceeded {}ms",
                            timeout.as_millis()
                        ),
                    })
                }
            }
        })
    }
}

fn run_sql_blocking(
    spec: SqlTestSpec,
    submitted: &str,
    limits: &ExecutionLimits,
    handle_tx: tokio::sync::oneshot::Sender<InterruptHandle>,
    timed_out_flag: Arc<AtomicBool>,
) -> Result<SandboxRunResult, ExecError> {
    let conn = Connection::open_in_memory()?;
    let _ = handle_tx.send(conn.get_interrupt_handle());

    harden_connection(&conn, limits, timed_out_flag.clone())?;

    if !spec.setup.trim().is_empty()
        && let Err(err) = conn.execute_batch(&spec.setup)
    {
        return Ok(sql_error_result(
            "setup SQL failed",
            &err,
            &timed_out_flag,
            limits,
        ));
    }

    let query_result = match &spec.query_override {
        Some(verification_query) => {
            if let Err(err) = conn.execute_batch(submitted) {
                return Ok(sql_error_result(
                    "SQL execution failed",
                    &err,
                    &timed_out_flag,
                    limits,
                ));
            }
            execute_and_collect(&conn, verification_query, limits)
        }
        None => execute_submitted_statements(&conn, submitted, limits),
    };

    let actual_rows = match query_result {
        Ok(rows) => rows,
        Err(SqlRunFailure::Sqlite(err)) => {
            return Ok(sql_error_result(
                "SQL query failed",
                &err,
                &timed_out_flag,
                limits,
            ));
        }
        Err(SqlRunFailure::CapExceeded(msg)) => {
            return Ok(SandboxRunResult {
                passed: false,
                exit_code: Some(1),
                timed_out: false,
                stdout: String::new(),
                stderr: msg.clone(),
                summary: format!("FAIL: {msg}"),
            });
        }
    };

    let passed = rows_match(&actual_rows, &spec.expected, spec.order_sensitive);
    let actual_json = truncate_str(
        &serde_json::to_string(&actual_rows).unwrap_or_else(|_| "[]".into()),
        limits.max_output_bytes,
    );
    let expected_json = truncate_str(
        &serde_json::to_string(&spec.expected).unwrap_or_else(|_| "[]".into()),
        limits.max_output_bytes,
    );

    if passed {
        Ok(SandboxRunResult {
            passed: true,
            exit_code: Some(0),
            timed_out: false,
            stdout: format!("rows: {actual_json}"),
            stderr: String::new(),
            summary: format!(
                "PASS: {} row(s) matched expected output.",
                actual_rows.len()
            ),
        })
    } else {
        let diff = format!("expected {expected_json}\nactual   {actual_json}");
        Ok(SandboxRunResult {
            passed: false,
            exit_code: Some(1),
            timed_out: false,
            stdout: format!("rows: {actual_json}"),
            stderr: diff.clone(),
            summary: format!("FAIL: SQL output mismatch.\n{}", truncate_str(&diff, 1024)),
        })
    }
}

fn harden_connection(
    conn: &Connection,
    limits: &ExecutionLimits,
    timed_out_flag: Arc<AtomicBool>,
) -> Result<(), ExecError> {
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false)?;

    conn.set_limit(Limit::SQLITE_LIMIT_ATTACHED, 0)?;
    let max_len = limits.max_sql_value_bytes.clamp(1024, i32::MAX as usize) as i32;
    conn.set_limit(Limit::SQLITE_LIMIT_LENGTH, max_len)?;
    conn.set_limit(Limit::SQLITE_LIMIT_SQL_LENGTH, 65_536)?;
    conn.set_limit(Limit::SQLITE_LIMIT_EXPR_DEPTH, 100)?;
    conn.set_limit(Limit::SQLITE_LIMIT_COMPOUND_SELECT, 50)?;

    // Configure page cap before installing the authorizer (the authorizer denies PRAGMA).
    let max_pages = limits.max_sql_pages.max(16);
    conn.pragma_update(None, "max_page_count", max_pages)?;

    // Strict allow-list authorizer: blocks ATTACH, DETACH, PRAGMA, VACUUM, and virtual tables.
    conn.authorizer(Some(|ctx: AuthContext<'_>| authorize_sql(ctx)));

    let step_budget = limits.max_sql_vm_steps.max(1000);
    let steps = Arc::new(AtomicU64::new(0));
    conn.progress_handler(
        500,
        Some(move || {
            if timed_out_flag.load(Ordering::Relaxed) {
                return true;
            }
            let total = steps.fetch_add(500, Ordering::Relaxed) + 500;
            total > step_budget
        }),
    );
    Ok(())
}

fn authorize_sql(ctx: AuthContext<'_>) -> Authorization {
    match ctx.action {
        AuthAction::Select
        | AuthAction::Read { .. }
        | AuthAction::Insert { .. }
        | AuthAction::Update { .. }
        | AuthAction::Delete { .. }
        | AuthAction::CreateTable { .. }
        | AuthAction::CreateTempTable { .. }
        | AuthAction::CreateIndex { .. }
        | AuthAction::CreateTempIndex { .. }
        | AuthAction::CreateView { .. }
        | AuthAction::CreateTempView { .. }
        | AuthAction::DropTable { .. }
        | AuthAction::DropTempTable { .. }
        | AuthAction::DropIndex { .. }
        | AuthAction::DropTempIndex { .. }
        | AuthAction::DropView { .. }
        | AuthAction::DropTempView { .. }
        | AuthAction::CreateTrigger { .. }
        | AuthAction::CreateTempTrigger { .. }
        | AuthAction::DropTrigger { .. }
        | AuthAction::DropTempTrigger { .. }
        | AuthAction::Transaction { .. }
        | AuthAction::Savepoint { .. }
        | AuthAction::Recursive => Authorization::Allow,
        AuthAction::Function { function_name } => {
            if function_name.eq_ignore_ascii_case("load_extension") {
                Authorization::Deny
            } else {
                Authorization::Allow
            }
        }
        // Explicitly deny Attach, Detach, Pragma, Vacuum, CreateVtable, DropVtable,
        // AlterTable, Reindex, Analyze, Copy, and any unknown operations.
        _ => Authorization::Deny,
    }
}

enum SqlRunFailure {
    Sqlite(rusqlite::Error),
    CapExceeded(String),
}

impl From<rusqlite::Error> for SqlRunFailure {
    fn from(err: rusqlite::Error) -> Self {
        Self::Sqlite(err)
    }
}

fn execute_submitted_statements(
    conn: &Connection,
    submitted: &str,
    limits: &ExecutionLimits,
) -> Result<Vec<Vec<Value>>, SqlRunFailure> {
    let trimmed = submitted.trim();
    if trimmed.is_empty() {
        return Err(SqlRunFailure::CapExceeded("SQL submission is empty".into()));
    }
    // Reject VACUUM before preparation as defense in depth on top of the authorizer.
    if contains_vacuum_keyword(trimmed) {
        return Err(SqlRunFailure::CapExceeded(
            "VACUUM statements are not permitted in the SQL sandbox".into(),
        ));
    }
    let mut rest = trimmed;
    let mut last_rows: Option<Vec<Vec<Value>>> = None;
    while !rest.trim().is_empty() {
        let mut stmt = conn.prepare(rest)?;
        let tail_offset = stmt.column_count();
        let _ = tail_offset;
        // rusqlite::Connection::prepare only compiles the first statement in `rest`; check if
        // there is a remaining tail by splitting at the prepared statement's SQL length.
        let compiled_len = stmt
            .expanded_sql()
            .map(|s| s.len())
            .unwrap_or(rest.len())
            .min(rest.len());
        if stmt.column_count() > 0 {
            last_rows = Some(collect_rows(&mut stmt, limits)?);
        } else {
            stmt.execute([])?;
        }
        // Advance past the statement just compiled (preferring exact semicolon boundary).
        let after = advance_sql_tail(rest, compiled_len);
        if after.len() == rest.len() {
            break;
        }
        rest = after;
    }
    Ok(last_rows.unwrap_or_default())
}

fn execute_and_collect(
    conn: &Connection,
    sql: &str,
    limits: &ExecutionLimits,
) -> Result<Vec<Vec<Value>>, SqlRunFailure> {
    if contains_vacuum_keyword(sql) {
        return Err(SqlRunFailure::CapExceeded(
            "VACUUM statements are not permitted in the SQL sandbox".into(),
        ));
    }
    let mut stmt = conn.prepare(sql)?;
    collect_rows(&mut stmt, limits)
}

fn collect_rows(
    stmt: &mut rusqlite::Statement<'_>,
    limits: &ExecutionLimits,
) -> Result<Vec<Vec<Value>>, SqlRunFailure> {
    let col_count = stmt.column_count();
    let mut rows_out = Vec::new();
    let mut total_bytes = 0usize;
    let mut rows = stmt.query([])?;

    while let Some(row) = rows.next()? {
        if rows_out.len() >= limits.max_sql_rows {
            return Err(SqlRunFailure::CapExceeded(format!(
                "SQL result exceeded max row limit ({})",
                limits.max_sql_rows
            )));
        }
        let mut record = Vec::with_capacity(col_count);
        for idx in 0..col_count {
            let val = match row.get_ref(idx)? {
                ValueRef::Null => Value::Null,
                ValueRef::Integer(i) => {
                    total_bytes += 8;
                    Value::from(i)
                }
                ValueRef::Real(f) => {
                    total_bytes += 8;
                    serde_json::Number::from_f64(f)
                        .map(Value::Number)
                        .unwrap_or(Value::Null)
                }
                ValueRef::Text(bytes) => {
                    total_bytes += bytes.len();
                    Value::String(String::from_utf8_lossy(bytes).into_owned())
                }
                ValueRef::Blob(bytes) => {
                    total_bytes += bytes.len();
                    Value::String(format!("<blob {} bytes>", bytes.len()))
                }
            };
            if total_bytes > limits.max_output_bytes {
                return Err(SqlRunFailure::CapExceeded(format!(
                    "SQL result exceeded max output byte limit ({} bytes)",
                    limits.max_output_bytes
                )));
            }
            record.push(val);
        }
        rows_out.push(record);
    }
    Ok(rows_out)
}

fn sql_error_result(
    prefix: &str,
    err: &rusqlite::Error,
    timed_out_flag: &AtomicBool,
    limits: &ExecutionLimits,
) -> SandboxRunResult {
    let timed_out = timed_out_flag.load(Ordering::Relaxed);
    let detail = truncate_str(&err.to_string(), limits.max_output_bytes);
    let summary = if timed_out {
        format!(
            "TIMEOUT: SQL execution exceeded {}ms",
            limits.timeout.as_millis()
        )
    } else {
        format!("FAIL: {prefix}: {}", truncate_str(&detail, 512))
    };
    SandboxRunResult {
        passed: false,
        exit_code: if timed_out { None } else { Some(1) },
        timed_out,
        stdout: String::new(),
        stderr: detail,
        summary,
    }
}

fn rows_match(actual: &[Vec<Value>], expected: &[Vec<Value>], order_sensitive: bool) -> bool {
    if actual.len() != expected.len() {
        return false;
    }
    if order_sensitive {
        return actual
            .iter()
            .zip(expected.iter())
            .all(|(a, e)| row_eq(a, e));
    }
    let mut a_keys: Vec<String> = actual.iter().map(canonical_row_key).collect();
    let mut e_keys: Vec<String> = expected.iter().map(canonical_row_key).collect();
    a_keys.sort();
    e_keys.sort();
    a_keys == e_keys
}

fn row_eq(a: &[Value], b: &[Value]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b.iter()).all(|(av, bv)| match (av, bv) {
        (Value::Number(an), Value::Number(bn)) => match (an.as_f64(), bn.as_f64()) {
            (Some(af), Some(bf)) => (af - bf).abs() <= 1e-9,
            _ => an == bn,
        },
        _ => av == bv,
    })
}

fn canonical_row_key(row: &Vec<Value>) -> String {
    serde_json::to_string(row).unwrap_or_default()
}

fn contains_vacuum_keyword(sql: &str) -> bool {
    let bytes = sql.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if in_single {
            if b == b'\'' {
                in_single = false;
            }
            i += 1;
            continue;
        }
        if in_double {
            if b == b'"' {
                in_double = false;
            }
            i += 1;
            continue;
        }
        if b == b'\'' {
            in_single = true;
            i += 1;
            continue;
        }
        if b == b'"' {
            in_double = true;
            i += 1;
            continue;
        }
        if b.is_ascii_alphabetic() {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            if sql[start..i].eq_ignore_ascii_case("vacuum") {
                return true;
            }
            continue;
        }
        i += 1;
    }
    false
}

/// Finds the slice following the first SQL statement terminated by a semicolon outside quotes.
fn advance_sql_tail(sql: &str, fallback_offset: usize) -> &str {
    let bytes = sql.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\'' if !in_double => in_single = !in_single,
            b'"' if !in_single => in_double = !in_double,
            b';' if !in_single && !in_double => return &sql[i + 1..],
            _ => {}
        }
        i += 1;
    }
    if fallback_offset >= sql.len() {
        ""
    } else {
        &sql[fallback_offset..]
    }
}
