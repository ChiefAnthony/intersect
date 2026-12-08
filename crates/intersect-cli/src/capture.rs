//! `intersect capture`: a one-line concept dropped into the vault for later study.

use chrono::{DateTime, Duration, Utc};
use intersect_domain::{CaptureItem, CaptureStatus, SourceRef};
use intersect_memory::{SqliteIndex, VaultStore, new_capture_id};

use intersect_daemon::RuntimeError;

/// Splits `path:line` into a [`SourceRef`]. A non-numeric suffix stays part of the path, so
/// `C:\notes.md` and `notes.md` both parse as a path with no line.
pub fn parse_source(raw: &str) -> SourceRef {
    if let Some((path, line)) = raw.rsplit_once(':')
        && !path.is_empty()
        && let Ok(line) = line.parse::<u32>()
    {
        return SourceRef {
            path: path.to_owned(),
            line: Some(line),
        };
    }
    SourceRef {
        path: raw.to_owned(),
        line: None,
    }
}

/// Writes a pending capture to `captures/<id>.md` and the index, and returns it.
// The error type is the shared runtime error; boxing it here would churn every caller.
#[allow(clippy::result_large_err)]
pub fn create_capture(
    vault: &VaultStore,
    index: &mut SqliteIndex,
    concept: &str,
    source: Option<SourceRef>,
    now: DateTime<Utc>,
) -> Result<CaptureItem, RuntimeError> {
    // Ids carry a one-second timestamp, so a repeat within the second takes the next free second.
    let mut id = new_capture_id(concept, now);
    let mut bump = 0;
    while vault.capture_path(&id).exists() {
        bump += 1;
        id = new_capture_id(concept, now + Duration::seconds(bump));
    }
    let item = CaptureItem {
        id,
        concept: concept.trim().to_owned(),
        source,
        captured_at: now,
        status: CaptureStatus::Pending,
    };
    vault.save_capture(&item)?;
    index.upsert_capture(&item)?;
    Ok(item)
}
