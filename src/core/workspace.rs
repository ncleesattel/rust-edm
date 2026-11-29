use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use super::project::{read_toml, set_writable, write_toml};
use super::scfile::{
    LinkTarget, PartResolver, part_number_from_path, read_sc, read_sc_resolved, rewrite_links_with,
    rewrite_part_links,
};
use super::{
    Baseline, BaselinePart, ParentUpdate, Part, PartKind, Project, Revision, RevisionState,
};

const MANIFEST: &str = ".edm/workspace.toml";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WorkspaceManifest {
    #[serde(alias = "vault")]
    pub project: String,
    pub configuration: String,
    pub entries: Vec<WorkspaceEntry>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WorkspaceEntry {
    pub number: String,
    /// Empty for a part that was registered from a new workspace file but not checked in yet.
    pub revision: String,
    pub files: Vec<WorkspaceFile>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WorkspaceFile {
    #[serde(alias = "vault_name")]
    pub project_name: String,
    pub workspace_name: String,
    pub sha256: String,
}

impl WorkspaceEntry {
    pub fn model(&self) -> Option<&WorkspaceFile> {
        self.files.iter().find(|file| is_model(&file.project_name))
    }
}

impl WorkspaceManifest {
    pub fn entry(&self, number: &str) -> Option<&WorkspaceEntry> {
        self.entries.iter().find(|entry| entry.number == number)
    }

    /// Path of a part's SolidCraft model inside the workspace.
    pub fn model_path(&self, workspace: &Path, number: &str) -> Option<PathBuf> {
        Some(workspace.join(&self.entry(number)?.model()?.workspace_name))
    }
}

fn is_model(name: &str) -> bool {
    name.to_ascii_lowercase().ends_with(".sc")
}

fn project_root(project: &Project) -> Result<String> {
    Ok(project
        .root()
        .canonicalize()?
        .to_string_lossy()
        .into_owned())
}

pub fn is_workspace(workspace: impl AsRef<Path>) -> bool {
    workspace.as_ref().join(MANIFEST).is_file()
}

fn open_or_create_manifest(
    project: &Project,
    workspace: &Path,
    configuration: &str,
) -> Result<WorkspaceManifest> {
    fs::create_dir_all(workspace.join(".edm"))?;
    let root = project_root(project)?;
    if is_workspace(workspace) {
        let manifest = read_manifest(workspace)?;
        ensure!(
            manifest.project == root,
            "workspace {} belongs to a different project ({})",
            workspace.display(),
            manifest.project
        );
        Ok(manifest)
    } else {
        Ok(WorkspaceManifest {
            project: root,
            configuration: configuration.to_owned(),
            entries: Vec::new(),
        })
    }
}

fn write_manifest(workspace: &Path, manifest: &WorkspaceManifest) -> Result<()> {
    write_toml(&workspace.join(MANIFEST), manifest)
}

/// Maps link paths to parts by their project file stems and their workspace file names.
fn link_resolver(project: &Project, manifest: &WorkspaceManifest) -> Result<PartResolver> {
    let mut parts = project.part_resolver()?;
    for entry in &manifest.entries {
        for file in &entry.files {
            if is_model(&file.workspace_name) {
                parts.add_file(&file.workspace_name, &entry.number);
            }
        }
    }
    Ok(parts)
}

/// Checks a part and everything it uses out into a workspace and locks them for editing.
/// A workspace that already belongs to the same project is extended, not replaced.
pub fn checkout(
    project: &Project,
    number: &str,
    workspace: impl AsRef<Path>,
    configuration: &str,
) -> Result<WorkspaceManifest> {
    bring_into_workspace(project, number, workspace.as_ref(), configuration, true)
}

/// Copies a part (and its children) into a workspace under its flat file name and records it in
/// the workspace manifest without locking it, e.g. to use it in a new assembly. Parts already in
/// the workspace are kept as they are. A changed part is locked when it is checked in.
pub fn add_to_workspace(
    project: &Project,
    number: &str,
    workspace: impl AsRef<Path>,
    configuration: &str,
) -> Result<WorkspaceManifest> {
    bring_into_workspace(project, number, workspace.as_ref(), configuration, false)
}

fn bring_into_workspace(
    project: &Project,
    number: &str,
    workspace: &Path,
    configuration: &str,
    lock: bool,
) -> Result<WorkspaceManifest> {
    project.ensure_not_build()?;
    let mut manifest = open_or_create_manifest(project, workspace, configuration)?;
    let first_new = manifest.entries.len();
    let result = checkout_part(
        project,
        number,
        workspace,
        configuration,
        lock,
        &mut manifest,
        &mut BTreeSet::new(),
    );
    relink_entries(project, &mut manifest, first_new, workspace)?;
    protect_external_entries(project, &manifest, workspace)?;
    write_manifest(workspace, &manifest)?;
    result?;
    Ok(manifest)
}

/// Workspace copies of parts from other projects are read-only: they are used, not edited.
fn protect_external_entries(
    project: &Project,
    manifest: &WorkspaceManifest,
    workspace: &Path,
) -> Result<()> {
    for entry in &manifest.entries {
        if project.is_external(&entry.number) {
            for file in &entry.files {
                let path = workspace.join(&file.workspace_name);
                if path.is_file() {
                    set_writable(&path, false)?;
                }
            }
        }
    }
    Ok(())
}

/// Removes a part from a workspace: deletes its workspace files, drops it from the manifest and
/// releases its lock, so the next check-in neither stores nor re-registers it. Refused when another
/// part of the workspace links to it, or when its workspace copy has changes that were not checked
/// in (unless `discard_changes`). Parts it uses stay in the workspace.
pub fn remove_from_workspace(
    project: &Project,
    number: &str,
    workspace: impl AsRef<Path>,
    discard_changes: bool,
) -> Result<()> {
    let workspace = workspace.as_ref();
    let mut manifest = read_manifest(workspace)?;
    removable_entry(project, number, workspace, &manifest, discard_changes)?;
    drop_entries(project, workspace, &mut manifest, &[number.to_owned()])?;
    Ok(())
}

/// Deletes the workspace files of the entries for `numbers` (their tracked files and the
/// generated `<stem>_model.3mf`/`<stem>_iso.png`), drops them from the manifest and releases
/// their locks held by this workspace. Returns the numbers that were dropped.
fn drop_entries(
    project: &Project,
    workspace: &Path,
    manifest: &mut WorkspaceManifest,
    numbers: &[String],
) -> Result<Vec<String>> {
    let canonical = workspace.canonicalize()?;
    let mut dropped = Vec::new();
    for number in numbers {
        let Some(index) = manifest.entries.iter().position(|entry| &entry.number == number) else {
            continue;
        };
        let entry = manifest.entries.remove(index);
        let mut names: Vec<String> = entry.files.iter().map(|file| file.workspace_name.clone()).collect();
        if let Ok(part) = project.part(number) {
            names.push(format!("{}_model.3mf", part.file_stem));
            names.push(format!("{}_iso.png", part.file_stem));
        }
        for name in names {
            // Only plain file names inside the workspace are ever deleted.
            let mut components = Path::new(&name).components();
            if !matches!((components.next(), components.next()), (Some(std::path::Component::Normal(_)), None)) {
                continue;
            }
            let path = workspace.join(&name);
            if fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_file()) {
                set_writable(&path, true)?;
                fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
            }
        }
        if project.lock_owner(number)? == Some(canonical.clone()) {
            project.clear_lock(number)?;
        }
        dropped.push(number.clone());
    }
    write_manifest(workspace, manifest)?;
    Ok(dropped)
}

/// Every file in the workspace folder (relative paths, sorted), without `.edm/` and without
/// following symbolic links (a link itself is listed as a file).
fn workspace_files(workspace: &Path) -> Result<Vec<PathBuf>> {
    fn walk(root: &Path, directory: &Path, files: &mut Vec<PathBuf>) -> Result<()> {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let path = entry.path();
            let relative = path.strip_prefix(root).unwrap_or(&path).to_path_buf();
            if relative == Path::new(".edm") {
                continue;
            }
            let kind = entry.file_type()?;
            if kind.is_dir() {
                walk(root, &path, files)?;
            } else {
                files.push(relative);
            }
        }
        Ok(())
    }
    let mut files = Vec::new();
    walk(workspace, workspace, &mut files)?;
    files.sort();
    Ok(files)
}

/// What [`wipe_workspace`] deletes (or deleted).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WipePreview {
    /// Tracked files with changes that were never checked in (relative paths).
    pub changed: Vec<PathBuf>,
    /// Files rust-edm doesn't track, including new SolidCraft files (relative paths).
    pub untracked: Vec<PathBuf>,
    /// Number of tracked files (unchanged ones included) in the workspace.
    pub tracked: usize,
    /// The parts in the workspace; they are unlocked.
    pub parts: Vec<String>,
}

impl WipePreview {
    pub fn is_empty(&self) -> bool {
        self.untracked.is_empty() && self.tracked == 0 && self.parts.is_empty()
    }
}

/// Lists what [`wipe_workspace`] would delete. Only folders that are workspaces of `project` are
/// accepted.
pub fn wipe_preview(project: &Project, workspace: impl AsRef<Path>) -> Result<WipePreview> {
    let workspace = workspace.as_ref();
    ensure!(
        is_workspace(workspace),
        "{} is not a rust-edm workspace (it has no {MANIFEST})",
        workspace.display()
    );
    let manifest = read_manifest(workspace)?;
    ensure!(
        manifest.project == project_root(project)?,
        "workspace {} belongs to a different project ({})",
        workspace.display(),
        manifest.project
    );
    let mut preview = WipePreview::default();
    let mut tracked = BTreeSet::new();
    for entry in &manifest.entries {
        preview.parts.push(entry.number.clone());
        for file in &entry.files {
            let path = workspace.join(&file.workspace_name);
            tracked.insert(PathBuf::from(&file.workspace_name));
            if !fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_file()) {
                continue;
            }
            preview.tracked += 1;
            if entry.revision.is_empty() || Project::hash_file(&path)? != file.sha256 {
                preview.changed.push(PathBuf::from(&file.workspace_name));
            }
        }
        // Previews generated by a check-in count as tracked too.
        if let Ok(part) = project.part(&entry.number) {
            for name in [format!("{}_model.3mf", part.file_stem), format!("{}_iso.png", part.file_stem)] {
                if tracked.insert(PathBuf::from(&name)) && workspace.join(&name).is_file() {
                    preview.tracked += 1;
                }
            }
        }
    }
    preview.untracked = workspace_files(workspace)?
        .into_iter()
        .filter(|file| !tracked.contains(file))
        .collect();
    preview.changed.sort();
    Ok(preview)
}

/// Empties a workspace: deletes every tracked and untracked file (also changes that were never
/// checked in), unlocks its parts and empties its manifest. `.edm/` stays, nothing outside the
/// folder is touched and symbolic links are removed, not followed. Returns what was deleted.
pub fn wipe_workspace(project: &Project, workspace: impl AsRef<Path>) -> Result<WipePreview> {
    let workspace = workspace.as_ref();
    let preview = wipe_preview(project, workspace)?;
    let mut manifest = read_manifest(workspace)?;
    let numbers: Vec<String> = manifest.entries.iter().map(|entry| entry.number.clone()).collect();
    drop_entries(project, workspace, &mut manifest, &numbers)?;
    let mut folders = BTreeSet::new();
    for file in &preview.untracked {
        let path = workspace.join(file);
        let Ok(metadata) = fs::symlink_metadata(&path) else {
            continue;
        };
        if metadata.is_file() {
            set_writable(&path, true)?;
        }
        fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
        let mut parent = file.parent();
        while let Some(folder) = parent.filter(|folder| !folder.as_os_str().is_empty()) {
            folders.insert(folder.to_path_buf());
            parent = folder.parent();
        }
    }
    // Sub-folders that are empty now go too (deepest first).
    for folder in folders.iter().rev() {
        let _ = fs::remove_dir(workspace.join(folder));
    }
    Ok(preview)
}

/// The manifest index of `number`, after checking that it can be removed from the workspace.
fn removable_entry(
    project: &Project,
    number: &str,
    workspace: &Path,
    manifest: &WorkspaceManifest,
    discard_changes: bool,
) -> Result<usize> {
    ensure!(
        manifest.project == project_root(project)?,
        "workspace belongs to a different project"
    );
    let index = manifest
        .entries
        .iter()
        .position(|entry| entry.number == number)
        .with_context(|| format!("{number} is not in workspace {}", workspace.display()))?;
    let parts = link_resolver(project, manifest)?;
    let users: Vec<&str> = manifest
        .entries
        .iter()
        .filter(|entry| entry.number != number)
        .filter(|entry| {
            entry
                .model()
                .and_then(|model| {
                    read_sc_resolved(workspace.join(&model.workspace_name), &parts).ok()
                })
                .is_some_and(|document| document.bom.iter().any(|child| child.number == number))
        })
        .map(|entry| entry.number.as_str())
        .collect();
    ensure!(
        users.is_empty(),
        "{number} is used by {} in this workspace; remove it from that assembly or remove the assembly first",
        users.join(", ")
    );
    if !discard_changes {
        let entry = &manifest.entries[index];
        let mut changed = Vec::new();
        for file in &entry.files {
            let path = workspace.join(&file.workspace_name);
            if path.is_file() && (entry.revision.is_empty() || Project::hash_file(&path)? != file.sha256)
            {
                changed.push(file.workspace_name.as_str());
            }
        }
        ensure!(
            changed.is_empty(),
            "{number} has changes in the workspace that were not checked in ({}); check them in first or discard them",
            changed.join(", ")
        );
    }
    Ok(index)
}

/// Deletes a part from the project (see [`Project::delete_part`]). Its copies in `workspace` and in
/// the workspace it is checked out to are removed first; nothing changes if any of that is refused.
pub fn delete_part(
    project: &Project,
    number: &str,
    workspace: Option<&Path>,
    discard_changes: bool,
) -> Result<PathBuf> {
    let blockers = project.delete_blockers(number)?;
    ensure!(
        blockers.is_empty(),
        "{number} cannot be deleted because {}",
        blockers.join(" and ")
    );
    let mut candidates = Vec::new();
    if let Some(owner) = project.lock_owner(number)? {
        candidates.push(owner);
    }
    if let Some(workspace) = workspace.filter(|workspace| is_workspace(workspace)) {
        let workspace = workspace.canonicalize()?;
        if !candidates.contains(&workspace) {
            candidates.push(workspace);
        }
    }
    let root = project_root(project)?;
    let mut holding = Vec::new();
    for candidate in candidates {
        if !is_workspace(&candidate) {
            continue;
        }
        let manifest = read_manifest(&candidate)?;
        if manifest.project != root || manifest.entry(number).is_none() {
            continue;
        }
        removable_entry(project, number, &candidate, &manifest, discard_changes)?;
        holding.push(candidate);
    }
    for workspace in &holding {
        remove_from_workspace(project, number, workspace, discard_changes)?;
    }
    // A lock left behind by a workspace that no longer holds the part.
    project.clear_lock(number)?;
    project.delete_part(number)
}

/// Deletes an assembly together with the parts it contains (see [`Project::delete_tree_plan`]):
/// each one as by [`delete_part`], the assembly first. Contained parts used elsewhere or named in
/// a baseline stay. Returns the deleted numbers with their folders in `deleted/`, and the kept
/// parts with the reason.
pub fn delete_tree(
    project: &Project,
    number: &str,
    workspace: Option<&Path>,
    discard_changes: bool,
) -> Result<(Vec<(String, PathBuf)>, Vec<(String, String)>)> {
    let plan = project.delete_tree_plan(number)?;
    for part in &plan.delete {
        super::manufacturing::ensure_not_mfg_locked(project, part)?;
    }
    let mut deleted = Vec::new();
    for part in &plan.delete {
        let moved = delete_part(project, part, workspace, discard_changes)
            .map_err(|error| super::project::deleted_so_far(error, &deleted))?;
        deleted.push((part.clone(), moved));
    }
    Ok((deleted, plan.kept))
}

/// Copies a part tree into `destination` without locking anything, for viewing only.
/// All files are read-only and no workspace manifest is written, so it cannot be checked in.
pub fn open_read_only_view(
    project: &Project,
    number: &str,
    configuration: &str,
    destination: impl AsRef<Path>,
) -> Result<PathBuf> {
    let destination = destination.as_ref();
    if destination.exists() {
        ensure!(
            fs::read_dir(destination)?.next().is_none(),
            "{} is not empty",
            destination.display()
        );
    }
    fs::create_dir_all(destination)?;
    let mut manifest = WorkspaceManifest {
        project: project_root(project)?,
        configuration: configuration.to_owned(),
        entries: Vec::new(),
    };
    checkout_part(
        project,
        number,
        destination,
        configuration,
        false,
        &mut manifest,
        &mut BTreeSet::new(),
    )?;
    relink_entries(project, &mut manifest, 0, destination)?;
    for entry in &manifest.entries {
        for file in &entry.files {
            set_writable(&destination.join(&file.workspace_name), false)?;
        }
    }
    manifest
        .model_path(destination, number)
        .context("the part has no SolidCraft model")
}

/// A fresh folder for a read-only view, under `$XDG_CACHE_HOME/rust-edm/views`.
pub fn default_view_dir(project: &Project, number: &str) -> Result<PathBuf> {
    let cache = match std::env::var_os("XDG_CACHE_HOME") {
        Some(path) if !path.is_empty() => PathBuf::from(path),
        _ => PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?).join(".cache"),
    };
    let project_name = slug(&project.config.name, "project");
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S%.3f");
    Ok(cache
        .join("rust-edm")
        .join("views")
        .join(format!("{project_name}-{number}-{stamp}")))
}

fn checkout_part(
    project: &Project,
    number: &str,
    workspace: &Path,
    configuration: &str,
    lock: bool,
    manifest: &mut WorkspaceManifest,
    visited: &mut BTreeSet<String>,
) -> Result<()> {
    if !visited.insert(number.to_owned()) {
        return Ok(());
    }
    if let Some(index) = manifest.entries.iter().position(|entry| entry.number == number) {
        let entry = &manifest.entries[index];
        let known = !entry.revision.is_empty() && project.revision(number, &entry.revision).is_ok();
        if !entry.revision.is_empty() && entry_is_unchanged(workspace, entry) {
            // An untouched copy of a revision this project no longer has (the workspace was made
            // for an earlier project in the same folder), or of an older revision than the one
            // being checked out: replace it with a fresh copy of the selected revision.
            // External parts follow the release chosen for use, also without a lock.
            let stale = !known
                || ((lock || project.is_external(number))
                    && select_revision(project, number, configuration)
                        .is_ok_and(|selected| selected.id != entry.revision));
            if stale {
                let revision = select_revision(project, number, configuration)?;
                if lock {
                    project.lock_workspace(number, workspace)?;
                }
                let fresh = copy_revision(project, number, &revision, workspace)?;
                for old in &manifest.entries[index].files {
                    let path = workspace.join(&old.workspace_name);
                    let kept = fresh
                        .files
                        .iter()
                        .any(|file| file.workspace_name == old.workspace_name);
                    if !kept && path.is_file() {
                        set_writable(&path, true)?;
                        fs::remove_file(&path)
                            .with_context(|| format!("removing {}", path.display()))?;
                    }
                }
                manifest.entries[index] = fresh;
                for child in project.effective_bom(number, &revision)? {
                    checkout_part(
                        project,
                        &child.number,
                        workspace,
                        configuration,
                        lock,
                        manifest,
                        visited,
                    )?;
                }
                // Not in the caller's range of new entries, so relink it here; its children are
                // in the manifest by now.
                let parts = link_resolver(project, manifest)?;
                if rewrite_workspace_entry_links(&parts, manifest, index, workspace)? > 0 {
                    if let Some(model) = manifest.entries[index]
                        .files
                        .iter_mut()
                        .find(|file| is_model(&file.project_name))
                    {
                        model.sha256 = Project::hash_file(workspace.join(&model.workspace_name))?;
                    }
                }
                return Ok(());
            }
        } else if !entry.revision.is_empty() && !known {
            // Edited, but based on a revision that does not exist: keep the edits and treat them
            // as changes to the part's latest revision, so they can be checked in.
            let latest = project.latest_revision(number)?.id;
            eprintln!(
                "warning: the workspace copy of {number} was {} which is not in this project; its changes will be checked in on top of {latest}",
                entry.revision
            );
            manifest.entries[index].revision = latest;
        }
        let revision = manifest.entries[index].revision.clone();
        if lock {
            project.lock_workspace(number, workspace)?;
        }
        if !revision.is_empty() {
            let revision = project.revision(number, &revision)?;
            for child in project.effective_bom(number, &revision)? {
                checkout_part(
                    project,
                    &child.number,
                    workspace,
                    configuration,
                    lock,
                    manifest,
                    visited,
                )?;
            }
        }
        return Ok(());
    }
    let revision = select_revision(project, number, configuration)?;
    if lock {
        project.lock_workspace(number, workspace)?;
    }
    let entry = copy_revision(project, number, &revision, workspace)?;
    manifest.entries.push(entry);
    for child in project.effective_bom(number, &revision)? {
        checkout_part(
            project,
            &child.number,
            workspace,
            configuration,
            lock,
            manifest,
            visited,
        )?;
    }
    Ok(())
}

/// Copies the files of a revision into the workspace under their flat names (writable) and
/// returns the manifest entry describing them.
fn copy_revision(
    project: &Project,
    number: &str,
    revision: &Revision,
    workspace: &Path,
) -> Result<WorkspaceEntry> {
    let part = project.part(number)?;
    let source_dir = project.revision_dir(number, &revision.id);
    let mut entry = WorkspaceEntry {
        number: number.to_owned(),
        revision: revision.id.clone(),
        files: Vec::new(),
    };
    for file in &revision.files {
        let workspace_name = workspace_file_name(&part.file_stem, &file.name);
        let target = workspace.join(&workspace_name);
        if target.exists() {
            set_writable(&target, true)?;
        }
        fs::copy(source_dir.join(&file.name), &target)
            .with_context(|| format!("checking out {}", file.name))?;
        set_writable(&target, true)?;
        entry.files.push(WorkspaceFile {
            project_name: file.name.clone(),
            workspace_name,
            sha256: file.sha256.clone(),
        });
    }
    Ok(entry)
}

/// Whether every file of a checked-in workspace entry is still exactly as it was copied.
fn entry_is_unchanged(workspace: &Path, entry: &WorkspaceEntry) -> bool {
    entry.files.iter().all(|file| {
        let path = workspace.join(&file.workspace_name);
        path.is_file() && Project::hash_file(&path).is_ok_and(|hash| hash == file.sha256)
    })
}

/// Entries that name a revision the project doesn't have (e.g. a workspace left over from an
/// earlier project in the same folder) are pointed at the part's latest revision, so their files
/// are checked in on top of it. Returns the numbers that were changed.
fn adopt_missing_revisions(project: &Project, manifest: &mut WorkspaceManifest) -> Vec<String> {
    let mut adopted = Vec::new();
    for entry in &mut manifest.entries {
        if entry.revision.is_empty() || project.revision(&entry.number, &entry.revision).is_ok() {
            continue;
        }
        if let Ok(latest) = project.latest_revision(&entry.number) {
            eprintln!(
                "warning: the workspace copy of {} was {}, which is not in this project; checking it in on top of {}",
                entry.number, entry.revision, latest.id
            );
            entry.revision = latest.id;
            adopted.push(entry.number.clone());
        }
    }
    adopted
}

/// Points the links of newly copied entries at the flat workspace file names.
fn relink_entries(
    project: &Project,
    manifest: &mut WorkspaceManifest,
    first: usize,
    workspace: &Path,
) -> Result<()> {
    let parts = link_resolver(project, manifest)?;
    // Children first: a sub-assembly used in several places must have its own links (and so
    // its hash) settled before the assemblies that link to it record that hash.
    let order: Vec<usize> = checkin_order(project, &parts, workspace, manifest)
        .into_iter()
        .filter(|index| *index >= first)
        .collect();
    for index in order {
        if rewrite_workspace_entry_links(&parts, manifest, index, workspace)? > 0 {
            if let Some(model) = manifest.entries[index]
                .files
                .iter_mut()
                .find(|file| is_model(&file.project_name))
            {
                model.sha256 = Project::hash_file(workspace.join(&model.workspace_name))?;
            }
        }
    }
    Ok(())
}

/// A released revision of a top-level assembly. As the configuration `release:<number>:<revision>`
/// it shows the whole tree exactly as it was released.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseConfiguration {
    pub number: String,
    pub name: String,
    /// The full revision id, e.g. `A.3`.
    pub revision: String,
}

impl ReleaseConfiguration {
    /// The configuration string, e.g. `release:TEL-0008:A.3`.
    pub fn key(&self) -> String {
        format!("release:{}:{}", self.number, self.revision)
    }

    /// e.g. `TEL-0008 Telescope - Release A`.
    pub fn label(&self) -> String {
        format!("{} {} - Release {}", self.number, self.name, revision_letter(&self.revision))
    }
}

/// The revision letter of an id (`A` for `A.3`).
pub fn revision_letter(revision: &str) -> &str {
    revision.split_once('.').map_or(revision, |(major, _)| major)
}

/// The released revisions of every top-level assembly (one no other part's latest revision uses),
/// by number, then oldest release first.
pub fn release_configurations(project: &Project) -> Result<Vec<ReleaseConfiguration>> {
    let parts = project.list_parts()?;
    let mut used = BTreeSet::new();
    for part in &parts {
        if let Ok(latest) = project.latest_revision(&part.number) {
            for child in project.effective_bom(&part.number, &latest).unwrap_or_default() {
                if child.number != part.number {
                    used.insert(child.number);
                }
            }
        }
    }
    let mut releases = Vec::new();
    for part in parts {
        if part.kind != PartKind::Assembly || used.contains(&part.number) {
            continue;
        }
        for revision in project.revisions(&part.number)? {
            if revision.state == RevisionState::Released {
                releases.push(ReleaseConfiguration {
                    number: part.number.clone(),
                    name: part.name.clone(),
                    revision: revision.id,
                });
            }
        }
    }
    Ok(releases)
}

type ReleaseTreeCache = BTreeMap<(PathBuf, String, String), BTreeMap<String, String>>;

static RELEASE_TREES: std::sync::Mutex<ReleaseTreeCache> = std::sync::Mutex::new(BTreeMap::new());

/// Every part (number -> revision id) in the tree of a released revision, following the exact
/// revisions each assembly links to, the top itself included. `revision` may also be just the
/// letter (`A`) of a released revision. Released revisions never change, so the result is cached.
pub fn release_tree_revisions(
    project: &Project,
    number: &str,
    revision: &str,
) -> Result<BTreeMap<String, String>> {
    let top = if revision.contains('.') {
        project.revision(number, revision)?
    } else {
        project
            .revisions(number)?
            .into_iter()
            .rev()
            .find(|r| r.state == RevisionState::Released && revision_letter(&r.id) == revision)
            .with_context(|| format!("{number} has no released revision {revision}"))?
    };
    ensure!(
        top.state == RevisionState::Released,
        "{number} {} is not released",
        top.id
    );
    let key = (project.root().to_path_buf(), number.to_owned(), top.id.clone());
    if let Some(tree) = RELEASE_TREES.lock().ok().and_then(|cache| cache.get(&key).cloned()) {
        return Ok(tree);
    }
    let mut tree = BTreeMap::new();
    tree.insert(number.to_owned(), top.id.clone());
    let mut pending = vec![(number.to_owned(), top)];
    while let Some((parent, revision)) = pending.pop() {
        for (child, child_rev) in project.bom_revisions(&parent, &revision)? {
            // A part used twice keeps the first revision found; a flat workspace holds only one.
            if tree.contains_key(&child) {
                continue;
            }
            tree.insert(child.clone(), child_rev.clone());
            let child_revision = project.revision(&child, &child_rev)?;
            pending.push((child, child_revision));
        }
    }
    if let Ok(mut cache) = RELEASE_TREES.lock() {
        cache.insert(key, tree.clone());
    }
    Ok(tree)
}

/// The revision of `number` a configuration uses: `latest`, `released` (latest released),
/// `baseline:<name>`, or `release:<top number>:<revision>` (the tree of one top-level release).
pub fn select_revision(project: &Project, number: &str, configuration: &str) -> Result<Revision> {
    if let Some(release) = configuration.strip_prefix("release:") {
        let (top, revision) = release
            .rsplit_once(':')
            .context("a release configuration is release:<number>:<revision>")?;
        let tree = release_tree_revisions(project, top, revision)?;
        let id = tree
            .get(number)
            .with_context(|| format!("part is not included in release {top} {revision}"))?;
        return project.revision(number, id);
    }
    if let Some(name) = configuration.strip_prefix("baseline:") {
        ensure!(safe_name(name), "invalid baseline name");
        let baseline: Baseline = read_toml(
            &project
                .root()
                .join("baselines")
                .join(format!("{name}.toml")),
        )?;
        let part = baseline
            .parts
            .iter()
            .find(|part| part.number == number)
            .context("part is not included in baseline")?;
        return project.revision(number, &part.revision);
    }
    if project.is_external(number) {
        // Its own project releases it; here it is always the release chosen for use.
        return project.latest_revision(number);
    }
    let revisions = project.revisions(number)?;
    if configuration == "released" {
        revisions
            .into_iter()
            .rev()
            .find(|r| r.state == RevisionState::Released)
            .context("no released revision")
    } else {
        revisions
            .into_iter()
            .rev()
            .find(|r| r.state != RevisionState::Obsolete)
            .context("no available revision")
    }
}

/// Names of saved baselines, usable as `baseline:<name>` configurations.
pub fn baselines(project: &Project) -> Result<Vec<String>> {
    let mut names = Vec::new();
    let directory = project.root().join("baselines");
    if directory.is_dir() {
        for entry in fs::read_dir(directory)? {
            let path = entry?.path();
            if path.extension().is_some_and(|ext| ext == "toml") {
                if let Some(name) = path.file_stem().and_then(|stem| stem.to_str()) {
                    names.push(name.to_owned());
                }
            }
        }
    }
    names.sort();
    Ok(names)
}

pub fn save_baseline(
    project: &Project,
    name: &str,
    workspace: impl AsRef<Path>,
) -> Result<Baseline> {
    ensure!(safe_name(name), "baseline name must be a simple file name");
    let manifest = read_manifest(workspace)?;
    ensure!(
        manifest.project == project_root(project)?,
        "workspace belongs to a different project"
    );
    ensure!(
        manifest.entries.iter().all(|entry| !entry.revision.is_empty()),
        "check in the new parts of this workspace before saving a baseline"
    );
    let baseline = Baseline {
        name: name.to_owned(),
        created: chrono::Utc::now().to_rfc3339(),
        parts: manifest
            .entries
            .into_iter()
            .map(|entry| BaselinePart {
                number: entry.number,
                revision: entry.revision,
            })
            .collect(),
    };
    write_toml(
        &project
            .root()
            .join("baselines")
            .join(format!("{name}.toml")),
        &baseline,
    )?;
    Ok(baseline)
}

fn safe_name(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && !value.contains('/')
        && !value.contains('\\')
}

/// Turns free text into a file-name friendly slug such as `telescope_assembly`.
pub fn slug(value: &str, fallback: &str) -> String {
    let mut result = String::new();
    for character in value.trim().chars() {
        if character.is_alphanumeric() || character == '-' {
            result.push(character.to_ascii_lowercase());
        } else if !result.is_empty() && !result.ends_with('_') {
            result.push('_');
        }
    }
    let result = result.trim_matches(['_', '-']).to_owned();
    if result.is_empty() {
        fallback.to_owned()
    } else {
        result
    }
}

fn workspace_file_name(stem: &str, file: &str) -> String {
    let extension = Path::new(file)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default();
    if extension.eq_ignore_ascii_case("sc") {
        format!("{stem}.sc")
    } else {
        let suffix = Path::new(file)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(file);
        format!("{stem}_{suffix}")
    }
}

pub fn read_manifest(workspace: impl AsRef<Path>) -> Result<WorkspaceManifest> {
    read_toml(&workspace.as_ref().join(MANIFEST))
}

/// Creates a new assembly from project parts. The parts are added to the workspace (not locked), an assembly
/// file with one instance per quantity is made with `solidcraft-cli`, stored as revision A.1 and
/// checked out into the workspace. Returns the part and its workspace file.
pub fn new_assembly(
    project: &Project,
    name: &str,
    description: &str,
    components: &[(String, u32)],
    workspace: impl AsRef<Path>,
) -> Result<(Part, PathBuf)> {
    let workspace = workspace.as_ref();
    ensure!(!name.trim().is_empty(), "assembly name cannot be empty");
    for (number, qty) in components {
        ensure!(*qty >= 1, "quantity of {number} must be at least 1");
        project.part(number)?;
    }
    let mut manifest = open_or_create_manifest(project, workspace, "latest")?;
    write_manifest(workspace, &manifest)?;
    for (number, _) in components {
        manifest = add_to_workspace(project, number, workspace, "latest")?;
    }
    let number = project.next_part_number()?;
    let stem = format!("{number}_{}", slug(name, "assembly"));
    let output = workspace.join(format!("{stem}.sc"));
    ensure!(!output.exists(), "{} already exists", output.display());
    let mut instances = Vec::new();
    for (child, qty) in components {
        let part = project.part(child)?;
        let path = manifest
            .model_path(workspace, child)
            .with_context(|| format!("{child} has no SolidCraft model"))?;
        for index in 1..=*qty {
            let label = if *qty > 1 {
                format!("{}-{index}", part.name)
            } else {
                part.name.clone()
            };
            instances.push((path.clone(), label));
        }
    }
    let created = super::solidcraft::create_assembly_file(
        &project.config.solidcraft_cli,
        &output,
        &number,
        description,
        &instances,
    )
    .context("creating the assembly file with solidcraft-cli")
    .and_then(|()| {
        project.create_part(
            name,
            PartKind::Assembly,
            &stem,
            description,
            &[output.clone()],
        )
    });
    let _ = fs::remove_file(&output);
    let part = created?;
    ensure!(
        part.number == number,
        "project numbering changed while creating the assembly"
    );
    let stored_model = project.revision_dir(&part.number, "A.1").join("model.sc");
    let parts = link_resolver(project, &manifest)?;
    let targets = project_link_targets(project, &manifest)?;
    if rewrite_part_links(&stored_model, &parts, &targets)? > 0 {
        let revision = project.revision(&part.number, "A.1")?;
        project.update_revision(&part.number, &revision)?;
    }
    let manifest = checkout(project, &part.number, workspace, "latest")?;
    let path = manifest
        .model_path(workspace, &part.number)
        .context("assembly model missing from workspace")?;
    Ok((part, path))
}

/// `.sc` files in the workspace folder that are not tracked by the manifest.
fn untracked_models(workspace: &Path, manifest: &WorkspaceManifest) -> Result<Vec<String>> {
    let tracked: BTreeSet<&str> = manifest
        .entries
        .iter()
        .flat_map(|entry| entry.files.iter().map(|file| file.workspace_name.as_str()))
        .collect();
    let mut names = Vec::new();
    for item in fs::read_dir(workspace)? {
        let item = item?;
        let name = item.file_name().to_string_lossy().into_owned();
        if item.file_type()?.is_file()
            && !name.starts_with('.')
            && is_model(&name)
            && !tracked.contains(name.as_str())
        {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}

/// Registers new `.sc` files saved in the workspace as new parts (or assemblies, when they
/// link to other files). Each file is renamed to `<number>_<name>.sc` and links to it are updated.
fn register_new_models(
    project: &Project,
    workspace: &Path,
    manifest: &mut WorkspaceManifest,
) -> Result<usize> {
    let mut renamed = BTreeMap::new();
    for old_name in untracked_models(workspace, manifest)? {
        let old_path = workspace.join(&old_name);
        let stem = Path::new(&old_name)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("part");
        let base = match part_number_from_path(stem) {
            Some(number) => stem[number.len()..].trim_start_matches(['_', '-', ' ']),
            None => stem,
        };
        let base = slug(base, "part");
        let document = read_sc(&old_path).ok();
        let kind = if document
            .as_ref()
            .is_some_and(|document| !document.links.is_empty())
        {
            PartKind::Assembly
        } else {
            PartKind::Part
        };
        let mut name = base.replace('_', " ");
        if let Some(first) = name.get(..1) {
            name = first.to_uppercase() + &name[1..];
        }
        let description = document
            .and_then(|document| document.description)
            .unwrap_or_default();
        let number = project.next_part_number()?;
        let file_stem = format!("{number}_{base}");
        let new_name = format!("{file_stem}.sc");
        ensure!(
            !workspace.join(&new_name).exists(),
            "cannot register {old_name}: {new_name} already exists in the workspace"
        );
        let part = project.register_part(&name, kind, &file_stem, &description)?;
        fs::rename(&old_path, workspace.join(&new_name))?;
        project.lock_workspace(&part.number, workspace)?;
        manifest.entries.push(WorkspaceEntry {
            number: part.number,
            revision: String::new(),
            files: vec![WorkspaceFile {
                project_name: "model.sc".to_owned(),
                workspace_name: new_name.clone(),
                sha256: String::new(),
            }],
        });
        renamed.insert(old_name, new_name);
    }
    if renamed.is_empty() {
        return Ok(0);
    }
    let mut targets = BTreeMap::new();
    for (old_name, new_name) in &renamed {
        targets.insert(
            old_name.clone(),
            LinkTarget {
                path: new_name.clone(),
                sha256: Project::hash_file(workspace.join(new_name))?,
            },
        );
    }
    for entry in &manifest.entries {
        let Some(model) = entry.model() else {
            continue;
        };
        let result = rewrite_links_with(workspace.join(&model.workspace_name), |old_path| {
            let file_name = Path::new(old_path).file_name()?.to_str()?;
            targets.get(file_name).cloned()
        });
        if let Err(error) = result {
            eprintln!(
                "warning: could not update links in {}: {error:#}",
                model.workspace_name
            );
        }
    }
    Ok(renamed.len())
}

/// Adds project parts that workspace models link to (for example inserted straight from the
/// project folder) but that are not in the workspace yet.
fn add_linked_parts(
    project: &Project,
    workspace: &Path,
    manifest: &mut WorkspaceManifest,
) -> Result<usize> {
    let parts = link_resolver(project, manifest)?;
    let mut missing = BTreeSet::new();
    for entry in &manifest.entries {
        let Some(model) = entry.model() else {
            continue;
        };
        let Ok(document) = read_sc_resolved(workspace.join(&model.workspace_name), &parts) else {
            continue;
        };
        for child in document.bom {
            let known = project
                .revisions(&child.number)
                .is_ok_and(|revisions| !revisions.is_empty());
            if known && manifest.entry(&child.number).is_none() {
                missing.insert(child.number);
            }
        }
    }
    let first_new = manifest.entries.len();
    let mut visited = BTreeSet::new();
    for number in &missing {
        checkout_part(
            project,
            number,
            workspace,
            "latest",
            false,
            manifest,
            &mut visited,
        )?;
    }
    relink_entries(project, manifest, first_new, workspace)?;
    Ok(manifest.entries.len() - first_new)
}

/// Entry indices ordered so that every part comes before the assemblies that use it.
fn checkin_order(
    project: &Project,
    parts: &PartResolver,
    workspace: &Path,
    manifest: &WorkspaceManifest,
) -> Vec<usize> {
    let index_of: BTreeMap<&str, usize> = manifest
        .entries
        .iter()
        .enumerate()
        .map(|(index, entry)| (entry.number.as_str(), index))
        .collect();
    let children: Vec<Vec<usize>> = manifest
        .entries
        .iter()
        .map(|entry| {
            let bom = entry
                .model()
                .and_then(|model| {
                    read_sc_resolved(workspace.join(&model.workspace_name), parts).ok()
                })
                .map(|document| document.bom)
                .or_else(|| {
                    project
                        .revision(&entry.number, &entry.revision)
                        .ok()
                        .map(|revision| revision.bom)
                })
                .unwrap_or_default();
            bom.iter()
                .filter_map(|child| index_of.get(child.number.as_str()).copied())
                .collect()
        })
        .collect();
    fn visit(index: usize, children: &[Vec<usize>], seen: &mut [bool], order: &mut Vec<usize>) {
        if seen[index] {
            return;
        }
        seen[index] = true;
        for &child in &children[index] {
            visit(child, children, seen, order);
        }
        order.push(index);
    }
    let mut seen = vec![false; manifest.entries.len()];
    let mut order = Vec::new();
    for index in 0..manifest.entries.len() {
        visit(index, &children, &mut seen, &mut order);
    }
    order
}

pub fn checkin(project: &Project, workspace: impl AsRef<Path>) -> Result<Vec<Revision>> {
    Ok(checkin_report(project, workspace)?
        .revisions
        .into_iter()
        .map(|(_, revision)| revision)
        .collect())
}

/// What a check-in stored: the new revisions of the workspace parts, and the assemblies outside
/// the workspace that were brought up to date to use them.
#[derive(Debug, Default)]
pub struct CheckinReport {
    pub revisions: Vec<(String, Revision)>,
    pub parents: Vec<ParentUpdate>,
    /// Remarks for the user, e.g. a pre-release revision kept because a baseline names it.
    pub notes: Vec<String>,
    /// Parts removed from the workspace after the check-in (it is emptied every time).
    pub cleaned: Vec<String>,
    /// Files rust-edm doesn't track that stayed in the workspace (relative paths).
    pub left_over: Vec<PathBuf>,
}

/// Checks in a workspace; assemblies above the checked-in parts that are not in the workspace
/// get new revisions linking to them ([`Project::update_parents`]).
pub fn checkin_report(project: &Project, workspace: impl AsRef<Path>) -> Result<CheckinReport> {
    let workspace = workspace.as_ref();
    let mut manifest = read_manifest(workspace)?;
    ensure!(
        manifest.project == project_root(project)?,
        "workspace belongs to a different project"
    );
    let adopted = adopt_missing_revisions(project, &mut manifest);
    let registered = register_new_models(project, workspace, &mut manifest)?;
    let added = add_linked_parts(project, workspace, &mut manifest);
    if !adopted.is_empty() || registered > 0 || added.as_ref().is_ok_and(|count| *count > 0) {
        write_manifest(workspace, &manifest)?;
    }
    added?;
    let edited_external: Vec<String> = manifest
        .entries
        .iter()
        .filter(|entry| project.is_external(&entry.number) && !entry_is_unchanged(workspace, entry))
        .map(|entry| {
            let source = project
                .origin(&entry.number)
                .map(|origin| origin.project_name)
                .unwrap_or_default();
            format!("{} (from project {source})", entry.number)
        })
        .collect();
    ensure!(
        edited_external.is_empty(),
        "{} changed in the workspace, but parts from other projects can only be changed in their own project; remove them from the workspace with discard and add them again",
        edited_external.join(", ")
    );
    let parts = link_resolver(project, &manifest)?;
    let mut updated = Vec::new();
    let mut notes = Vec::new();
    for index in checkin_order(project, &parts, workspace, &manifest) {
        let _ = rewrite_workspace_entry_links(&parts, &manifest, index, workspace)?;
        let mut entry = manifest.entries[index].clone();
        if project.is_external(&entry.number) {
            continue;
        }
        let part = project.part(&entry.number)?;
        let previous = if entry.revision.is_empty() {
            None
        } else {
            Some(project.revision(&entry.number, &entry.revision)?)
        };
        let previous_bom = previous
            .as_ref()
            .map(|revision| revision.bom.clone())
            .unwrap_or_default();
        let model = entry.model().cloned();
        let (bom, parsed_bom) = if let Some(model) = &model {
            match read_sc_resolved(workspace.join(&model.workspace_name), &parts) {
                Ok(document) => (document.bom, true),
                Err(_) => (previous_bom.clone(), false),
            }
        } else {
            (previous_bom.clone(), false)
        };
        let mut changed = previous.is_none() || (parsed_bom && bom != previous_bom);
        let mut files = Vec::new();
        for file in &entry.files {
            let path = workspace.join(&file.workspace_name);
            ensure!(
                path.is_file(),
                "tracked file is missing: {}",
                path.display()
            );
            changed |= Project::hash_file(&path)? != file.sha256;
            files.push((path, file.project_name.clone()));
        }
        if !changed {
            project.unlock_workspace(&entry.number, workspace)?;
            continue;
        }
        project.lock_workspace(&entry.number, workspace)?;
        let mut generated_previews = None;
        if let Some(model) = &model {
            let model_path = workspace.join(&model.workspace_name);
            // The assembly keeps copies of its parts' bodies; take the ones in the workspace now
            // (its parts were checked in just before it) so the stored file and previews match.
            project.reload_linked_parts(&model_path);
            let preview_3mf = workspace.join(format!("{}_model.3mf", part.file_stem));
            let preview_png = workspace.join(format!("{}_iso.png", part.file_stem));
            match super::solidcraft::generate_previews_to(
                &project.config,
                model_path,
                &preview_3mf,
                &preview_png,
            ) {
                Ok(None) => {
                    files.push((preview_3mf.clone(), "model.3mf".to_owned()));
                    files.push((preview_png.clone(), "iso.png".to_owned()));
                    generated_previews = Some(vec![("model.3mf", preview_3mf), ("iso.png", preview_png)]);
                }
                Ok(Some(problem)) if preview_3mf.is_file() => {
                    eprintln!("warning: {}: {problem}", entry.number);
                    files.push((preview_3mf.clone(), "model.3mf".to_owned()));
                    files.push((preview_png.clone(), "iso.png".to_owned()));
                    generated_previews = Some(vec![("model.3mf", preview_3mf), ("iso.png", preview_png)]);
                }
                Ok(Some(problem)) => {
                    eprintln!("warning: only the ISO image was made for {}, {problem}", entry.number);
                    files.push((preview_png.clone(), "iso.png".to_owned()));
                    generated_previews = Some(vec![("iso.png", preview_png)]);
                }
                Err(error) => eprintln!(
                    "warning: could not generate previews for {}: {error:#}",
                    entry.number
                ),
            }
        }
        let mut rewritten_model = None;
        if let Some(model) = &model {
            let temporary_model = workspace
                .join(".edm")
                .join(format!("{}-project-links.sc", entry.number));
            fs::copy(workspace.join(&model.workspace_name), &temporary_model)?;
            let targets = project_link_targets(project, &manifest)?;
            if rewrite_part_links(&temporary_model, &parts, &targets).unwrap_or_default() > 0 {
                if let Some(source) = files
                    .iter_mut()
                    .find(|(_, name)| name == &model.project_name)
                {
                    source.0 = temporary_model.clone();
                    rewritten_model = Some(temporary_model);
                }
            } else {
                let _ = fs::remove_file(temporary_model);
            }
        }
        if let Ok(Some(target)) = project.next_store_target(&entry.number) {
            if !target.overwrite && !target.baselines.is_empty() {
                notes.push(format!(
                    "{} {} is in baseline {}, so it was kept and {} was stored",
                    entry.number,
                    target.previous.id,
                    target.baselines.join(", "),
                    target.id
                ));
            }
        }
        let revision_result = project.checkin_files(&entry.number, &files, bom);
        if let Some(path) = rewritten_model {
            let _ = fs::remove_file(path);
        }
        let revision = revision_result?;
        entry.revision = revision.id.clone();
        if let Some(previews) = generated_previews {
            for (name, path) in previews {
                let tracked = WorkspaceFile {
                    project_name: name.to_owned(),
                    workspace_name: path.file_name().unwrap().to_string_lossy().into_owned(),
                    sha256: Project::hash_file(&path)?,
                };
                if let Some(existing) = entry
                    .files
                    .iter_mut()
                    .find(|file| file.project_name == name)
                {
                    *existing = tracked;
                } else {
                    entry.files.push(tracked);
                }
            }
        }
        for file in &mut entry.files {
            let path = workspace.join(&file.workspace_name);
            if path.is_file() {
                file.sha256 = Project::hash_file(path)?;
            }
        }
        project.unlock_workspace(&entry.number, workspace)?;
        updated.push((entry.number.clone(), revision));
        manifest.entries[index] = entry;
        write_manifest(workspace, &manifest)?;
    }
    write_manifest(workspace, &manifest)?;
    let numbers: Vec<String> = updated.iter().map(|(number, _)| number.clone()).collect();
    let parents = if numbers.is_empty() {
        Vec::new()
    } else {
        project.update_parents(&numbers)?
    };
    // Everything is stored: empty the workspace so it can't hold outdated copies.
    let all: Vec<String> = manifest.entries.iter().map(|entry| entry.number.clone()).collect();
    let cleaned = drop_entries(project, workspace, &mut manifest, &all)?;
    let left_over = workspace_files(workspace)?;
    Ok(CheckinReport {
        revisions: updated,
        parents,
        notes,
        cleaned,
        left_over,
    })
}

fn rewrite_workspace_entry_links(
    parts: &PartResolver,
    manifest: &WorkspaceManifest,
    index: usize,
    workspace: &Path,
) -> Result<usize> {
    let entry = manifest
        .entries
        .get(index)
        .context("workspace entry not found")?;
    let Some(model) = entry.model() else {
        return Ok(0);
    };
    let targets = workspace_link_targets(manifest, workspace)?;
    match rewrite_part_links(workspace.join(&model.workspace_name), parts, &targets) {
        Ok(count) => Ok(count),
        Err(error) => {
            eprintln!(
                "warning: could not rewrite SolidCraft links in {}: {error:#}",
                model.workspace_name
            );
            Ok(0)
        }
    }
}

fn workspace_link_targets(
    manifest: &WorkspaceManifest,
    workspace: &Path,
) -> Result<BTreeMap<String, LinkTarget>> {
    let mut targets = BTreeMap::new();
    for entry in &manifest.entries {
        if let Some(model) = entry.model() {
            let path = workspace.join(&model.workspace_name);
            if !path.is_file() {
                continue;
            }
            targets.insert(
                entry.number.clone(),
                LinkTarget {
                    path: model.workspace_name.clone(),
                    sha256: Project::hash_file(path)?,
                },
            );
        }
    }
    Ok(targets)
}

fn project_link_targets(
    project: &Project,
    manifest: &WorkspaceManifest,
) -> Result<BTreeMap<String, LinkTarget>> {
    let mut targets = BTreeMap::new();
    for entry in &manifest.entries {
        if entry.revision.is_empty() {
            continue;
        }
        let revision = project.revision(&entry.number, &entry.revision)?;
        if let Some(model) = revision.files.iter().find(|file| is_model(&file.name)) {
            targets.insert(
                entry.number.clone(),
                LinkTarget {
                    path: format!("../../{}/{}/{}", entry.number, entry.revision, model.name),
                    sha256: model.sha256.clone(),
                },
            );
        }
    }
    Ok(targets)
}

/// File states in a workspace: `<number>:<file>` with `true` when modified, and
/// `new:<file>` for SolidCraft files that the next check-in will register as new parts.
pub fn status(workspace: impl AsRef<Path>) -> Result<Vec<(String, bool)>> {
    let workspace = workspace.as_ref();
    let manifest = read_manifest(workspace)?;
    let mut result = Vec::new();
    for entry in &manifest.entries {
        for file in &entry.files {
            let path: PathBuf = workspace.join(&file.workspace_name);
            let changed = entry.revision.is_empty()
                || !path.is_file()
                || Project::hash_file(&path)? != file.sha256;
            result.push((format!("{}:{}", entry.number, file.workspace_name), changed));
        }
    }
    for name in untracked_models(workspace, &manifest)? {
        result.push((format!("new:{name}"), true));
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{PartKind, ProjectConfig};
    use std::fs;

    #[test]
    fn checkout_modify_checkin_creates_next_iteration() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let project_dir = temp.path().join("project");
        let project = Project::initialize(&project_dir, ProjectConfig::default())?;
        let source = temp.path().join("part.sc");
        fs::write(&source, b"version one")?;
        let part = project.create_part("Tube", PartKind::Part, "TEL-0001_tube", "", &[source])?;
        let work = temp.path().join("workspace");
        checkout(&project, &part.number, &work, "latest")?;
        let competing = temp.path().join("other-workspace");
        assert!(checkout(&project, &part.number, &competing, "latest").is_err());
        fs::write(work.join("TEL-0001_tube.sc"), b"version two")?;
        let revisions = checkin(&project, &work)?;
        // Before the first release the check-in overwrites A.1.
        assert_eq!(revisions[0].id, "A.1");
        assert_eq!(project.revisions(&part.number)?.len(), 1);
        let a1 = project.revision_dir(&part.number, "A.1");
        assert_eq!(fs::read(a1.join("model.sc"))?, b"version two");
        assert_eq!(project.revision(&part.number, "A.1")?.files[0].sha256, Project::hash_file(a1.join("model.sc"))?);
        assert!(!project.part_dir(&part.number).join("A.1.new").exists());
        assert!(!project.part_dir(&part.number).join("A.1.old").exists());
        let history = crate::core::history::read_history(&project.part_dir(&part.number))?;
        assert!(history.iter().any(|event| event.comment.contains("overwrote A.1")), "{history:?}");
        // The workspace is emptied after the check-in.
        assert!(read_manifest(&work)?.entries.is_empty());
        assert!(!work.join("TEL-0001_tube.sc").exists());
        assert!(status(&work)?.is_empty());
        assert!(!project.part_dir(&part.number).join("lock.toml").exists());
        add_to_workspace(&project, &part.number, &work, "latest")?;
        let baseline = save_baseline(&project, "prototype", &work)?;
        assert_eq!(baseline.parts[0].revision, "A.1");
        let baseline_workspace = temp.path().join("baseline-workspace");
        checkout(
            &project,
            &part.number,
            &baseline_workspace,
            "baseline:prototype",
        )?;
        assert_eq!(
            read_manifest(&baseline_workspace)?.entries[0].revision,
            "A.1"
        );
        // The baseline freezes A.1, so the next check-in makes A.2.
        let target = project.next_store_target(&part.number)?.unwrap();
        assert!(!target.overwrite);
        assert_eq!(target.baselines, vec!["prototype".to_owned()]);
        remove_from_workspace(&project, &part.number, &baseline_workspace, true)?;
        checkout(&project, &part.number, &work, "latest")?;
        fs::write(work.join("TEL-0001_tube.sc"), b"version three")?;
        let report = checkin_report(&project, &work)?;
        assert_eq!(report.revisions[0].1.id, "A.2");
        assert_eq!(report.notes, vec!["TEL-0001 A.1 is in baseline prototype, so it was kept and A.2 was stored".to_owned()]);
        assert_eq!(fs::read(a1.join("model.sc"))?, b"version two");
        Ok(())
    }

    #[test]
    fn stale_workspace_entries_are_refreshed_or_checked_in_on_top_of_latest() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let project = Project::initialize(temp.path().join("project"), ProjectConfig::default())?;
        let source = temp.path().join("part.sc");
        fs::write(&source, b"version one")?;
        let part = project.create_part("Tube", PartKind::Part, "TEL-0001_tube", "", &[source])?;
        let number = part.number.clone();
        let work = temp.path().join("workspace");
        add_to_workspace(&project, &number, &work, "latest")?;
        project.release(&number, "A.1")?;
        project.revise(&number, "next")?;
        fs::write(project.revision_dir(&number, "B.1").join("model.sc"), b"version B")?;
        let revision = project.revision(&number, "B.1")?;
        project.update_revision(&number, &revision)?;

        // An untouched A.1 copy is replaced by B.1 when the part is checked out.
        checkout(&project, &number, &work, "latest")?;
        assert_eq!(read_manifest(&work)?.entries[0].revision, "B.1");
        assert_eq!(fs::read(work.join("TEL-0001_tube.sc"))?, b"version B");
        assert!(status(&work)?.iter().all(|(_, changed)| !changed));

        // A workspace left from an earlier project names a revision that doesn't exist here.
        let mut manifest = read_manifest(&work)?;
        manifest.entries[0].revision = "B.2".to_owned();
        write_manifest(&work, &manifest)?;
        checkout(&project, &number, &work, "latest")?;
        assert_eq!(read_manifest(&work)?.entries[0].revision, "B.1");

        // Edited on top of the missing revision: the edits are checked in as the next iteration.
        let mut manifest = read_manifest(&work)?;
        manifest.entries[0].revision = "B.2".to_owned();
        write_manifest(&work, &manifest)?;
        fs::write(work.join("TEL-0001_tube.sc"), b"edited")?;
        let revisions = checkin(&project, &work)?;
        assert_eq!(revisions.len(), 1);
        assert_eq!(revisions[0].id, "B.2");
        assert_eq!(
            fs::read(project.revision_dir(&number, "B.2").join("model.sc"))?,
            b"edited"
        );
        assert!(read_manifest(&work)?.entries.is_empty());
        assert!(!project.part_dir(&number).join("lock.toml").exists());
        assert!(checkin(&project, &work)?.is_empty());
        Ok(())
    }

    #[test]
    fn clean_checkin_does_not_create_an_iteration() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let project = Project::initialize(temp.path().join("project"), ProjectConfig::default())?;
        let source = temp.path().join("part.sc");
        fs::write(&source, b"unchanged")?;
        let part = project.create_part("Tube", PartKind::Part, "TEL-0001_tube", "", &[source])?;
        let workspace = temp.path().join("workspace");
        checkout(&project, &part.number, &workspace, "latest")?;
        assert!(checkin(&project, &workspace)?.is_empty());
        assert_eq!(project.revisions(&part.number)?.len(), 1);
        Ok(())
    }

    #[test]
    fn checkin_refreshes_3mf_and_iso_previews() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir()?;
        let cli = temp.path().join("solidcraft-cli");
        fs::write(
            &cli,
            "#!/bin/sh\ncase \"$1\" in run) content=checked-in-mesh ;; snapshot) content=checked-in-png ;; esac\nwhile [ $# -gt 0 ]; do if [ \"$1\" = \"--out\" ]; then shift; printf '%s' \"$content\" > \"$1\"; fi; shift; done\n",
        )?;
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o755))?;
        let project_dir = temp.path().join("project");
        let project = Project::initialize(
            &project_dir,
            ProjectConfig {
                solidcraft_cli: cli.to_string_lossy().into_owned(),
                ..ProjectConfig::default()
            },
        )?;
        let source = temp.path().join("part.sc");
        fs::write(&source, b"initial")?;
        let part = project.create_part("Tube", PartKind::Part, "TEL-0001_tube", "", &[source])?;
        let workspace = temp.path().join("workspace");
        checkout(&project, &part.number, &workspace, "latest")?;
        fs::write(workspace.join("TEL-0001_tube.sc"), b"changed")?;
        let checked_in = checkin(&project, &workspace)?;
        assert_eq!(checked_in[0].id, "A.1");
        let revision_dir = project.revision_dir(&part.number, "A.1");
        assert_eq!(
            fs::read(revision_dir.join("model.3mf"))?,
            b"checked-in-mesh"
        );
        assert_eq!(fs::read(revision_dir.join("iso.png"))?, b"checked-in-png");
        Ok(())
    }

    #[test]
    fn checkin_empties_the_workspace_but_keeps_untracked_files() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir()?;
        let cli = temp.path().join("solidcraft-cli");
        fs::write(
            &cli,
            "#!/bin/sh\ncase \"$1\" in run) content=mesh ;; snapshot) content=png ;; esac\nwhile [ $# -gt 0 ]; do if [ \"$1\" = \"--out\" ]; then shift; printf '%s' \"$content\" > \"$1\"; fi; shift; done\n",
        )?;
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o755))?;
        let project = Project::initialize(
            temp.path().join("project"),
            ProjectConfig { solidcraft_cli: cli.to_string_lossy().into_owned(), ..ProjectConfig::default() },
        )?;
        let source = temp.path().join("part.sc");
        fs::write(&source, b"initial")?;
        let part = project.create_part("Tube", PartKind::Part, "TEL-0001_tube", "", &[source])?;
        let workspace = temp.path().join("workspace");
        checkout(&project, &part.number, &workspace, "latest")?;

        // A failed check-in (a tracked file is missing) leaves the workspace and the lock alone.
        let model = workspace.join("TEL-0001_tube.sc");
        fs::rename(&model, temp.path().join("aside.sc"))?;
        assert!(checkin(&project, &workspace).is_err());
        assert_eq!(read_manifest(&workspace)?.entries.len(), 1);
        assert!(project.lock_owner(&part.number)?.is_some());
        fs::rename(temp.path().join("aside.sc"), &model)?;

        fs::write(&model, b"changed")?;
        fs::write(workspace.join("notes.txt"), b"keep me")?;
        let report = checkin_report(&project, &workspace)?;
        assert_eq!(report.revisions.len(), 1);
        assert_eq!(report.cleaned, vec![part.number.clone()]);
        assert_eq!(report.left_over, vec![PathBuf::from("notes.txt")]);
        assert!(!model.exists());
        assert!(!workspace.join("TEL-0001_tube_model.3mf").exists());
        assert!(!workspace.join("TEL-0001_tube_iso.png").exists());
        assert!(workspace.join("notes.txt").is_file());
        assert!(read_manifest(&workspace)?.entries.is_empty());
        assert!(project.lock_owner(&part.number)?.is_none());
        // The project kept everything.
        let stored = project.revision_dir(&part.number, "A.1");
        assert_eq!(fs::read(stored.join("model.sc"))?, b"changed");
        assert_eq!(fs::read(stored.join("model.3mf"))?, b"mesh");
        Ok(())
    }

    #[test]
    fn wipe_previews_then_empties_the_workspace() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let project = Project::initialize(temp.path().join("project"), ProjectConfig::default())?;
        let tube_source = temp.path().join("tube.sc");
        fs::write(&tube_source, b"tube")?;
        let tube = project.create_part("Tube", PartKind::Part, "TEL-0001_tube", "", &[tube_source])?;
        let bolt_source = temp.path().join("bolt.sc");
        fs::write(&bolt_source, b"bolt")?;
        let bolt = project.create_part("Bolt", PartKind::Part, "TEL-0002_bolt", "", &[bolt_source])?;
        let workspace = temp.path().join("workspace");
        checkout(&project, &tube.number, &workspace, "latest")?;
        add_to_workspace(&project, &bolt.number, &workspace, "latest")?;
        fs::write(workspace.join("TEL-0001_tube.sc"), b"edited, never checked in")?;
        fs::write(workspace.join("draft.sc"), b"new model")?;
        fs::create_dir_all(workspace.join("exports"))?;
        fs::write(workspace.join("exports/old.stl"), b"stl")?;
        // A link pointing outside the workspace is removed, its target is not touched.
        let outside = temp.path().join("outside");
        fs::create_dir_all(&outside)?;
        fs::write(outside.join("keep.txt"), b"keep")?;
        std::os::unix::fs::symlink(&outside, workspace.join("link"))?;

        let preview = wipe_preview(&project, &workspace)?;
        assert_eq!(preview.changed, vec![PathBuf::from("TEL-0001_tube.sc")]);
        assert_eq!(
            preview.untracked,
            vec![PathBuf::from("draft.sc"), PathBuf::from("exports/old.stl"), PathBuf::from("link")]
        );
        assert_eq!(preview.tracked, 2);
        assert_eq!(preview.parts, vec![tube.number.clone(), bolt.number.clone()]);
        // The preview changes nothing.
        assert!(workspace.join("draft.sc").is_file());
        assert!(project.lock_owner(&tube.number)?.is_some());

        assert_eq!(wipe_workspace(&project, &workspace)?, preview);
        assert_eq!(workspace_files(&workspace)?, Vec::<PathBuf>::new());
        assert!(!workspace.join("exports").exists());
        assert!(workspace.join(MANIFEST).is_file());
        assert!(read_manifest(&workspace)?.entries.is_empty());
        assert!(project.lock_owner(&tube.number)?.is_none());
        assert!(outside.join("keep.txt").is_file());
        // The project is unchanged; the edit was discarded.
        assert_eq!(project.revisions(&tube.number)?.len(), 1);
        assert_eq!(fs::read(project.revision_dir(&tube.number, "A.1").join("model.sc"))?, b"tube");
        assert!(wipe_preview(&project, &workspace)?.is_empty());

        // Refused: a folder without a manifest, and a workspace of another project.
        let plain = temp.path().join("plain");
        fs::create_dir_all(&plain)?;
        fs::write(plain.join("file.txt"), b"x")?;
        assert!(wipe_preview(&project, &plain).is_err());
        assert!(wipe_workspace(&project, &plain).is_err());
        assert!(plain.join("file.txt").is_file());
        let other = Project::initialize(temp.path().join("other"), ProjectConfig::default())?;
        assert!(wipe_workspace(&other, &workspace).is_err());
        Ok(())
    }

    fn write_sc(path: &Path, document: &str) -> Result<()> {
        use std::io::Write;
        let mut archive = zip::ZipWriter::new(fs::File::create(path)?);
        archive.start_file("document.json", zip::write::SimpleFileOptions::default())?;
        archive.write_all(document.as_bytes())?;
        archive.finish()?;
        Ok(())
    }

    fn link_path(path: &Path) -> Result<String> {
        use std::io::Read;
        let mut archive = zip::ZipArchive::new(fs::File::open(path)?)?;
        let mut content = String::new();
        archive
            .by_name("document.json")?
            .read_to_string(&mut content)?;
        let document: serde_json::Value = serde_json::from_str(&content)?;
        Ok(document["links"]["1"]["path"]
            .as_str()
            .unwrap_or_default()
            .to_owned())
    }

    #[test]
    fn changed_child_is_checked_in_before_parent_and_links_follow_revisions() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let project = Project::initialize(temp.path().join("project"), ProjectConfig::default())?;
        let child_source = temp.path().join("tube.sc");
        write_sc(&child_source, r#"{"metadata":{"part_number":"TEL-0001"}}"#)?;
        let child =
            project.create_part("Tube", PartKind::Part, "TEL-0001_tube", "", &[child_source])?;
        let parent_source = temp.path().join("assembly.sc");
        write_sc(
            &parent_source,
            r#"{"links":{"1":{"path":"../../TEL-0001/A.1/model.sc"}},"occurrences":[{"component":1},{"component":1}]}"#,
        )?;
        let parent = project.create_part(
            "Assembly",
            PartKind::Assembly,
            "TEL-0002_assembly",
            "",
            &[parent_source],
        )?;
        assert_eq!(project.latest_revision(&parent.number)?.bom[0].qty, 2);

        let workspace = temp.path().join("workspace");
        let manifest = checkout(&project, &parent.number, &workspace, "latest")?;
        assert_eq!(manifest.entries.len(), 2);
        assert_eq!(
            link_path(&workspace.join("TEL-0002_assembly.sc"))?,
            "TEL-0001_tube.sc"
        );

        write_sc(
            &workspace.join("TEL-0001_tube.sc"),
            r#"{"metadata":{"part_number":"TEL-0001","description":"longer"}}"#,
        )?;
        let revisions = checkin(&project, &workspace)?;
        assert_eq!(
            revisions.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["A.1", "A.1"]
        );
        // Both are pre-release, so both are overwritten in place and the link keeps its path.
        assert_eq!(project.latest_revision(&child.number)?.id, "A.1");
        assert_eq!(project.revisions(&parent.number)?.len(), 1);
        assert_eq!(
            link_path(&project.revision_dir(&parent.number, "A.1").join("model.sc"))?,
            "../../TEL-0001/A.1/model.sc"
        );
        // Both are cleaned out of the workspace.
        assert!(!workspace.join("TEL-0002_assembly.sc").exists());
        assert!(!workspace.join("TEL-0001_tube.sc").exists());
        assert!(status(&workspace)?.is_empty());
        Ok(())
    }

    fn link_paths(path: &Path) -> Result<BTreeMap<String, String>> {
        use std::io::Read;
        let mut archive = zip::ZipArchive::new(fs::File::open(path)?)?;
        let mut content = String::new();
        archive
            .by_name("document.json")?
            .read_to_string(&mut content)?;
        let document: serde_json::Value = serde_json::from_str(&content)?;
        let mut paths = BTreeMap::new();
        if let Some(links) = document["links"].as_object() {
            for (id, link) in links {
                paths.insert(
                    id.clone(),
                    link["path"].as_str().unwrap_or_default().to_owned(),
                );
            }
        }
        Ok(paths)
    }

    #[test]
    fn checkin_registers_new_workspace_files_as_parts_and_assemblies() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let project = Project::initialize(temp.path().join("project"), ProjectConfig::default())?;
        let tube_source = temp.path().join("tube.sc");
        write_sc(&tube_source, r#"{"metadata":{"part_number":"TEL-0001"}}"#)?;
        let tube = project.create_part("Tube", PartKind::Part, "TEL-0001_tube", "", &[tube_source])?;
        let workspace = temp.path().join("workspace");
        checkout(&project, &tube.number, &workspace, "latest")?;

        write_sc(
            &workspace.join("Finder bracket.sc"),
            r#"{"metadata":{"description":"Holds the finder"}}"#,
        )?;
        write_sc(
            &workspace.join("my_scope.sc"),
            r#"{"links":{"1":{"path":"TEL-0001_tube.sc"},"2":{"path":"Finder bracket.sc"}},"occurrences":[{"component":1},{"component":2},{"component":2}]}"#,
        )?;
        let pending = status(&workspace)?;
        assert!(pending.contains(&("new:Finder bracket.sc".to_owned(), true)));
        assert!(pending.contains(&("new:my_scope.sc".to_owned(), true)));

        let revisions = checkin(&project, &workspace)?;
        assert_eq!(
            revisions.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["A.1", "A.1"]
        );
        let bracket = project.part("TEL-0002")?;
        assert_eq!(bracket.name, "Finder bracket");
        assert_eq!(bracket.kind, PartKind::Part);
        assert_eq!(bracket.file_stem, "TEL-0002_finder_bracket");
        assert_eq!(bracket.description, "Holds the finder");
        let assembly = project.part("TEL-0003")?;
        assert_eq!(assembly.kind, PartKind::Assembly);
        assert_eq!(assembly.file_stem, "TEL-0003_my_scope");
        assert!(!workspace.join("Finder bracket.sc").exists());
        // Registered under its new name, then cleaned out with the rest.
        assert!(!workspace.join("TEL-0002_finder_bracket.sc").exists());

        let bom = project.latest_revision("TEL-0003")?.bom;
        assert_eq!(
            bom.iter()
                .map(|entry| (entry.number.as_str(), entry.qty))
                .collect::<Vec<_>>(),
            [("TEL-0001", 1), ("TEL-0002", 2)]
        );
        let stored = link_paths(&project.revision_dir("TEL-0003", "A.1").join("model.sc"))?;
        assert_eq!(stored["1"], "../../TEL-0001/A.1/model.sc");
        assert_eq!(stored["2"], "../../TEL-0002/A.1/model.sc");
        assert_eq!(project.revisions(&tube.number)?.len(), 1);
        assert!(status(&workspace)?.is_empty());
        assert!(project.locked_workspaces()?.is_empty());
        Ok(())
    }

    #[test]
    fn new_part_revisions_give_the_assemblies_above_them_new_revisions() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let project = Project::initialize(temp.path().join("project"), ProjectConfig::default())?;
        let source = |name: &str, json: &str| -> Result<PathBuf> {
            let path = temp.path().join(name);
            write_sc(&path, json)?;
            Ok(path)
        };
        let links = |number: &str, revision: &str| -> Result<Vec<String>> {
            let revision = project.revision(number, revision)?;
            let mut links = read_sc(project.revision_dir(number, &revision.id).join("model.sc"))?.links;
            links.sort();
            Ok(links)
        };
        let tube = project.create_part("Tube", PartKind::Part, "TEL-0001_tube", "", &[source("tube.sc", "{}")?])?;
        let bolt = project.create_part("Bolt", PartKind::Part, "TEL-0002_bolt", "", &[source("bolt.sc", "{}")?])?;
        let set = project.create_part(
            "Bracket set",
            PartKind::Assembly,
            "TEL-0003_bracket_set",
            "",
            &[source(
                "set.sc",
                r#"{"links":{"1":{"path":"../../TEL-0002/A.1/model.sc"}},"occurrences":[{"component":1},{"component":1}]}"#,
            )?],
        )?;
        let top = project.create_part(
            "Telescope",
            PartKind::Assembly,
            "TEL-0004_telescope",
            "",
            &[source(
                "top.sc",
                r#"{"links":{"1":{"path":"../../TEL-0001/A.1/model.sc"},"2":{"path":"../../TEL-0003/A.1/model.sc"}},"occurrences":[{"component":1},{"component":2}]}"#,
            )?],
        )?;
        project.release_with_children(&top.number, "A.1")?;

        // Revising the bolt revises the released bracket set and the telescope above it.
        let (revision, parents) = project.revise_with_parents(&bolt.number, "longer bolt")?;
        assert_eq!(revision.id, "B.1");
        assert_eq!(
            parents
                .iter()
                .map(|parent| (parent.number.as_str(), parent.from.as_str(), parent.revision.as_deref()))
                .collect::<Vec<_>>(),
            [(set.number.as_str(), "A.1", Some("B.1")), (top.number.as_str(), "A.1", Some("B.1"))],
            "children first"
        );
        assert_eq!(links(&set.number, "B.1")?, ["../../TEL-0002/B.1/model.sc"]);
        assert_eq!(
            links(&top.number, "B.1")?,
            ["../../TEL-0001/A.1/model.sc", "../../TEL-0003/B.1/model.sc"]
        );
        let set_b1 = project.revision(&set.number, "B.1")?;
        assert_eq!(set_b1.state, RevisionState::InWork);
        assert_eq!(set_b1.bom.iter().map(|child| (child.number.as_str(), child.qty)).collect::<Vec<_>>(), [("TEL-0002", 2)]);
        assert_eq!(
            set_b1.files.iter().find(|file| file.name == "model.sc").unwrap().sha256,
            Project::hash_file(project.revision_dir(&set.number, "B.1").join("model.sc"))?
        );
        // The released revisions are untouched and still what "latest released" uses.
        assert_eq!(links(&top.number, "A.1")?, ["../../TEL-0001/A.1/model.sc", "../../TEL-0003/A.1/model.sc"]);
        assert_eq!(select_revision(&project, &top.number, "released")?.id, "A.1");
        assert_eq!(select_revision(&project, &top.number, "latest")?.id, "B.1");
        // Releasing the new top revision needs exactly the new revisions below it.
        assert_eq!(
            project
                .unreleased_children(&top.number, "B.1")?
                .iter()
                .map(|item| format!("{} {}", item.number, item.revision))
                .collect::<Vec<_>>(),
            ["TEL-0002 B.1", "TEL-0003 B.1"]
        );

        // A check-in of the bolt alone gives the in-work assemblies their next iteration.
        let workspace = temp.path().join("workspace");
        checkout(&project, &bolt.number, &workspace, "latest")?;
        write_sc(&workspace.join("TEL-0002_bolt.sc"), r#"{"metadata":{"description":"M4x25"}}"#)?;
        let report = checkin_report(&project, &workspace)?;
        assert_eq!(report.revisions.len(), 1);
        assert_eq!(report.revisions[0].1.id, "B.2");
        assert_eq!(
            report.parents.iter().map(|parent| parent.revision.as_deref()).collect::<Vec<_>>(),
            [Some("B.2"), Some("B.2")]
        );
        assert_eq!(links(&set.number, "B.2")?, ["../../TEL-0002/B.2/model.sc"]);
        assert_eq!(links(&top.number, "B.2")?, ["../../TEL-0001/A.1/model.sc", "../../TEL-0003/B.2/model.sc"]);
        // Nothing left to do: running it again changes nothing.
        assert!(project.update_parents(&[bolt.number.clone()])?.is_empty());

        // A checked-out assembly is not changed behind its workspace's back.
        let other = temp.path().join("other");
        fs::create_dir_all(&other)?;
        project.lock_workspace(&top.number, &other)?;
        let (_, parents) = project.revise_with_parents(&tube.number, "")?;
        assert_eq!(parents.len(), 1);
        assert_eq!(parents[0].revision, None);
        assert!(parents[0].problem.as_deref().unwrap().contains("checked out"));
        assert_eq!(project.latest_revision(&top.number)?.id, "B.2");
        Ok(())
    }

    #[test]
    fn every_top_level_release_stays_available_as_a_configuration() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let project = Project::initialize(temp.path().join("project"), ProjectConfig::default())?;
        let source = |name: &str, json: &str| -> Result<PathBuf> {
            let path = temp.path().join(name);
            write_sc(&path, json)?;
            Ok(path)
        };
        let tube = project.create_part("Tube", PartKind::Part, "TEL-0001_tube", "", &[source("tube.sc", "{}")?])?;
        let bolt = project.create_part("Bolt", PartKind::Part, "TEL-0002_bolt", "", &[source("bolt.sc", "{}")?])?;
        let set = project.create_part(
            "Bracket set",
            PartKind::Assembly,
            "TEL-0003_bracket_set",
            "",
            &[source(
                "set.sc",
                r#"{"links":{"1":{"path":"../../TEL-0002/A.1/model.sc"}},"occurrences":[{"component":1},{"component":1}]}"#,
            )?],
        )?;
        let top = project.create_part(
            "Telescope",
            PartKind::Assembly,
            "TEL-0004_telescope",
            "",
            &[source(
                "top.sc",
                r#"{"links":{"1":{"path":"../../TEL-0001/A.1/model.sc"},"2":{"path":"../../TEL-0003/A.1/model.sc"}},"occurrences":[{"component":1},{"component":2}]}"#,
            )?],
        )?;
        assert!(release_configurations(&project)?.is_empty());
        project.release_with_children(&top.number, "A.1")?;
        project.revise_with_parents(&bolt.number, "longer bolt")?;
        project.release_with_children(&top.number, "B.1")?;
        // A part made after both releases is in neither of them.
        let later = project.create_part("Cap", PartKind::Part, "TEL-0005_cap", "", &[source("cap.sc", "{}")?])?;

        let releases = release_configurations(&project)?;
        assert_eq!(
            releases.iter().map(ReleaseConfiguration::key).collect::<Vec<_>>(),
            ["release:TEL-0004:A.1", "release:TEL-0004:B.1"],
            "only the top assembly, oldest release first"
        );
        assert_eq!(releases[0].label(), "TEL-0004 Telescope - Release A");

        let shown = |configuration: &str| -> Vec<String> {
            [&tube.number, &bolt.number, &set.number, &top.number, &later.number]
                .iter()
                .map(|number| {
                    select_revision(&project, number, configuration)
                        .map_or_else(|_| "-".to_owned(), |revision| revision.id)
                })
                .collect()
        };
        assert_eq!(shown("release:TEL-0004:A.1"), ["A.1", "A.1", "A.1", "A.1", "-"]);
        assert_eq!(shown("release:TEL-0004:A"), ["A.1", "A.1", "A.1", "A.1", "-"]);
        assert_eq!(shown("release:TEL-0004:B"), ["A.1", "B.1", "B.1", "B.1", "-"]);
        // "Latest released" now only reaches release B; release A is still there by name.
        assert_eq!(shown("released"), ["A.1", "B.1", "B.1", "B.1", "-"]);
        assert_eq!(shown("latest"), ["A.1", "B.1", "B.1", "B.1", "A.1"]);

        // A revision in work is not a release, and a letter that was never released is refused.
        project.revise(&top.number, "next")?;
        assert!(select_revision(&project, &top.number, "release:TEL-0004:C.1").is_err());
        assert!(select_revision(&project, &top.number, "release:TEL-0004:D").is_err());
        assert_eq!(release_configurations(&project)?.len(), 2);

        // Checking out release A brings the old tree back into a workspace.
        let workspace = temp.path().join("workspace");
        add_to_workspace(&project, &top.number, &workspace, "release:TEL-0004:A")?;
        let manifest = read_manifest(&workspace)?;
        let mut entries: Vec<(String, String)> = manifest
            .entries
            .iter()
            .map(|entry| (entry.number.clone(), entry.revision.clone()))
            .collect();
        entries.sort();
        assert_eq!(
            entries,
            [
                ("TEL-0001".to_owned(), "A.1".to_owned()),
                ("TEL-0002".to_owned(), "A.1".to_owned()),
                ("TEL-0003".to_owned(), "A.1".to_owned()),
                ("TEL-0004".to_owned(), "A.1".to_owned()),
            ]
        );
        let local = link_paths(&workspace.join("TEL-0003_bracket_set.sc"))?;
        assert_eq!(local["1"], "TEL-0002_bolt.sc");
        Ok(())
    }

    #[test]
    fn an_older_revision_can_be_rolled_back_and_released_as_the_next_one() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let project = Project::initialize(temp.path().join("project"), ProjectConfig::default())?;
        let source = |name: &str, json: &str| -> Result<PathBuf> {
            let dir = temp.path().join(name);
            fs::create_dir_all(&dir)?;
            let path = dir.join("model.sc");
            write_sc(&path, json)?;
            Ok(path)
        };
        let bolt = project.create_part("Bolt", PartKind::Part, "TEL-0001_bolt", "", &[source("a", r#"{"v":"A"}"#)?])?;
        let set = project.create_part(
            "Bolt set",
            PartKind::Assembly,
            "TEL-0002_bolt_set",
            "",
            &[source(
                "set",
                r#"{"links":{"1":{"path":"../../TEL-0001/A.1/model.sc"}},"occurrences":[{"component":1},{"component":1}]}"#,
            )?],
        )?;
        project.release_with_children(&set.number, "A.1")?;
        // B, C, D and E of the bolt, each with its own model; the bolt set follows each one.
        for letter in ["B", "C", "D", "E"] {
            project.revise_with_parents(&bolt.number, letter)?;
            project.add_files(&bolt.number, &[source(letter, &format!(r#"{{"v":"{letter}"}}"#))?])?;
            let top = project.latest_revision(&set.number)?;
            project.release_with_children(&set.number, &top.id)?;
        }
        let model_of = |revision: &str| project.revision(&bolt.number, revision).map(|r| r.files);
        assert_eq!(project.latest_revision(&bolt.number)?.id, "E.1");
        assert_eq!(project.roll_back_target(&bolt.number)?, "F.1");
        assert!(project.roll_back(&bolt.number, "E.1", "").is_err(), "E is already the latest");

        // C was better than E: bring it back as F.1, and the bolt set follows.
        let (rolled, parents) = project.roll_back_with_parents(&bolt.number, "C.1", "C is stronger")?;
        assert_eq!(rolled.id, "F.1");
        assert_eq!(rolled.state, RevisionState::InWork);
        assert_eq!(rolled.files, model_of("C.1")?, "same files and checksums as C.1");
        assert_eq!(rolled.comment, "Rolled back to C.1: C is stronger");
        let copied = project.revision_dir(&bolt.number, "F.1").join("model.sc");
        assert_eq!(fs::read(&copied)?, fs::read(project.revision_dir(&bolt.number, "C.1").join("model.sc"))?);
        assert!(!fs::metadata(&copied)?.permissions().readonly(), "the new revision is editable");
        assert_eq!(parents.len(), 1);
        let set_latest = project.latest_revision(&set.number)?;
        assert_eq!(parents[0].revision.as_deref(), Some(set_latest.id.as_str()));
        assert_eq!(
            project.bom_revisions(&set.number, &set_latest)?,
            [(bolt.number.clone(), "F.1".to_owned())]
        );
        // Older revisions are untouched and the history records the roll-back.
        assert_eq!(project.revision(&bolt.number, "E.1")?.state, RevisionState::Released);
        assert!(project
            .history(&bolt.number)?
            .iter()
            .any(|event| event.action == super::super::history::HistoryAction::RolledBack && event.revision == "F.1"));

        // F.1 releases like any other revision, here together with the bolt set above it.
        project.release_with_children(&set.number, &set_latest.id)?;
        assert_eq!(project.revision(&bolt.number, "F.1")?.state, RevisionState::Released);

        // While the latest is still in work, a roll-back is its next iteration.
        project.revise(&bolt.number, "G")?;
        let again = project.roll_back(&bolt.number, "A.1", "")?;
        assert_eq!(again.id, "G.2");
        assert_eq!(again.files, model_of("A.1")?);

        // A checked-out part cannot be rolled back.
        let workspace = temp.path().join("ws");
        fs::create_dir_all(&workspace)?;
        project.lock_workspace(&bolt.number, &workspace)?;
        assert!(project.roll_back(&bolt.number, "B.1", "").is_err());
        Ok(())
    }

    #[test]
    fn assemblies_release_only_with_released_children_or_release_them_all() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let project = Project::initialize(temp.path().join("project"), ProjectConfig::default())?;
        let source = |name: &str, json: &str| -> Result<PathBuf> {
            let path = temp.path().join(name);
            write_sc(&path, json)?;
            Ok(path)
        };
        // Tube A released and B.1 in work; the assembly keeps using the released A.1.
        let tube = project.create_part("Tube", PartKind::Part, "TEL-0001_tube", "", &[source("tube.sc", "{}")?])?;
        project.release(&tube.number, "A.1")?;
        project.revise(&tube.number, "next")?;
        let bolt = project.create_part("Bolt", PartKind::Part, "TEL-0002_bolt", "", &[source("bolt.sc", "{}")?])?;
        let set = project.create_part(
            "Bracket set",
            PartKind::Assembly,
            "TEL-0003_bracket_set",
            "",
            &[source(
                "set.sc",
                r#"{"links":{"1":{"path":"../../TEL-0002/A.1/model.sc"}},"occurrences":[{"component":1},{"component":1}]}"#,
            )?],
        )?;
        let top = project.create_part(
            "Telescope",
            PartKind::Assembly,
            "TEL-0004_telescope",
            "",
            &[source(
                "top.sc",
                r#"{"links":{"1":{"path":"../../TEL-0001/A.1/model.sc"},"2":{"path":"../../TEL-0003/A.1/model.sc"}},"occurrences":[{"component":1},{"component":2}]}"#,
            )?],
        )?;
        assert_eq!(
            project.bom_revisions(&top.number, &project.revision(&top.number, "A.1")?)?,
            [("TEL-0001".to_owned(), "A.1".to_owned()), ("TEL-0003".to_owned(), "A.1".to_owned())]
        );
        let unreleased = project.unreleased_children(&top.number, "A.1")?;
        assert_eq!(
            unreleased.iter().map(|item| (item.number.as_str(), item.revision.as_str())).collect::<Vec<_>>(),
            [("TEL-0002", "A.1"), ("TEL-0003", "A.1")],
            "children first, released tube A.1 not listed"
        );
        let error = project.release(&top.number, "A.1").unwrap_err().to_string();
        assert!(error.contains("TEL-0002 A.1") && error.contains("TEL-0003 A.1"), "{error}");

        // A checked-out child blocks the release of the whole tree, and nothing is released.
        let workspace = temp.path().join("workspace");
        fs::create_dir_all(&workspace)?;
        project.lock_workspace(&bolt.number, &workspace)?;
        let error = project.release_with_children(&top.number, "A.1").unwrap_err().to_string();
        assert!(error.contains("TEL-0002 A.1 is checked out"), "{error}");
        for number in [&bolt.number, &set.number, &top.number] {
            assert_eq!(project.revision(number, "A.1")?.state, RevisionState::InWork);
        }
        fs::remove_file(project.part_dir(&bolt.number).join("lock.toml"))?;

        let released = project.release_with_children(&top.number, "A.1")?;
        assert_eq!(
            released.iter().map(|(number, revision)| (number.as_str(), revision.id.as_str())).collect::<Vec<_>>(),
            [("TEL-0002", "A.1"), ("TEL-0003", "A.1"), ("TEL-0004", "A.1")]
        );
        for number in [&bolt.number, &set.number, &top.number] {
            assert_eq!(project.revision(number, "A.1")?.state, RevisionState::Released);
        }
        assert_eq!(project.revision(&tube.number, "B.1")?.state, RevisionState::InWork);
        assert!(project.unreleased_children(&top.number, "A.1")?.is_empty());
        assert!(project.release(&top.number, "A.1").is_err(), "already released");
        Ok(())
    }

    #[test]
    fn checkin_adds_parts_inserted_straight_from_the_project_folder() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let project = Project::initialize(temp.path().join("project"), ProjectConfig::default())?;
        let tube_source = temp.path().join("tube.sc");
        write_sc(&tube_source, r#"{"metadata":{"part_number":"TEL-0001"}}"#)?;
        let tube = project.create_part("Tube", PartKind::Part, "TEL-0001_tube", "", &[tube_source])?;
        let assembly_source = temp.path().join("assembly.sc");
        write_sc(&assembly_source, r#"{"metadata":{}}"#)?;
        let assembly = project.create_part(
            "Assembly",
            PartKind::Assembly,
            "TEL-0002_assembly",
            "",
            &[assembly_source],
        )?;
        let workspace = temp.path().join("workspace");
        assert_eq!(
            checkout(&project, &assembly.number, &workspace, "latest")?
                .entries
                .len(),
            1
        );
        let project_model = project
            .revision_dir(&tube.number, "A.1")
            .join("model.sc")
            .canonicalize()?;
        write_sc(
            &workspace.join("TEL-0002_assembly.sc"),
            &format!(
                r#"{{"links":{{"1":{{"path":"{}"}}}},"occurrences":[{{"component":1}}]}}"#,
                project_model.display()
            ),
        )?;
        let report = checkin_report(&project, &workspace)?;
        assert_eq!(report.revisions.len(), 1);
        // The linked part was taken into the workspace, and both were cleaned out afterwards.
        assert_eq!(report.cleaned, vec![assembly.number.clone(), tube.number.clone()]);
        assert!(read_manifest(&workspace)?.entries.is_empty());
        assert!(!workspace.join("TEL-0001_tube.sc").exists());
        assert_eq!(
            link_paths(&project.revision_dir(&assembly.number, "A.1").join("model.sc"))?["1"],
            "../../TEL-0001/A.1/model.sc"
        );
        assert_eq!(project.latest_revision(&assembly.number)?.bom[0].qty, 1);
        assert!(project.locked_workspaces()?.is_empty());
        Ok(())
    }

    #[test]
    fn add_to_workspace_extends_it_and_read_only_views_do_not_lock() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let project = Project::initialize(temp.path().join("project"), ProjectConfig::default())?;
        let tube_source = temp.path().join("tube.sc");
        fs::write(&tube_source, b"tube")?;
        let tube = project.create_part("Tube", PartKind::Part, "TEL-0001_tube", "", &[tube_source])?;
        let bolt_source = temp.path().join("bolt.sc");
        fs::write(&bolt_source, b"bolt")?;
        let bolt = project.create_part("Bolt", PartKind::Part, "TEL-0002_bolt", "", &[bolt_source])?;

        let workspace = temp.path().join("workspace");
        checkout(&project, &tube.number, &workspace, "latest")?;
        fs::write(workspace.join("TEL-0001_tube.sc"), b"tube edited")?;
        let manifest = add_to_workspace(&project, &bolt.number, &workspace, "latest")?;
        assert_eq!(manifest.entries.len(), 2);
        assert_eq!(fs::read(workspace.join("TEL-0001_tube.sc"))?, b"tube edited");
        let canonical = workspace.canonicalize()?;
        assert_eq!(project.lock_owner(&bolt.number)?, None);
        assert_eq!(project.locked_workspaces()?, [canonical.clone()]);
        checkout(&project, &bolt.number, &workspace, "latest")?;
        assert_eq!(read_manifest(&workspace)?.entries.len(), 2);
        assert_eq!(project.lock_owner(&bolt.number)?, Some(canonical));

        let other = temp.path().join("other-project");
        let other_project = Project::initialize(&other, ProjectConfig::default())?;
        let other_source = temp.path().join("other.sc");
        fs::write(&other_source, b"other")?;
        other_project.create_part("Other", PartKind::Part, "TEL-0001_other", "", &[other_source])?;
        assert!(add_to_workspace(&other_project, "TEL-0001", &workspace, "latest").is_err());

        let view = temp.path().join("view");
        let model = open_read_only_view(&project, &tube.number, "latest", &view)?;
        assert_eq!(model, view.join("TEL-0001_tube.sc"));
        assert_eq!(fs::read(&model)?, b"tube");
        assert!(fs::metadata(&model)?.permissions().readonly());
        assert!(!is_workspace(&view));
        assert!(checkin(&project, &view).is_err());
        assert_eq!(project.locked_workspaces()?.len(), 1);
        Ok(())
    }

    #[test]
    fn assemblies_of_parts_whose_file_names_do_not_start_with_their_number() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let project = Project::initialize(temp.path().join("project"), ProjectConfig::default())?;
        let cube_source = temp.path().join("Cube-0001.sc");
        write_sc(&cube_source, r#"{"metadata":{}}"#)?;
        let cube = project.create_part("Cube", PartKind::Part, "Cube-0001", "", &[cube_source])?;
        let ball_source = temp.path().join("Cube.sc");
        write_sc(&ball_source, r#"{"metadata":{}}"#)?;
        let ball = project.create_part("Ball", PartKind::Part, "Cube", "", &[ball_source])?;

        let workspace = temp.path().join("workspace");
        add_to_workspace(&project, &cube.number, &workspace, "latest")?;
        add_to_workspace(&project, &ball.number, &workspace, "latest")?;
        let assembly_source = workspace.join("TEL-0003_subassy.sc");
        write_sc(
            &assembly_source,
            r#"{"links":{"1":{"path":"Cube-0001.sc"},"4":{"path":"Cube.sc"}},"occurrences":[{"component":1},{"component":4},{"component":4}]}"#,
        )?;
        let assembly = project.create_part(
            "Subassy",
            PartKind::Assembly,
            "TEL-0003_subassy",
            "",
            &[assembly_source.clone()],
        )?;
        fs::remove_file(&assembly_source)?;
        let bom = project.latest_revision(&assembly.number)?.bom;
        assert_eq!(
            bom.iter()
                .map(|entry| (entry.number.as_str(), entry.qty))
                .collect::<Vec<_>>(),
            [("TEL-0001", 1), ("TEL-0002", 2)]
        );

        let manifest = checkout(&project, &assembly.number, &workspace, "latest")?;
        assert_eq!(manifest.entries.len(), 3);
        let local = link_paths(&workspace.join("TEL-0003_subassy.sc"))?;
        assert_eq!(local["1"], "Cube-0001.sc");
        assert_eq!(local["4"], "Cube.sc");

        let revisions = checkin(&project, &workspace)?;
        assert!(revisions.is_empty());
        // Even a check-in with nothing to store empties the workspace.
        assert!(read_manifest(&workspace)?.entries.is_empty());
        checkout(&project, &assembly.number, &workspace, "latest")?;
        write_sc(
            &workspace.join("Cube.sc"),
            r#"{"metadata":{"description":"rounder"}}"#,
        )?;
        let revisions = checkin(&project, &workspace)?;
        assert_eq!(
            revisions.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["A.1", "A.1"]
        );
        let stored = link_paths(&project.revision_dir(&assembly.number, "A.1").join("model.sc"))?;
        assert_eq!(stored["1"], "../../TEL-0001/A.1/model.sc");
        assert_eq!(stored["4"], "../../TEL-0002/A.1/model.sc");
        assert_eq!(project.latest_revision(&assembly.number)?.bom, bom);
        assert!(status(&workspace)?.is_empty());
        Ok(())
    }

    #[test]
    fn checkout_repairs_parts_lists_that_name_unknown_parts() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let project = Project::initialize(temp.path().join("project"), ProjectConfig::default())?;
        let cube_source = temp.path().join("Cube-0001.sc");
        write_sc(&cube_source, r#"{"metadata":{}}"#)?;
        project.create_part("Cube", PartKind::Part, "Cube-0001", "", &[cube_source])?;
        let assembly_source = temp.path().join("subassy.sc");
        write_sc(
            &assembly_source,
            r#"{"links":{"1":{"path":"Cube-0001.sc"}},"occurrences":[{"component":1}]}"#,
        )?;
        let assembly = project.create_part(
            "Subassy",
            PartKind::Assembly,
            "TEL-0002_subassy",
            "",
            &[assembly_source],
        )?;
        // A parts list as stored by earlier versions, which guessed numbers from file names.
        let mut revision = project.latest_revision(&assembly.number)?;
        revision.bom[0].number = "Cube-0001".to_owned();
        write_toml(
            &project.revision_dir(&assembly.number, "A.1").join("rev.toml"),
            &revision,
        )?;
        assert_eq!(
            project.effective_bom(&assembly.number, &revision)?[0].number,
            "TEL-0001"
        );
        let workspace = temp.path().join("workspace");
        let manifest = checkout(&project, &assembly.number, &workspace, "latest")?;
        assert!(manifest.entry("TEL-0001").is_some());
        assert_eq!(checkin(&project, &workspace)?[0].id, "A.1");
        assert_eq!(
            project.latest_revision(&assembly.number)?.bom[0].number,
            "TEL-0001"
        );
        Ok(())
    }

    #[test]
    fn deleting_parts_respects_assemblies_baselines_and_workspace_changes() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let project = Project::initialize(temp.path().join("project"), ProjectConfig::default())?;
        let cube_source = temp.path().join("cube.sc");
        write_sc(&cube_source, r#"{"metadata":{}}"#)?;
        let cube = project.create_part("Cube", PartKind::Part, "TEL-0001_cube", "", &[cube_source])?;
        let assembly_document =
            r#"{"links":{"1":{"path":"TEL-0001_cube.sc"}},"occurrences":[{"component":1}]}"#;
        let assembly_source = temp.path().join("assy.sc");
        write_sc(&assembly_source, assembly_document)?;
        let assembly = project.create_part(
            "Assy",
            PartKind::Assembly,
            "TEL-0002_assy",
            "",
            &[assembly_source],
        )?;
        let workspace = temp.path().join("workspace");
        checkout(&project, &assembly.number, &workspace, "latest")?;

        let error = delete_part(&project, &cube.number, Some(&workspace), false).unwrap_err();
        assert!(format!("{error:#}").contains("used by TEL-0002 A.1"));
        let error = remove_from_workspace(&project, &cube.number, &workspace, false).unwrap_err();
        assert!(format!("{error:#}").contains("used by TEL-0002 in this workspace"));
        assert!(workspace.join("TEL-0001_cube.sc").is_file());

        write_sc(
            &workspace.join("TEL-0002_assy.sc"),
            r#"{"metadata":{"description":"edited"},"links":{"1":{"path":"TEL-0001_cube.sc"}},"occurrences":[{"component":1}]}"#,
        )?;
        let error = delete_part(&project, &assembly.number, Some(&workspace), false).unwrap_err();
        assert!(format!("{error:#}").contains("not checked in"));
        assert!(project.part(&assembly.number).is_ok());
        assert!(workspace.join("TEL-0002_assy.sc").is_file());
        assert!(project.lock_owner(&assembly.number)?.is_some());

        let moved = delete_part(&project, &assembly.number, Some(&workspace), true)?;
        assert!(moved.starts_with(project.root().join("deleted")));
        assert!(moved.join("A.1").join("model.sc").is_file());
        assert!(project.part(&assembly.number).is_err());
        assert!(!workspace.join("TEL-0002_assy.sc").exists());
        assert!(read_manifest(&workspace)?.entry(&assembly.number).is_none());
        assert!(project.where_used(&cube.number)?.is_empty());

        save_baseline(&project, "v1", &workspace)?;
        let error = delete_part(&project, &cube.number, Some(&workspace), false).unwrap_err();
        assert!(format!("{error:#}").contains("baseline v1"));
        fs::remove_file(project.root().join("baselines").join("v1.toml"))?;

        delete_part(&project, &cube.number, Some(&workspace), false)?;
        assert!(project.list_parts()?.is_empty());
        assert!(read_manifest(&workspace)?.entries.is_empty());
        assert!(!workspace.join("TEL-0001_cube.sc").exists());
        assert!(checkin(&project, &workspace)?.is_empty());
        assert!(project.list_parts()?.is_empty());
        assert_eq!(project.next_part_number()?, "TEL-0003");
        Ok(())
    }

    #[test]
    fn removing_from_a_workspace_keeps_the_part_in_the_project() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let project = Project::initialize(temp.path().join("project"), ProjectConfig::default())?;
        let source = temp.path().join("cube.sc");
        write_sc(&source, r#"{"metadata":{}}"#)?;
        let cube = project.create_part("Cube", PartKind::Part, "TEL-0001_cube", "", &[source])?;
        project.release(&cube.number, "A.1")?;
        let workspace = temp.path().join("workspace");
        checkout(&project, &cube.number, &workspace, "latest")?;
        remove_from_workspace(&project, &cube.number, &workspace, false)?;
        assert!(project.lock_owner(&cube.number)?.is_none());
        assert!(!workspace.join("TEL-0001_cube.sc").exists());
        assert!(checkin(&project, &workspace)?.is_empty());
        assert_eq!(project.list_parts()?.len(), 1);

        // Released revisions do not prevent deleting a part.
        delete_part(&project, &cube.number, None, false)?;
        assert!(project.list_parts()?.is_empty());
        Ok(())
    }

    #[test]
    fn slugs_are_safe_file_name_parts() {
        assert_eq!(slug("Telescope Assembly 200/1000", "x"), "telescope_assembly_200_1000");
        assert_eq!(slug(" ../ ", "assembly"), "assembly");
    }
}
