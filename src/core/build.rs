//! The Build area: special parts and assemblies needed for building, such as drilling fixtures,
//! protective plates and holding devices.
//!
//! It is a nested project in `build/` of a project, with its own numbers (`TEL-B0001`) and
//! `build = true` in its `edm-project.toml`. Build items have no release process: they keep their
//! single in-work revision, whose files are added, replaced and removed in place. Release,
//! revise, roll back, manufacturing data and workspace check-out are refused there. Creating
//! items, STEP import, previews, delete (to `build/deleted/`) and the viewer are the same code as
//! for the project's own parts. The SolidCraft, PrusaSlicer, user and GPG settings are taken from
//! the parent project, so they are set once.

use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Result, ensure};

use super::history::HistoryAction;
use super::model::{Part, ProjectConfig, Revision, RevisionState};
use super::project::{Project, write_toml};

pub const BUILD_DIR: &str = "build";

/// The folder of the Build area (it may not exist yet).
pub fn build_dir(project: &Project) -> PathBuf {
    project.root().join(BUILD_DIR)
}

/// Whether the project has a Build area already.
pub fn has_build(project: &Project) -> bool {
    Project::is_project(build_dir(project))
}

/// Opens the Build area of `project`, creating it the first time. Its tool settings follow the
/// parent project (they are not stored in `build/edm-project.toml`).
pub fn build_project(project: &Project) -> Result<Project> {
    ensure!(!project.is_build(), "{} is a Build area itself", project.root().display());
    let directory = build_dir(project);
    let mut build = if has_build(project) {
        Project::open(&directory)?
    } else {
        Project::initialize(
            &directory,
            ProjectConfig {
                name: format!("{} Build", project.config.name),
                number_prefix: project.config.number_prefix.clone(),
                number_digits: project.config.number_digits,
                build: true,
                ..ProjectConfig::default()
            },
        )?
    };
    let parent = &project.config;
    build.config.build = true;
    build.config.solidcraft_cli = parent.solidcraft_cli.clone();
    build.config.solidcraft_app = parent.solidcraft_app.clone();
    build.config.prusaslicer = parent.prusaslicer.clone();
    build.config.freecad_cli = parent.freecad_cli.clone();
    build.config.freecad_fallback = parent.freecad_fallback;
    build.config.import_jobs = parent.import_jobs;
    build.config.user = parent.user.clone();
    build.config.gpg_key = parent.gpg_key.clone();
    Ok(build)
}

/// The Build area, when it exists (nothing is created).
pub fn existing_build(project: &Project) -> Option<Result<Project>> {
    has_build(project).then(|| build_project(project))
}

fn ensure_build(build: &Project) -> Result<()> {
    ensure!(build.is_build(), "{} is not a Build area", build.root().display());
    Ok(())
}

/// Adds files to a Build item or replaces files of the same name (a `.sc` replaces its
/// `model.sc`) in its one revision; a new model gets new previews.
pub fn replace_files(build: &Project, number: &str, sources: &[PathBuf]) -> Result<Revision> {
    ensure_build(build)?;
    ensure!(!sources.is_empty(), "no files to add");
    build.add_files(number, sources)
}

/// Removes a file from a Build item. Its model and the generated previews stay (replace the
/// model, or delete the item instead).
pub fn remove_file(build: &Project, number: &str, name: &str) -> Result<Revision> {
    ensure_build(build)?;
    ensure!(
        !matches!(name, "model.sc" | "model.3mf" | "iso.png"),
        "{name} belongs to the model; replace the model or delete {number} instead"
    );
    let mut revision = build.latest_revision(number)?;
    ensure!(
        revision.files.iter().any(|file| file.name == name),
        "{number} has no file {name}"
    );
    revision.files.retain(|file| file.name != name);
    let directory = build.revision_dir(number, &revision.id);
    let path = directory.join(name);
    if path.exists() {
        fs::remove_file(&path)?;
    }
    write_toml(&directory.join("rev.toml"), &revision)?;
    build.log_event(number, HistoryAction::FilesAdded, &revision.id, "", &format!("removed {name}"), &revision.files);
    Ok(revision)
}

/// Makes `model.3mf` and `iso.png` of a Build item again and records the checksums of all its
/// files (the model may have been saved in SolidCraft in place).
pub fn regenerate_previews(build: &Project, number: &str) -> Result<Revision> {
    ensure_build(build)?;
    let mut revision = build.latest_revision(number)?;
    ensure!(
        revision.files.iter().any(|file| file.name.to_ascii_lowercase().ends_with(".sc")),
        "{number} has no SolidCraft model"
    );
    let directory = build.revision_dir(number, &revision.id);
    build.generate_revision_previews(&directory, &mut revision.files);
    for file in &mut revision.files {
        if let Ok(sha256) = Project::hash_file(directory.join(&file.name)) {
            file.sha256 = sha256;
        }
    }
    revision.files.sort_by(|a, b| a.name.cmp(&b.name));
    write_toml(&directory.join("rev.toml"), &revision)?;
    Ok(revision)
}

/// What stops [`move_to_build`] from moving part `number` of `project` (empty when it can).
pub fn move_blockers(project: &Project, number: &str) -> Result<Vec<String>> {
    let mut blockers = Vec::new();
    let part = project.part(number)?;
    if part.is_external() {
        blockers.push("it comes from another project".to_owned());
    }
    if let Some(workspace) = project.lock_owner(number)? {
        blockers.push(format!("it is checked out to {}", workspace.display()));
    }
    if let Some(folder) = super::manufacturing::mfg_lock_owner(project, number) {
        blockers.push(format!("its manufacturing data is checked out to {}", folder.display()));
    }
    if super::manufacturing::mfg_revisions(project, number)?
        .iter()
        .any(|revision| revision.state == RevisionState::Released)
    {
        blockers.push("it has released manufacturing data".to_owned());
    }
    let latest = project.latest_revision(number)?;
    if !latest.bom.is_empty() {
        blockers.push("it is an assembly that uses project parts; move or remove them from it first".to_owned());
    }
    for blocker in project.delete_blockers(number)? {
        if !blockers.contains(&blocker) {
            blockers.push(blocker);
        }
    }
    Ok(blockers)
}

/// Moves a part of the project (e.g. one tagged `tool` or `rig`) into the Build area: its latest
/// revision's files, name and description become a new Build item (noting where it came from),
/// then the part is deleted from the project (moved to `deleted/`, so it can be restored).
/// Refused for parts used in assemblies or baselines, checked-out parts, parts from other
/// projects and parts with released manufacturing data. Returns the new Build item.
pub fn move_to_build(project: &Project, number: &str) -> Result<Part> {
    ensure!(!project.is_build(), "{number} is already in a Build area");
    let blockers = move_blockers(project, number)?;
    ensure!(
        blockers.is_empty(),
        "{number} cannot be moved to Build because {}",
        blockers.join(" and ")
    );
    let part = project.part(number)?;
    let revision = project.latest_revision(number)?;
    let directory = project.revision_dir(number, &revision.id);
    // The previews are made again for the new item.
    let sources: Vec<PathBuf> = revision
        .files
        .iter()
        .filter(|file| !matches!(file.name.as_str(), "model.3mf" | "iso.png"))
        .map(|file| directory.join(&file.name))
        .collect();
    let build = build_project(project)?;
    let moved = format!("moved from {number} {}", revision.id);
    let description = if part.description.trim().is_empty() {
        format!("Moved from {number} {}", revision.id)
    } else {
        format!("{} ({moved})", part.description.trim())
    };
    let stem = format!("{}_{}", build.next_part_number()?, super::workspace::slug(&part.name, "item"));
    let item = build.create_part(&part.name, part.kind.clone(), &stem, &description, &sources)?;
    if let Err(error) = project.delete_part(number) {
        let _ = build.delete_part(&item.number);
        return Err(error.context(format!("{number} was not moved")));
    }
    Ok(item)
}

/// The folder of a Build item's files.
pub fn item_dir(build: &Project, number: &str) -> Result<PathBuf> {
    let revision = build.latest_revision(number)?;
    Ok(build.revision_dir(number, &revision.id))
}

/// `true` when `path` is (inside) the Build area of a project, e.g. to open it as a project.
pub fn is_inside_build(path: &Path) -> bool {
    path.ancestors().any(|ancestor| {
        ancestor.file_name().is_some_and(|name| name == BUILD_DIR)
            && Project::open(ancestor).is_ok_and(|project| project.is_build())
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;
    use crate::core::model::{BomEntry, PartKind, PartOrigin};
    use crate::core::project::write_toml;

    /// A project whose `solidcraft-cli` writes "preview" into every `--out` file.
    pub(crate) fn project_with_fake_cli(root: &Path) -> Result<Project> {
        let cli = root.join("solidcraft-cli");
        fs::write(
            &cli,
            "#!/bin/sh\nwhile [ $# -gt 0 ]; do if [ \"$1\" = --out ]; then echo preview > \"$2\"; fi; shift; done\n",
        )?;
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o755))?;
        let config = ProjectConfig {
            name: "Telescope".to_owned(),
            user: "Norm Tester".to_owned(),
            solidcraft_cli: cli.display().to_string(),
            ..ProjectConfig::default()
        };
        Project::initialize(root.join("project"), config)
    }

    #[test]
    fn the_build_area_is_a_nested_project_without_release() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let project = project_with_fake_cli(temp.path())?;
        let model = temp.path().join("plate.sc");
        fs::write(&model, b"plate v1")?;
        project.create_part("Tube", PartKind::Part, "TEL-0001_tube", "", &[model.clone()])?;
        assert!(!has_build(&project));

        let build = build_project(&project)?;
        assert!(has_build(&project));
        assert!(build.is_build());
        assert_eq!(build.root(), project.root().join("build"));
        assert_eq!(build.config.name, "Telescope Build");
        assert_eq!(build.config.solidcraft_cli, project.config.solidcraft_cli);
        assert_eq!(build.user(), "Norm Tester");
        let stored = fs::read_to_string(build.root().join("edm-project.toml"))?;
        assert!(stored.contains("build = true"), "{stored}");
        assert!(!stored.contains("Norm Tester"), "tool settings are inherited, not stored");
        // Opening again gives the same area; the parent's parts are not affected.
        assert_eq!(build_project(&project)?.root(), build.root());
        assert!(build_project(&build).is_err());

        let plate = build.create_part("Protective plate", PartKind::Part, "TEL-B0001_plate", "", &[model.clone()])?;
        assert_eq!(plate.number, "TEL-B0001");
        assert_eq!(build.next_part_number()?, "TEL-B0002");
        assert_eq!(project.next_part_number()?, "TEL-0002");
        assert_eq!(project.list_parts()?.len(), 1);
        assert_eq!(build.list_parts()?.len(), 1);
        let revision = build.latest_revision(&plate.number)?;
        assert!(revision.files.iter().any(|file| file.name == "iso.png"));

        // No release process.
        for error in [
            build.release_tree(&plate.number, "A.1", false).map(|_| ()),
            build.revise(&plate.number, "").map(|_| ()),
            build.roll_back(&plate.number, "A.1", "").map(|_| ()),
            crate::core::manufacturing::create_mfg(&build, &plate.number, "A.1", "").map(|_| ()),
            crate::core::workspace::checkout(&build, &plate.number, temp.path().join("ws"), "latest").map(|_| ()),
        ] {
            let error = format!("{:#}", error.unwrap_err());
            assert!(error.contains("no release process"), "{error}");
        }

        // Replace the model and add/remove a document in place.
        fs::write(&model, b"plate v2")?;
        let drawing = temp.path().join("drawing.pdf");
        fs::write(&drawing, b"%PDF")?;
        let replaced = replace_files(&build, &plate.number, &[model.clone(), drawing])?;
        assert_eq!(replaced.id, "A.1");
        assert_eq!(replaced.state, RevisionState::InWork);
        let item = item_dir(&build, &plate.number)?;
        assert_eq!(fs::read(item.join("model.sc"))?, b"plate v2");
        let model_hash = replaced.files.iter().find(|file| file.name == "model.sc").unwrap().sha256.clone();
        assert_eq!(model_hash, Project::hash_file(item.join("model.sc"))?);
        assert!(remove_file(&build, &plate.number, "model.sc").is_err());
        let removed = remove_file(&build, &plate.number, "drawing.pdf")?;
        assert!(!removed.files.iter().any(|file| file.name == "drawing.pdf"));
        assert!(!item.join("drawing.pdf").exists());
        fs::remove_file(item.join("iso.png"))?;
        regenerate_previews(&build, &plate.number)?;
        assert!(item.join("iso.png").is_file());
        // Not for the project's own parts.
        assert!(replace_files(&project, "TEL-0001", &[model]).is_err());

        // Deleting moves the item to build/deleted/, and its number is not reused.
        let deleted = build.delete_part(&plate.number)?;
        assert!(deleted.starts_with(project.root().join("build/deleted")));
        assert_eq!(build.next_part_number()?, "TEL-B0002");
        assert_eq!(project.list_parts()?.len(), 1);
        assert!(is_inside_build(&build.root().join("parts")));
        assert!(!is_inside_build(project.root()));
        Ok(())
    }

    #[test]
    fn tagged_parts_move_to_build_unless_something_needs_them() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let project = project_with_fake_cli(temp.path())?;
        let model = temp.path().join("jig.sc");
        fs::write(&model, b"jig")?;
        let drawing = temp.path().join("jig.pdf");
        fs::write(&drawing, b"%PDF jig")?;
        let jig = project.create_part("Drill jig", PartKind::Part, "TEL-0001_jig", "Drills the tube", &[model.clone(), drawing])?;
        project.set_category(&jig.number, "tool")?;
        project.release_tree(&jig.number, "A.1", false)?;
        project.revise(&jig.number, "wider")?;
        let used = project.create_part("Clamp", PartKind::Part, "TEL-0002_clamp", "", &[model.clone()])?;
        let frame = project.create_part("Frame", PartKind::Assembly, "TEL-0003_frame", "", &[model.clone()])?;
        let mut revision = project.revision(&frame.number, "A.1")?;
        revision.bom = vec![BomEntry { number: used.number.clone(), qty: 2 }];
        project.update_revision(&frame.number, &revision)?;
        let held = project.create_part("Holder", PartKind::Part, "TEL-0004_holder", "", &[model.clone()])?;
        let workspace = temp.path().join("ws");
        fs::create_dir_all(&workspace)?;
        project.lock_workspace(&held.number, &workspace)?;
        let copied = project.create_part("Copied", PartKind::Part, "TEL-0005_copied", "", &[model])?;
        let mut part = project.part(&copied.number)?;
        part.origin = Some(PartOrigin {
            project: "/elsewhere".to_owned(),
            project_name: "Other".to_owned(),
            revision: "A.1".to_owned(),
            imported: String::new(),
        });
        write_toml(&project.part_dir(&copied.number).join("part.toml"), &part)?;

        for (number, reason) in [
            (&used.number, "used by TEL-0003"),
            (&frame.number, "assembly that uses project parts"),
            (&held.number, "checked out"),
            (&copied.number, "another project"),
        ] {
            let error = format!("{:#}", move_to_build(&project, number).unwrap_err());
            assert!(error.contains(reason), "{number}: {error}");
            assert!(project.part(number).is_ok(), "{number} stays");
        }

        // A free part: its latest revision (B.1) becomes a Build item, the part is deleted.
        let item = move_to_build(&project, &jig.number)?;
        assert_eq!(item.number, "TEL-B0001");
        assert_eq!(item.name, "Drill jig");
        assert_eq!(item.description, "Drills the tube (moved from TEL-0001 B.1)");
        assert_eq!(item.category, "");
        let build = build_project(&project)?;
        let files: Vec<String> = build.latest_revision(&item.number)?.files.into_iter().map(|file| file.name).collect();
        assert!(files.contains(&"model.sc".to_owned()) && files.contains(&"jig.pdf".to_owned()), "{files:?}");
        assert!(files.contains(&"iso.png".to_owned()));
        assert!(project.part(&jig.number).is_err());
        assert!(project.root().join("deleted").read_dir()?.next().is_some());
        assert_eq!(project.next_part_number()?, "TEL-0006", "the number is not reused");
        assert!(move_to_build(&build, &item.number).is_err());
        Ok(())
    }

    #[test]
    fn parts_with_released_manufacturing_data_stay() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let (project, number) = crate::core::manufacturing::tests::released_part(temp.path())?;
        crate::core::manufacturing::create_mfg(&project, &number, "A.1", "")?;
        let stl = temp.path().join("bracket.stl");
        fs::write(&stl, b"solid")?;
        crate::core::manufacturing::add_mfg_files(&project, &number, &[stl])?;
        crate::core::manufacturing::release_mfg(&project, &number, "M1.1")?;
        let error = format!("{:#}", move_to_build(&project, &number).unwrap_err());
        assert!(error.contains("released manufacturing data"), "{error}");
        assert!(!has_build(&project), "nothing was created");
        Ok(())
    }
}
