use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use chrono::{SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::history::{self, HistoryAction, HistoryEvent};
use super::model::{Part, PartKind, ProjectConfig, Revision, RevisionFile, RevisionState};

/// A revision below an assembly that is not released yet (see [`Project::unreleased_children`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseItem {
    pub number: String,
    pub name: String,
    pub revision: String,
    pub state: RevisionState,
    /// The part is checked out to a workspace and must be checked in first.
    pub locked: bool,
}

impl ReleaseItem {
    /// Why this revision cannot be released automatically, if it cannot.
    pub fn problem(&self) -> Option<String> {
        if self.state == RevisionState::Obsolete {
            Some(format!("{} {} is obsolete", self.number, self.revision))
        } else if self.locked {
            Some(format!("{} {} is checked out; check it in first", self.number, self.revision))
        } else {
            None
        }
    }
}

/// What [`Project::release_tree`] released, and the release record it wrote (or why not).
#[derive(Clone, Debug)]
pub struct ReleaseOutcome {
    /// `(number, revision)`, children before the assemblies that use them; the requested
    /// revision last.
    pub released: Vec<(String, Revision)>,
    pub record: std::result::Result<super::release::ReleaseRecord, String>,
}

/// An assembly that [`Project::update_parents`] brought up to date (or could not).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParentUpdate {
    pub number: String,
    pub name: String,
    /// The revision that linked to older parts.
    pub from: String,
    /// The new revision, `None` when the assembly could not be updated.
    pub revision: Option<String>,
    pub problem: Option<String>,
}

fn is_model_name(name: &str) -> bool {
    name.to_ascii_lowercase().ends_with(".sc")
}

/// Where the next stored state of a part goes (see [`Project::next_store_target`]).
#[derive(Clone, Debug)]
pub struct StoreTarget {
    /// The revision id that is written.
    pub id: String,
    /// `true` when `id` is the latest in-work revision, rewritten in place (pre-release).
    pub overwrite: bool,
    /// The latest revision before storing.
    pub previous: Revision,
    /// Baselines that name the latest revision of a pre-release part and so force a new iteration.
    pub baselines: Vec<String>,
}

/// Deleting an assembly together with its contents (see [`Project::delete_tree_plan`]).
#[derive(Clone, Debug, Default)]
pub struct DeleteTreePlan {
    /// The parts deleted, the assembly first and every part after the assemblies that use it.
    pub delete: Vec<String>,
    /// Contained parts that stay in the project, with the reason.
    pub kept: Vec<(String, String)>,
}

/// Adds the parts a stopped [`Project::delete_tree`] already deleted to its error.
pub(crate) fn deleted_so_far(error: anyhow::Error, deleted: &[(String, PathBuf)]) -> anyhow::Error {
    if deleted.is_empty() {
        return error;
    }
    let numbers: Vec<&str> = deleted.iter().map(|(number, _)| number.as_str()).collect();
    error.context(format!(
        "stopped after deleting {} (they can be restored from deleted/)",
        numbers.join(", ")
    ))
}

const STAGED_SUFFIX: &str = ".new";
const REPLACED_SUFFIX: &str = ".old";

fn next_iteration(id: &str) -> Result<String> {
    let (major, iteration) = id.split_once('.').context("invalid revision id")?;
    let iteration: u32 = iteration.parse().context("invalid revision iteration")?;
    Ok(format!("{major}.{}", iteration + 1))
}

/// Removes a folder even if files in it were made read-only.
fn remove_dir_writable(path: &Path) -> Result<()> {
    if fs::remove_dir_all(path).is_ok() {
        return Ok(());
    }
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            remove_dir_writable(&entry.path())?;
        } else {
            let _ = set_writable(&entry.path(), true);
        }
    }
    let _ = set_writable(path, true);
    fs::remove_dir_all(path).with_context(|| format!("removing {}", path.display()))
}

const CONFIG_FILE: &str = "edm-project.toml";
const LEGACY_CONFIG_FILE: &str = "edm-vault.toml";

#[derive(Clone, Debug)]
pub struct Project {
    root: PathBuf,
    pub config: ProjectConfig,
}

impl Project {
    pub fn initialize(root: impl AsRef<Path>, config: ProjectConfig) -> Result<Self> {
        let root = root.as_ref();
        ensure!(
            !Self::is_project(root),
            "project already initialized at {}",
            root.display()
        );
        ensure!(
            !config.name.trim().is_empty(),
            "project name cannot be empty"
        );
        ensure!(
            !config.number_prefix.is_empty()
                && config
                    .number_prefix
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric()),
            "number prefix must be letters or digits"
        );
        ensure!(
            (1..=9).contains(&config.number_digits),
            "number digits must be between 1 and 9"
        );
        if root.exists() {
            ensure!(
                root.is_dir() && fs::read_dir(root)?.next().is_none(),
                "{} is not an empty folder; choose a new or empty folder for the project",
                root.display()
            );
        }
        fs::create_dir_all(root.join("parts"))?;
        fs::create_dir_all(root.join("baselines"))?;
        let config_path = root.join(CONFIG_FILE);
        write_toml(&config_path, &config)?;
        Ok(Self {
            root: root.to_path_buf(),
            config,
        })
    }

    pub fn open(root: impl AsRef<Path>) -> Result<Self> {
        let root = root.as_ref().to_path_buf();
        let config_path =
            if root.join(CONFIG_FILE).exists() || !root.join(LEGACY_CONFIG_FILE).exists() {
                root.join(CONFIG_FILE)
            } else {
                root.join(LEGACY_CONFIG_FILE)
            };
        let config = read_toml(&config_path)
            .with_context(|| format!("{} is not an EDM project folder", root.display()))?;
        Ok(Self { root, config })
    }

    /// Replaces the project settings (e.g. the user name or GPG key) and writes them to
    /// `edm-project.toml` (or the legacy `edm-vault.toml` of older projects).
    pub fn save_config(&mut self, config: ProjectConfig) -> Result<()> {
        ensure!(!config.name.trim().is_empty(), "project name cannot be empty");
        let path = if !self.root.join(CONFIG_FILE).exists() && self.root.join(LEGACY_CONFIG_FILE).exists() {
            self.root.join(LEGACY_CONFIG_FILE)
        } else {
            self.root.join(CONFIG_FILE)
        };
        write_toml(&path, &config)?;
        self.config = config;
        Ok(())
    }

    pub fn is_project(root: impl AsRef<Path>) -> bool {
        let root = root.as_ref();
        root.join(CONFIG_FILE).exists() || root.join(LEGACY_CONFIG_FILE).exists()
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn part_dir(&self, number: &str) -> PathBuf {
        self.root.join("parts").join(number)
    }

    pub fn revision_dir(&self, number: &str, revision: &str) -> PathBuf {
        self.part_dir(number).join(revision)
    }

    pub fn create_part(
        &self,
        name: &str,
        kind: PartKind,
        file_stem: &str,
        description: &str,
        sources: &[PathBuf],
    ) -> Result<Part> {
        self.create_part_with(name, kind, file_stem, description, sources, None)
    }

    /// [`Project::create_part`] with previews made beforehand (e.g. by the STEP import, in
    /// parallel): `previews` are (file, stored name) pairs such as `model.3mf` and `iso.png`;
    /// files that do not exist are left out. No previews are generated.
    pub fn create_part_with_previews(
        &self,
        name: &str,
        kind: PartKind,
        file_stem: &str,
        description: &str,
        sources: &[PathBuf],
        previews: &[(PathBuf, &str)],
    ) -> Result<Part> {
        self.create_part_with(name, kind, file_stem, description, sources, Some(previews))
    }

    fn create_part_with(
        &self,
        name: &str,
        kind: PartKind,
        file_stem: &str,
        description: &str,
        sources: &[PathBuf],
        previews: Option<&[(PathBuf, &str)]>,
    ) -> Result<Part> {
        ensure!(
            sources.iter().any(|source| source
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("sc"))),
            "a SolidCraft .sc CAD model is required"
        );
        validate_sources(sources)?;
        let part = self.register_part(name, kind, file_stem, description)?;
        let number = part.number.clone();
        let rev_dir = self.revision_dir(&number, "A.1");
        fs::create_dir_all(&rev_dir)?;
        let mut files = copy_sources(sources, &rev_dir)?;
        let model_source = sources.iter().find(|source| {
            source
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("sc"))
        });
        let parts = self.part_resolver()?;
        let bom = model_source
            .and_then(|source| super::scfile::read_sc_resolved(source, &parts).ok())
            .map(|document| document.bom)
            .unwrap_or_default();
        match previews {
            Some(previews) => {
                for (source, stored) in previews {
                    if !source.is_file() {
                        continue;
                    }
                    let target = rev_dir.join(stored);
                    fs::copy(source, &target)
                        .with_context(|| format!("copying {}", source.display()))?;
                    files.retain(|file| file.name != *stored);
                    files.push(RevisionFile {
                        name: (*stored).to_owned(),
                        sha256: Self::hash_file(&target)?,
                    });
                }
                files.sort_by(|a, b| a.name.cmp(&b.name));
            }
            None if model_source.is_some() => self.generate_revision_previews(&rev_dir, &mut files),
            None => {}
        }
        let revision = Revision {
            id: "A.1".to_owned(),
            state: RevisionState::InWork,
            created: now(),
            comment: "Initial revision".to_owned(),
            files,
            bom,
        };
        write_toml(&rev_dir.join("rev.toml"), &revision)?;
        self.log_event(
            &number,
            HistoryAction::Created,
            &revision.id,
            "",
            &revision.comment,
            &revision.files,
        );
        Ok(part)
    }

    /// Creates the part folder and `part.toml` with the next free number, but no revision yet.
    /// The first check-in of its files creates revision A.1.
    pub fn register_part(
        &self,
        name: &str,
        kind: PartKind,
        file_stem: &str,
        description: &str,
    ) -> Result<Part> {
        ensure!(!name.trim().is_empty(), "part name cannot be empty");
        ensure!(safe_name(file_stem), "file stem must be a simple file name");
        ensure!(
            !self
                .list_parts()?
                .iter()
                .any(|part| part.file_stem == file_stem),
            "file stem {file_stem} is already in use"
        );
        let number = self.next_part_number()?;
        let part = Part {
            number: number.clone(),
            name: name.trim().to_owned(),
            kind,
            file_stem: file_stem.to_owned(),
            description: description.to_owned(),
            category: String::new(),
            origin: None,
        };
        let part_dir = self.part_dir(&number);
        fs::create_dir_all(&part_dir)?;
        write_toml(&part_dir.join("part.toml"), &part)?;
        Ok(part)
    }

    pub fn part(&self, number: &str) -> Result<Part> {
        self.check_number(number)?;
        read_toml(&self.part_dir(number).join("part.toml"))
    }

    /// Sets the category tag of a part (e.g. `tool`, `rig`); an empty value clears it. Works for
    /// parts from other projects too: the tag is only used here to group and filter.
    pub fn set_category(&self, number: &str, category: &str) -> Result<Part> {
        let mut part = self.part(number)?;
        let category = category.trim();
        ensure!(
            !category.contains(['\n', '\r']),
            "a category must be a single line"
        );
        part.category = category.to_owned();
        write_toml(&self.part_dir(number).join("part.toml"), &part)?;
        Ok(part)
    }

    /// Where an external part comes from (`None` for this project's own parts).
    pub fn origin(&self, number: &str) -> Option<super::model::PartOrigin> {
        self.part(number).ok()?.origin
    }

    pub fn is_external(&self, number: &str) -> bool {
        self.origin(number).is_some()
    }

    /// Refuses changes to a part copied from another project: that project owns its revisions
    /// and release states.
    pub(crate) fn ensure_own(&self, number: &str) -> Result<()> {
        if let Some(origin) = self.origin(number) {
            anyhow::bail!(
                "{number} comes from project {} ({}); change it there, then choose its new release here",
                origin.project_name,
                origin.project
            );
        }
        Ok(())
    }

    /// Whether this is a Build area (see `core::build`).
    pub fn is_build(&self) -> bool {
        self.config.build
    }

    /// Refuses release, revise, roll back, manufacturing data and check-out in a Build area.
    pub(crate) fn ensure_not_build(&self) -> Result<()> {
        ensure!(
            !self.config.build,
            "Build items have no release process; change their files in place instead"
        );
        Ok(())
    }

    /// The name recorded in the history log and on release forms.
    pub fn user(&self) -> String {
        history::current_user(&self.config.user)
    }

    /// The history log of a part, oldest first (empty for parts made by older versions).
    pub fn history(&self, number: &str) -> Result<Vec<HistoryEvent>> {
        self.check_number(number)?;
        history::read_history(&self.part_dir(number))
    }

    /// Appends to a part's history log. A log that can't be written is reported, but never
    /// makes the action itself fail.
    pub(crate) fn log_event(
        &self,
        number: &str,
        action: HistoryAction,
        revision: &str,
        workspace: &str,
        comment: &str,
        files: &[RevisionFile],
    ) {
        let event = HistoryEvent {
            time: now(),
            user: self.user(),
            action,
            revision: revision.to_owned(),
            workspace: workspace.to_owned(),
            comment: comment.to_owned(),
            files: files.to_vec(),
        };
        if let Err(error) = history::append_event(&self.part_dir(number), event) {
            eprintln!("warning: could not write the history of {number}: {error:#}");
        }
    }

    pub fn revision(&self, number: &str, revision: &str) -> Result<Revision> {
        self.check_number(number)?;
        ensure!(safe_name(revision), "invalid revision id");
        read_revision(number, &self.revision_dir(number, revision).join("rev.toml"))
    }

    pub fn revisions(&self, number: &str) -> Result<Vec<Revision>> {
        self.check_number(number)?;
        let mut revisions: Vec<Revision> = Vec::new();
        for entry in fs::read_dir(self.part_dir(number))? {
            let entry = entry?;
            // `<id>.new`/`<id>.old` are staging folders of an overwrite (see `swap_revision_dir`).
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.ends_with(STAGED_SUFFIX) || name.ends_with(REPLACED_SUFFIX) {
                continue;
            }
            if entry.file_type()?.is_dir() && entry.path().join("rev.toml").exists() {
                revisions.push(read_revision(number, &entry.path().join("rev.toml"))?);
            }
        }
        revisions.sort_by(|a, b| compare_revisions(&a.id, &b.id));
        Ok(revisions)
    }

    /// A part is pre-release while none of its revisions has been released (or made obsolete).
    /// Until then its in-work revision is overwritten in place instead of getting iterations.
    pub fn is_pre_release(&self, number: &str) -> Result<bool> {
        Ok(self
            .revisions(number)?
            .iter()
            .all(|revision| revision.state == RevisionState::InWork))
    }

    /// Where the next stored state of `number` goes (check-in, parent update, roll back while in
    /// work): its latest in-work revision itself while the part is pre-release, unless a baseline
    /// names that revision; otherwise the next iteration. `None` when the part has no revision.
    pub fn next_store_target(&self, number: &str) -> Result<Option<StoreTarget>> {
        let Some(latest) = self.revisions(number)?.into_iter().last() else {
            return Ok(None);
        };
        ensure!(
            latest.state == RevisionState::InWork,
            "release revisions are immutable; revise the part first"
        );
        if self.is_pre_release(number)? {
            let baselines = self.baselines_naming(number, Some(&latest.id))?;
            if baselines.is_empty() {
                return Ok(Some(StoreTarget { id: latest.id.clone(), overwrite: true, previous: latest, baselines }));
            }
            return Ok(Some(StoreTarget { id: next_iteration(&latest.id)?, overwrite: false, previous: latest, baselines }));
        }
        Ok(Some(StoreTarget { id: next_iteration(&latest.id)?, overwrite: false, previous: latest, baselines: Vec::new() }))
    }

    /// An empty staging folder `<id>.new` for overwriting revision `id`; stale staging folders
    /// of an interrupted overwrite are removed first.
    fn staging_dir(&self, number: &str, id: &str) -> Result<PathBuf> {
        let staged = self.part_dir(number).join(format!("{id}{STAGED_SUFFIX}"));
        let old = self.part_dir(number).join(format!("{id}{REPLACED_SUFFIX}"));
        for stale in [&staged, &old] {
            if stale.exists() {
                remove_dir_writable(stale)?;
            }
        }
        fs::create_dir_all(&staged)?;
        Ok(staged)
    }

    /// Replaces revision folder `id` with the complete `staged` folder: the old one is renamed to
    /// `<id>.old` first, so either the old or the new state is complete at any time.
    fn swap_revision_dir(&self, number: &str, id: &str, staged: &Path) -> Result<()> {
        let target = self.revision_dir(number, id);
        let old = self.part_dir(number).join(format!("{id}{REPLACED_SUFFIX}"));
        if old.exists() {
            remove_dir_writable(&old)?;
        }
        if target.exists() {
            fs::rename(&target, &old).with_context(|| format!("moving {number} {id} aside"))?;
        }
        if let Err(error) = fs::rename(staged, &target) {
            if old.exists() {
                let _ = fs::rename(&old, &target);
            }
            return Err(error).with_context(|| format!("replacing {number} {id}"));
        }
        if old.exists() {
            if let Err(error) = remove_dir_writable(&old) {
                eprintln!("warning: could not remove {}: {error:#}", old.display());
            }
        }
        Ok(())
    }

    pub fn list_parts(&self) -> Result<Vec<Part>> {
        let mut parts: Vec<Part> = Vec::new();
        for entry in fs::read_dir(self.root.join("parts"))? {
            let entry = entry?;
            if entry.file_type()?.is_dir() && entry.path().join("part.toml").exists() {
                parts.push(read_toml(&entry.path().join("part.toml"))?);
            }
        }
        parts.sort_by(|a, b| a.number.cmp(&b.number));
        Ok(parts)
    }

    /// Maps SolidCraft link paths to the parts of this project.
    pub fn part_resolver(&self) -> Result<super::scfile::PartResolver> {
        let mut resolver = super::scfile::PartResolver::default();
        for part in self.list_parts()? {
            resolver.add_part(&part.number, &part.file_stem);
        }
        Ok(resolver)
    }

    /// The parts list of a revision. Lists stored by older versions may name parts that do not
    /// exist (guessed from file names); those are worked out again from the stored model.
    pub fn effective_bom(
        &self,
        number: &str,
        revision: &Revision,
    ) -> Result<Vec<super::model::BomEntry>> {
        let parts = self.part_resolver()?;
        if revision.bom.iter().all(|child| parts.contains(&child.number)) {
            return Ok(revision.bom.clone());
        }
        let Some(model) = revision
            .files
            .iter()
            .find(|file| file.name.to_ascii_lowercase().ends_with(".sc"))
        else {
            return Ok(Vec::new());
        };
        let model = self.revision_dir(number, &revision.id).join(&model.name);
        Ok(super::scfile::read_sc_resolved(&model, &parts)
            .with_context(|| format!("reading the parts list of {number} {}", revision.id))?
            .bom)
    }

    /// The newest revision; for an external part the release chosen for use in this project.
    pub fn latest_revision(&self, number: &str) -> Result<Revision> {
        if let Some(origin) = self.origin(number) {
            if let Ok(revision) = self.revision(number, &origin.revision) {
                return Ok(revision);
            }
        }
        self.revisions(number)?
            .into_iter()
            .last()
            .context("part has no revisions")
    }

    pub fn add_files(&self, number: &str, sources: &[PathBuf]) -> Result<Revision> {
        self.ensure_own(number)?;
        ensure!(
            !self.part_dir(number).join("lock.toml").exists(),
            "part is checked out in a workspace"
        );
        let mut revision = self.latest_revision(number)?;
        ensure!(
            revision.state == RevisionState::InWork,
            "released revisions cannot be changed; revise the part first"
        );
        let rev_dir = self.revision_dir(number, &revision.id);
        for item in copy_sources(sources, &rev_dir)? {
            revision.files.retain(|existing| existing.name != item.name);
            revision.files.push(item);
        }
        if let Some(model_source) = sources.iter().find(|source| {
            source
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("sc"))
        }) {
            if let Ok(document) = super::scfile::read_sc_resolved(model_source, &self.part_resolver()?) {
                revision.bom = document.bom;
            }
            self.generate_revision_previews(&rev_dir, &mut revision.files);
        }
        revision.files.sort_by(|a, b| a.name.cmp(&b.name));
        write_toml(&rev_dir.join("rev.toml"), &revision)?;
        let names: Vec<String> = sources
            .iter()
            .filter_map(|source| source.file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .collect();
        self.log_event(
            number,
            HistoryAction::FilesAdded,
            &revision.id,
            "",
            &names.join(", "),
            &revision.files,
        );
        Ok(revision)
    }

    pub fn checkin_files(
        &self,
        number: &str,
        sources: &[(PathBuf, String)],
        bom: Vec<super::model::BomEntry>,
    ) -> Result<Revision> {
        self.store_iteration(number, sources, bom, None)
    }

    /// Stores the next iteration (or `A.1`). `update` is the comment of an automatic parent
    /// update; `None` for a check-in from a workspace.
    /// Before the part's first release the latest in-work revision is overwritten in place
    /// (see [`Project::next_store_target`]).
    fn store_iteration(
        &self,
        number: &str,
        sources: &[(PathBuf, String)],
        bom: Vec<super::model::BomEntry>,
        update: Option<&str>,
    ) -> Result<Revision> {
        self.ensure_own(number)?;
        let mut files = BTreeMap::new();
        let mut overwritten = None;
        let (id, destination) = if let Some(target) = self.next_store_target(number)? {
            let destination = if target.overwrite {
                self.staging_dir(number, &target.id)?
            } else {
                let destination = self.revision_dir(number, &target.id);
                fs::create_dir_all(&destination)?;
                destination
            };
            let old_dir = self.revision_dir(number, &target.previous.id);
            for file in target.previous.files {
                fs::copy(old_dir.join(&file.name), destination.join(&file.name))
                    .with_context(|| format!("copying {} to new iteration", file.name))?;
                set_writable(&destination.join(&file.name), true)?;
                files.insert(file.name.clone(), file);
            }
            if target.overwrite {
                overwritten = Some(target.previous.created);
            }
            (target.id, destination)
        } else {
            ensure!(
                sources.iter().any(|(_, name)| name == "model.sc"),
                "the first revision of {number} needs a model.sc"
            );
            let destination = self.revision_dir(number, "A.1");
            fs::create_dir_all(&destination)?;
            ("A.1".to_owned(), destination)
        };
        let first = overwritten.is_none() && id == "A.1";
        for (source, name) in sources {
            ensure!(
                safe_name(name) && name != "rev.toml",
                "invalid workspace file name: {name}"
            );
            ensure!(
                source.is_file(),
                "workspace file is missing: {}",
                source.display()
            );
            fs::copy(source, destination.join(name))?;
            files.insert(
                name.clone(),
                RevisionFile {
                    name: name.clone(),
                    sha256: Self::hash_file(destination.join(name))?,
                },
            );
        }
        let overwrite_note = format!("Checked in from workspace (overwrote {id})");
        let (comment, action) = match update {
            Some(comment) => (comment, HistoryAction::Updated),
            None if first => ("Created from workspace", HistoryAction::Created),
            None if overwritten.is_some() => (overwrite_note.as_str(), HistoryAction::CheckedIn),
            None => ("Checked in from workspace", HistoryAction::CheckedIn),
        };
        let revision = Revision {
            id,
            state: RevisionState::InWork,
            created: overwritten.clone().unwrap_or_else(now),
            comment: comment.to_owned(),
            files: files.into_values().collect(),
            bom,
        };
        write_toml(&destination.join("rev.toml"), &revision)?;
        if overwritten.is_some() {
            self.swap_revision_dir(number, &revision.id, &destination)?;
        }
        // Automatic updates are logged once their links and previews are final.
        if update.is_none() {
            self.log_event(number, action, &revision.id, "", comment, &revision.files);
        }
        Ok(revision)
    }

    pub fn revise(&self, number: &str, comment: &str) -> Result<Revision> {
        self.ensure_not_build()?;
        self.ensure_own(number)?;
        ensure!(
            !self.part_dir(number).join("lock.toml").exists(),
            "part is checked out in a workspace"
        );
        let previous = self.latest_revision(number)?;
        ensure!(
            previous.state == RevisionState::Released || previous.state == RevisionState::Obsolete,
            "release the current in-work revision before starting a new major revision"
        );
        let next_major = previous
            .id
            .split('.')
            .next()
            .unwrap_or("A")
            .chars()
            .next()
            .context("invalid revision id")? as u8
            + 1;
        ensure!(next_major <= b'Z', "revision sequence exhausted");
        let id = format!("{}.1", next_major as char);
        let destination = self.revision_dir(number, &id);
        fs::create_dir_all(&destination)?;
        let source = self.revision_dir(number, &previous.id);
        for file in &previous.files {
            fs::copy(source.join(&file.name), destination.join(&file.name))
                .with_context(|| format!("copying {} to new revision", file.name))?;
            set_writable(&destination.join(&file.name), true)?;
        }
        let revision = Revision {
            id,
            state: RevisionState::InWork,
            created: now(),
            comment: comment.to_owned(),
            files: previous.files,
            bom: previous.bom,
        };
        write_toml(&destination.join("rev.toml"), &revision)?;
        self.log_event(
            number,
            HistoryAction::Revised,
            &revision.id,
            "",
            &format!("From {}: {comment}", previous.id),
            &revision.files,
        );
        Ok(revision)
    }

    /// Brings back an older revision (e.g. `C.2` when `C` was better than `E`): its files and parts
    /// list are copied into a new in-work revision, ready to be released. After a released or
    /// obsolete latest revision that is the next letter (`F.1`); while the latest revision is still
    /// in work it is that revision's next iteration (`E.3`). Revisions are never renumbered or
    /// changed, so the history stays complete.
    pub fn roll_back(&self, number: &str, source: &str, comment: &str) -> Result<Revision> {
        self.ensure_not_build()?;
        self.ensure_own(number)?;
        ensure!(
            !self.part_dir(number).join("lock.toml").exists(),
            "part is checked out in a workspace; check it in or remove it from the workspace first"
        );
        let source = self.revision(number, source)?;
        let latest = self.latest_revision(number)?;
        ensure!(
            source.id != latest.id,
            "{number} {} is already the latest revision",
            source.id
        );
        let deleted = self.deleted_numbers()?;
        let missing: Vec<String> = source
            .bom
            .iter()
            .filter(|child| {
                !self.part_dir(&child.number).join("part.toml").is_file() && deleted.contains(&child.number)
            })
            .map(|child| child.number.clone())
            .collect();
        ensure!(
            missing.is_empty(),
            "{number} {} uses {}, which was deleted from the project",
            source.id,
            missing.join(", ")
        );
        let (id, overwrite) = self.roll_back_plan(number)?;
        let destination = if overwrite {
            self.staging_dir(number, &id)?
        } else {
            let destination = self.revision_dir(number, &id);
            ensure!(!destination.exists(), "{number} {id} already exists");
            fs::create_dir_all(&destination)?;
            destination
        };
        let from = self.revision_dir(number, &source.id);
        for file in &source.files {
            fs::copy(from.join(&file.name), destination.join(&file.name))
                .with_context(|| format!("copying {} from {}", file.name, source.id))?;
            set_writable(&destination.join(&file.name), true)?;
        }
        let note = if overwrite {
            format!("Rolled back to {} (overwrote {id})", source.id)
        } else {
            format!("Rolled back to {}", source.id)
        };
        let revision = Revision {
            id,
            state: RevisionState::InWork,
            created: if overwrite { latest.created.clone() } else { now() },
            comment: if comment.trim().is_empty() {
                note.clone()
            } else {
                format!("{note}: {}", comment.trim())
            },
            files: source.files,
            bom: source.bom,
        };
        write_toml(&destination.join("rev.toml"), &revision)?;
        if overwrite {
            self.swap_revision_dir(number, &revision.id, &destination)?;
        }
        self.log_event(
            number,
            HistoryAction::RolledBack,
            &revision.id,
            "",
            &format!("{note} (latest was {}): {}", latest.id, comment.trim()),
            &revision.files,
        );
        Ok(revision)
    }

    /// The id a roll-back of `number` would get: the next letter (`F.1`) after a released or
    /// obsolete latest revision, the next iteration (`E.3`) of one still in work, and the latest
    /// revision itself (overwritten) before the part's first release.
    pub fn roll_back_target(&self, number: &str) -> Result<String> {
        Ok(self.roll_back_plan(number)?.0)
    }

    /// [`Project::roll_back_target`] and whether it overwrites the latest revision.
    fn roll_back_plan(&self, number: &str) -> Result<(String, bool)> {
        let latest = self.latest_revision(number)?;
        if latest.state == RevisionState::InWork {
            let target = self.next_store_target(number)?.context("part has no revisions")?;
            return Ok((target.id, target.overwrite));
        }
        let (major, _) = latest.id.split_once('.').context("invalid revision id")?;
        let next = major.chars().next().context("invalid revision id")? as u8 + 1;
        ensure!(next <= b'Z', "revision sequence exhausted");
        Ok((format!("{}.1", next as char), false))
    }

    /// [`Project::roll_back`], then the assemblies above the part follow it to the top
    /// (see [`Project::update_parents`]).
    pub fn roll_back_with_parents(
        &self,
        number: &str,
        source: &str,
        comment: &str,
    ) -> Result<(Revision, Vec<ParentUpdate>)> {
        let revision = self.roll_back(number, source, comment)?;
        let parents = self.update_parents(&[number.to_owned()])?;
        Ok((revision, parents))
    }

    /// The child revisions (number, revision id) a revision uses. An assembly stored in the project
    /// links to exact revision folders (`../../TEL-0001/A.2/model.sc`); children whose link names
    /// no existing revision folder fall back to their latest revision.
    pub fn bom_revisions(&self, number: &str, revision: &Revision) -> Result<Vec<(String, String)>> {
        let bom = self.effective_bom(number, revision)?;
        if bom.is_empty() {
            return Ok(Vec::new());
        }
        let mut linked: BTreeMap<String, String> = BTreeMap::new();
        if let Some(model) = revision
            .files
            .iter()
            .find(|file| file.name.to_ascii_lowercase().ends_with(".sc"))
        {
            let model = self.revision_dir(number, &revision.id).join(&model.name);
            if let Ok(document) = super::scfile::read_sc(&model) {
                for link in &document.links {
                    let path = Path::new(link);
                    let name = |path: Option<&Path>| {
                        path.and_then(Path::file_name)
                            .and_then(|name| name.to_str())
                            .map(str::to_owned)
                    };
                    let (Some(rev), Some(child)) = (
                        name(path.parent()),
                        name(path.parent().and_then(Path::parent)),
                    ) else {
                        continue;
                    };
                    if safe_name(&child)
                        && safe_name(&rev)
                        && self.revision_dir(&child, &rev).join("rev.toml").exists()
                    {
                        linked.insert(child, rev);
                    }
                }
            }
        }
        let mut result = Vec::new();
        for entry in bom {
            let rev = match linked.get(&entry.number) {
                Some(rev) => rev.clone(),
                None => self.latest_revision(&entry.number)?.id,
            };
            result.push((entry.number, rev));
        }
        Ok(result)
    }

    /// Every revision below `number`/`revision_id` (at any depth) that is not released, in the
    /// order they have to be released: children before the assemblies that use them.
    pub fn unreleased_children(&self, number: &str, revision_id: &str) -> Result<Vec<ReleaseItem>> {
        let mut items = Vec::new();
        let mut visited = BTreeSet::new();
        let mut path = vec![number.to_owned()];
        self.collect_unreleased(number, revision_id, &mut path, &mut visited, &mut items)?;
        Ok(items)
    }

    fn collect_unreleased(
        &self,
        number: &str,
        revision_id: &str,
        path: &mut Vec<String>,
        visited: &mut BTreeSet<(String, String)>,
        items: &mut Vec<ReleaseItem>,
    ) -> Result<()> {
        let revision = self.revision(number, revision_id)?;
        for (child, child_rev) in self.bom_revisions(number, &revision)? {
            // Assemblies that (wrongly) contain themselves must not recurse forever.
            if path.contains(&child) || !visited.insert((child.clone(), child_rev.clone())) {
                continue;
            }
            path.push(child.clone());
            self.collect_unreleased(&child, &child_rev, path, visited, items)?;
            path.pop();
            let state = self.revision(&child, &child_rev)?.state;
            if state != RevisionState::Released {
                items.push(ReleaseItem {
                    name: self.part(&child).map(|part| part.name).unwrap_or_default(),
                    locked: self.part_dir(&child).join("lock.toml").exists(),
                    number: child,
                    revision: child_rev,
                    state,
                });
            }
        }
        Ok(())
    }

    /// Releases a revision. An assembly can only be released when every part and sub-assembly
    /// it uses is released; use [`Project::release_with_children`] to release those as well.
    pub fn release(&self, number: &str, revision_id: &str) -> Result<Revision> {
        let outcome = self.release_tree(number, revision_id, false)?;
        Ok(outcome
            .released
            .into_iter()
            .last()
            .map(|(_, revision)| revision)
            .context("nothing was released")?)
    }

    /// Releases a revision together with every unreleased revision below it, children first.
    /// Nothing is released if any of them cannot be (checked out or obsolete).
    pub fn release_with_children(
        &self,
        number: &str,
        revision_id: &str,
    ) -> Result<Vec<(String, Revision)>> {
        Ok(self.release_tree(number, revision_id, true)?.released)
    }

    /// Releases a revision (with `with_children`, also every unreleased revision below it) and
    /// then writes one release record for the whole tree into the folder of `revision_id`: the
    /// manifest, its GPG signature when the project has a key, and the PDF form (see
    /// [`super::release`]). A record that can't be written doesn't undo the release; the problem
    /// is returned in [`ReleaseOutcome::record`].
    pub fn release_tree(
        &self,
        number: &str,
        revision_id: &str,
        with_children: bool,
    ) -> Result<ReleaseOutcome> {
        let released = if with_children {
            self.release_all(number, revision_id)?
        } else {
            vec![(number.to_owned(), self.release_alone(number, revision_id)?)]
        };
        let record = super::release::write_release_record(self, number, revision_id)
            .map_err(|error| format!("{error:#}"));
        match &record {
            Err(error) => eprintln!("warning: could not write the release form: {error}"),
            Ok(record) => {
                if let Some(warning) = record.warning() {
                    eprintln!("warning: {warning}");
                }
            }
        }
        Ok(ReleaseOutcome { released, record })
    }

    fn release_alone(&self, number: &str, revision_id: &str) -> Result<Revision> {
        self.check_releasable(number, revision_id)?;
        let unreleased = self.unreleased_children(number, revision_id)?;
        ensure!(
            unreleased.is_empty(),
            "{number} {revision_id} uses parts that are not released: {}; release them first",
            unreleased
                .iter()
                .map(|item| format!("{} {}", item.number, item.revision))
                .collect::<Vec<_>>()
                .join(", ")
        );
        self.release_one(number, revision_id)
    }

    fn release_all(&self, number: &str, revision_id: &str) -> Result<Vec<(String, Revision)>> {
        self.check_releasable(number, revision_id)?;
        let unreleased = self.unreleased_children(number, revision_id)?;
        let problems: Vec<String> = unreleased.iter().filter_map(ReleaseItem::problem).collect();
        ensure!(problems.is_empty(), "cannot release: {}", problems.join("; "));
        let mut released = Vec::new();
        for item in &unreleased {
            released.push((item.number.clone(), self.release_one(&item.number, &item.revision)?));
        }
        released.push((number.to_owned(), self.release_one(number, revision_id)?));
        Ok(released)
    }

    fn check_releasable(&self, number: &str, revision_id: &str) -> Result<()> {
        self.ensure_not_build()?;
        self.ensure_own(number)?;
        ensure!(
            !self.part_dir(number).join("lock.toml").exists(),
            "part is checked out in a workspace"
        );
        ensure!(
            self.revision(number, revision_id)?.state == RevisionState::InWork,
            "only an in-work revision can be released"
        );
        Ok(())
    }

    fn release_one(&self, number: &str, revision_id: &str) -> Result<Revision> {
        self.check_releasable(number, revision_id)?;
        let mut revision = self.revision(number, revision_id)?;
        revision.state = RevisionState::Released;
        write_toml(
            &self.revision_dir(number, revision_id).join("rev.toml"),
            &revision,
        )?;
        let revision_dir = self.revision_dir(number, revision_id);
        for file in &revision.files {
            set_writable(&revision_dir.join(&file.name), false)?;
        }
        set_writable(&revision_dir.join("rev.toml"), false)?;
        set_writable(&revision_dir, false)?;
        self.log_event(
            number,
            HistoryAction::Released,
            revision_id,
            "",
            "",
            &revision.files,
        );
        Ok(revision)
    }

    /// Starts a new major revision (`B.1`) and then gives every assembly above the part a new
    /// in-work revision that uses it (see [`Project::update_parents`]).
    pub fn revise_with_parents(
        &self,
        number: &str,
        comment: &str,
    ) -> Result<(Revision, Vec<ParentUpdate>)> {
        let revision = self.revise(number, comment)?;
        let parents = self.update_parents(&[number.to_owned()])?;
        Ok((revision, parents))
    }

    /// Brings the assemblies above `changed` up to date, bottom-up to the top assemblies: every
    /// assembly whose latest revision links to an older revision of one of its parts gets a new
    /// revision linking to the latest ones. A released assembly is revised (`A` → `B.1`), an
    /// in-work one gets its next iteration (`B.1` → `B.2`). Checked-out assemblies are left alone
    /// (their workspace check-in updates them) and reported with a problem.
    pub fn update_parents(&self, changed: &[String]) -> Result<Vec<ParentUpdate>> {
        let mut parents_of: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut children_of: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for part in self.list_parts()? {
            let Ok(revision) = self.latest_revision(&part.number) else {
                continue;
            };
            if revision.state == RevisionState::Obsolete {
                continue;
            }
            let bom = self.effective_bom(&part.number, &revision).unwrap_or_default();
            for child in &bom {
                parents_of
                    .entry(child.number.clone())
                    .or_default()
                    .push(part.number.clone());
            }
            children_of.insert(
                part.number.clone(),
                bom.into_iter().map(|child| child.number).collect(),
            );
        }
        let mut affected = BTreeSet::new();
        let mut stack: Vec<String> = changed.to_vec();
        while let Some(number) = stack.pop() {
            for parent in parents_of.get(&number).into_iter().flatten() {
                if affected.insert(parent.clone()) {
                    stack.push(parent.clone());
                }
            }
        }
        // Children first, so a sub-assembly has its new revision before its parent links to it.
        fn visit(
            number: &str,
            children_of: &BTreeMap<String, Vec<String>>,
            affected: &BTreeSet<String>,
            seen: &mut BTreeSet<String>,
            order: &mut Vec<String>,
        ) {
            if !affected.contains(number) || !seen.insert(number.to_owned()) {
                return;
            }
            for child in children_of.get(number).into_iter().flatten() {
                visit(child, children_of, affected, seen, order);
            }
            order.push(number.to_owned());
        }
        let mut order = Vec::new();
        let mut seen = BTreeSet::new();
        for number in &affected {
            visit(number, &children_of, &affected, &mut seen, &mut order);
        }

        let mut updates = Vec::new();
        for number in order {
            let revision = self.latest_revision(&number)?;
            // A child overwritten in place (pre-release) keeps its id; its link hash tells.
            let link_hashes = revision
                .files
                .iter()
                .find(|file| is_model_name(&file.name))
                .and_then(|model| {
                    super::scfile::read_sc(self.revision_dir(&number, &revision.id).join(&model.name)).ok()
                })
                .map(|document| document.link_hashes)
                .unwrap_or_default();
            let mut targets = BTreeMap::new();
            for (child, linked) in self.bom_revisions(&number, &revision)? {
                let Ok(current) = self.latest_revision(&child) else {
                    continue;
                };
                if current.state == RevisionState::Obsolete {
                    continue;
                }
                if let Some(model) = current.files.iter().find(|file| is_model_name(&file.name)) {
                    if current.id == linked {
                        // Only own pre-release parts are ever overwritten in place.
                        if self.is_external(&child) || !self.is_pre_release(&child)? {
                            continue;
                        }
                        let suffix = format!("{child}/{}/{}", current.id, model.name);
                        let stale = link_hashes
                            .iter()
                            .any(|(path, sha)| path.replace('\\', "/").ends_with(&suffix) && *sha != model.sha256);
                        if !stale {
                            continue;
                        }
                    }
                    targets.insert(
                        child.clone(),
                        super::scfile::LinkTarget {
                            path: format!("../../{child}/{}/{}", current.id, model.name),
                            sha256: model.sha256.clone(),
                        },
                    );
                }
            }
            if targets.is_empty() {
                continue;
            }
            let mut update = ParentUpdate {
                name: self.part(&number).map(|part| part.name).unwrap_or_default(),
                number: number.clone(),
                from: revision.id.clone(),
                revision: None,
                problem: None,
            };
            if let Some(origin) = self.origin(&number) {
                update.problem = Some(format!(
                    "{number} {} comes from project {}; it uses other parts than the releases chosen here",
                    revision.id, origin.project_name
                ));
                updates.push(update);
                continue;
            }
            if self.part_dir(&number).join("lock.toml").exists() {
                update.problem = Some(format!(
                    "{number} {} is checked out; check it in to use the latest parts",
                    revision.id
                ));
                updates.push(update);
                continue;
            }
            let comment = format!(
                "Updated to {}",
                targets
                    .iter()
                    .map(|(child, target)| {
                        let revision = Path::new(&target.path)
                            .parent()
                            .and_then(Path::file_name)
                            .map(|name| name.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        format!("{child} {revision}")
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            let created = match revision.state {
                RevisionState::Released => self.revise(&number, &comment)?,
                RevisionState::InWork => {
                    self.store_iteration(&number, &[], revision.bom.clone(), Some(&comment))?
                }
                RevisionState::Obsolete => continue,
            };
            let directory = self.revision_dir(&number, &created.id);
            let mut created = self.revision(&number, &created.id)?;
            created.comment = comment;
            if let Some(model) = created.files.iter().find(|file| is_model_name(&file.name)) {
                let model = directory.join(&model.name);
                let resolver = self.part_resolver()?;
                super::scfile::rewrite_part_links(&model, &resolver, &targets)
                    .with_context(|| format!("updating the links of {number} {}", created.id))?;
                if let Some(problem) = self.reload_linked_parts(&model) {
                    update.problem = Some(format!("{number} {}: {problem}", created.id));
                }
                if let Ok(document) = super::scfile::read_sc_resolved(&model, &resolver) {
                    created.bom = document.bom;
                    created.bom.retain(|child| child.number != number);
                }
            }
            self.generate_revision_previews(&directory, &mut created.files);
            for file in &mut created.files {
                file.sha256 = Self::hash_file(directory.join(&file.name))?;
            }
            write_toml(&directory.join("rev.toml"), &created)?;
            if revision.state == RevisionState::InWork {
                let comment = if created.id == revision.id {
                    format!("{} (overwrote {})", created.comment, created.id)
                } else {
                    created.comment.clone()
                };
                self.log_event(&number, HistoryAction::Updated, &created.id, "", &comment, &created.files);
            }
            update.revision = Some(created.id);
            updates.push(update);
        }
        Ok(updates)
    }

    pub fn update_revision(&self, number: &str, revision: &Revision) -> Result<()> {
        let mut current = self.revision(number, &revision.id)?;
        ensure!(
            current.state == RevisionState::InWork,
            "released revisions are immutable"
        );
        current.bom = revision.bom.clone();
        current.comment = revision.comment.clone();
        let revision_dir = self.revision_dir(number, &revision.id);
        for file in &mut current.files {
            file.sha256 = Self::hash_file(revision_dir.join(&file.name))?;
        }
        write_toml(&revision_dir.join("rev.toml"), &current)
    }

    /// Locks a part for editing in `workspace`. External parts are never locked: they can be
    /// used in a workspace but not changed.
    pub fn lock_workspace(&self, number: &str, workspace: &Path) -> Result<()> {
        self.check_number(number)?;
        if self.is_external(number) {
            return Ok(());
        }
        let workspace = workspace.canonicalize()?.to_string_lossy().into_owned();
        let path = self.part_dir(number).join("lock.toml");
        if path.exists() {
            let lock: WorkspaceLock = read_toml(&path)?;
            ensure!(
                lock.workspace == workspace,
                "part {number} is already checked out to {}",
                lock.workspace
            );
            return Ok(());
        }
        write_toml(
            &path,
            &WorkspaceLock {
                workspace: workspace.clone(),
                created: now(),
            },
        )?;
        let revision = self.latest_revision(number).map(|revision| revision.id).unwrap_or_default();
        self.log_event(number, HistoryAction::CheckedOut, &revision, &workspace, "", &[]);
        Ok(())
    }

    /// The workspace a part is checked out to, if any.
    pub fn lock_owner(&self, number: &str) -> Result<Option<PathBuf>> {
        self.check_number(number)?;
        let path = self.part_dir(number).join("lock.toml");
        if !path.exists() {
            return Ok(None);
        }
        let lock: WorkspaceLock = read_toml(&path)?;
        Ok(Some(PathBuf::from(lock.workspace)))
    }

    /// All workspaces that currently hold checked-out parts of this project.
    pub fn locked_workspaces(&self) -> Result<Vec<PathBuf>> {
        let mut workspaces = Vec::new();
        for part in self.list_parts()? {
            if let Some(workspace) = self.lock_owner(&part.number)? {
                if !workspaces.contains(&workspace) {
                    workspaces.push(workspace);
                }
            }
        }
        Ok(workspaces)
    }

    /// Removes a lock whose workspace no longer holds the part (e.g. a deleted workspace folder).
    pub fn clear_lock(&self, number: &str) -> Result<()> {
        self.check_number(number)?;
        let path = self.part_dir(number).join("lock.toml");
        if path.exists() {
            fs::remove_file(path)?;
        }
        Ok(())
    }

    /// Revisions of other parts whose parts list contains `number`, as `(number, revision)`.
    /// Replaced in-work iterations of pre-release parts (`A.1` when `A.2` exists) don't count:
    /// nothing can be released from them any more.
    pub fn where_used(&self, number: &str) -> Result<Vec<(String, String)>> {
        self.check_number(number)?;
        let mut users = Vec::new();
        for part in self.list_parts()? {
            if part.number == number {
                continue;
            }
            let mut revisions = self.revisions(&part.number)?;
            if revisions.iter().all(|revision| revision.state == RevisionState::InWork) {
                revisions.drain(..revisions.len().saturating_sub(1));
            }
            for revision in revisions {
                let bom = self
                    .effective_bom(&part.number, &revision)
                    .unwrap_or_else(|_| revision.bom.clone());
                if bom.iter().chain(&revision.bom).any(|child| child.number == number) {
                    users.push((part.number.clone(), revision.id.clone()));
                }
            }
        }
        Ok(users)
    }

    /// Names of the saved baselines that contain `number`.
    pub fn baselines_using(&self, number: &str) -> Result<Vec<String>> {
        self.baselines_naming(number, None)
    }

    /// Names of the saved baselines that contain `number` (in `revision`, if given).
    fn baselines_naming(&self, number: &str, revision: Option<&str>) -> Result<Vec<String>> {
        let mut names = Vec::new();
        let directory = self.root.join("baselines");
        if !directory.is_dir() {
            return Ok(names);
        }
        for entry in fs::read_dir(directory)? {
            let path = entry?.path();
            if path.extension().is_none_or(|ext| ext != "toml") {
                continue;
            }
            let baseline: super::model::Baseline = read_toml(&path)?;
            if baseline
                .parts
                .iter()
                .any(|part| part.number == number && revision.is_none_or(|revision| part.revision == revision))
            {
                names.push(baseline.name);
            }
        }
        names.sort();
        Ok(names)
    }

    /// Why a part cannot be deleted from the project, if anything prevents it (ignoring locks).
    pub fn delete_blockers(&self, number: &str) -> Result<Vec<String>> {
        let mut blockers = Vec::new();
        let users = self.where_used(number)?;
        if !users.is_empty() {
            blockers.push(format!(
                "it is used by {}",
                users
                    .iter()
                    .map(|(number, revision)| format!("{number} {revision}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        let baselines = self.baselines_using(number)?;
        if !baselines.is_empty() {
            blockers.push(format!("it is part of baseline {}", baselines.join(", ")));
        }
        Ok(blockers)
    }

    /// Deletes a part with all its revisions by moving its folder to `deleted/<number>_<time>`.
    /// The folder can be moved back to `parts/<number>` to restore it; its number is not reused.
    pub fn delete_part(&self, number: &str) -> Result<PathBuf> {
        self.check_number(number)?;
        if let Some(workspace) = self.lock_owner(number)? {
            anyhow::bail!(
                "{number} is checked out to {}; check it in or remove it from that workspace first",
                workspace.display()
            );
        }
        super::manufacturing::ensure_not_mfg_locked(self, number)?;
        let blockers = self.delete_blockers(number)?;
        ensure!(
            blockers.is_empty(),
            "{number} cannot be deleted because {}",
            blockers.join(" and ")
        );
        let deleted = self.root.join("deleted");
        fs::create_dir_all(&deleted)?;
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
        let mut target = deleted.join(format!("{number}_{stamp}"));
        let mut counter = 1;
        while target.exists() {
            counter += 1;
            target = deleted.join(format!("{number}_{stamp}-{counter}"));
        }
        fs::rename(self.part_dir(number), &target)
            .with_context(|| format!("moving {number} to {}", target.display()))?;
        Ok(target)
    }

    /// What deleting `number` together with the parts it contains would do (see
    /// [`DeleteTreePlan`]). The contents are the parts and sub-assemblies of its latest revision,
    /// level by level. A contained part is kept when anything outside the deleted set uses it or a
    /// baseline names it; its own contents are then kept too, unless only deleted parts use them.
    pub fn delete_tree_plan(&self, number: &str) -> Result<DeleteTreePlan> {
        self.check_number(number)?;
        let blockers = self.delete_blockers(number)?;
        ensure!(
            blockers.is_empty(),
            "{number} cannot be deleted because {}",
            blockers.join(" and ")
        );
        // Everything below `number`, in the order found.
        let mut contained: Vec<String> = Vec::new();
        let mut queue = vec![number.to_owned()];
        while let Some(current) = queue.pop() {
            let Ok(revision) = self.latest_revision(&current) else {
                continue;
            };
            let bom = self.effective_bom(&current, &revision).unwrap_or_else(|_| revision.bom.clone());
            for child in bom {
                if child.number == number
                    || contained.contains(&child.number)
                    || !self.part_dir(&child.number).join("part.toml").is_file()
                {
                    continue;
                }
                contained.push(child.number.clone());
                queue.push(child.number);
            }
        }
        let mut users = BTreeMap::new();
        let mut kept = Vec::new();
        let mut members: BTreeSet<String> = BTreeSet::from([number.to_owned()]);
        for child in &contained {
            let baselines = self.baselines_using(child)?;
            if !baselines.is_empty() {
                kept.push((child.clone(), format!("it is part of baseline {}", baselines.join(", "))));
                continue;
            }
            let mut found: Vec<String> = self.where_used(child)?.into_iter().map(|(user, _)| user).collect();
            found.dedup();
            users.insert(child.clone(), found);
            members.insert(child.clone());
        }
        // A part used from outside stays, which can make the parts below it stay as well.
        loop {
            let outside = members.iter().find_map(|member| {
                let outside: Vec<&String> = users.get(member)?.iter().filter(|user| !members.contains(*user)).collect();
                (!outside.is_empty()).then(|| {
                    let names: Vec<&str> = outside.iter().map(|user| user.as_str()).collect();
                    (member.clone(), format!("it is also used by {}", names.join(", ")))
                })
            });
            let Some((member, reason)) = outside else {
                break;
            };
            members.remove(&member);
            kept.push((member, reason));
        }
        // The assembly first; every part after all deleted assemblies that use it.
        let mut delete = vec![number.to_owned()];
        let mut pending: Vec<String> = contained.into_iter().filter(|child| members.contains(child)).collect();
        while !pending.is_empty() {
            let ready = pending.iter().position(|child| {
                users[child].iter().all(|user| !members.contains(user) || delete.contains(user))
            });
            // A cycle cannot happen in a valid structure; take the rest in the order found.
            let index = ready.unwrap_or(0);
            delete.push(pending.remove(index));
        }
        kept.sort();
        Ok(DeleteTreePlan { delete, kept })
    }

    /// Deletes `number` and the parts it contains (see [`Project::delete_tree_plan`]); returns
    /// the deleted numbers with the folders they were moved to, and the kept parts.
    pub fn delete_tree(&self, number: &str) -> Result<(Vec<(String, PathBuf)>, Vec<(String, String)>)> {
        let plan = self.delete_tree_plan(number)?;
        for part in &plan.delete {
            if let Some(workspace) = self.lock_owner(part)? {
                anyhow::bail!(
                    "{part} is checked out to {}; check it in or remove it from that workspace first",
                    workspace.display()
                );
            }
            super::manufacturing::ensure_not_mfg_locked(self, part)?;
        }
        let mut deleted = Vec::new();
        for part in &plan.delete {
            let moved = self.delete_part(part).map_err(|error| deleted_so_far(error, &deleted))?;
            deleted.push((part.clone(), moved));
        }
        Ok((deleted, plan.kept))
    }

    /// Numbers of parts that were deleted (moved to `deleted/`).
    fn deleted_numbers(&self) -> Result<Vec<String>> {
        let mut numbers = Vec::new();
        let directory = self.root.join("deleted");
        if !directory.is_dir() {
            return Ok(numbers);
        }
        for entry in fs::read_dir(directory)? {
            let path = entry?.path().join("part.toml");
            if path.is_file() {
                let part: Part = read_toml(&path)?;
                numbers.push(part.number);
            }
        }
        Ok(numbers)
    }

    pub fn unlock_workspace(&self, number: &str, workspace: &Path) -> Result<()> {
        self.check_number(number)?;
        let path = self.part_dir(number).join("lock.toml");
        if !path.exists() {
            return Ok(());
        }
        let lock: WorkspaceLock = read_toml(&path)?;
        let workspace = workspace.canonicalize()?.to_string_lossy().into_owned();
        ensure!(
            lock.workspace == workspace,
            "part {number} is locked by another workspace"
        );
        fs::remove_file(path)?;
        let revision = self.latest_revision(number).map(|revision| revision.id).unwrap_or_default();
        self.log_event(number, HistoryAction::LockReleased, &revision, &workspace, "", &[]);
        Ok(())
    }

    /// Has SolidCraft load the current geometry of every part `model` links to (see
    /// [`super::solidcraft::update_links`]), so the file and its previews no longer show the
    /// bodies it copied from older part revisions. Models without links are left alone. Returns
    /// a problem to report; the model then keeps the bodies it had.
    pub(crate) fn reload_linked_parts(&self, model: &Path) -> Option<String> {
        let has_links = super::scfile::read_sc(model)
            .map(|document| !document.links.is_empty())
            .unwrap_or(false);
        if !has_links {
            return None;
        }
        match super::solidcraft::update_links(&self.config.solidcraft_cli, model) {
            Ok(failed) if failed.is_empty() => None,
            Ok(failed) => {
                let problem = format!(
                    "SolidCraft could not reload {}; they keep their old geometry",
                    failed.join(", ")
                );
                eprintln!("warning: {}: {problem}", model.display());
                Some(problem)
            }
            Err(error) => {
                let problem =
                    format!("could not reload the linked parts with SolidCraft: {error:#}");
                eprintln!("warning: {}: {problem}", model.display());
                Some(problem)
            }
        }
    }

    /// Repairs an in-work assembly revision whose stored model still holds the geometry of older
    /// part revisions: reloads its linked parts, makes the 3MF and PNG again and updates the
    /// checksums. Released revisions are never changed; revise them instead.
    pub fn refresh_assembly(&self, number: &str, revision_id: &str) -> Result<Option<String>> {
        self.ensure_own(number)?;
        let mut revision = self.revision(number, revision_id)?;
        ensure!(
            revision.state == RevisionState::InWork,
            "{number} {revision_id} is {:?} and can't be changed; revise it to refresh its parts",
            revision.state
        );
        let directory = self.revision_dir(number, revision_id);
        let model = revision
            .files
            .iter()
            .find(|file| is_model_name(&file.name))
            .map(|file| directory.join(&file.name))
            .with_context(|| format!("{number} {revision_id} has no SolidCraft model"))?;
        let problem = self.reload_linked_parts(&model);
        self.generate_revision_previews(&directory, &mut revision.files);
        for file in &mut revision.files {
            file.sha256 = Self::hash_file(directory.join(&file.name))?;
        }
        write_toml(&directory.join("rev.toml"), &revision)?;
        Ok(problem)
    }

    /// [`Project::refresh_assembly`] on the latest revision of `numbers` (every assembly when
    /// empty) and of the assemblies below them, sub-assemblies first. Released revisions are
    /// skipped. Returns `(number, revision, problem)` for every refreshed revision.
    pub fn refresh_assemblies(
        &self,
        numbers: &[String],
    ) -> Result<Vec<(String, String, Option<String>)>> {
        let assemblies: BTreeSet<String> = self
            .list_parts()?
            .into_iter()
            .filter(|part| part.kind == PartKind::Assembly)
            .map(|part| part.number)
            .collect();
        let roots: Vec<String> = if numbers.is_empty() {
            assemblies.iter().cloned().collect()
        } else {
            numbers.to_vec()
        };
        fn visit(
            project: &Project,
            number: &str,
            assemblies: &BTreeSet<String>,
            seen: &mut BTreeSet<String>,
            order: &mut Vec<String>,
        ) {
            if !assemblies.contains(number) || !seen.insert(number.to_owned()) {
                return;
            }
            if let Ok(revision) = project.latest_revision(number) {
                for child in project.effective_bom(number, &revision).unwrap_or_default() {
                    visit(project, &child.number, assemblies, seen, order);
                }
            }
            order.push(number.to_owned());
        }
        let mut order = Vec::new();
        let mut seen = BTreeSet::new();
        for number in &roots {
            ensure!(
                assemblies.contains(number),
                "{number} is not an assembly in this project"
            );
            visit(self, number, &assemblies, &mut seen, &mut order);
        }
        let mut refreshed = Vec::new();
        for number in order {
            let revision = self.latest_revision(&number)?;
            if revision.state != RevisionState::InWork || self.is_external(&number) {
                continue;
            }
            let problem = self.refresh_assembly(&number, &revision.id)?;
            refreshed.push((number, revision.id, problem));
        }
        Ok(refreshed)
    }

    pub(crate) fn generate_revision_previews(&self, directory: &Path, files: &mut Vec<RevisionFile>) {
        let Some(model) = files
            .iter()
            .find(|file| file.name.to_ascii_lowercase().ends_with(".sc"))
        else {
            return;
        };
        match super::solidcraft::generate_previews(
            &self.config,
            directory.join(&model.name),
            directory,
        ) {
            Ok(problem) => {
                if let Some(problem) = problem {
                    eprintln!("warning: {problem}");
                }
                for name in ["model.3mf", "iso.png"] {
                    files.retain(|file| file.name != name);
                    if let Ok(sha256) = Self::hash_file(directory.join(name)) {
                        files.push(RevisionFile {
                            name: name.to_owned(),
                            sha256,
                        });
                    }
                }
                files.sort_by(|a, b| a.name.cmp(&b.name));
            }
            Err(error) => eprintln!("warning: could not generate SolidCraft previews: {error:#}"),
        }
    }

    pub fn hash_file(path: impl AsRef<Path>) -> Result<String> {
        let mut file = fs::File::open(path.as_ref())?;
        let mut hasher = Sha256::new();
        let mut buffer = [0; 65536];
        loop {
            let count = file.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            hasher.update(&buffer[..count]);
        }
        Ok(format!("{:x}", hasher.finalize()))
    }

    /// What every part number starts with: `TEL-`, or `TEL-B` in a Build area.
    pub fn number_head(&self) -> String {
        if self.config.build {
            format!("{}-B", self.config.number_prefix)
        } else {
            format!("{}-", self.config.number_prefix)
        }
    }

    pub fn next_part_number(&self) -> Result<String> {
        Ok(self.next_part_numbers(1)?.remove(0))
    }

    /// The next `count` free part numbers, in order (what `count` new parts in a row get).
    pub fn next_part_numbers(&self, count: usize) -> Result<Vec<String>> {
        let head = self.number_head();
        let mut max_number = 0u64;
        let numbers = self
            .list_parts()?
            .into_iter()
            .map(|part| part.number)
            .chain(self.deleted_numbers()?);
        for number in numbers {
            if let Some(suffix) = number.strip_prefix(&head) {
                if let Ok(value) = suffix.parse::<u64>() {
                    max_number = max_number.max(value);
                }
            }
        }
        Ok((1..=count as u64)
            .map(|offset| {
                format!(
                    "{head}{:0width$}",
                    max_number + offset,
                    width = self.config.number_digits
                )
            })
            .collect())
    }

    fn check_number(&self, number: &str) -> Result<()> {
        ensure!(safe_name(number), "invalid part number");
        ensure!(
            self.part_dir(number).join("part.toml").exists(),
            "unknown part {number}"
        );
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
struct WorkspaceLock {
    workspace: String,
    created: String,
}

fn validate_sources(sources: &[PathBuf]) -> Result<()> {
    let mut names = BTreeMap::new();
    for source in sources {
        ensure!(
            source.is_file(),
            "source file does not exist: {}",
            source.display()
        );
        let name = source
            .file_name()
            .and_then(|name| name.to_str())
            .context("source file name is not UTF-8")?;
        let name = if source
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("sc"))
        {
            "model.sc"
        } else {
            name
        };
        ensure!(
            safe_name(name) && name != "rev.toml",
            "invalid revision file name: {name}"
        );
        ensure!(
            name != "model.3mf" && name != "iso.png",
            "{name} is reserved for generated previews"
        );
        ensure!(
            !names.insert(name, ()).is_some(),
            "multiple source files map to {name}"
        );
    }
    Ok(())
}

fn copy_sources(sources: &[PathBuf], destination: &Path) -> Result<Vec<RevisionFile>> {
    validate_sources(sources)?;
    let mut files = BTreeMap::new();
    for source in sources {
        let source_name = source
            .file_name()
            .and_then(|n| n.to_str())
            .context("source file name is not UTF-8")?;
        let name = if source
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("sc"))
        {
            "model.sc"
        } else {
            source_name
        };
        ensure!(
            safe_name(name) && name != "rev.toml",
            "invalid revision file name: {name}"
        );
        fs::copy(source, destination.join(name))
            .with_context(|| format!("copying {}", source.display()))?;
        set_writable(&destination.join(name), true)?;
        files.insert(
            name.to_owned(),
            RevisionFile {
                name: name.to_owned(),
                sha256: Project::hash_file(destination.join(name))?,
            },
        );
    }
    Ok(files.into_values().collect())
}

pub(crate) fn set_writable(path: &Path, writable: bool) -> Result<()> {
    let mut permissions = fs::metadata(path)?.permissions();
    permissions.set_readonly(!writable);
    fs::set_permissions(path, permissions)?;
    Ok(())
}

pub(crate) fn safe_name(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && !value.contains('/')
        && !value.contains('\\')
}

pub(crate) fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn compare_revisions(a: &str, b: &str) -> std::cmp::Ordering {
    fn key(value: &str) -> (String, u32) {
        let mut parts = value.split('.');
        (
            parts.next().unwrap_or_default().to_owned(),
            parts.next().unwrap_or("0").parse().unwrap_or(0),
        )
    }
    key(a).cmp(&key(b))
}

pub(crate) fn write_toml<T: serde::Serialize>(path: &Path, value: &T) -> Result<()> {
    fs::write(path, toml::to_string_pretty(value)?)?;
    Ok(())
}

/// Reads a `rev.toml`. Parts lists saved by older versions could name the part itself (e.g. a
/// STEP import guessed from the imported file's name); a part is never a component of itself.
fn read_revision(number: &str, path: &Path) -> Result<Revision> {
    let mut revision: Revision = read_toml(path)?;
    revision.bom.retain(|child| child.number != number);
    Ok(revision)
}

pub(crate) fn read_toml<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    let content =
        fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    toml::from_str(&content).with_context(|| format!("parsing {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_revises_and_releases_without_database() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let project = Project::initialize(temp.path(), ProjectConfig::default())?;
        let model = temp.path().join("model.sc");
        fs::write(&model, b"model A")?;
        let part = project.create_part(
            "Tube",
            PartKind::Part,
            "TEL-0001_tube",
            "",
            &[model.clone()],
        )?;
        assert_eq!(part.number, "TEL-0001");
        assert_eq!(project.latest_revision(&part.number)?.id, "A.1");
        project.release(&part.number, "A.1")?;
        assert!(
            fs::metadata(project.revision_dir(&part.number, "A.1").join("model.sc"))?
                .permissions()
                .readonly()
        );
        let changed = project.add_files(&part.number, &[model]);
        assert!(changed.is_err());
        assert_eq!(project.revise(&part.number, "Tube update")?.id, "B.1");
        assert!(
            !fs::metadata(project.revision_dir(&part.number, "B.1").join("model.sc"))?
                .permissions()
                .readonly()
        );
        assert!(temp.path().join("edm-project.toml").is_file());
        assert!(!temp.path().join("edm.db").exists());
        Ok(())
    }

    #[test]
    fn category_tags_round_trip_and_filter() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let project = Project::initialize(temp.path().join("project"), ProjectConfig::default())?;
        let model = temp.path().join("model.sc");
        fs::write(&model, b"model")?;
        let jig = project.create_part("Drill jig", PartKind::Part, "TEL-0001_jig", "", &[model.clone()])?;
        project.create_part("Tube", PartKind::Part, "TEL-0002_tube", "", &[model])?;
        // No category: nothing is written, so old and new part.toml files look the same.
        let text = fs::read_to_string(project.part_dir(&jig.number).join("part.toml"))?;
        assert!(!text.contains("category"));
        assert_eq!(project.set_category(&jig.number, " tool ")?.category, "tool");
        assert_eq!(project.part(&jig.number)?.category, "tool");
        let tools: Vec<String> = project
            .list_parts()?
            .into_iter()
            .filter(|part| part.has_category("Tool"))
            .map(|part| part.number)
            .collect();
        assert_eq!(tools, vec![jig.number.clone()]);
        assert_eq!(project.list_parts()?.iter().filter(|part| part.has_category("")).count(), 2);
        assert!(project.set_category(&jig.number, "a\nb").is_err());
        assert_eq!(project.set_category(&jig.number, "")?.category, "");
        // A part.toml from an older version (no category field) still loads.
        let old: Part = toml::from_str("number = \"TEL-0009\"\nname = \"Old\"\nkind = \"part\"\nfile_stem = \"old\"\n")?;
        assert!(old.category.is_empty());
        Ok(())
    }

    #[test]
    fn creates_projects_only_in_new_or_empty_folders() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let target = temp.path().join("telescope");
        let config = ProjectConfig {
            name: "Telescope".to_owned(),
            number_prefix: "SCP".to_owned(),
            number_digits: 3,
            ..ProjectConfig::default()
        };
        let project = Project::initialize(&target, config.clone())?;
        assert!(Project::is_project(&target));
        assert!(target.join("parts").is_dir() && target.join("baselines").is_dir());
        assert_eq!(project.next_part_number()?, "SCP-001");
        assert_eq!(Project::open(&target)?.config, config);
        assert!(Project::initialize(&target, config.clone()).is_err());
        let occupied = temp.path().join("occupied");
        fs::create_dir_all(&occupied)?;
        fs::write(occupied.join("notes.txt"), b"keep me")?;
        assert!(Project::initialize(&occupied, config.clone()).is_err());
        assert!(!occupied.join("parts").exists());
        let bad_prefix = ProjectConfig {
            number_prefix: "T/L".to_owned(),
            ..config
        };
        assert!(Project::initialize(temp.path().join("bad"), bad_prefix).is_err());
        assert!(Project::open(temp.path()).is_err());
        Ok(())
    }

    #[test]
    fn opens_folders_created_with_the_former_vault_name() -> Result<()> {
        let temp = tempfile::tempdir()?;
        fs::create_dir_all(temp.path().join("parts"))?;
        write_toml(
            &temp.path().join("edm-vault.toml"),
            &ProjectConfig::default(),
        )?;
        assert!(Project::is_project(temp.path()));
        assert_eq!(Project::open(temp.path())?.config, ProjectConfig::default());
        Ok(())
    }

    #[test]
    fn adds_files_to_in_work_iteration_and_hashes_them() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let project = Project::initialize(temp.path().join("project"), ProjectConfig::default())?;
        let model = temp.path().join("model.sc");
        fs::write(&model, b"CAD model")?;
        let source = temp.path().join("drawing.pdf");
        fs::write(&source, b"drawing")?;
        let part = project.create_part("Tube", PartKind::Part, "TEL-0001_tube", "", &[model])?;
        let revision = project.add_files(&part.number, &[source])?;
        assert_eq!(revision.files.len(), 2);
        assert!(revision.files.iter().all(|file| file.sha256.len() == 64));
        Ok(())
    }

    #[test]
    fn new_models_generate_and_record_previews() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir()?;
        let cli = temp.path().join("solidcraft-cli");
        fs::write(
            &cli,
            "#!/bin/sh\ncase \"$1\" in run) content=mesh ;; snapshot) content=png ;; esac\nwhile [ $# -gt 0 ]; do if [ \"$1\" = \"--out\" ]; then shift; printf '%s' \"$content\" > \"$1\"; fi; shift; done\n",
        )?;
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o755))?;
        let model = temp.path().join("tube.sc");
        fs::write(&model, b"native model")?;
        let config = ProjectConfig {
            solidcraft_cli: cli.to_string_lossy().into_owned(),
            ..ProjectConfig::default()
        };
        let project = Project::initialize(temp.path().join("project"), config)?;
        let part = project.create_part("Tube", PartKind::Part, "TEL-0001_tube", "", &[model])?;
        let revision = project.latest_revision(&part.number)?;
        assert!(revision.files.iter().any(|file| file.name == "model.3mf"));
        assert!(revision.files.iter().any(|file| file.name == "iso.png"));
        assert_eq!(
            fs::read(project.revision_dir(&part.number, "A.1").join("model.3mf"))?,
            b"mesh"
        );
        assert_eq!(
            fs::read(project.revision_dir(&part.number, "A.1").join("iso.png"))?,
            b"png"
        );
        Ok(())
    }

    /// A project whose SolidCraft CLI is a stand-in that writes fake previews.
    fn fake_cli_project(temp: &Path) -> Result<Project> {
        use std::os::unix::fs::PermissionsExt;
        let cli = temp.join("solidcraft-cli");
        fs::write(
            &cli,
            "#!/bin/sh\ncase \"$1\" in run) content=mesh ;; snapshot) content=png ;; esac\nwhile [ $# -gt 0 ]; do if [ \"$1\" = \"--out\" ]; then shift; printf '%s' \"$content\" > \"$1\"; fi; shift; done\n",
        )?;
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o755))?;
        let config = ProjectConfig {
            solidcraft_cli: cli.to_string_lossy().into_owned(),
            ..ProjectConfig::default()
        };
        Project::initialize(temp.join("project"), config)
    }

    fn write_sc(path: &Path, document: &str) -> Result<()> {
        use std::io::Write;
        let mut archive = zip::ZipWriter::new(fs::File::create(path)?);
        archive.start_file("document.json", zip::write::SimpleFileOptions::default())?;
        archive.write_all(document.as_bytes())?;
        archive.finish()?;
        Ok(())
    }

    fn model_hash(project: &Project, number: &str) -> Result<String> {
        let revision = project.latest_revision(number)?;
        Ok(revision.files.iter().find(|file| file.name == "model.sc").context("no model")?.sha256.clone())
    }

    #[test]
    fn pre_release_parts_are_overwritten_in_place_and_parents_follow() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let project = fake_cli_project(temp.path())?;
        let tube_source = temp.path().join("tube.sc");
        write_sc(&tube_source, r#"{"metadata":{}}"#)?;
        let tube = project.create_part("Tube", PartKind::Part, "TEL-0001_tube", "", &[tube_source])?;
        let assembly_source = temp.path().join("assembly.sc");
        write_sc(
            &assembly_source,
            &format!(
                r#"{{"links":{{"1":{{"path":"../../TEL-0001/A.1/model.sc","file_sha256":"{}"}}}},"occurrences":[{{"component":1}}]}}"#,
                model_hash(&project, &tube.number)?
            ),
        )?;
        let assembly = project.create_part("Assembly", PartKind::Assembly, "TEL-0002_assembly", "", &[assembly_source])?;
        assert!(project.is_pre_release(&tube.number)?);

        // The child is overwritten: same id, new content.
        let changed = temp.path().join("tube2.sc");
        write_sc(&changed, r#"{"metadata":{"description":"longer"}}"#)?;
        let stored = project.checkin_files(&tube.number, &[(changed.clone(), "model.sc".to_owned())], Vec::new())?;
        assert_eq!(stored.id, "A.1");
        assert_eq!(project.revisions(&tube.number)?.len(), 1);
        let new_hash = model_hash(&project, &tube.number)?;
        assert_eq!(new_hash, Project::hash_file(&changed)?);

        // The parent's link hash is stale, so it is refreshed, also in place.
        let updates = project.update_parents(&[tube.number.clone()])?;
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].revision.as_deref(), Some("A.1"));
        assert_eq!(project.revisions(&assembly.number)?.len(), 1);
        let document = crate::core::scfile::read_sc(project.revision_dir(&assembly.number, "A.1").join("model.sc"))?;
        assert_eq!(document.link_hashes["../../TEL-0001/A.1/model.sc"], new_hash);
        let history = history::read_history(&project.part_dir(&assembly.number))?;
        assert!(history.iter().any(|event| event.comment.contains("overwrote A.1")), "{history:?}");
        // Nothing left to update.
        assert!(project.update_parents(&[tube.number.clone()])?.is_empty());

        // A stale staging folder is no revision and is removed by the next store.
        let stale = project.part_dir(&tube.number).join("A.1.new");
        fs::create_dir_all(&stale)?;
        fs::copy(project.revision_dir(&tube.number, "A.1").join("rev.toml"), stale.join("rev.toml"))?;
        assert_eq!(project.revisions(&tube.number)?.len(), 1);
        project.checkin_files(&tube.number, &[(changed.clone(), "model.sc".to_owned())], Vec::new())?;
        assert!(!stale.exists());
        assert!(!project.part_dir(&tube.number).join("A.1.old").exists());

        // After the first release iterations work as before.
        project.release(&tube.number, "A.1")?;
        assert!(!project.is_pre_release(&tube.number)?);
        project.revise(&tube.number, "next")?;
        let stored = project.checkin_files(&tube.number, &[(changed, "model.sc".to_owned())], Vec::new())?;
        assert_eq!(stored.id, "B.2");
        Ok(())
    }

    #[test]
    fn roll_back_before_release_overwrites_the_latest_revision() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let project = fake_cli_project(temp.path())?;
        let one = temp.path().join("one.sc");
        fs::write(&one, b"one")?;
        let part = project.create_part("Tube", PartKind::Part, "TEL-0001_tube", "", &[one])?;
        // A baseline on A.1 forces A.2 (the layout older projects have as well).
        let baseline = project.root().join("baselines").join("proto.toml");
        write_toml(
            &baseline,
            &super::super::model::Baseline {
                name: "proto".to_owned(),
                created: now(),
                parts: vec![super::super::model::BaselinePart { number: part.number.clone(), revision: "A.1".to_owned() }],
            },
        )?;
        let two = temp.path().join("two.sc");
        fs::write(&two, b"two")?;
        assert_eq!(project.checkin_files(&part.number, &[(two, "model.sc".to_owned())], Vec::new())?.id, "A.2");
        fs::remove_file(&baseline)?;

        assert_eq!(project.roll_back_target(&part.number)?, "A.2");
        let rolled = project.roll_back(&part.number, "A.1", "")?;
        assert_eq!(rolled.id, "A.2");
        assert_eq!(project.revisions(&part.number)?.len(), 2);
        assert_eq!(fs::read(project.revision_dir(&part.number, "A.2").join("model.sc"))?, b"one");
        assert!(rolled.comment.contains("overwrote A.2"));
        Ok(())
    }

    #[test]
    fn removed_subassemblies_can_be_deleted_before_release() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let project = fake_cli_project(temp.path())?;
        let source = |name: &str, json: &str| -> Result<PathBuf> {
            let path = temp.path().join(name);
            write_sc(&path, json)?;
            Ok(path)
        };
        let uses = |number: &str| format!(r#"{{"links":{{"1":{{"path":"../../{number}/A.1/model.sc"}}}},"occurrences":[{{"component":1}}]}}"#);
        let sub = project.create_part("Sub", PartKind::Assembly, "TEL-0001_sub", "", &[source("sub.sc", "{}")?])?;
        let old = project.create_part("Old", PartKind::Assembly, "TEL-0002_old", "", &[source("old.sc", "{}")?])?;
        let top = project.create_part(
            "Top",
            PartKind::Assembly,
            "TEL-0003_top",
            "",
            &[source("top.sc", &uses(&sub.number))?],
        )?;
        assert_eq!(project.where_used(&sub.number)?, vec![(top.number.clone(), "A.1".to_owned())]);
        assert!(project.delete_part(&sub.number).is_err());

        // New flow: the check-in without the subassembly overwrites A.1, so it is free to delete.
        let empty = source("top-empty.sc", "{}")?;
        let stored = project.checkin_files(&top.number, &[(empty.clone(), "model.sc".to_owned())], Vec::new())?;
        assert_eq!(stored.id, "A.1");
        assert!(project.where_used(&sub.number)?.is_empty());
        project.delete_part(&sub.number)?;

        // Legacy layout: A.1 uses `old`, A.2 (made by older versions) doesn't.
        let mut a1 = project.revision(&top.number, "A.1")?;
        let a2_dir = project.revision_dir(&top.number, "A.2");
        fs::create_dir_all(&a2_dir)?;
        fs::copy(project.revision_dir(&top.number, "A.1").join("model.sc"), a2_dir.join("model.sc"))?;
        let mut a2 = a1.clone();
        a2.id = "A.2".to_owned();
        a2.files.retain(|file| file.name == "model.sc");
        write_toml(&a2_dir.join("rev.toml"), &a2)?;
        let a1_dir = project.revision_dir(&top.number, "A.1");
        write_sc(&a1_dir.join("model.sc"), &uses(&old.number))?;
        a1.bom = vec![crate::core::model::BomEntry { number: old.number.clone(), qty: 1 }];
        write_toml(&a1_dir.join("rev.toml"), &a1)?;
        assert!(project.where_used(&old.number)?.is_empty());
        project.delete_part(&old.number)?;
        // Rolling back to A.1 would bring back the deleted part.
        let error = format!("{:#}", project.roll_back(&top.number, "A.1", "").unwrap_err());
        assert!(error.contains("TEL-0002") && error.contains("deleted"), "{error}");

        // Once released, every revision of an assembly counts again (also the replaced B.1).
        let bolt = project.create_part("Bolt", PartKind::Part, "TEL-0004_bolt", "", &[source("bolt.sc", "{}")?])?;
        let frame = project.create_part(
            "Frame",
            PartKind::Assembly,
            "TEL-0005_frame",
            "",
            &[source("frame.sc", &uses(&bolt.number))?],
        )?;
        project.release_with_children(&frame.number, "A.1")?;
        project.revise(&frame.number, "without the bolt")?;
        project.checkin_files(&frame.number, &[(empty, "model.sc".to_owned())], Vec::new())?;
        assert_eq!(
            project.where_used(&bolt.number)?,
            vec![(frame.number.clone(), "A.1".to_owned()), (frame.number.clone(), "B.1".to_owned())]
        );
        Ok(())
    }

    #[test]
    fn assemblies_are_deleted_with_the_parts_only_they_use() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let project = fake_cli_project(temp.path())?;
        let source = |name: &str, json: &str| -> Result<PathBuf> {
            let path = temp.path().join(name);
            write_sc(&path, json)?;
            Ok(path)
        };
        let uses = |numbers: &[&str]| {
            let links: Vec<String> = numbers
                .iter()
                .enumerate()
                .map(|(index, number)| format!(r#""{}":{{"path":"../../{number}/A.1/model.sc"}}"#, index + 1))
                .collect();
            let occurrences: Vec<String> =
                (1..=numbers.len()).map(|index| format!(r#"{{"component":{index}}}"#)).collect();
            format!(r#"{{"links":{{{}}},"occurrences":[{}]}}"#, links.join(","), occurrences.join(","))
        };
        let part = |name: &str, stem: &str| project.create_part(name, PartKind::Part, stem, "", &[source(&format!("{stem}.sc"), "{}")?]);
        let bolt = part("Bolt", "TEL-0001_bolt")?;
        let shared = part("Shared", "TEL-0002_shared")?;
        let pinned = part("Pinned", "TEL-0003_pinned")?;
        let nut = part("Nut", "TEL-0004_nut")?;
        let assembly = |name: &str, stem: &str, children: &[&str]| {
            project.create_part(name, PartKind::Assembly, stem, "", &[source(&format!("{stem}.sc"), &uses(children))?])
        };
        // `nut` is used by `sub` and directly by `top`; both are deleted, so it goes too.
        let sub = assembly("Sub", "TEL-0005_sub", &[&bolt.number, &shared.number, &pinned.number, &nut.number])?;
        let other = assembly("Other", "TEL-0006_other", &[&shared.number])?;
        let top = assembly("Top", "TEL-0007_top", &[&sub.number, &nut.number])?;
        write_toml(
            &project.root().join("baselines").join("proto.toml"),
            &super::super::model::Baseline {
                name: "proto".to_owned(),
                created: now(),
                parts: vec![super::super::model::BaselinePart { number: pinned.number.clone(), revision: "A.1".to_owned() }],
            },
        )?;

        let plan = project.delete_tree_plan(&top.number)?;
        assert_eq!(plan.delete[..2], [top.number.clone(), sub.number.clone()]);
        let mut rest = plan.delete[2..].to_vec();
        rest.sort();
        assert_eq!(rest, vec![bolt.number.clone(), nut.number.clone()]);
        assert_eq!(plan.kept.len(), 2, "{:?}", plan.kept);
        assert_eq!(plan.kept[0].0, shared.number);
        assert!(plan.kept[0].1.contains(&other.number));
        assert_eq!(plan.kept[1].0, pinned.number);
        assert!(plan.kept[1].1.contains("proto"));
        // A part used elsewhere cannot be the starting point.
        assert!(project.delete_tree_plan(&sub.number).is_err());

        let (deleted, kept) = project.delete_tree(&top.number)?;
        assert_eq!(deleted.len(), 4);
        assert!(deleted.iter().all(|(_, folder)| folder.join("part.toml").is_file()));
        assert_eq!(kept.len(), 2);
        let mut left: Vec<String> = project.list_parts()?.into_iter().map(|part| part.number).collect();
        left.sort();
        assert_eq!(left, vec![shared.number, pinned.number, other.number]);
        Ok(())
    }
}
