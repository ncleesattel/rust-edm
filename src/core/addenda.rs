//! Files added after a release ("addenda"): reports, certificates or other information that
//! turns up after a revision was released and must be kept with it without revising the part.
//!
//! They live beside the revision, in `parts/<number>/addenda/<revision>/` with an
//! `addenda.toml` listing name, SHA-256, time, user and note. The released revision folder (and
//! its signed release manifest) stays byte-identical, so `verify` stays valid; it lists the
//! addenda as information.

use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use super::history::HistoryAction;
use super::model::{Addendum, RevisionFile, RevisionState};
use super::project::{Project, now, read_toml, safe_name, set_writable, write_toml};

pub const ADDENDA_DIR: &str = "addenda";
pub const ADDENDA_FILE: &str = "addenda.toml";

#[derive(Default, Serialize, Deserialize)]
struct AddendaFile {
    #[serde(default, rename = "addendum")]
    addenda: Vec<Addendum>,
}

/// The folder holding the addenda of one revision (it may not exist yet).
pub fn addenda_dir(project: &Project, number: &str, revision: &str) -> PathBuf {
    project.part_dir(number).join(ADDENDA_DIR).join(revision)
}

/// The files added after the release of a revision, oldest first (empty when there are none).
pub fn addenda(project: &Project, number: &str, revision: &str) -> Result<Vec<Addendum>> {
    ensure!(safe_name(number) && safe_name(revision), "invalid part number or revision");
    let path = addenda_dir(project, number, revision).join(ADDENDA_FILE);
    if !path.is_file() {
        return Ok(Vec::new());
    }
    Ok(read_toml::<AddendaFile>(&path)?.addenda)
}

/// Adds files to a released or obsolete engineering revision without revising it. Each file is
/// copied read-only into the addenda folder and recorded with its checksum, the time, the user
/// and `note`. A name that is already an addendum of that revision is refused (addenda are
/// never replaced).
pub fn add_addenda(
    project: &Project,
    number: &str,
    revision_id: &str,
    sources: &[PathBuf],
    note: &str,
) -> Result<Vec<Addendum>> {
    project.ensure_own(number)?;
    let revision = project.revision(number, revision_id)?;
    ensure!(
        revision.state != RevisionState::InWork,
        "{number} {revision_id} is in work; add the files to the revision itself"
    );
    let directory = addenda_dir(project, number, revision_id);
    let added = store_addenda(project, &directory, sources, note, &[ADDENDA_FILE])?;
    let files: Vec<RevisionFile> = added
        .iter()
        .map(|item| RevisionFile {
            name: item.name.clone(),
            sha256: item.sha256.clone(),
        })
        .collect();
    let mut comment = added.iter().map(|item| item.name.clone()).collect::<Vec<_>>().join(", ");
    if !note.trim().is_empty() {
        comment = format!("{comment}: {}", note.trim());
    }
    project.log_event(number, HistoryAction::AddendumAdded, revision_id, "", &comment, &files);
    Ok(added)
}

/// Copies `sources` into `directory` and appends them to its `addenda.toml`. `reserved` names
/// cannot be used. Shared with the addenda of manufacturing revisions.
pub(crate) fn store_addenda(
    project: &Project,
    directory: &Path,
    sources: &[PathBuf],
    note: &str,
    reserved: &[&str],
) -> Result<Vec<Addendum>> {
    ensure!(!sources.is_empty(), "no files to add");
    let list_path = directory.join(ADDENDA_FILE);
    let mut list: AddendaFile = if list_path.is_file() {
        read_toml(&list_path)?
    } else {
        AddendaFile::default()
    };
    let mut names = Vec::new();
    for source in sources {
        ensure!(source.is_file(), "source file does not exist: {}", source.display());
        let name = source
            .file_name()
            .and_then(|name| name.to_str())
            .context("source file name is not UTF-8")?
            .to_owned();
        ensure!(
            safe_name(&name) && !reserved.contains(&name.as_str()),
            "invalid file name: {name}"
        );
        ensure!(
            !names.contains(&name) && !list.addenda.iter().any(|item| item.name == name),
            "{name} was already added after the release; give the new file another name"
        );
        names.push(name);
    }
    fs::create_dir_all(directory)?;
    let user = project.user();
    let time = now();
    let mut added = Vec::new();
    for (source, name) in sources.iter().zip(names) {
        let target = directory.join(&name);
        fs::copy(source, &target).with_context(|| format!("copying {}", source.display()))?;
        let sha256 = Project::hash_file(&target)?;
        set_writable(&target, false)?;
        added.push(Addendum {
            name,
            sha256,
            added: time.clone(),
            user: user.clone(),
            note: note.trim().to_owned(),
        });
    }
    list.addenda.extend(added.iter().cloned());
    write_toml(&list_path, &list)?;
    Ok(added)
}

/// Information lines about the addenda of a revision for `verify`: each file with who added it
/// when, or that it changed or is missing. Never counted as release problems.
pub fn addenda_info(project: &Project, number: &str, revision: &str) -> Vec<String> {
    let directory = addenda_dir(project, number, revision);
    addenda(project, number, revision)
        .unwrap_or_default()
        .into_iter()
        .map(|item| {
            let status = match Project::hash_file(directory.join(&item.name)) {
                Ok(hash) if hash == item.sha256 => "",
                Ok(_) => " (CHANGED: checksum differs)",
                Err(_) => " (MISSING)",
            };
            format!(
                "{number} {revision}: {} added after release by {} at {}{}{status}",
                item.name,
                item.user,
                item.added,
                if item.note.is_empty() {
                    String::new()
                } else {
                    format!(" - {}", item.note)
                }
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::model::{PartKind, ProjectConfig};

    #[test]
    fn addenda_are_stored_beside_a_released_revision_and_keep_verify_ok() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let config = ProjectConfig {
            user: "Norm Tester".to_owned(),
            ..ProjectConfig::default()
        };
        let project = Project::initialize(temp.path().join("project"), config)?;
        let model = temp.path().join("bolt.sc");
        fs::write(&model, b"model")?;
        let bolt = project.create_part("Bolt", PartKind::Part, "TEL-0001_bolt", "", &[model])?;
        let report = temp.path().join("test-report.pdf");
        fs::write(&report, b"%PDF report")?;

        // In-work revisions take normal files instead.
        assert!(add_addenda(&project, &bolt.number, "A.1", &[report.clone()], "").is_err());

        project.release_tree(&bolt.number, "A.1", false)?;
        let added = add_addenda(&project, &bolt.number, "A.1", &[report.clone()], "Load test")?;
        assert_eq!(added.len(), 1);
        assert_eq!(added[0].user, "Norm Tester");
        assert_eq!(added[0].note, "Load test");
        let stored = addenda_dir(&project, &bolt.number, "A.1").join("test-report.pdf");
        assert!(stored.is_file());
        assert!(fs::metadata(&stored)?.permissions().readonly());
        assert_eq!(addenda(&project, &bolt.number, "A.1")?, added);
        // The same name again is refused.
        assert!(add_addenda(&project, &bolt.number, "A.1", &[report], "").is_err());

        // The addenda folder is not a revision, and the release stays valid.
        let revisions = project.revisions(&bolt.number)?;
        assert_eq!(revisions.len(), 1);
        let verify = crate::core::release::verify_release(&project, &bolt.number, "A.1")?;
        assert!(verify.ok(), "{:?}", verify.problems);
        assert_eq!(verify.info.len(), 1);
        assert!(verify.info[0].contains("test-report.pdf added after release"));
        assert_eq!(
            project.history(&bolt.number)?.last().unwrap().action,
            HistoryAction::AddendumAdded
        );

        // Deleting the part moves the addenda with it.
        let deleted = project.delete_part(&bolt.number)?;
        assert!(deleted.join(ADDENDA_DIR).join("A.1").join("test-report.pdf").is_file());
        Ok(())
    }
}
