//! What is kept in the database, as the interface lists it.
//!
//! Only inputs are kept: a session is a seed and a command list, and the
//! files a platform is described by. Opening one simulates it again, so
//! nothing listed here states an outcome.

use serde::{Deserialize, Serialize};

/// A session saved by name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedSession {
    pub id: u64,
    pub name: String,
    /// When it was saved, by the server's clock or the page's: milliseconds
    /// since the start of 1970, in UTC.
    pub saved_at_ms: u64,
    /// The size of the session file as it is kept.
    pub bytes: u64,
    /// The topology its timeline runs on.
    pub topology_id: String,
    /// The length of its timeline.
    pub duration_ms: u64,
    /// Whether it carries the files of its platform, which opening it
    /// imports.
    pub carries_platform: bool,
}

/// The sessions saved, newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedSessions {
    /// Whether there is a database to keep sessions in: the server's
    /// (`AEGIS_DATABASE`), or the one the page keeps in the browser.
    pub enabled: bool,
    /// Why there is none where one was asked for: in the browser, the page
    /// could not open what it kept, has no place to keep it, or the site is
    /// open in another tab that keeps it. A server without `AEGIS_DATABASE`
    /// states none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    /// How many it keeps at most.
    pub limit: usize,
    pub sessions: Vec<SavedSession>,
}
