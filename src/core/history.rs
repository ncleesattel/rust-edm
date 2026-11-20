//! Per-part history log (`parts/<number>/history.toml`): who created, checked out, checked in,
//! revised and released a part, and when. Plain TOML, appended to; never a database.

use std::{fs, path::Path};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use super::model::RevisionFile;

pub const HISTORY_FILE: &str = "history.toml";

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HistoryAction {
    Created,
    CheckedOut,
    CheckedIn,
    LockReleased,
    FilesAdded,
    Revised,
    /// A new revision copied from an older one (`Project::roll_back`).
    RolledBack,
    /// A new revision made because a part it uses changed (see `Project::update_parents`).
    Updated,
    Released,
    /// A released revision copied from another project (see `core::external`).
    Imported,
    /// Another release of an external part was chosen for use in this project.
    ReleaseSelected,
    /// The release state of a copied revision followed its source project.
    StateSynced,
    /// A file added to a released revision afterwards (see `core::addenda`).
    AddendumAdded,
    /// Manufacturing revisions (see `core::manufacturing`).
    MfgCreated,
    MfgFilesAdded,
    MfgOrderChanged,
    MfgCheckedIn,
    MfgReleased,
    MfgRevised,
}

impl HistoryAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::Created => "Created",
            Self::CheckedOut => "Checked out",
            Self::CheckedIn => "Checked in",
            Self::LockReleased => "Lock released",
            Self::FilesAdded => "Files added",
            Self::Revised => "Revised",
            Self::RolledBack => "Rolled back",
            Self::Updated => "Updated parts",
            Self::Released => "Released",
            Self::Imported => "Copied from project",
            Self::ReleaseSelected => "Release in use",
            Self::StateSynced => "State from source project",
            Self::AddendumAdded => "Added after release",
            Self::MfgCreated => "Mfg created",
            Self::MfgFilesAdded => "Mfg files added",
            Self::MfgOrderChanged => "Mfg order items",
            Self::MfgCheckedIn => "Mfg checked in",
            Self::MfgReleased => "Mfg released",
            Self::MfgRevised => "Mfg revised",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct HistoryEvent {
    /// UTC, RFC 3339.
    pub time: String,
    pub user: String,
    pub action: HistoryAction,
    #[serde(default)]
    pub revision: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub workspace: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub comment: String,
    /// File checksums at the time of the event (creation, check-in, release).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<RevisionFile>,
}

#[derive(Default, Serialize, Deserialize)]
struct HistoryFile {
    #[serde(default, rename = "event")]
    events: Vec<HistoryEvent>,
}

/// The events of a part folder, oldest first. A missing log (parts made by older versions) is
/// an empty history.
pub fn read_history(part_dir: &Path) -> Result<Vec<HistoryEvent>> {
    let path = part_dir.join(HISTORY_FILE);
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let file: HistoryFile = super::project::read_toml(&path)?;
    Ok(file.events)
}

pub fn append_event(part_dir: &Path, event: HistoryEvent) -> Result<()> {
    let mut events = read_history(part_dir)?;
    events.push(event);
    fs::write(
        part_dir.join(HISTORY_FILE),
        toml::to_string_pretty(&HistoryFile { events })?,
    )?;
    Ok(())
}

/// The user name to record: the project's `user` setting, else the login name.
pub fn current_user(configured: &str) -> String {
    if !configured.trim().is_empty() {
        return configured.trim().to_owned();
    }
    ["USER", "LOGNAME", "USERNAME"]
        .iter()
        .find_map(|name| std::env::var(name).ok().filter(|value| !value.is_empty()))
        .unwrap_or_else(|| "unknown".to_owned())
}

/// Formats an RFC 3339 time stamp in local time (`2026-11-14 16:14`); other text unchanged.
pub fn local_time(value: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(value)
        .map(|time| {
            time.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_else(|_| value.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appends_and_reads_events() -> Result<()> {
        let temp = tempfile::tempdir()?;
        assert!(read_history(temp.path())?.is_empty());
        for action in [HistoryAction::Created, HistoryAction::Released] {
            append_event(
                temp.path(),
                HistoryEvent {
                    time: "2026-11-14T15:14:00Z".to_owned(),
                    user: "norm".to_owned(),
                    action,
                    revision: "A.1".to_owned(),
                    workspace: String::new(),
                    comment: String::new(),
                    files: vec![RevisionFile {
                        name: "model.sc".to_owned(),
                        sha256: "ab".to_owned(),
                    }],
                },
            )?;
        }
        let events = read_history(temp.path())?;
        assert_eq!(events.len(), 2);
        assert_eq!(events[1].action, HistoryAction::Released);
        assert_eq!(current_user("  Norm  "), "Norm");
        assert_eq!(local_time("not a time"), "not a time");
        Ok(())
    }
}
