//! The database: what is kept across restarts.
//!
//! The file is a FerrousDB database (`ferrous_db`, an embedded SQL database)
//! and holds inputs only: the files of the last import applied, and sessions
//! saved by name. Everything taken out of it goes through the checks a file
//! sent to the API goes through ([`crate::workspace::build_import`],
//! [`SessionFile::validate`], then `load_session` when it is opened), so
//! nothing kept here states an outcome or reaches the timeline another way.
//!
//! On the server it is optional, and off unless `AEGIS_DATABASE` names a
//! file. Besides `workspace::load`, this is the only place the server touches
//! the file system, and it touches only the file it was configured with and
//! the write-ahead log FerrousDB keeps beside it (`<file>.wal`). A path never
//! comes from a request.
//!
//! The engine built for the browser (`apps/wasm`) keeps the same tables in
//! memory, in a database opened from the image the page kept
//! ([`Store::from_image`]); after a change the page is handed the image
//! again ([`Store::take_image`]) and keeps it where it likes. FerrousDB
//! builds for `wasm32` itself, so the statements, the checks and the bounds
//! are the same code on both.

use std::sync::Mutex;

use crate::application::session::SessionFile;
use crate::domain::SavedSession;
use crate::workspace::Bundle;

/// How many sessions are kept at most.
pub const MAX_SAVED_SESSIONS: usize = 100;
/// How many bytes of session files are kept at most, all of them together.
/// One session is bounded by the body of the request that saves it.
pub const MAX_SAVED_BYTES: u64 = 64 * 1024 * 1024;
/// Longest name of a saved session, in characters.
pub const MAX_SESSION_NAME_CHARS: usize = 120;

/// Why the database could not do what was asked.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("the database: {0}")]
    Database(String),
    #[error(
        "the database was laid out by another version of AEGIS (layout {found}; this one writes layout {expected}), and it is never rewritten"
    )]
    Layout { found: i64, expected: i64 },
    /// A bound would be passed; nothing was written.
    #[error("{0}")]
    Full(String),
    #[error("something kept in the database cannot be read: {0}")]
    Unreadable(String),
}

/// A name for a saved session: trimmed, not empty, without control
/// characters and at most [`MAX_SESSION_NAME_CHARS`] long.
pub fn session_name(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("a saved session needs a name".to_string());
    }
    if name.chars().count() > MAX_SESSION_NAME_CHARS {
        return Err(format!(
            "a name is at most {MAX_SESSION_NAME_CHARS} characters"
        ));
    }
    if name.chars().any(char::is_control) {
        return Err("a name cannot hold a line break or another control character".to_string());
    }
    Ok(name.to_string())
}

/// The database if there is one, why there is none where one was asked
/// for, and what start-up could not open again from it.
pub struct Storage {
    store: Option<Store>,
    problem: Mutex<Option<String>>,
    restore_problem: Mutex<Option<String>>,
}

impl Storage {
    /// No database: nothing is kept, and nothing says otherwise. A server
    /// without `AEGIS_DATABASE`.
    pub fn none() -> Self {
        Self {
            store: None,
            problem: Mutex::new(None),
            restore_problem: Mutex::new(None),
        }
    }

    pub fn with(store: Store) -> Self {
        Self {
            store: Some(store),
            problem: Mutex::new(None),
            restore_problem: Mutex::new(None),
        }
    }

    /// A database was asked for and there is none: nothing is kept, and
    /// `reason` says why. The engine in the browser, when the page could not
    /// open the image it kept or has no place to keep one.
    pub fn refused(reason: String) -> Self {
        Self {
            store: None,
            problem: Mutex::new(Some(reason)),
            restore_problem: Mutex::new(None),
        }
    }

    /// The database, while things are being kept in it.
    pub fn store(&self) -> Option<&Store> {
        if self.problem().is_some() {
            return None;
        }
        self.store.as_ref()
    }

    /// Why nothing is kept although a database was asked for.
    pub fn problem(&self) -> Option<String> {
        self.problem.lock().map_or(None, |problem| problem.clone())
    }

    /// The place the database was kept in stopped keeping it (the browser
    /// refused its image). From now on nothing is kept, and `reason` says
    /// why; what was kept before stays wherever it was.
    pub fn lose(&self, reason: String) {
        if let Ok(mut problem) = self.problem.lock() {
            *problem = Some(reason);
        }
    }

    /// Why the files kept from the last import were not opened again when
    /// the server started, while that still holds.
    pub fn restore_problem(&self) -> Option<String> {
        self.restore_problem
            .lock()
            .map_or(None, |problem| problem.clone())
    }

    pub fn set_restore_problem(&self, problem: Option<String>) {
        if let Ok(mut held) = self.restore_problem.lock() {
            *held = problem;
        }
    }
}

pub use file::{Store, LAYOUT};

mod file {
    #[cfg(not(target_arch = "wasm32"))]
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex;

    use ferrous_db::{
        params, Connection, DataType, Database, ExecutionLimits, FerrousDBError, Output,
    };

    use super::{
        Bundle, SavedSession, SessionFile, StoreError, MAX_SAVED_BYTES, MAX_SAVED_SESSIONS,
    };

    /// The layout of the tables. A file laid out another way is refused,
    /// never rewritten.
    pub const LAYOUT: i64 = 1;

    const TABLES: [&str; 3] = [
        "CREATE TABLE IF NOT EXISTS meta (name TEXT PRIMARY KEY, value INTEGER NOT NULL)",
        "CREATE TABLE IF NOT EXISTS kept_import (\
            slot INTEGER PRIMARY KEY, \
            saved_at_ms INTEGER NOT NULL, \
            bundle TEXT NOT NULL)",
        "CREATE TABLE IF NOT EXISTS saved_sessions (\
            id INTEGER PRIMARY KEY, \
            name TEXT NOT NULL, \
            saved_at_ms INTEGER NOT NULL, \
            bytes INTEGER NOT NULL, \
            topology_id TEXT NOT NULL, \
            duration_ms INTEGER NOT NULL, \
            carries_platform BOOLEAN NOT NULL, \
            body TEXT NOT NULL)",
    ];

    /// The one row of `kept_import`.
    const SLOT: i64 = 1;

    /// What the server's statements may do once the tables are laid out,
    /// enforced by the database itself: change rows one at a time, and never
    /// the tables.
    fn limits() -> ExecutionLimits {
        ExecutionLimits {
            allow_read: true,
            allow_write: true,
            allow_schema: false,
            allow_unfiltered_write: false,
            allow_drop: false,
            max_rows_affected: Some(1),
        }
    }

    impl From<FerrousDBError> for StoreError {
        fn from(error: FerrousDBError) -> Self {
            Self::Database(error.to_string())
        }
    }

    /// The database things are kept in.
    pub struct Store {
        db: Database,
        /// Changes one at a time, so a bound that was checked is the bound
        /// that holds when the row is written.
        writing: Mutex<()>,
        /// Whether a change was committed since the image was last taken.
        changed: AtomicBool,
    }

    impl std::fmt::Debug for Store {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("Store").finish_non_exhaustive()
        }
    }

    /// Milliseconds since the start of 1970, in UTC.
    #[cfg(not(target_arch = "wasm32"))]
    fn now_ms() -> i64 {
        use std::time::{SystemTime, UNIX_EPOCH};
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| {
                i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
            })
    }

    /// The same, from the time the page gave with the call in progress.
    #[cfg(target_arch = "wasm32")]
    fn now_ms() -> i64 {
        crate::clock::wall_ms() as i64
    }

    fn rows(output: Output) -> Result<Vec<Vec<Option<DataType>>>, StoreError> {
        match output {
            Output::Rows(result) => Ok(result.rows),
            other => Err(StoreError::Database(format!(
                "a query gave no rows: {other}"
            ))),
        }
    }

    fn affected(output: &Output) -> usize {
        match output {
            Output::Affected { rows, .. } => *rows,
            _ => 0,
        }
    }

    fn integer(value: Option<&Option<DataType>>) -> Result<i64, StoreError> {
        match value {
            Some(Some(DataType::Integer(n))) => Ok(*n),
            other => Err(StoreError::Unreadable(format!(
                "expected a whole number, found {other:?}"
            ))),
        }
    }

    fn unsigned(value: Option<&Option<DataType>>) -> Result<u64, StoreError> {
        let n = integer(value)?;
        u64::try_from(n).map_err(|_| StoreError::Unreadable(format!("{n} is negative")))
    }

    fn text(value: Option<&Option<DataType>>) -> Result<String, StoreError> {
        match value {
            Some(Some(DataType::Text(text))) => Ok(text.clone()),
            other => Err(StoreError::Unreadable(format!(
                "expected text, found {other:?}"
            ))),
        }
    }

    fn boolean(value: Option<&Option<DataType>>) -> Result<bool, StoreError> {
        match value {
            Some(Some(DataType::Boolean(flag))) => Ok(*flag),
            other => Err(StoreError::Unreadable(format!(
                "expected true or false, found {other:?}"
            ))),
        }
    }

    fn meta(conn: &mut Connection, name: &str) -> Result<Option<i64>, StoreError> {
        let found =
            rows(conn.execute_with("SELECT value FROM meta WHERE name = ?", params![name])?)?;
        found.first().map(|row| integer(row.first())).transpose()
    }

    impl Store {
        /// Opens the database in `path`, creating it if there is none, and
        /// lays out its tables.
        #[cfg(not(target_arch = "wasm32"))]
        pub fn open(path: &Path) -> Result<Self, StoreError> {
            Self::prepared(Database::open(path)?)
        }

        /// A database that lives as long as the value, in memory: for tests
        /// and for the contract samples.
        pub fn in_memory() -> Result<Self, StoreError> {
            Self::prepared(Database::in_memory())
        }

        /// A database in memory, opened from the image of one
        /// ([`Store::take_image`]); an empty image is a new database. The
        /// image is checked as a file is: FerrousDB reads its structure
        /// before anything else, and a layout of another version is
        /// refused.
        pub fn from_image(image: &[u8]) -> Result<Self, StoreError> {
            if image.is_empty() {
                return Self::in_memory();
            }
            Self::prepared(Database::from_bytes(image)?)
        }

        /// The image of the database, if a change was committed since it was
        /// last taken: the bytes of its file, to open again with
        /// [`Store::from_image`].
        pub fn take_image(&self) -> Result<Option<Vec<u8>>, StoreError> {
            let _one_at_a_time = self
                .writing
                .lock()
                .map_err(|_| StoreError::Database("a write stopped half-way".to_string()))?;
            if !self.changed.swap(false, Ordering::SeqCst) {
                return Ok(None);
            }
            self.db.to_bytes().map(Some).map_err(|error| {
                // Still changed: the next call tries again.
                self.changed.store(true, Ordering::SeqCst);
                StoreError::from(error)
            })
        }

        #[cfg(test)]
        pub(super) fn prepared_for_tests(db: Database) -> Result<Self, StoreError> {
            Self::prepared(db)
        }

        fn prepared(db: Database) -> Result<Self, StoreError> {
            // The only connection allowed to lay out tables.
            let mut conn = db.connect();
            for table in TABLES {
                conn.execute(table)?;
            }
            match meta(&mut conn, "layout")? {
                Some(found) if found != LAYOUT => {
                    return Err(StoreError::Layout {
                        found,
                        expected: LAYOUT,
                    });
                }
                Some(_) => {}
                None => {
                    conn.transaction(|conn| {
                        conn.execute_with(
                            "INSERT INTO meta (name, value) VALUES (?, ?)",
                            params!["layout", LAYOUT],
                        )?;
                        conn.execute_with(
                            "INSERT INTO meta (name, value) VALUES (?, ?)",
                            params!["next_session", 1],
                        )?;
                        Ok(())
                    })?;
                }
            }
            Ok(Self {
                db,
                writing: Mutex::new(()),
                changed: AtomicBool::new(false),
            })
        }

        fn connect(&self) -> Connection {
            self.db.connect_with_limits(limits())
        }

        /// Runs `work` in one transaction, alone: it commits whole or not at
        /// all.
        fn write<T>(
            &self,
            work: impl FnOnce(&mut Connection) -> Result<T, StoreError>,
        ) -> Result<T, StoreError> {
            let _one_at_a_time = self
                .writing
                .lock()
                .map_err(|_| StoreError::Database("a write stopped half-way".to_string()))?;
            let mut conn = self.connect();
            conn.begin()?;
            match work(&mut conn) {
                Ok(value) => {
                    conn.commit()?;
                    self.changed.store(true, Ordering::SeqCst);
                    Ok(value)
                }
                Err(error) => {
                    // Dropping the connection would roll back as well.
                    let _ = conn.rollback();
                    Err(error)
                }
            }
        }

        /// The files of the last import applied, if one was kept.
        pub fn kept_import(&self) -> Result<Option<Bundle>, StoreError> {
            let found = rows(self.connect().execute_with(
                "SELECT bundle FROM kept_import WHERE slot = ?",
                params![SLOT],
            )?)?;
            let Some(row) = found.first() else {
                return Ok(None);
            };
            let bundle = text(row.first())?;
            serde_json::from_str(&bundle)
                .map(Some)
                .map_err(|error| StoreError::Unreadable(format!("the kept import: {error}")))
        }

        /// Keeps the files of an import, in place of any kept before.
        pub fn keep_import(&self, bundle: &Bundle) -> Result<(), StoreError> {
            let body = serde_json::to_string(bundle)
                .map_err(|error| StoreError::Database(error.to_string()))?;
            self.write(|conn| {
                conn.execute_with("DELETE FROM kept_import WHERE slot = ?", params![SLOT])?;
                conn.execute_with(
                    "INSERT INTO kept_import (slot, saved_at_ms, bundle) VALUES (?, ?, ?)",
                    params![SLOT, now_ms(), body],
                )?;
                Ok(())
            })
        }

        /// Forgets the kept import, if there is one.
        pub fn forget_import(&self) -> Result<(), StoreError> {
            self.write(|conn| {
                conn.execute_with("DELETE FROM kept_import WHERE slot = ?", params![SLOT])?;
                Ok(())
            })
        }

        /// The saved sessions, newest first.
        pub fn sessions(&self) -> Result<Vec<SavedSession>, StoreError> {
            let found = rows(self.connect().execute(
                "SELECT id, name, saved_at_ms, bytes, topology_id, duration_ms, carries_platform \
                 FROM saved_sessions ORDER BY id DESC",
            )?)?;
            found
                .iter()
                .map(|row| {
                    Ok(SavedSession {
                        id: unsigned(row.first())?,
                        name: text(row.get(1))?,
                        saved_at_ms: unsigned(row.get(2))?,
                        bytes: unsigned(row.get(3))?,
                        topology_id: text(row.get(4))?,
                        duration_ms: unsigned(row.get(5))?,
                        carries_platform: boolean(row.get(6))?,
                    })
                })
                .collect()
        }

        /// One saved session's file.
        pub fn session(&self, id: u64) -> Result<Option<SessionFile>, StoreError> {
            let Ok(id) = i64::try_from(id) else {
                return Ok(None);
            };
            let found = rows(
                self.connect()
                    .execute_with("SELECT body FROM saved_sessions WHERE id = ?", params![id])?,
            )?;
            let Some(row) = found.first() else {
                return Ok(None);
            };
            let body = text(row.first())?;
            serde_json::from_str(&body)
                .map(Some)
                .map_err(|error| StoreError::Unreadable(format!("session {id}: {error}")))
        }

        /// Saves a session under a name. The caller has checked the file
        /// and the name; this holds the database to its bounds.
        pub fn save_session(
            &self,
            name: &str,
            file: &SessionFile,
        ) -> Result<SavedSession, StoreError> {
            let body = serde_json::to_string(file)
                .map_err(|error| StoreError::Database(error.to_string()))?;
            let bytes = body.len() as u64;
            let saved_at_ms = now_ms();
            let duration_ms = i64::try_from(file.recording.duration_ms)
                .map_err(|_| StoreError::Full("the session is too long".to_string()))?;
            self.write(|conn| {
                let usage = rows(conn.execute(
                    "SELECT COUNT(*), COALESCE(SUM(bytes), 0) FROM saved_sessions",
                )?)?;
                let row = usage.first();
                let count = unsigned(row.and_then(|row| row.first()))?;
                let used = unsigned(row.and_then(|row| row.get(1)))?;
                if count >= MAX_SAVED_SESSIONS as u64 {
                    return Err(StoreError::Full(format!(
                        "at most {MAX_SAVED_SESSIONS} sessions are kept; delete one first"
                    )));
                }
                if used + bytes > MAX_SAVED_BYTES {
                    return Err(StoreError::Full(format!(
                        "at most {} MiB of sessions are kept; delete one first",
                        MAX_SAVED_BYTES / (1024 * 1024)
                    )));
                }
                let id = meta(conn, "next_session")?.unwrap_or(1);
                conn.execute_with(
                    "UPDATE meta SET value = ? WHERE name = ?",
                    params![id + 1, "next_session"],
                )?;
                conn.execute_with(
                    "INSERT INTO saved_sessions \
                     (id, name, saved_at_ms, bytes, topology_id, duration_ms, carries_platform, body) \
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                    params![
                        id,
                        name,
                        saved_at_ms,
                        i64::try_from(bytes).unwrap_or(i64::MAX),
                        file.recording.topology_id.as_str(),
                        duration_ms,
                        file.workspace.is_some(),
                        body
                    ],
                )?;
                Ok(SavedSession {
                    id: u64::try_from(id).unwrap_or_default(),
                    name: name.to_string(),
                    saved_at_ms: u64::try_from(saved_at_ms).unwrap_or_default(),
                    bytes,
                    topology_id: file.recording.topology_id.clone(),
                    duration_ms: file.recording.duration_ms,
                    carries_platform: file.workspace.is_some(),
                })
            })
        }

        /// Deletes a saved session. False when there was none of that id.
        pub fn delete_session(&self, id: u64) -> Result<bool, StoreError> {
            let Ok(id) = i64::try_from(id) else {
                return Ok(false);
            };
            self.write(|conn| {
                let output =
                    conn.execute_with("DELETE FROM saved_sessions WHERE id = ?", params![id])?;
                Ok(affected(&output) == 1)
            })
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::application::session::{SessionFormat, SESSION_FILE_VERSION};
    use crate::incidents::recordings::Recording;
    use crate::workspace::{SourceFile, FORMAT_VERSION};

    fn session(topology: &str, with_files: bool) -> SessionFile {
        SessionFile {
            format: SessionFormat::AegisSession,
            version: SESSION_FILE_VERSION,
            recording: Recording {
                id: "session".to_string(),
                name: "Session".to_string(),
                description: String::new(),
                topology_id: topology.to_string(),
                seed: 42,
                duration_ms: 4000,
                commands: Vec::new(),
            },
            cursor_ms: Some(2000),
            view: None,
            workspace: with_files.then(|| Bundle {
                format_version: FORMAT_VERSION,
                files: vec![SourceFile {
                    path: "topologies/tiny.json".to_string(),
                    text: "{}".to_string(),
                }],
            }),
        }
    }

    #[test]
    fn names_are_held_to_their_bounds() {
        assert_eq!(session_name("  DDoS de ontem  ").unwrap(), "DDoS de ontem");
        assert!(session_name("   ").is_err());
        assert!(session_name("one\nline").is_err());
        assert!(session_name(&"x".repeat(MAX_SESSION_NAME_CHARS)).is_ok());
        assert!(session_name(&"x".repeat(MAX_SESSION_NAME_CHARS + 1)).is_err());
    }

    #[test]
    fn a_saved_session_comes_back_as_it_was_saved() {
        let store = Store::in_memory().unwrap();
        assert!(store.sessions().unwrap().is_empty());
        let first = store
            .save_session("first", &session("helios-commerce", false))
            .unwrap();
        let second = store
            .save_session("second", &session("tiny", true))
            .unwrap();
        assert_eq!((first.id, second.id), (1, 2));
        assert!(second.carries_platform && !first.carries_platform);
        let listed = store.sessions().unwrap();
        assert_eq!(listed, vec![second.clone(), first.clone()], "newest first");
        assert_eq!(
            store.session(2).unwrap(),
            Some(session("tiny", true)),
            "the file is kept whole"
        );
        assert_eq!(store.session(3).unwrap(), None);
    }

    #[test]
    fn a_deleted_session_is_gone_and_its_id_is_not_given_again() {
        let store = Store::in_memory().unwrap();
        let saved = store
            .save_session("one", &session("helios-commerce", false))
            .unwrap();
        assert!(store.delete_session(saved.id).unwrap());
        assert!(!store.delete_session(saved.id).unwrap());
        assert!(store.sessions().unwrap().is_empty());
        let next = store
            .save_session("two", &session("helios-commerce", false))
            .unwrap();
        assert_eq!(next.id, saved.id + 1);
    }

    #[test]
    fn no_more_than_the_limit_is_kept() {
        let store = Store::in_memory().unwrap();
        for n in 0..MAX_SAVED_SESSIONS {
            store
                .save_session(&format!("s{n}"), &session("helios-commerce", false))
                .unwrap();
        }
        let refused = store.save_session("one more", &session("helios-commerce", false));
        assert!(matches!(refused, Err(StoreError::Full(_))), "{refused:?}");
        assert_eq!(store.sessions().unwrap().len(), MAX_SAVED_SESSIONS);
    }

    #[test]
    fn an_import_is_kept_replaced_and_forgotten() {
        let store = Store::in_memory().unwrap();
        assert_eq!(store.kept_import().unwrap(), None);
        let mut bundle = session("tiny", true).workspace.unwrap();
        store.keep_import(&bundle).unwrap();
        assert_eq!(store.kept_import().unwrap(), Some(bundle.clone()));
        bundle.files[0].text = "{\"changed\": true}".to_string();
        store.keep_import(&bundle).unwrap();
        assert_eq!(store.kept_import().unwrap(), Some(bundle));
        store.forget_import().unwrap();
        assert_eq!(store.kept_import().unwrap(), None);
    }

    #[test]
    fn a_file_survives_being_closed_and_opened_again() {
        let dir = std::env::temp_dir().join(format!("aegis-store-unit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("kept.ferrous");
        {
            let store = Store::open(&path).unwrap();
            store
                .save_session("kept", &session("helios-commerce", false))
                .unwrap();
            store
                .keep_import(&session("tiny", true).workspace.unwrap())
                .unwrap();
        }
        let store = Store::open(&path).unwrap();
        assert_eq!(store.sessions().unwrap()[0].name, "kept");
        assert!(store.kept_import().unwrap().is_some());
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_file_laid_out_another_way_is_refused() {
        let db = ferrous_db::Database::in_memory();
        let mut conn = db.connect();
        conn.execute("CREATE TABLE meta (name TEXT PRIMARY KEY, value INTEGER NOT NULL)")
            .unwrap();
        conn.execute("INSERT INTO meta (name, value) VALUES ('layout', 99)")
            .unwrap();
        drop(conn);
        let refused = Store::prepared_for_tests(db);
        assert!(
            matches!(refused, Err(StoreError::Layout { found: 99, .. })),
            "{refused:?}"
        );
    }
}
