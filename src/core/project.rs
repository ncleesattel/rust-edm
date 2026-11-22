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
            if entry.file_type()?.is_dir() && entry.path().join("rev.toml").exists() {
                revisions.push(read_revision(number, &entry.path().join("rev.toml"))?);
            }
        }
        revisions.sort_by(|a, b| compare_revisions(&a.id, &b.id));
        Ok(revisions)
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
    fn store_iteration(
        &self,
        number: &str,
        sources: &[(PathBuf, String)],
        bom: Vec<super::model::BomEntry>,
        update: Option<&str>,
    ) -> Result<Revision> {
        self.ensure_own(number)?;
        let previous = self.revisions(number)?.into_iter().last();
        let mut files = BTreeMap::new();
        let id = if let Some(previous) = previous {
            ensure!(
                previous.state == RevisionState::InWork,
                "release revisions are immutable; revise the part first"
            );
            let (major, iteration) = previous.id.split_once('.').context("invalid revision id")?;
            let iteration: u32 = iteration.parse().context("invalid revision iteration")?;
            let id = format!("{major}.{}", iteration + 1);
            let destination = self.revision_dir(number, &id);
            fs::create_dir_all(&destination)?;
            let old_dir = self.revision_dir(number, &previous.id);
            for file in previous.files {
                fs::copy(old_dir.join(&file.name), destination.join(&file.name))
                    .with_context(|| format!("copying {} to new iteration", file.name))?;
                files.insert(file.name.clone(), file);
            }
            id
        } else {
            ensure!(
                sources.iter().any(|(_, name)| name == "model.sc"),
                "the first revision of {number} needs a model.sc"
            );
            "A.1".to_owned()
        };
        let destination = self.revision_dir(number, &id);
        fs::create_dir_all(&destination)?;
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
        let (comment, action) = match update {
            Some(comment) => (comment, HistoryAction::Updated),
            None if id == "A.1" => ("Created from workspace", HistoryAction::Created),
            None => ("Checked in from workspace", HistoryAction::CheckedIn),
        };
        let revision = Revision {
            id,
            state: RevisionState::InWork,
            created: now(),
            comment: comment.to_owned(),
            files: files.into_values().collect(),
            bom,
        };
        write_toml(&destination.join("rev.toml"), &revision)?;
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
        let id = self.roll_back_target(number)?;
        let destination = self.revision_dir(number, &id);
        ensure!(!destination.exists(), "{number} {id} already exists");
        fs::create_dir_all(&destination)?;
        let from = self.revision_dir(number, &source.id);
        for file in &source.files {
            fs::copy(from.join(&file.name), destination.join(&file.name))
                .with_context(|| format!("copying {} from {}", file.name, source.id))?;
            set_writable(&destination.join(&file.name), true)?;
        }
        let note = format!("Rolled back to {}", source.id);
        let revision = Revision {
            id,
            state: RevisionState::InWork,
            created: now(),
            comment: if comment.trim().is_empty() {
                note.clone()
            } else {
                format!("{note}: {}", comment.trim())
            },
            files: source.files,
            bom: source.bom,
        };
        write_toml(&destination.join("rev.toml"), &revision)?;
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
    /// obsolete latest revision, the next iteration (`E.3`) of one still in work.
    pub fn roll_back_target(&self, number: &str) -> Result<String> {
        let latest = self.latest_revision(number)?;
        let (major, iteration) = latest.id.split_once('.').context("invalid revision id")?;
        Ok(if latest.state == RevisionState::InWork {
            let iteration: u32 = iteration.parse().context("invalid revision iteration")?;
            format!("{major}.{}", iteration + 1)
        } else {
            let next = major.chars().next().context("invalid revision id")? as u8 + 1;
            ensure!(next <= b'Z', "revision sequence exhausted");
            format!("{}.1", next as char)
        })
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
            let mut targets = BTreeMap::new();
            for (child, linked) in self.bom_revisions(&number, &revision)? {
                let Ok(current) = self.latest_revision(&child) else {
                    continue;
                };
                if current.state == RevisionState::Obsolete || current.id == linked {
                    continue;
                }
                if let Some(model) = current.files.iter().find(|file| is_model_name(&file.name)) {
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
                self.log_event(
                    &number,
                    HistoryAction::Updated,
                    &created.id,
                    "",
                    &created.comment,
                    &created.files,
                );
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
    pub fn where_used(&self, number: &str) -> Result<Vec<(String, String)>> {
        self.check_number(number)?;
        let mut users = Vec::new();
        for part in self.list_parts()? {
            if part.number == number {
                continue;
            }
            for revision in self.revisions(&part.number)? {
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
            if baseline.parts.iter().any(|part| part.number == number) {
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
}
