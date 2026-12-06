//! A timeline written out as what reproduces it.
//!
//! Because the engine is deterministic, the history on screen is fully
//! described by a topology, a seed and the commands that were issued: the
//! same three things a recording file holds. A session is the timeline in
//! use in that form, to be saved, sent to someone and loaded again.
//!
//! What a recording may not carry is left out and counted: a decision has
//! to come from Cedar, never from a file that says so.

use serde::{Deserialize, Serialize};

use crate::domain::{WorkspaceOrigin, SCHEMA_VERSION};
use crate::incidents::recordings::{RecordedCommand, Recording, MAX_SESSION_COMMANDS};
use crate::simulation::{Command, Timeline, TICK_MS};
use crate::workspace::{Bundle, FORMAT_VERSION, MAX_IMPORT_FILES};

/// Commands of the timeline that a session does not carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Omitted {
    /// Authorization decisions evaluated on demand.
    pub decisions: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionExport {
    pub schema_version: &'static str,
    /// The timeline as a seed and a command list.
    pub recording: Recording,
    /// Where the cursor is.
    pub cursor_ms: u64,
    pub omitted: Omitted,
    /// False when loading the recording would not give this history back.
    pub reproducible: bool,
    /// Why not, when it would not.
    pub note: Option<String>,
    /// Where the files the timeline runs on came from. Anything but
    /// `bundled` has to travel with the session.
    pub workspace_origin: WorkspaceOrigin,
}

/// Writes a timeline out as a session.
pub fn export(timeline: &Timeline, workspace_origin: WorkspaceOrigin) -> SessionExport {
    let mut omitted = Omitted::default();
    let mut commands = Vec::new();
    for (tick, command) in timeline.commands() {
        match command {
            Command::RecordDecision { .. } => omitted.decisions += 1,
            command => commands.push(RecordedCommand {
                at_ms: tick * TICK_MS,
                command: command.clone(),
            }),
        }
    }
    let note = if timeline.window_start_tick() > 0 {
        Some("the beginning of this timeline is older than the history that is kept".to_string())
    } else if commands.len() > MAX_SESSION_COMMANDS {
        Some(format!(
            "this timeline holds {} commands; a session carries at most {MAX_SESSION_COMMANDS}",
            commands.len()
        ))
    } else {
        None
    };
    commands.truncate(MAX_SESSION_COMMANDS);
    // A command issued at the head has not been simulated yet; the
    // recording has to last one tick past it for it to count.
    let last = commands.last().map_or(0, |c| c.at_ms + TICK_MS);
    SessionExport {
        schema_version: SCHEMA_VERSION,
        recording: Recording {
            id: "session".to_string(),
            name: "Session".to_string(),
            description: String::new(),
            topology_id: timeline.topology().spec.id.clone(),
            seed: timeline.seed(),
            duration_ms: (timeline.head_tick() * TICK_MS).max(last).max(TICK_MS),
            commands,
        },
        cursor_ms: timeline.tick() * TICK_MS,
        omitted,
        reproducible: note.is_none(),
        note,
        workspace_origin,
    }
}

/// The version of the session file format this server reads.
pub const SESSION_FILE_VERSION: u32 = 1;
/// Longest selection a session file may name (`node:<id>`, `edge:<id>` or
/// `group:<id>`).
pub const MAX_SELECT_CHARS: usize = 300;

/// What a session file says it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionFormat {
    #[serde(rename = "aegis-session")]
    AegisSession,
}

/// The arrangement the model was seen in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Arrangement {
    Layers,
    Regions,
    Dependencies,
}

/// Whether the platform was seen as the model or as the table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ViewMode {
    Scene,
    Table,
}

/// How the model was being looked at. The page reads it back; the server
/// only holds it to its bounds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionView {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arrangement: Option<Arrangement>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<ViewMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub select: Option<String>,
}

/// A session file, as the page writes it (`apps/web/src/app/session.ts`):
/// a session, how the model was being looked at, and the files of its
/// platform when it was imported. Nothing in it states an outcome; opening
/// it imports the files and simulates the timeline again.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionFile {
    pub format: SessionFormat,
    pub version: u32,
    pub recording: Recording,
    /// Where the cursor was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<SessionView>,
    /// The platform's files, when it is not the bundled one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<Bundle>,
}

impl SessionFile {
    /// Checks what can be checked without a platform: the version, the
    /// recording as a session is held to it, and the bounds of the rest. The
    /// files it carries are checked as an import checks them, by the caller.
    pub fn validate(&self) -> Result<(), String> {
        if self.version != SESSION_FILE_VERSION {
            return Err(format!(
                "a session file of version {} cannot be read; this server reads version {SESSION_FILE_VERSION}",
                self.version
            ));
        }
        self.recording.validate_session()?;
        if let Some(select) = self.view.as_ref().and_then(|view| view.select.as_ref()) {
            if select.chars().count() > MAX_SELECT_CHARS {
                return Err(format!(
                    "a selection is at most {MAX_SELECT_CHARS} characters"
                ));
            }
        }
        if let Some(bundle) = &self.workspace {
            if bundle.format_version != FORMAT_VERSION {
                return Err(format!(
                    "its files are in workspace format {}; this server reads format {FORMAT_VERSION}",
                    bundle.format_version
                ));
            }
            if bundle.files.is_empty() || bundle.files.len() > MAX_IMPORT_FILES {
                return Err(format!(
                    "a session carries between 1 and {MAX_IMPORT_FILES} files of its platform"
                ));
            }
        }
        Ok(())
    }
}
