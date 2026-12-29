//! Named workspace sessions and versioned crash-recovery snapshots (`FEN-014.2`).

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub const SESSION_SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedTab {
    pub left: PathBuf,
    pub right: Option<PathBuf>,
    pub right_active: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamedSession {
    pub name: String,
    pub active: usize,
    pub tabs: Vec<SavedTab>,
}

/// Versioned atomic workspace snapshot for crash recovery (`FEN-014.2`).
/// Never replays destructive file operations; unreachable paths fall back safely.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionSnapshot {
    pub schema_version: u32,
    pub active_tab: usize,
    pub focus_mode: bool,
    pub tabs: Vec<SavedTab>,
}

impl Default for SessionSnapshot {
    fn default() -> Self {
        Self {
            schema_version: SESSION_SCHEMA_VERSION,
            active_tab: 0,
            focus_mode: false,
            tabs: Vec::new(),
        }
    }
}

impl SessionSnapshot {}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionLibrary {
    pub sessions: Vec<NamedSession>,
}

impl SessionLibrary {
    pub fn upsert(&mut self, session: NamedSession) {
        if let Some(slot) = self
            .sessions
            .iter_mut()
            .find(|s| s.name.eq_ignore_ascii_case(&session.name))
        {
            *slot = session;
        } else {
            self.sessions.push(session);
        }
    }

    pub fn remove(&mut self, name: &str) -> bool {
        let before = self.sessions.len();
        self.sessions.retain(|s| !s.name.eq_ignore_ascii_case(name));
        self.sessions.len() != before
    }
}
