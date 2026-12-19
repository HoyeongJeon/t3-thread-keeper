//! Reads T3's own database (read-only) to tell whether the thread a session
//! belongs to was deleted or archived. Anything unexpected means "don't know",
//! and "don't know" never ends a session.

use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, OptionalExtension};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThreadStatus {
    Live(String),
    Closed,
    Unknown(String),
}

/// `T3RC_T3_DB` if set, else `<home>/.t3/userdata/statev2.sqlite`.
pub fn default_db_path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("T3RC_T3_DB").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(p));
    }
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let home = std::env::var_os(var).filter(|v| !v.is_empty())?;
    Some(PathBuf::from(home).join(".t3").join("userdata").join("statev2.sqlite"))
}

/// `seen_thread` is the thread id found on an earlier call: once a thread has
/// been seen, its row disappearing also counts as closed.
pub fn thread_status(db: &Path, session: &str, seen_thread: Option<&str>) -> ThreadStatus {
    if !db.is_file() {
        return ThreadStatus::Unknown(format!("no T3 database at {}", db.display()));
    }
    let conn = match Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX) {
        Ok(c) => c,
        Err(e) => return ThreadStatus::Unknown(format!("cannot open T3 database: {e}")),
    };
    let _ = conn.busy_timeout(Duration::from_secs(2));
    let thread: Result<Option<String>, _> = conn
        .query_row(
            // Only the session's own row: a fork or handoff row may mention
            // the session id too. CASE keeps one malformed row from failing
            // the whole query.
            "SELECT thread_id FROM orchestration_v2_projection_provider_threads
             WHERE CASE WHEN json_valid(payload_json) THEN json_extract(payload_json, '$.nativeThreadRef.nativeId') END = ?1
             LIMIT 1",
            [session],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()
        .map(Option::flatten);
    let thread = match thread {
        Ok(t) => t,
        Err(e) => return ThreadStatus::Unknown(format!("T3 database not as expected: {e}")),
    };
    let thread = match (thread, seen_thread) {
        (Some(t), _) => t,
        (None, Some(seen)) => seen.to_string(),
        (None, None) => return ThreadStatus::Unknown("session not found in T3 database".into()),
    };
    let row: Result<Option<(Option<String>, Option<String>)>, _> = conn
        .query_row(
            "SELECT archived_at, deleted_at FROM orchestration_v2_projection_threads WHERE thread_id = ?1",
            [&thread],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional();
    match row {
        Err(e) => ThreadStatus::Unknown(format!("T3 database not as expected: {e}")),
        Ok(Some((None, None))) => ThreadStatus::Live(thread),
        Ok(Some(_)) => ThreadStatus::Closed,
        // Gone after being seen means deleted, unless T3 emptied the whole
        // table (a rebuild or migration): that would end every session.
        Ok(None) if seen_thread.is_some() => {
            match conn.query_row("SELECT count(*) FROM orchestration_v2_projection_threads", [], |r| r.get::<_, i64>(0)) {
                Ok(n) if n > 0 => ThreadStatus::Closed,
                Ok(_) => ThreadStatus::Unknown("T3's thread table is empty".into()),
                Err(e) => ThreadStatus::Unknown(format!("T3 database not as expected: {e}")),
            }
        }
        Ok(None) => ThreadStatus::Unknown("thread row not found in T3 database".into()),
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use rusqlite::Connection;

    pub const S: &str = "11111111-2222-3333-4444-555555555555";

    pub fn make_db(path: &std::path::Path, payload_session: &str) {
        let c = Connection::open(path).unwrap();
        c.execute_batch(
            "CREATE TABLE orchestration_v2_projection_provider_threads (provider_thread_id TEXT PRIMARY KEY, thread_id TEXT, payload_json TEXT NOT NULL);
             CREATE TABLE orchestration_v2_projection_threads (thread_id TEXT PRIMARY KEY, archived_at TEXT, deleted_at TEXT);",
        )
        .unwrap();
        drop(c);
        make_rows(path, payload_session);
    }

    /// The live thread `t1` whose provider row belongs to `payload_session`.
    pub fn make_rows(path: &std::path::Path, payload_session: &str) {
        let c = Connection::open(path).unwrap();
        c.execute(
            "INSERT INTO orchestration_v2_projection_provider_threads VALUES ('p1', 't1', ?1)",
            [format!("{{\"nativeThreadRef\":{{\"nativeId\":\"{payload_session}\"}}}}")],
        )
        .unwrap();
        c.execute("INSERT INTO orchestration_v2_projection_threads VALUES ('t1', NULL, NULL)", []).unwrap();
    }

    /// A fork's row names the parent's session too (forkedFrom); deleting
    /// the fork must not end the parent.
    #[test]
    fn only_the_sessions_own_row_counts() {
        let t = tempfile::tempdir().unwrap();
        let db = t.path().join("statev2.sqlite");
        let c = Connection::open(&db).unwrap();
        c.execute_batch(
            "CREATE TABLE orchestration_v2_projection_provider_threads (provider_thread_id TEXT PRIMARY KEY, thread_id TEXT, payload_json TEXT NOT NULL);
             CREATE TABLE orchestration_v2_projection_threads (thread_id TEXT PRIMARY KEY, archived_at TEXT, deleted_at TEXT);",
        )
        .unwrap();
        let fork = format!(
            "{{\"nativeThreadRef\":{{\"nativeId\":\"99999999-0000-0000-0000-000000000000\"}},\"forkedFrom\":{{\"nativeId\":\"{S}\"}}}}"
        );
        c.execute("INSERT INTO orchestration_v2_projection_provider_threads VALUES ('p0', 'fork', ?1)", [fork]).unwrap();
        c.execute("INSERT INTO orchestration_v2_projection_threads VALUES ('fork', NULL, '2026-12-17T00:00:00Z')", []).unwrap();
        drop(c);
        assert!(matches!(thread_status(&db, S, None), ThreadStatus::Unknown(_)), "only the fork's row exists");
        make_rows(&db, S);
        assert_eq!(thread_status(&db, S, None), ThreadStatus::Live("t1".into()));
    }

    /// T3 rebuilding its tables (empty for a moment) must not end every session.
    #[test]
    fn empty_tables_are_unknown_even_if_seen() {
        let t = tempfile::tempdir().unwrap();
        let db = t.path().join("statev2.sqlite");
        make_db(&db, S);
        let c = Connection::open(&db).unwrap();
        c.execute("DELETE FROM orchestration_v2_projection_threads", []).unwrap();
        c.execute("DELETE FROM orchestration_v2_projection_provider_threads", []).unwrap();
        assert!(matches!(thread_status(&db, S, Some("t1")), ThreadStatus::Unknown(_)));
    }

    #[test]
    fn status_live_closed_unknown() {
        let t = tempfile::tempdir().unwrap();
        let db = t.path().join("statev2.sqlite");
        assert!(matches!(thread_status(&db, S, None), ThreadStatus::Unknown(_)), "missing file");

        make_db(&db, S);
        assert_eq!(thread_status(&db, S, None), ThreadStatus::Live("t1".into()));
        assert!(matches!(thread_status(&db, "99999999-2222-3333-4444-555555555555", None), ThreadStatus::Unknown(_)));

        let c = Connection::open(&db).unwrap();
        c.execute("UPDATE orchestration_v2_projection_threads SET deleted_at = '2026-12-17T00:00:00Z'", []).unwrap();
        assert_eq!(thread_status(&db, S, None), ThreadStatus::Closed);
        c.execute("UPDATE orchestration_v2_projection_threads SET deleted_at = NULL, archived_at = 'x'", []).unwrap();
        assert_eq!(thread_status(&db, S, None), ThreadStatus::Closed);
        c.execute("INSERT INTO orchestration_v2_projection_threads VALUES ('other', NULL, NULL)", []).unwrap();
        c.execute("DELETE FROM orchestration_v2_projection_threads WHERE thread_id = 't1'", []).unwrap();
        assert!(matches!(thread_status(&db, S, None), ThreadStatus::Unknown(_)), "never seen: unknown");
        assert_eq!(thread_status(&db, S, Some("t1")), ThreadStatus::Closed, "seen, then gone");
        c.execute("DELETE FROM orchestration_v2_projection_provider_threads", []).unwrap();
        assert_eq!(thread_status(&db, S, Some("t1")), ThreadStatus::Closed, "mapping gone too");
        drop(c);

        let other = t.path().join("other.sqlite");
        Connection::open(&other).unwrap().execute_batch("CREATE TABLE x (a TEXT);").unwrap();
        assert!(matches!(thread_status(&other, S, None), ThreadStatus::Unknown(_)), "no tables");
        assert!(matches!(thread_status(&other, S, Some("t1")), ThreadStatus::Unknown(_)), "no tables even if seen");
    }
}
