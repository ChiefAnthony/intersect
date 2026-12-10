//! Per-connection registration of the statically linked `sqlite-vec` extension.

use std::ffi::{CStr, c_char, c_int, c_void};

use rusqlite::Connection;

#[link(name = "sqlite_vec0")]
unsafe extern "C" {
    fn sqlite3_vec_init(
        db: *mut rusqlite::ffi::sqlite3,
        pz_err_msg: *mut *mut c_char,
        p_api: *const c_void,
    ) -> c_int;
}

/// Registers `vec0` and the `vec_*` scalar functions on this connection only.
///
/// The vendored `sqlite-vec` build defines `SQLITE_CORE`, so `p_api` is ignored
/// and every registration goes to the handle passed in `db`.
pub fn register_vec0(conn: &Connection) -> rusqlite::Result<()> {
    let mut err_msg: *mut c_char = std::ptr::null_mut();
    let rc = unsafe { sqlite3_vec_init(conn.handle(), &mut err_msg, std::ptr::null()) };
    if rc == rusqlite::ffi::SQLITE_OK {
        return Ok(());
    }
    let message = if err_msg.is_null() {
        format!("sqlite3_vec_init failed with code {rc}")
    } else {
        let message = unsafe { CStr::from_ptr(err_msg) }
            .to_string_lossy()
            .into_owned();
        unsafe { rusqlite::ffi::sqlite3_free(err_msg.cast()) };
        message
    };
    Err(rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rc),
        Some(message),
    ))
}

/// Serializes an embedding as the little-endian `f32` blob `vec0` expects.
pub fn embedding_to_blob(values: &[f32]) -> Vec<u8> {
    let mut blob = Vec::with_capacity(values.len() * 4);
    for value in values {
        blob.extend_from_slice(&value.to_le_bytes());
    }
    blob
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registers_only_the_given_connection() {
        let registered = Connection::open_in_memory().unwrap();
        register_vec0(&registered).unwrap();
        let version: String = registered
            .query_row("SELECT vec_version()", [], |r| r.get(0))
            .unwrap();
        assert!(version.starts_with('v'), "unexpected vec_version {version}");

        let sibling = Connection::open_in_memory().unwrap();
        assert!(
            sibling
                .query_row("SELECT vec_version()", [], |r| r.get::<_, String>(0))
                .is_err()
        );
        assert!(
            sibling
                .execute_batch("CREATE VIRTUAL TABLE leak USING vec0(x INTEGER PRIMARY KEY)")
                .is_err()
        );
    }
}
