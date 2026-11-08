use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use super::project::{read_toml, set_writable, write_toml};
use super::{Baseline, BaselinePart, Project, Revision, RevisionState};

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

pub fn checkout(
    project: &Project,
    number: &str,
    workspace: impl AsRef<Path>,
    configuration: &str,
) -> Result<WorkspaceManifest> {
    let workspace = workspace.as_ref();
    fs::create_dir_all(workspace.join(".edm"))?;
    let mut manifest = WorkspaceManifest {
        project: project
            .root()
            .canonicalize()?
            .to_string_lossy()
            .into_owned(),
        configuration: configuration.to_owned(),
        entries: Vec::new(),
    };
    let mut visited = BTreeSet::new();
    checkout_part(project, number, workspace, &mut manifest, &mut visited)?;
    for index in (0..manifest.entries.len()).rev() {
        if rewrite_workspace_entry_links(&manifest, index, workspace)? > 0 {
            let model = manifest.entries[index]
                .files
                .iter_mut()
                .find(|file| file.project_name.to_ascii_lowercase().ends_with(".sc"));
            if let Some(model) = model {
                model.sha256 = Project::hash_file(workspace.join(&model.workspace_name))?;
            }
        }
    }
    write_toml(&workspace.join(".edm/workspace.toml"), &manifest)?;
    Ok(manifest)
}

fn checkout_part(
    project: &Project,
    number: &str,
    workspace: &Path,
    manifest: &mut WorkspaceManifest,
    visited: &mut BTreeSet<String>,
) -> Result<()> {
    if !visited.insert(number.to_owned()) {
        return Ok(());
    }
    let part = project.part(number)?;
    let revision = select_revision(project, number, &manifest.configuration)?;
    project.lock_workspace(number, workspace)?;
    let source_dir = project.revision_dir(number, &revision.id);
    let mut entry = WorkspaceEntry {
        number: number.to_owned(),
        revision: revision.id.clone(),
        files: Vec::new(),
    };
    for file in &revision.files {
        let workspace_name = workspace_file_name(&part.file_stem, &file.name);
        fs::copy(source_dir.join(&file.name), workspace.join(&workspace_name))
            .with_context(|| format!("checking out {}", file.name))?;
        set_writable(&workspace.join(&workspace_name), true)?;
        entry.files.push(WorkspaceFile {
            project_name: file.name.clone(),
            workspace_name,
            sha256: file.sha256.clone(),
        });
    }
    manifest.entries.push(entry);
    for child in revision.bom {
        checkout_part(project, &child.number, workspace, manifest, visited)?;
    }
    Ok(())
}

fn select_revision(project: &Project, number: &str, configuration: &str) -> Result<Revision> {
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

pub fn save_baseline(
    project: &Project,
    name: &str,
    workspace: impl AsRef<Path>,
) -> Result<Baseline> {
    ensure!(safe_name(name), "baseline name must be a simple file name");
    let manifest = read_manifest(workspace)?;
    ensure!(
        manifest.project == project.root().canonicalize()?.to_string_lossy(),
        "workspace belongs to a different project"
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
    read_toml(&workspace.as_ref().join(".edm/workspace.toml"))
}

pub fn checkin(project: &Project, workspace: impl AsRef<Path>) -> Result<Vec<Revision>> {
    let workspace = workspace.as_ref();
    let mut manifest = read_manifest(workspace)?;
    let project_root = project
        .root()
        .canonicalize()?
        .to_string_lossy()
        .into_owned();
    ensure!(
        manifest.project == project_root,
        "workspace belongs to a different project"
    );
    let mut updated = Vec::new();
    for index in (0..manifest.entries.len()).rev() {
        let _ = rewrite_workspace_entry_links(&manifest, index, workspace)?;
        let mut entry = manifest.entries[index].clone();
        let part = project.part(&entry.number)?;
        let previous = project.revision(&entry.number, &entry.revision)?;
        let model = entry
            .files
            .iter()
            .find(|f| f.project_name.to_ascii_lowercase().ends_with(".sc"))
            .cloned();
        let (bom, parsed_bom) = if let Some(model) = model {
            match super::scfile::read_sc(workspace.join(&model.workspace_name)) {
                Ok(document) => (document.bom, true),
                Err(_) => (previous.bom.clone(), false),
            }
        } else {
            (previous.bom.clone(), false)
        };
        let mut changed = parsed_bom && bom != previous.bom;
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
        let model = entry
            .files
            .iter()
            .find(|f| f.project_name.to_ascii_lowercase().ends_with(".sc"))
            .cloned();
        let mut generated_previews = None;
        if let Some(model) = &model {
            let model_path = workspace.join(&model.workspace_name);
            let preview_3mf = workspace.join(format!("{}_model.3mf", part.file_stem));
            let preview_png = workspace.join(format!("{}_iso.png", part.file_stem));
            match super::solidcraft::generate_previews_to(
                &project.config.solidcraft_cli,
                model_path,
                &preview_3mf,
                &preview_png,
            ) {
                Ok(()) => {
                    files.push((preview_3mf.clone(), "model.3mf".to_owned()));
                    files.push((preview_png.clone(), "iso.png".to_owned()));
                    generated_previews = Some((preview_3mf, preview_png));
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
            if super::scfile::rewrite_links(&temporary_model, &targets).unwrap_or_default() > 0 {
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
        let revision_result = project.checkin_files(&entry.number, &files, bom);
        if let Some(path) = rewritten_model {
            let _ = fs::remove_file(path);
        }
        let revision = revision_result?;
        entry.revision = revision.id.clone();
        if let Some((preview_3mf, preview_png)) = generated_previews {
            for (name, path) in [("model.3mf", preview_3mf), ("iso.png", preview_png)] {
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
        updated.push(revision);
        manifest.entries[index] = entry;
    }
    write_toml(&workspace.join(".edm/workspace.toml"), &manifest)?;
    Ok(updated)
}

fn rewrite_workspace_entry_links(
    manifest: &WorkspaceManifest,
    index: usize,
    workspace: &Path,
) -> Result<usize> {
    let entry = manifest
        .entries
        .get(index)
        .context("workspace entry not found")?;
    let Some(model) = entry
        .files
        .iter()
        .find(|file| file.project_name.to_ascii_lowercase().ends_with(".sc"))
    else {
        return Ok(0);
    };
    let targets = workspace_link_targets(manifest, workspace)?;
    match super::scfile::rewrite_links(workspace.join(&model.workspace_name), &targets) {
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
) -> Result<BTreeMap<String, super::scfile::LinkTarget>> {
    let mut targets = BTreeMap::new();
    for entry in &manifest.entries {
        if let Some(model) = entry
            .files
            .iter()
            .find(|file| file.project_name.to_ascii_lowercase().ends_with(".sc"))
        {
            targets.insert(
                entry.number.clone(),
                super::scfile::LinkTarget {
                    path: model.workspace_name.clone(),
                    sha256: Project::hash_file(workspace.join(&model.workspace_name))?,
                },
            );
        }
    }
    Ok(targets)
}

fn project_link_targets(
    project: &Project,
    manifest: &WorkspaceManifest,
) -> Result<BTreeMap<String, super::scfile::LinkTarget>> {
    let mut targets = BTreeMap::new();
    for entry in &manifest.entries {
        let revision = project.revision(&entry.number, &entry.revision)?;
        if let Some(model) = revision
            .files
            .iter()
            .find(|file| file.name.to_ascii_lowercase().ends_with(".sc"))
        {
            targets.insert(
                entry.number.clone(),
                super::scfile::LinkTarget {
                    path: format!("../../{}/{}/{}", entry.number, entry.revision, model.name),
                    sha256: model.sha256.clone(),
                },
            );
        }
    }
    Ok(targets)
}

pub fn status(workspace: impl AsRef<Path>) -> Result<Vec<(String, bool)>> {
    let workspace = workspace.as_ref();
    let manifest = read_manifest(workspace)?;
    let mut result = Vec::new();
    for entry in manifest.entries {
        for file in entry.files {
            let path: PathBuf = workspace.join(&file.workspace_name);
            let changed = !path.is_file() || Project::hash_file(&path)? != file.sha256;
            result.push((format!("{}:{}", entry.number, file.workspace_name), changed));
        }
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
        assert_eq!(revisions[0].id, "A.2");
        assert!(status(&work)?.iter().all(|(_, changed)| !changed));
        assert!(!project.part_dir(&part.number).join("lock.toml").exists());
        let baseline = save_baseline(&project, "prototype", &work)?;
        assert_eq!(baseline.parts[0].revision, "A.2");
        let baseline_workspace = temp.path().join("baseline-workspace");
        checkout(
            &project,
            &part.number,
            &baseline_workspace,
            "baseline:prototype",
        )?;
        assert_eq!(
            read_manifest(&baseline_workspace)?.entries[0].revision,
            "A.2"
        );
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
        assert_eq!(checked_in[0].id, "A.2");
        let revision_dir = project.revision_dir(&part.number, "A.2");
        assert_eq!(
            fs::read(revision_dir.join("model.3mf"))?,
            b"checked-in-mesh"
        );
        assert_eq!(fs::read(revision_dir.join("iso.png"))?, b"checked-in-png");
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
            ["A.2", "A.2"]
        );
        assert_eq!(project.latest_revision(&child.number)?.id, "A.2");
        assert_eq!(
            link_path(&project.revision_dir(&parent.number, "A.2").join("model.sc"))?,
            "../../TEL-0001/A.2/model.sc"
        );
        assert_eq!(
            link_path(&workspace.join("TEL-0002_assembly.sc"))?,
            "TEL-0001_tube.sc"
        );
        assert!(status(&workspace)?.iter().all(|(_, changed)| !changed));
        Ok(())
    }
}
