//! Imports a STEP assembly into a project: every part becomes a part (its geometry imported into
//! a SolidCraft design of its own) and every assembly an assembly of those parts, placed as in
//! the STEP file.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use serde_json::json;

use super::{
    Part, PartKind, Project,
    scfile::{LinkTarget, rewrite_part_links},
    solidcraft::{metadata_command, run_script},
    stepfile::{StepFile, StepStructure, is_identity},
    workspace::slug,
};

/// The name of the original STEP geometry stored with an imported part.
pub const STEP_MODEL: &str = "model.step";

#[derive(Debug, Clone)]
pub struct ImportOptions {
    /// Merge products that are identical copies (`Wippe_Assy`, `Wippe_Assy_1`, …) into one part.
    pub merge_identical: bool,
    /// A part with several solid bodies (as Fusion writes a multi-body design) becomes a
    /// sub-assembly with one part per body.
    pub split_bodies: bool,
    /// Import only this product (an index into [`StepStructure::nodes`], as read with the same
    /// `merge_identical`) and what is below it, e.g. one sub-assembly; `None` imports everything.
    pub root: Option<usize>,
}

impl Default for ImportOptions {
    fn default() -> Self {
        Self {
            merge_identical: true,
            split_bodies: true,
            root: None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ImportReport {
    /// Parts and assemblies created, children before the assemblies that use them.
    pub created: Vec<Part>,
    /// Part numbers of the top-level products.
    pub top: Vec<String>,
    pub warnings: Vec<String>,
}

/// Reads the structure of a STEP file without importing anything (the whole file; see
/// [`selected_structure`] for the part `options.root` selects).
pub fn read_structure(step: impl AsRef<Path>, options: &ImportOptions) -> Result<StepStructure> {
    StepFile::read(step)?.structure_with(options.merge_identical, options.split_bodies)
}

/// The part of `structure` an import with `options` creates: everything, or only the subtree of
/// `options.root`.
pub fn selected_structure(structure: &StepStructure, options: &ImportOptions) -> Result<StepStructure> {
    match options.root {
        Some(root) => structure.subtree(root),
        None => Ok(structure.clone()),
    }
}

/// Imports a STEP assembly. `progress` is told about each part before it is made
/// (index, count, name). If any part fails, the parts already created are deleted again
/// (moved to the project's `deleted/` folder).
pub fn import_step(
    project: &Project,
    step: impl AsRef<Path>,
    options: &ImportOptions,
    mut progress: impl FnMut(usize, usize, &str),
) -> Result<ImportReport> {
    let step = step.as_ref();
    let file = StepFile::read(step)?;
    let structure = selected_structure(
        &file.structure_with(options.merge_identical, options.split_bodies)?,
        options,
    )?;
    let staging = tempfile::Builder::new()
        .prefix("rust-edm-step-import-")
        .tempdir()
        .context("creating a folder for the import")?;
    let mut report = ImportReport {
        warnings: structure.warnings.clone(),
        ..ImportReport::default()
    };
    let source_name = step
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let result = import_nodes(
        project,
        &file,
        &structure,
        staging.path(),
        &source_name,
        &mut report,
        &mut progress,
    );
    if let Err(error) = result {
        for part in report.created.iter().rev() {
            let _ = project.delete_part(&part.number);
        }
        return Err(error.context(format!("importing {}", step.display())));
    }
    Ok(report)
}

fn import_nodes(
    project: &Project,
    file: &StepFile,
    structure: &StepStructure,
    staging: &Path,
    source_name: &str,
    report: &mut ImportReport,
    progress: &mut impl FnMut(usize, usize, &str),
) -> Result<()> {
    let cli = &project.config.solidcraft_cli;
    // node → (part, its model in the staging folder)
    let mut made: BTreeMap<usize, (Part, PathBuf)> = BTreeMap::new();
    let count = structure.nodes.len();
    for (index, node) in structure.nodes.iter().enumerate() {
        progress(index, count, &node.name);
        let number = project.next_part_number()?;
        let stem = format!("{number}_{}", slug(&node.name, "part"));
        let model = staging.join(format!("{stem}.sc"));
        let description = if node.description.is_empty() {
            format!("Imported from {source_name}")
        } else {
            format!("{} (imported from {source_name})", node.description)
        };
        // A part's own STEP geometry, kept with it as `model.step` (with the original header,
        // so the schema / application protocol stays visible).
        let mut part_step = None;
        let kind = if node.is_assembly() {
            let mut commands = Vec::new();
            let mut inserted: BTreeMap<usize, usize> = BTreeMap::new();
            for child in &node.children {
                let (_, child_model) = &made[&child.node];
                let label = child_model
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .context("model file name is not UTF-8")?
                    .to_owned();
                let path = child_model
                    .to_str()
                    .context("import folder path is not UTF-8")?;
                let copies = inserted.entry(child.node).or_default();
                *copies += 1;
                commands.push(if *copies == 1 {
                    json!({"command":"component.insert_design","params":{"path":path,"name":label}})
                } else {
                    json!({"command":"component.insert_design","params":{"path":path,"name":label,"reuse":true}})
                });
                if !is_identity(&child.transform) {
                    let matrix: Vec<f64> = child.transform.iter().flatten().copied().collect();
                    commands.push(json!({
                        "command":"occurrence.move",
                        "params":{
                            "occurrence":format!("{label}:{copies}"),
                            "to_matrix":matrix,
                            "move_grounded":true,
                            "tolerance":1e-6
                        }
                    }));
                }
            }
            commands.push(metadata_command(&number, "A.1", &description));
            run_script(cli, staging, &json!({ "commands": commands }), &model)
                .with_context(|| format!("building assembly {} with solidcraft-cli", node.name))?;
            PartKind::Assembly
        } else {
            let step_dir = staging.join(&stem);
            fs::create_dir_all(&step_dir)?;
            let step_path = step_dir.join(STEP_MODEL);
            file.write_node(node, &step_path)?;
            let path = step_path
                .to_str()
                .context("import folder path is not UTF-8")?;
            let commands = vec![
                json!({"command":"file.insert_step","params":{"path":path,"name":node.name}}),
                metadata_command(&number, "A.1", &description),
            ];
            run_script(cli, staging, &json!({ "commands": commands }), &model)
                .with_context(|| format!("importing the geometry of {} with solidcraft-cli", node.name))?;
            part_step = Some(step_path);
            PartKind::Part
        };
        ensure!(model.is_file(), "solidcraft-cli did not write {}", model.display());
        let files: Vec<PathBuf> = std::iter::once(model.clone()).chain(part_step).collect();
        let part = project.create_part(&node.name, kind.clone(), &stem, &description, &files)?;
        ensure!(
            part.number == number,
            "project numbering changed while importing"
        );
        report.created.push(part.clone());
        if kind == PartKind::Assembly {
            point_links_at_project(project, &part, node.children.iter().map(|child| &made[&child.node].0))?;
        }
        made.insert(index, (part, model));
    }
    report.top = structure
        .roots
        .iter()
        .map(|root| made[root].0.number.clone())
        .collect();
    Ok(())
}

/// The stored assembly links its components by their names in the import folder; point the
/// links at the components' revision folders in the project instead, as check-in does.
fn point_links_at_project<'a>(
    project: &Project,
    assembly: &Part,
    children: impl Iterator<Item = &'a Part>,
) -> Result<()> {
    let mut targets = BTreeMap::new();
    for child in children {
        let revision = project.revision(&child.number, "A.1")?;
        if let Some(model) = revision.files.iter().find(|file| file.name == "model.sc") {
            targets.insert(
                child.number.clone(),
                LinkTarget {
                    path: format!("../../{}/A.1/{}", child.number, model.name),
                    sha256: model.sha256.clone(),
                },
            );
        }
    }
    let stored = project.revision_dir(&assembly.number, "A.1").join("model.sc");
    if rewrite_part_links(&stored, &project.part_resolver()?, &targets)? > 0 {
        let revision = project.revision(&assembly.number, "A.1")?;
        project.update_revision(&assembly.number, &revision)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{fs, io::Read, os::unix::fs::PermissionsExt};

    use super::*;
    use crate::core::{BomEntry, ProjectConfig, stepfile::tests::sample_step};

    /// A stand-in for `solidcraft-cli`: `run script --save out` writes a design whose links and
    /// occurrences follow the script's `component.insert_design` commands (and fails when told
    /// to), `--out` files get placeholder content.
    const FAKE_CLI: &str = r#"#!/usr/bin/env python3
import json, os, sys, zipfile
FAIL_ASSEMBLY = False
args = sys.argv[1:]
outs = [args[i + 1] for i, a in enumerate(args) if a == "--out"]
for out in outs:
    open(out, "w").write("preview")
if "--save" in args:
    script = json.load(open(args[1]))
    links, occurrences, metadata = {}, [], {}
    for command in script["commands"]:
        params = command["params"]
        if command["command"] == "file.insert_step":
            assert open(params["path"]).read().startswith("ISO-10303-21;"), "no STEP file"
        if command["command"] == "component.insert_design":
            if FAIL_ASSEMBLY:
                sys.exit("assembly refused")
            name = os.path.basename(params["path"])
            key = next((k for k, l in links.items() if l["path"] == name), None)
            if key is None or not params.get("reuse"):
                key = str(len(links) + 1)
                links[key] = {"path": name, "file_sha256": ""}
            occurrences.append({"component": int(key), "name": params["name"]})
        if command["command"] == "occurrence.move":
            assert len(params["to_matrix"]) == 12
        if command["command"] == "document.metadata.set":
            metadata = params["values"]
    with zipfile.ZipFile(args[args.index("--save") + 1], "w") as archive:
        archive.writestr("document.json", json.dumps({"metadata": metadata, "links": links, "occurrences": occurrences}))
"#;

    fn fake_project(temp: &Path, fail_assembly: bool) -> Result<Option<(Project, PathBuf)>> {
        if std::process::Command::new("python3").arg("--version").output().is_err() {
            eprintln!("python3 not found; skipping");
            return Ok(None);
        }
        let cli = temp.join("solidcraft-cli");
        let script = if fail_assembly {
            FAKE_CLI.replace("FAIL_ASSEMBLY = False", "FAIL_ASSEMBLY = True")
        } else {
            FAKE_CLI.to_owned()
        };
        fs::write(&cli, script)?;
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o755))?;
        let config = ProjectConfig {
            solidcraft_cli: cli.to_string_lossy().into_owned(),
            ..ProjectConfig::default()
        };
        let project = Project::initialize(temp.join("project"), config)?;
        let step = temp.join("sample.step");
        fs::write(&step, sample_step().chars().map(|c| c as u32 as u8).collect::<Vec<u8>>())?;
        Ok(Some((project, step)))
    }

    fn links(path: &Path) -> Result<Vec<String>> {
        let mut archive = zip::ZipArchive::new(fs::File::open(path)?)?;
        let mut text = String::new();
        archive.by_name("document.json")?.read_to_string(&mut text)?;
        let document: serde_json::Value = serde_json::from_str(&text)?;
        let mut paths: Vec<String> = document["links"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(_, link)| link["path"].as_str().map(str::to_owned))
            .collect();
        paths.sort();
        Ok(paths)
    }

    #[test]
    fn imports_parts_and_assemblies_with_their_quantities_and_links() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let Some((project, step)) = fake_project(temp.path(), false)? else {
            return Ok(());
        };
        let mut seen = Vec::new();
        let report = import_step(&project, &step, &ImportOptions::default(), |index, count, name| {
            seen.push(format!("{}/{count} {name}", index + 1));
        })?;
        assert_eq!(seen, ["1/4 Bolt", "2/4 Sub", "3/4 Hülse", "4/4 Top"]);
        let made: Vec<(String, String, PartKind)> = report
            .created
            .iter()
            .map(|part| (part.number.clone(), part.name.clone(), part.kind.clone()))
            .collect();
        assert_eq!(
            made,
            [
                ("TEL-0001".to_owned(), "Bolt".to_owned(), PartKind::Part),
                ("TEL-0002".to_owned(), "Sub".to_owned(), PartKind::Assembly),
                ("TEL-0003".to_owned(), "Hülse".to_owned(), PartKind::Part),
                ("TEL-0004".to_owned(), "Top".to_owned(), PartKind::Assembly),
            ]
        );
        assert_eq!(report.top, ["TEL-0004"]);
        assert_eq!(project.part("TEL-0003")?.file_stem, "TEL-0003_hülse");
        let bom = |number: &str| -> Result<Vec<BomEntry>> { Ok(project.revision(number, "A.1")?.bom) };
        let entry = |number: &str, qty| BomEntry {
            number: number.to_owned(),
            qty,
        };
        assert_eq!(bom("TEL-0002")?, [entry("TEL-0001", 1)]);
        assert_eq!(bom("TEL-0004")?, [entry("TEL-0002", 2), entry("TEL-0003", 1)]);
        let top_model = project.revision_dir("TEL-0004", "A.1").join("model.sc");
        assert_eq!(
            links(&top_model)?,
            ["../../TEL-0002/A.1/model.sc", "../../TEL-0003/A.1/model.sc"]
        );
        let revision = project.revision("TEL-0004", "A.1")?;
        let model = revision.files.iter().find(|file| file.name == "model.sc").unwrap();
        assert_eq!(model.sha256, Project::hash_file(&top_model)?, "hash follows the link rewrite");
        assert!(revision.files.iter().any(|file| file.name == "iso.png"));
        // Parts keep their own STEP geometry with the original header; assemblies have none.
        assert!(!revision.files.iter().any(|file| file.name == STEP_MODEL));
        let bolt = project.revision("TEL-0001", "A.1")?;
        let step_file = bolt.files.iter().find(|file| file.name == STEP_MODEL).expect("model.step stored");
        let stored = project.revision_dir("TEL-0001", "A.1").join(STEP_MODEL);
        assert_eq!(step_file.sha256, Project::hash_file(&stored)?);
        let schema = crate::core::stepfile::step_schema(&stored).expect("schema in the header");
        assert_eq!(schema.protocol, Some("AP214"));
        assert_eq!(StepFile::read(&stored)?.structure(true)?.part_count(), 1);
        Ok(())
    }

    #[test]
    fn imports_into_the_build_area_only() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let Some((project, step)) = fake_project(temp.path(), false)? else {
            return Ok(());
        };
        let build = crate::core::build::build_project(&project)?;
        let report = import_step(&build, &step, &ImportOptions::default(), |_, _, _| {})?;
        let numbers: Vec<&str> = report.created.iter().map(|part| part.number.as_str()).collect();
        assert_eq!(numbers, ["TEL-B0001", "TEL-B0002", "TEL-B0003", "TEL-B0004"]);
        assert_eq!(report.top, ["TEL-B0004"]);
        assert_eq!(build.list_parts()?.len(), 4);
        assert!(project.list_parts()?.is_empty());
        assert!(build.revision("TEL-B0004", "A.1")?.bom.iter().all(|entry| entry.number.starts_with("TEL-B")));
        Ok(())
    }

    #[test]
    fn imports_only_the_chosen_subassembly() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let Some((project, step)) = fake_project(temp.path(), false)? else {
            return Ok(());
        };
        let structure = read_structure(&step, &ImportOptions::default())?;
        let sub = structure.find("sub").expect("Sub is in the sample");
        let options = ImportOptions {
            root: Some(sub),
            ..ImportOptions::default()
        };
        let selected = selected_structure(&structure, &options)?;
        assert_eq!((selected.part_count(), selected.assembly_count()), (1, 1));
        let report = import_step(&project, &step, &options, |_, _, _| {})?;
        let names: Vec<&str> = report.created.iter().map(|part| part.name.as_str()).collect();
        assert_eq!(names, ["Bolt", "Sub"]);
        assert_eq!(report.top, ["TEL-0002"]);
        assert_eq!(
            project.revision("TEL-0002", "A.1")?.bom,
            [BomEntry { number: "TEL-0001".to_owned(), qty: 1 }]
        );
        assert!(structure.subtree(99).is_err());
        Ok(())
    }

    #[test]
    fn a_failed_import_removes_what_it_created() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let Some((project, step)) = fake_project(temp.path(), true)? else {
            return Ok(());
        };
        let result = import_step(&project, &step, &ImportOptions::default(), |_, _, _| {});
        let error = format!("{:#}", result.unwrap_err());
        assert!(error.contains("building assembly Sub"), "{error}");
        assert!(project.list_parts()?.is_empty());
        assert_eq!(project.next_part_number()?, "TEL-0002", "numbers are not reused");
        Ok(())
    }
}
