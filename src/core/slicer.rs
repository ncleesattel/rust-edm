//! The PrusaSlicer round trip of the manufacturing data, through a work folder:
//!
//! 1. [`mfg_checkout`] copies the files of the in-work manufacturing revision into a folder (the
//!    engineering `model.3mf` as `<stem>_print.3mf` when there is no manufacturing 3MF yet),
//!    records their checksums in `.edm/mfg-workspace.toml` and locks the manufacturing data
//!    (`parts/<number>/mfg-lock.toml`). It starts `M1.1` (or the next major revision after a
//!    manufacturing release) when there is no in-work revision.
//! 2. [`open_in_prusaslicer`] starts PrusaSlicer on the 3MF. PrusaSlicer has no API: the user
//!    saves the project (3MF) and exports the G-code into the same folder.
//! 3. [`mfg_checkin`] stores new or changed `.3mf`, `.gcode`, `.bgcode` and `.stl` files as the
//!    next manufacturing iteration (`M1.1` → `M1.2`), skips unchanged ones and releases the lock.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use super::history::HistoryAction;
use super::manufacturing::{self as mfg, MFG_LOCK_FILE};
use super::model::{MfgRevision, RevisionFile, RevisionState};
use super::project::{Project, now, read_toml, set_writable, write_toml};

pub const MFG_WORKSPACE_FILE: &str = "mfg-workspace.toml";
/// File types a check-in picks up from the work folder.
pub const SLICER_EXTENSIONS: &[&str] = &["3mf", "gcode", "bgcode", "stl"];

/// `.edm/mfg-workspace.toml`: which part and manufacturing revision the folder holds.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct MfgWorkspace {
    /// The project folder (canonical path).
    pub project: String,
    pub number: String,
    /// The manufacturing revision the files came from (updated by each check-in).
    pub revision: String,
    /// The 3MF to open in PrusaSlicer.
    #[serde(default)]
    pub model: String,
    /// The files as copied out (name in the folder and checksum).
    #[serde(default, rename = "file")]
    pub files: Vec<RevisionFile>,
}

#[derive(Serialize, Deserialize)]
struct MfgLock {
    workspace: String,
    created: String,
}

/// What a check-in stored.
#[derive(Clone, Debug)]
pub struct MfgCheckin {
    pub number: String,
    /// The new iteration; `None` when nothing changed.
    pub revision: Option<MfgRevision>,
    /// The new or changed files that were stored.
    pub stored: Vec<String>,
    /// Hints, e.g. that no G-code was found in the folder.
    pub hints: Vec<String>,
}

fn manifest_path(work: &Path) -> PathBuf {
    work.join(".edm").join(MFG_WORKSPACE_FILE)
}

pub fn is_mfg_workspace(work: &Path) -> bool {
    manifest_path(work).is_file()
}

pub fn read_mfg_workspace(work: &Path) -> Result<MfgWorkspace> {
    read_toml(&manifest_path(work))
        .with_context(|| format!("{} is not a manufacturing work folder", work.display()))
}

fn is_slicer_file(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| SLICER_EXTENSIONS.iter().any(|known| ext.eq_ignore_ascii_case(known)))
}

fn has_extension(name: &str, extension: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case(extension))
}

/// The in-work manufacturing revision, started when there is none: `M1.1` on the latest
/// released engineering revision, or the next major revision after a manufacturing release.
fn in_work_revision(project: &Project, number: &str) -> Result<MfgRevision> {
    match mfg::latest_mfg(project, number)? {
        Some(revision) if revision.state == RevisionState::InWork => Ok(revision),
        Some(_) => mfg::revise_mfg(project, number, None, "Started for PrusaSlicer"),
        None => {
            let engineering = project
                .revisions(number)?
                .into_iter()
                .rev()
                .find(|revision| revision.state == RevisionState::Released)
                .with_context(|| {
                    format!("{number} has no released engineering revision; release it before manufacturing")
                })?;
            mfg::create_mfg(project, number, &engineering.id, "")
        }
    }
}

/// Copies the manufacturing data of `number` into `work` for PrusaSlicer and locks it. Returns
/// the 3MF to open. Checking out again into the same folder just returns its 3MF.
pub fn mfg_checkout(project: &Project, number: &str, work: &Path) -> Result<PathBuf> {
    project.ensure_own(number)?;
    let root = project.root().canonicalize()?.to_string_lossy().into_owned();
    if work.exists() {
        ensure!(work.is_dir(), "{} is not a folder", work.display());
        ensure!(
            !work.join(".edm").join("workspace.toml").exists(),
            "{} is a SolidCraft workspace; use a separate folder for manufacturing",
            work.display()
        );
        if is_mfg_workspace(work) {
            let manifest = read_mfg_workspace(work)?;
            ensure!(
                manifest.project == root && manifest.number == number,
                "{} already holds {} (project {}); choose another folder",
                work.display(),
                manifest.number,
                manifest.project
            );
            if mfg::mfg_lock_owner(project, number).as_deref() == Some(work.canonicalize()?.as_path()) {
                return Ok(work.join(&manifest.model));
            }
        } else {
            ensure!(
                fs::read_dir(work)?.next().is_none(),
                "{} is not empty; choose a new or empty folder",
                work.display()
            );
        }
    }
    if let Some(owner) = mfg::mfg_lock_owner(project, number) {
        bail!(
            "the manufacturing data of {number} is already checked out to {}",
            owner.display()
        );
    }
    let revision = in_work_revision(project, number)?;
    let part = project.part(number)?;
    fs::create_dir_all(work.join(".edm"))?;
    let work_canonical = work.canonicalize()?;
    // Leftovers of an earlier round trip are replaced by the current files.
    let source_dir = mfg::mfg_revision_dir(project, number, &revision.id);
    let mut files = Vec::new();
    for file in &revision.files {
        let target = work.join(&file.name);
        if target.exists() {
            set_writable(&target, true)?;
        }
        fs::copy(source_dir.join(&file.name), &target)
            .with_context(|| format!("copying {}", file.name))?;
        set_writable(&target, true)?;
        files.push(file.clone());
    }
    let model = match revision.files.iter().find(|file| has_extension(&file.name, "3mf")) {
        Some(file) => file.name.clone(),
        None => {
            let source = project
                .revision_dir(number, &revision.engineering)
                .join("model.3mf");
            ensure!(
                source.is_file(),
                "{number} {} has no model.3mf to slice (make previews, or add a 3MF with mfg-add)",
                revision.engineering
            );
            let name = format!("{}_print.3mf", part.file_stem);
            let target = work.join(&name);
            if target.exists() {
                set_writable(&target, true)?;
            }
            fs::copy(&source, &target).with_context(|| format!("copying {}", source.display()))?;
            set_writable(&target, true)?;
            files.push(RevisionFile {
                name: name.clone(),
                sha256: Project::hash_file(&target)?,
            });
            name
        }
    };
    write_toml(
        &manifest_path(work),
        &MfgWorkspace {
            project: root,
            number: number.to_owned(),
            revision: revision.id.clone(),
            model: model.clone(),
            files,
        },
    )?;
    let workspace = work_canonical.to_string_lossy().into_owned();
    write_toml(
        &project.part_dir(number).join(MFG_LOCK_FILE),
        &MfgLock {
            workspace: workspace.clone(),
            created: now(),
        },
    )?;
    project.log_event(
        number,
        HistoryAction::CheckedOut,
        &revision.id,
        &workspace,
        "manufacturing work folder",
        &[],
    );
    Ok(work.join(model))
}

/// Stores the new and changed slicer files of the work folder as the next manufacturing
/// iteration and releases the manufacturing lock. Nothing is stored when nothing changed.
pub fn mfg_checkin(project: &Project, work: &Path) -> Result<MfgCheckin> {
    let mut manifest = read_mfg_workspace(work)?;
    let root = project.root().canonicalize()?.to_string_lossy().into_owned();
    ensure!(
        manifest.project == root,
        "{} belongs to project {}",
        work.display(),
        manifest.project
    );
    let number = manifest.number.clone();
    project.ensure_own(&number)?;
    let work_canonical = work.canonicalize()?;
    let owner = mfg::mfg_lock_owner(project, &number);
    if let Some(owner) = &owner {
        ensure!(
            owner == &work_canonical,
            "the manufacturing data of {number} is checked out to {}, not this folder",
            owner.display()
        );
    }
    let mut changed = Vec::new();
    let mut names = Vec::new();
    let mut entries: Vec<_> = fs::read_dir(work)?.flatten().collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !path.is_file() || !is_slicer_file(&name) {
            continue;
        }
        names.push(name.clone());
        let hash = Project::hash_file(&path)?;
        if !manifest.files.iter().any(|file| file.name == name && file.sha256 == hash) {
            changed.push((path, name, hash));
        }
    }
    let mut hints = Vec::new();
    if !names.iter().any(|name| has_extension(name, "gcode") || has_extension(name, "bgcode")) {
        hints.push(format!(
            "no G-code in {}; export it from PrusaSlicer into this folder and check in again",
            work.display()
        ));
    }
    let mut stored = Vec::new();
    let mut revision = None;
    if !changed.is_empty() {
        let latest = mfg::latest_mfg(project, &number)?
            .with_context(|| format!("{number} has no manufacturing revision"))?;
        ensure!(
            latest.id == manifest.revision && latest.state == RevisionState::InWork,
            "the manufacturing data of {number} changed since this folder was checked out ({} is now {} {:?}); check out again",
            manifest.revision,
            latest.id,
            latest.state
        );
        let sources: Vec<(PathBuf, String)> =
            changed.iter().map(|(path, name, _)| (path.clone(), name.clone())).collect();
        stored = changed.iter().map(|(_, name, _)| name.clone()).collect();
        let new = mfg::store_mfg_iteration(
            project,
            &number,
            &sources,
            &format!("Checked in from PrusaSlicer work folder: {}", stored.join(", ")),
        )?;
        for (_, name, hash) in &changed {
            manifest.files.retain(|file| &file.name != name);
            manifest.files.push(RevisionFile {
                name: name.clone(),
                sha256: hash.clone(),
            });
        }
        manifest.files.sort_by(|a, b| a.name.cmp(&b.name));
        manifest.revision = new.id.clone();
        write_toml(&manifest_path(work), &manifest)?;
        revision = Some(new);
    }
    if owner.is_some() {
        fs::remove_file(project.part_dir(&number).join(MFG_LOCK_FILE))?;
        let id = revision.as_ref().map_or(manifest.revision.clone(), |rev| rev.id.clone());
        project.log_event(
            &number,
            HistoryAction::LockReleased,
            &id,
            &work_canonical.to_string_lossy(),
            "manufacturing work folder",
            &[],
        );
    }
    Ok(MfgCheckin {
        number,
        revision,
        stored,
        hints,
    })
}

/// The work folder the GUI uses for a part: `$XDG_CACHE_HOME/rust-edm/mfg/<project>-<number>`.
/// It is reused for every round trip of that part.
pub fn default_mfg_dir(project: &Project, number: &str) -> Result<PathBuf> {
    let cache = match std::env::var_os("XDG_CACHE_HOME") {
        Some(path) if !path.is_empty() => PathBuf::from(path),
        _ => PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?).join(".cache"),
    };
    let name: String = project
        .config
        .name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' })
        .collect();
    let name = name.trim_matches('-');
    let name = if name.is_empty() { "project" } else { name };
    Ok(cache.join("rust-edm").join("mfg").join(format!("{name}-{number}")))
}

/// Releases the manufacturing lock without storing anything (the work folder stays as it is).
pub fn mfg_unlock(project: &Project, number: &str) -> Result<()> {
    let path = project.part_dir(number).join(MFG_LOCK_FILE);
    if path.exists() {
        fs::remove_file(path)?;
        project.log_event(number, HistoryAction::LockReleased, "", "", "manufacturing work folder", &[]);
    }
    Ok(())
}

/// The command used when no PrusaSlicer command is configured: the flatpak from Flathub.
pub const DEFAULT_PRUSASLICER: &str = "flatpak run com.prusa3d.PrusaSlicer";

/// The PrusaSlicer command line: the configured one, else [`DEFAULT_PRUSASLICER`].
/// [`detect_prusaslicer`] finds an installed one for the settings ("Use found").
pub fn resolve_prusaslicer(configured: &str) -> String {
    match configured.trim() {
        "" => DEFAULT_PRUSASLICER.to_owned(),
        command => command.to_owned(),
    }
}

/// Whether `program` is a path to a file or a name found on the `PATH`.
fn program_exists(program: &str) -> bool {
    let path = Path::new(program);
    if path.components().count() > 1 {
        return path.is_file();
    }
    std::env::var_os("PATH").is_some_and(|paths| {
        std::env::split_paths(&paths).any(|directory| directory.join(program).is_file())
    })
}

pub fn detect_prusaslicer() -> Option<String> {
    let directories = super::solidcraft::application_dirs();
    if let Some(exec) = super::solidcraft::find_desktop_exec(&directories, |name| {
        name.contains("prusaslicer") || name.contains("prusa-slicer")
    }) {
        return Some(exec);
    }
    let path = std::env::var_os("PATH")?;
    for directory in std::env::split_paths(&path) {
        for name in ["prusa-slicer", "PrusaSlicer"] {
            if directory.join(name).is_file() {
                return Some(directory.join(name).to_string_lossy().into_owned());
            }
        }
    }
    None
}

/// Starts PrusaSlicer on a file without waiting for it to exit.
pub fn open_in_prusaslicer(project: &Project, file: &Path) -> Result<()> {
    ensure!(file.is_file(), "{} does not exist", file.display());
    let command = resolve_prusaslicer(&project.config.prusaslicer);
    let arguments = super::solidcraft::exec_arguments(&command);
    let (program, rest) = arguments.split_first().context("the PrusaSlicer command is empty")?;
    ensure!(
        program_exists(program),
        "{program} not found; set the PrusaSlicer command in Settings (prusaslicer in edm-project.toml, default: {DEFAULT_PRUSASLICER})"
    );
    super::solidcraft::spawn_detached(
        Command::new(program)
            .args(rest)
            .arg(file)
            .current_dir(file.parent().unwrap_or(Path::new("."))),
    )
    .with_context(|| format!("starting PrusaSlicer ({program})"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::manufacturing::tests::released_part;

    /// A released part whose A.1 has a (fake) generated `model.3mf`.
    fn part_with_3mf(root: &Path) -> Result<(Project, String)> {
        let (project, number) = released_part(root)?;
        let directory = project.revision_dir(&number, "A.1");
        set_writable(&directory, true)?;
        fs::write(directory.join("model.3mf"), b"3mf from engineering")?;
        set_writable(&directory, false)?;
        Ok((project, number))
    }

    #[test]
    fn checkout_edit_and_checkin_store_the_next_iteration() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let (project, number) = part_with_3mf(temp.path())?;
        let work = temp.path().join("print");
        let model = mfg_checkout(&project, &number, &work)?;
        assert_eq!(model, work.join("TEL-0001_bracket_print.3mf"));
        assert_eq!(fs::read(&model)?, b"3mf from engineering");
        assert!(project.part_dir(&number).join(MFG_LOCK_FILE).is_file());
        // M1.1 was started on the released A.1.
        let first = mfg::latest_mfg(&project, &number)?.unwrap();
        assert_eq!((first.id.as_str(), first.engineering.as_str()), ("M1.1", "A.1"));
        // Locked: no second check-out elsewhere, no file changes, no release.
        let error = format!("{:#}", mfg_checkout(&project, &number, &temp.path().join("other")).unwrap_err());
        assert!(error.contains("already checked out"), "{error}");
        assert!(mfg::add_mfg_files(&project, &number, &[model.clone()]).is_err());
        assert!(mfg::release_mfg(&project, &number, "M1.1").is_err());
        // Checking out into the same folder again is fine.
        assert_eq!(mfg_checkout(&project, &number, &work)?, model);

        // "PrusaSlicer" saves the project and exports G-code.
        fs::write(&model, b"3mf with print settings")?;
        fs::write(work.join("TEL-0001_bracket.gcode"), b"G28\nG1 X10")?;
        fs::write(work.join("notes.txt"), b"ignored")?;
        let checkin = mfg_checkin(&project, &work)?;
        let revision = checkin.revision.expect("a new iteration");
        assert_eq!(revision.id, "M1.2");
        assert_eq!(checkin.stored, vec!["TEL-0001_bracket.gcode", "TEL-0001_bracket_print.3mf"]);
        assert!(checkin.hints.is_empty());
        assert_eq!(revision.files.len(), 2);
        assert_eq!(
            fs::read(mfg::mfg_revision_dir(&project, &number, "M1.2").join("TEL-0001_bracket_print.3mf"))?,
            b"3mf with print settings"
        );
        assert!(!project.part_dir(&number).join(MFG_LOCK_FILE).exists());

        // Nothing changed: nothing stored.
        let again = mfg_checkin(&project, &work)?;
        assert!(again.revision.is_none());
        assert!(again.stored.is_empty());
        assert_eq!(mfg::latest_mfg(&project, &number)?.unwrap().id, "M1.2");

        // The next check-out starts from the manufacturing 3MF, not the engineering one.
        let model = mfg_checkout(&project, &number, &work)?;
        assert_eq!(fs::read(&model)?, b"3mf with print settings");
        assert!(work.join("TEL-0001_bracket.gcode").is_file());
        Ok(())
    }

    #[test]
    fn checkin_without_gcode_gives_a_hint_and_folders_are_checked() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let (project, number) = part_with_3mf(temp.path())?;
        let busy = temp.path().join("busy");
        fs::create_dir_all(&busy)?;
        fs::write(busy.join("other.txt"), b"x")?;
        assert!(mfg_checkout(&project, &number, &busy).is_err());
        let work = temp.path().join("print");
        let model = mfg_checkout(&project, &number, &work)?;
        fs::write(&model, b"changed")?;
        let checkin = mfg_checkin(&project, &work)?;
        assert_eq!(checkin.revision.unwrap().id, "M1.2");
        assert_eq!(checkin.hints.len(), 1);
        assert!(checkin.hints[0].contains("no G-code"));
        Ok(())
    }

    #[test]
    fn a_configured_slicer_program_is_started_with_the_file() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir()?;
        let (mut project, number) = part_with_3mf(temp.path())?;
        let marker = temp.path().join("opened.txt");
        let script = temp.path().join("fake-slicer");
        fs::write(&script, format!("#!/bin/sh\necho \"$1\" > '{}'\n", marker.display()))?;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755))?;
        let mut config = project.config.clone();
        config.prusaslicer = script.display().to_string();
        project.save_config(config)?;
        assert_eq!(resolve_prusaslicer(&project.config.prusaslicer), script.display().to_string());
        let model = mfg_checkout(&project, &number, &temp.path().join("print"))?;
        open_in_prusaslicer(&project, &model)?;
        for _ in 0..50 {
            if marker.is_file() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert_eq!(fs::read_to_string(&marker)?.trim(), model.display().to_string());
        Ok(())
    }

    #[test]
    fn the_flatpak_is_the_default_and_a_configured_command_wins() {
        assert_eq!(resolve_prusaslicer(""), "flatpak run com.prusa3d.PrusaSlicer");
        assert_eq!(resolve_prusaslicer("  "), DEFAULT_PRUSASLICER);
        assert_eq!(resolve_prusaslicer(" /opt/PrusaSlicer.AppImage "), "/opt/PrusaSlicer.AppImage");
    }

    #[test]
    fn a_missing_slicer_program_gives_a_clear_error() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let (mut project, number) = part_with_3mf(temp.path())?;
        let mut config = project.config.clone();
        config.prusaslicer = temp.path().join("no-such-slicer").display().to_string();
        project.save_config(config)?;
        let model = mfg_checkout(&project, &number, &temp.path().join("print"))?;
        let error = format!("{:#}", open_in_prusaslicer(&project, &model).unwrap_err());
        assert!(error.contains("not found; set the PrusaSlicer command in Settings"), "{error}");
        assert!(!program_exists("rust-edm-no-such-program"));
        assert!(program_exists("sh"));
        Ok(())
    }
}
