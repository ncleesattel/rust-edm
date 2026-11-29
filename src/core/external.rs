//! Parts and assemblies from other projects. A released tree of another project is copied into
//! this one (same numbers, same `parts/<number>/<revision>/` folders, files read-only), with
//! `Part::origin` naming the source project and the release in use. The source project stays the
//! owner: the copies can be used in assemblies here, but never revised, released or checked in;
//! their release states follow the source ([`sync_states`]), and another of its releases can be
//! chosen at any time ([`use_release`]). Everything stays plain files: no links into the other
//! project are needed to open, check out or release the assemblies of this one.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use super::{
    ParentUpdate, Part, Project, RevisionState,
    history::{HISTORY_FILE, HistoryAction},
    model::PartOrigin,
    project::{read_toml, set_writable, write_toml},
    workspace::{release_tree_revisions, revision_letter},
};

/// What [`import_from_project`] or [`use_release`] did.
#[derive(Debug, Default)]
pub struct UseOutcome {
    /// The top part and the release now in use, e.g. `("MIR-0030", "B.1")`.
    pub top: (String, String),
    /// Revisions copied from the source project.
    pub copied: Vec<(String, String)>,
    /// Parts whose release in use changed: (number, from, to); `from` is empty for new parts.
    pub selected: Vec<(String, String, String)>,
    /// Assemblies of this project that got new revisions using the chosen releases.
    pub parents: Vec<ParentUpdate>,
}

/// A released revision of an external part, as offered for use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalRelease {
    pub revision: String,
    pub state: RevisionState,
    pub created: String,
    pub comment: String,
    /// Already copied into this project.
    pub copied: bool,
    /// The release in use here.
    pub in_use: bool,
}

impl ExternalRelease {
    /// e.g. `Release B (B.1)`.
    pub fn label(&self) -> String {
        format!("Release {} ({})", revision_letter(&self.revision), self.revision)
    }
}

fn canonical(path: &Path) -> String {
    path.canonicalize()
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// The project an external part comes from.
pub fn source_project(project: &Project, number: &str) -> Result<Project> {
    let origin = project
        .origin(number)
        .with_context(|| format!("{number} is a part of this project, not one from another project"))?;
    Project::open(&origin.project).with_context(|| {
        format!(
            "{number} comes from project {}, which can't be opened at {}",
            origin.project_name, origin.project
        )
    })
}

/// Released revisions of `number` in `source`, oldest first, for choosing what to bring in.
pub fn released_revisions(source: &Project, number: &str) -> Result<Vec<super::Revision>> {
    Ok(source
        .revisions(number)?
        .into_iter()
        .filter(|revision| revision.state == RevisionState::Released)
        .collect())
}

/// Copies the released tree of `number` (at `revision`, a full id like `B.1` or a letter; the
/// latest release when `None`) from the project at `source` into `project` and uses it there.
/// Parts the tree shares with earlier copies from the same project are reused. Refused when a
/// number or file name of the tree is already used by this project's own parts.
pub fn import_from_project(
    project: &Project,
    source: &Path,
    number: &str,
    revision: Option<&str>,
) -> Result<UseOutcome> {
    let source = Project::open(source)?;
    bring_release(project, &source, number, revision)
}

/// Uses another release of an external part (copying it first when needed). Assemblies of this
/// project that use the part get new revisions linking to it, up to the top.
pub fn use_release(project: &Project, number: &str, revision: &str) -> Result<UseOutcome> {
    let source = source_project(project, number)?;
    bring_release(project, &source, number, Some(revision))
}

fn bring_release(
    project: &Project,
    source: &Project,
    number: &str,
    revision: Option<&str>,
) -> Result<UseOutcome> {
    let source_root = canonical(source.root());
    ensure!(
        source_root != canonical(project.root()),
        "that is this project; choose another project"
    );
    let releases = released_revisions(source, number)?;
    let top = match revision {
        None => releases
            .last()
            .with_context(|| format!("{number} has no released revision in {}", source.config.name))?
            .id
            .clone(),
        Some(wanted) => releases
            .iter()
            .rev()
            .find(|r| r.id == wanted || (!wanted.contains('.') && revision_letter(&r.id) == wanted))
            .with_context(|| {
                format!("{number} has no released revision {wanted} in {}", source.config.name)
            })?
            .id
            .clone(),
    };
    let tree = release_tree_revisions(source, number, &top)?;

    // Check everything first, so nothing is copied when any of it would clash.
    let own_stems: BTreeMap<String, String> = project
        .list_parts()?
        .into_iter()
        .map(|part| (part.file_stem, part.number))
        .collect();
    for child in tree.keys() {
        let source_part = source.part(child)?;
        if project.part_dir(child).join("part.toml").exists() {
            let local = project.part(child)?;
            match &local.origin {
                None => bail!(
                    "{child} is already a part of this project ({}); it can't also come from {}",
                    local.name,
                    source.config.name
                ),
                Some(origin) if origin.project != source_root => bail!(
                    "{child} here comes from project {}, not from {}",
                    origin.project_name,
                    source.config.name
                ),
                Some(_) => {}
            }
        } else if let Some(other) = own_stems.get(&source_part.file_stem) {
            bail!(
                "the file name {} of {child} is already used by {other} in this project",
                source_part.file_stem
            );
        }
    }

    let mut outcome = UseOutcome {
        top: (number.to_owned(), top.clone()),
        ..UseOutcome::default()
    };
    for (child, child_revision) in &tree {
        let part_dir = project.part_dir(child);
        let source_part = source.part(child)?;
        let previous = if part_dir.join("part.toml").exists() {
            project.part(child)?.origin
        } else {
            fs::create_dir_all(&part_dir)?;
            let history = source.part_dir(child).join(HISTORY_FILE);
            if history.is_file() {
                fs::copy(&history, part_dir.join(HISTORY_FILE))?;
                set_writable(&part_dir.join(HISTORY_FILE), true)?;
            }
            None
        };
        let revision_dir = project.revision_dir(child, child_revision);
        if !revision_dir.join("rev.toml").exists() {
            copy_revision_folder(&source.revision_dir(child, child_revision), &revision_dir)?;
            project.log_event(
                child,
                HistoryAction::Imported,
                child_revision,
                "",
                &format!("Copied from project {} ({source_root})", source.config.name),
                &project.revision(child, child_revision).map(|r| r.files).unwrap_or_default(),
            );
            outcome.copied.push((child.clone(), child_revision.clone()));
        }
        let from = previous.as_ref().map(|origin| origin.revision.clone()).unwrap_or_default();
        let part = Part {
            origin: Some(PartOrigin {
                project: source_root.clone(),
                project_name: source.config.name.clone(),
                revision: child_revision.clone(),
                imported: previous.map(|origin| origin.imported).unwrap_or_else(now),
            }),
            ..source_part
        };
        write_toml(&part_dir.join("part.toml"), &part)?;
        if from != *child_revision {
            if !from.is_empty() {
                project.log_event(
                    child,
                    HistoryAction::ReleaseSelected,
                    child_revision,
                    "",
                    &format!("Uses {child_revision} instead of {from}"),
                    &[],
                );
            }
            outcome.selected.push((child.clone(), from, child_revision.clone()));
        }
    }
    let changed: Vec<String> = outcome
        .selected
        .iter()
        .filter(|(_, from, _)| !from.is_empty())
        .map(|(number, _, _)| number.clone())
        .collect();
    if !changed.is_empty() {
        outcome.parents = project.update_parents(&changed)?;
    }
    Ok(outcome)
}

/// Copies every file of a released revision folder and makes the copy read-only, like a
/// release in this project.
fn copy_revision_folder(from: &Path, to: &Path) -> Result<()> {
    ensure!(from.join("rev.toml").is_file(), "{} is not a revision folder", from.display());
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let target = to.join(entry.file_name());
        fs::copy(entry.path(), &target)
            .with_context(|| format!("copying {}", entry.path().display()))?;
        set_writable(&target, false)?;
    }
    set_writable(to, false)
}

/// The releases of an external part offered for use: those of its source project when it can be
/// opened (with their current states), else the ones already copied.
pub fn available_releases(project: &Project, number: &str) -> Result<Vec<ExternalRelease>> {
    let origin = project
        .origin(number)
        .with_context(|| format!("{number} is a part of this project, not one from another project"))?;
    let copied: BTreeSet<String> = project
        .revisions(number)?
        .into_iter()
        .map(|revision| revision.id)
        .collect();
    let revisions = match Project::open(&origin.project) {
        Ok(source) => source
            .revisions(number)?
            .into_iter()
            .filter(|revision| revision.state != RevisionState::InWork)
            .collect(),
        Err(_) => project.revisions(number)?,
    };
    Ok(revisions
        .into_iter()
        .map(|revision| ExternalRelease {
            copied: copied.contains(&revision.id),
            in_use: revision.id == origin.revision,
            revision: revision.id,
            state: revision.state,
            created: revision.created,
            comment: revision.comment,
        })
        .collect())
}

/// Makes the copied revisions follow the release states of their source projects (e.g. a release
/// made obsolete there). Returns `(number, revision, new state)` for each change, and the source
/// projects that couldn't be opened.
pub fn sync_states(project: &Project) -> Result<(Vec<(String, String, RevisionState)>, Vec<String>)> {
    let mut changes = Vec::new();
    let mut unreachable = BTreeSet::new();
    let mut sources: BTreeMap<String, Option<Project>> = BTreeMap::new();
    for part in project.list_parts()? {
        let Some(origin) = &part.origin else {
            continue;
        };
        let source = sources
            .entry(origin.project.clone())
            .or_insert_with(|| Project::open(&origin.project).ok());
        let Some(source) = source else {
            unreachable.insert(format!("{} ({})", origin.project_name, origin.project));
            continue;
        };
        for mut revision in project.revisions(&part.number)? {
            let Ok(original) = source.revision(&part.number, &revision.id) else {
                continue;
            };
            if original.state == revision.state {
                continue;
            }
            let directory = project.revision_dir(&part.number, &revision.id);
            let path = directory.join("rev.toml");
            set_writable(&directory, true)?;
            set_writable(&path, true)?;
            revision.state = original.state.clone();
            let written = write_toml(&path, &revision);
            set_writable(&path, false)?;
            set_writable(&directory, false)?;
            written?;
            project.log_event(
                &part.number,
                HistoryAction::StateSynced,
                &revision.id,
                "",
                &format!("{:?} in project {}", original.state, origin.project_name),
                &[],
            );
            changes.push((part.number.clone(), revision.id, original.state));
        }
    }
    Ok((changes, unreachable.into_iter().collect()))
}

/// Newer releases in the source projects than the ones in use: (number, in use, newest).
pub fn newer_releases(project: &Project) -> Result<Vec<(String, String, String)>> {
    let mut newer = Vec::new();
    for part in project.list_parts()? {
        let Some(origin) = &part.origin else {
            continue;
        };
        let Ok(source) = Project::open(&origin.project) else {
            continue;
        };
        if let Some(latest) = released_revisions(&source, &part.number)
            .unwrap_or_default()
            .last()
        {
            if latest.id != origin.revision
                && source
                    .revisions(&part.number)?
                    .iter()
                    .position(|r| r.id == latest.id)
                    > source.revisions(&part.number)?.iter().position(|r| r.id == origin.revision)
            {
                newer.push((part.number.clone(), origin.revision.clone(), latest.id.clone()));
            }
        }
    }
    Ok(newer)
}

/// One line of a where-used report: `number` uses the part (directly, or through the line above
/// it at `level - 1`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WhereUsedLine {
    pub level: usize,
    pub project_name: String,
    pub project: PathBuf,
    pub number: String,
    pub name: String,
    /// Revisions of `number` that use the part (or, for a copy line, the release in use).
    pub revisions: Vec<String>,
    /// The latest revision (for external parts: the release in use) is one of them.
    pub latest: bool,
    /// The line is a copy of the part in another project (level 0), not an assembly using it.
    pub copy: bool,
}

/// Where `number` is used: the assemblies of this project above it (all levels), then every other
/// project (of `others`, plus the part's own source project) holding a copy of it, with the
/// assemblies there that use it.
pub fn where_used_report(project: &Project, number: &str, others: &[PathBuf]) -> Result<Vec<WhereUsedLine>> {
    let mut lines = Vec::new();
    used_in(project, number, 0, &mut vec![number.to_owned()], &mut lines)?;
    let here = canonical(project.root());
    let home = project.origin(number).map(|origin| origin.project).unwrap_or_else(|| here.clone());
    let mut seen = BTreeSet::from([here.clone()]);
    let mut candidates: Vec<PathBuf> = vec![PathBuf::from(&home)];
    candidates.extend(others.iter().cloned());
    for candidate in candidates {
        let key = canonical(&candidate);
        if !seen.insert(key.clone()) || !Project::is_project(&candidate) {
            continue;
        }
        let Ok(other) = Project::open(&candidate) else {
            continue;
        };
        if !other.part_dir(number).join("part.toml").exists() {
            continue;
        }
        let Ok(part) = other.part(number) else {
            continue;
        };
        let (is_same, revisions) = match &part.origin {
            // A copy from the same home project.
            Some(origin) if origin.project == home => (true, vec![origin.revision.clone()]),
            // The home project itself, holding the original.
            None if key == home => (true, Vec::new()),
            _ => (false, Vec::new()),
        };
        if !is_same {
            continue;
        }
        lines.push(WhereUsedLine {
            level: 0,
            project_name: other.config.name.clone(),
            project: other.root().to_path_buf(),
            number: number.to_owned(),
            name: part.name.clone(),
            latest: true,
            revisions,
            copy: true,
        });
        used_in(&other, number, 1, &mut vec![number.to_owned()], &mut lines)?;
    }
    Ok(lines)
}

fn used_in(
    project: &Project,
    number: &str,
    level: usize,
    path: &mut Vec<String>,
    lines: &mut Vec<WhereUsedLine>,
) -> Result<()> {
    let mut users: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (user, revision) in project.where_used(number)? {
        users.entry(user).or_default().push(revision);
    }
    for (user, revisions) in users {
        let latest = project
            .latest_revision(&user)
            .is_ok_and(|latest| revisions.contains(&latest.id));
        lines.push(WhereUsedLine {
            level,
            project_name: project.config.name.clone(),
            project: project.root().to_path_buf(),
            name: project.part(&user).map(|part| part.name).unwrap_or_default(),
            number: user.clone(),
            revisions,
            latest,
            copy: false,
        });
        if !path.contains(&user) {
            path.push(user.clone());
            used_in(project, &user, level + 1, path, lines)?;
            path.pop();
        }
    }
    Ok(())
}

#[derive(Default, Serialize, Deserialize)]
struct KnownProjects {
    #[serde(default)]
    projects: Vec<String>,
}

/// `$XDG_CONFIG_HOME/rust-edm/projects.toml`: the projects opened or created on this machine,
/// searched by the where-used report. Kept outside the projects.
fn known_projects_file() -> Option<PathBuf> {
    let config = match std::env::var_os("XDG_CONFIG_HOME") {
        Some(path) if !path.is_empty() => PathBuf::from(path),
        _ => PathBuf::from(std::env::var_os("HOME")?).join(".config"),
    };
    Some(config.join("rust-edm").join("projects.toml"))
}

/// The projects known on this machine that still exist.
pub fn known_projects() -> Vec<PathBuf> {
    let Some(file) = known_projects_file() else {
        return Vec::new();
    };
    let known: KnownProjects = read_toml(&file).unwrap_or_default();
    known
        .projects
        .into_iter()
        .map(PathBuf::from)
        .filter(|path| Project::is_project(path))
        .collect()
}

/// Adds a project to [`known_projects`]; failures are ignored (it is only a search list).
pub fn remember_project(root: &Path) {
    let Some(file) = known_projects_file() else {
        return;
    };
    let mut known: KnownProjects = read_toml(&file).unwrap_or_default();
    let key = canonical(root);
    if known.projects.contains(&key) {
        return;
    }
    known.projects.push(key);
    known.projects.sort();
    if let Some(parent) = file.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = write_toml(&file, &known);
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;
    use crate::core::{
        PartKind, ProjectConfig,
        workspace::{checkin, checkout, select_revision},
    };

    fn write_sc(path: &Path, json: &str) -> Result<()> {
        let mut archive = zip::ZipWriter::new(fs::File::create(path)?);
        archive.start_file("document.json", zip::write::SimpleFileOptions::default())?;
        archive.write_all(json.as_bytes())?;
        archive.finish()?;
        Ok(())
    }

    fn project(root: &Path, name: &str, prefix: &str) -> Result<Project> {
        Project::initialize(
            root.join(name),
            ProjectConfig {
                name: name.to_owned(),
                number_prefix: prefix.to_owned(),
                // No SolidCraft in tests: previews and reloads are skipped with a warning.
                solidcraft_cli: "/nonexistent/solidcraft-cli".to_owned(),
                ..ProjectConfig::default()
            },
        )
    }

    #[test]
    fn uses_released_assemblies_of_another_project_and_switches_between_releases() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let source_file = |name: &str, json: &str| -> Result<PathBuf> {
            let dir = temp.path().join("sources").join(name);
            fs::create_dir_all(&dir)?;
            let path = dir.join("model.sc");
            write_sc(&path, json)?;
            Ok(path)
        };
        // The mirror project: a cell assembly MIR-0002 of two MIR-0001 plates, released as A and B.
        let mirror = project(temp.path(), "Mirror", "MIR")?;
        let plate = mirror.create_part("Plate", PartKind::Part, "MIR-0001_plate", "", &[source_file("plate", r#"{"v":1}"#)?])?;
        let cell = mirror.create_part(
            "Cell",
            PartKind::Assembly,
            "MIR-0002_cell",
            "",
            &[source_file(
                "cell",
                r#"{"links":{"1":{"path":"../../MIR-0001/A.1/model.sc"}},"occurrences":[{"component":1},{"component":1}]}"#,
            )?],
        )?;
        mirror.release_with_children(&cell.number, "A.1")?;
        mirror.revise_with_parents(&plate.number, "thicker")?;
        mirror.add_files(&plate.number, &[source_file("plate-b", r#"{"v":2}"#)?])?;
        mirror.release_with_children(&cell.number, "B.1")?;

        // The telescope project uses release A of the cell in its own assembly.
        let telescope = project(temp.path(), "Telescope", "TEL")?;
        let used = import_from_project(&telescope, mirror.root(), &cell.number, Some("A"))?;
        assert_eq!(used.top, ("MIR-0002".to_owned(), "A.1".to_owned()));
        assert_eq!(used.copied.len(), 2);
        let copy = telescope.part("MIR-0002")?;
        assert_eq!(copy.origin.as_ref().map(|o| o.revision.as_str()), Some("A.1"));
        assert_eq!(telescope.latest_revision("MIR-0001")?.id, "A.1");
        assert_eq!(select_revision(&telescope, "MIR-0002", "released")?.id, "A.1");
        assert_eq!(select_revision(&telescope, "MIR-0002", "latest")?.id, "A.1");
        let copied_model = telescope.revision_dir("MIR-0001", "A.1").join("model.sc");
        assert!(fs::metadata(&copied_model)?.permissions().readonly());
        telescope.create_part("Tube", PartKind::Part, "TEL-0001_tube", "", &[source_file("tube", r#"{"t":1}"#)?])?;
        let top = telescope.create_part(
            "Telescope",
            PartKind::Assembly,
            "TEL-0002_telescope",
            "",
            &[source_file(
                "top",
                r#"{"links":{"1":{"path":"../../MIR-0002/A.1/model.sc"},"2":{"path":"../../TEL-0001/A.1/model.sc"}},"occurrences":[{"component":1},{"component":2}]}"#,
            )?],
        )?;
        assert_eq!(telescope.next_part_number()?, "TEL-0003");
        assert_eq!(telescope.bom_revisions(&top.number, &telescope.revision(&top.number, "A.1")?)?.len(), 2);

        // Owned by the mirror project: nothing can change it here.
        assert!(telescope.revise("MIR-0002", "no").is_err());
        assert!(telescope.add_files("MIR-0001", &[source_file("x", "{}")?]).is_err());
        assert!(telescope.roll_back("MIR-0002", "A.1", "").is_err());
        // Released parts from elsewhere count as released for the release of this assembly.
        let released = telescope.release_with_children(&top.number, "A.1")?;
        let numbers: Vec<&str> = released.iter().map(|(number, _)| number.as_str()).collect();
        assert_eq!(numbers, ["TEL-0001", "TEL-0002"]);

        // Check-out: the copies are used, read-only and not locked; editing them is refused.
        let workspace = temp.path().join("ws");
        checkout(&telescope, &top.number, &workspace, "latest")?;
        assert!(telescope.lock_owner("MIR-0002")?.is_none());
        let cell_copy = workspace.join("MIR-0002_cell.sc");
        assert!(fs::metadata(&cell_copy)?.permissions().readonly());
        assert!(checkin(&telescope, &workspace)?.is_empty());
        // The check-in emptied the workspace; check out again to try editing the copy.
        assert!(!cell_copy.exists());
        checkout(&telescope, &top.number, &workspace, "latest")?;
        set_writable(&cell_copy, true)?;
        write_sc(&cell_copy, r#"{"edited":true}"#)?;
        let error = format!("{:#}", checkin(&telescope, &workspace).unwrap_err());
        assert!(error.contains("MIR-0002 (from project Mirror)"), "{error}");
        crate::core::workspace::remove_from_workspace(&telescope, &top.number, &workspace, true)?;

        // Release B is offered; switching to it copies it and the telescope follows (A -> B.1).
        let offered: Vec<(String, bool, bool)> = available_releases(&telescope, "MIR-0002")?
            .into_iter()
            .map(|r| (r.revision, r.copied, r.in_use))
            .collect();
        assert_eq!(offered, [("A.1".to_owned(), true, true), ("B.1".to_owned(), false, false)]);
        assert_eq!(newer_releases(&telescope)?.len(), 2);
        let switched = use_release(&telescope, "MIR-0002", "B")?;
        assert_eq!(switched.copied.len(), 2);
        let updated: Vec<(String, Option<String>)> =
            switched.parents.iter().map(|p| (p.number.clone(), p.revision.clone())).collect();
        assert_eq!(updated, [("TEL-0002".to_owned(), Some("B.1".to_owned()))]);
        assert_eq!(telescope.latest_revision("MIR-0001")?.id, "B.1");
        let new_top = telescope.revision(&top.number, "B.1")?;
        let children: BTreeMap<String, String> =
            telescope.bom_revisions(&top.number, &new_top)?.into_iter().collect();
        assert_eq!(children["MIR-0002"], "B.1");
        assert_eq!(children["TEL-0001"], "A.1");
        // Release A of the telescope still has the cell's release A.
        let old: BTreeMap<String, String> =
            telescope.bom_revisions(&top.number, &telescope.revision(&top.number, "A.1")?)?.into_iter().collect();
        assert_eq!(old["MIR-0002"], "A.1");
        // Back to A: nothing to copy, the telescope follows again.
        let back = use_release(&telescope, "MIR-0002", "A.1")?;
        assert!(back.copied.is_empty());
        assert_eq!(back.parents[0].revision.as_deref(), Some("B.2"));

        // The release state follows the source project.
        let directory = mirror.revision_dir("MIR-0002", "A.1");
        set_writable(&directory, true)?;
        set_writable(&directory.join("rev.toml"), true)?;
        let mut obsolete = mirror.revision("MIR-0002", "A.1")?;
        obsolete.state = RevisionState::Obsolete;
        write_toml(&directory.join("rev.toml"), &obsolete)?;
        let (changes, unreachable) = sync_states(&telescope)?;
        assert_eq!(changes, [("MIR-0002".to_owned(), "A.1".to_owned(), RevisionState::Obsolete)]);
        assert!(unreachable.is_empty());
        assert_eq!(telescope.revision("MIR-0002", "A.1")?.state, RevisionState::Obsolete);
        assert!(sync_states(&telescope)?.0.is_empty());

        // Where used, across both projects.
        let lines = where_used_report(&mirror, "MIR-0001", &[telescope.root().to_path_buf()])?;
        let summary: Vec<(usize, String, String, bool)> = lines
            .iter()
            .map(|l| (l.level, l.project_name.clone(), l.number.clone(), l.copy))
            .collect();
        assert_eq!(
            summary,
            [
                (0, "Mirror".to_owned(), "MIR-0002".to_owned(), false),
                (0, "Telescope".to_owned(), "MIR-0001".to_owned(), true),
                (1, "Telescope".to_owned(), "MIR-0002".to_owned(), false),
                (2, "Telescope".to_owned(), "TEL-0002".to_owned(), false),
            ]
        );
        // From the copy's side, the source project is found without being listed.
        let lines = where_used_report(&telescope, "MIR-0002", &[])?;
        assert!(lines.iter().any(|l| l.project_name == "Mirror" && l.copy));
        assert!(lines.iter().any(|l| l.number == "TEL-0002" && l.latest));
        Ok(())
    }

    #[test]
    fn refuses_clashing_numbers_and_unreleased_sources() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let model = temp.path().join("model.sc");
        write_sc(&model, r#"{"v":1}"#)?;
        let first = project(temp.path(), "First", "TEL")?;
        let second = project(temp.path(), "Second", "TEL")?;
        let bolt = first.create_part("Bolt", PartKind::Part, "TEL-0001_bolt", "", &[model.clone()])?;
        let error = format!("{:#}", import_from_project(&second, first.root(), &bolt.number, None).unwrap_err());
        assert!(error.contains("no released revision"), "{error}");
        first.release(&bolt.number, "A.1")?;
        second.create_part("Nut", PartKind::Part, "TEL-0001_nut", "", &[model])?;
        let error = format!("{:#}", import_from_project(&second, first.root(), &bolt.number, None).unwrap_err());
        assert!(error.contains("already a part of this project"), "{error}");
        assert!(import_from_project(&first, first.root(), &bolt.number, None).is_err());
        assert!(second.origin("TEL-0001").is_none(), "nothing was changed");
        Ok(())
    }
}
