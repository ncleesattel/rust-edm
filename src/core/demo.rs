use std::{collections::BTreeMap, fs, path::PathBuf};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::solidcraft::run_script;
use super::{Part, PartKind, Project};

pub fn create_telescope_demo(project: &Project) -> Result<Vec<Part>> {
    ensure!(
        project.list_parts()?.is_empty(),
        "the telescope demo requires an empty project"
    );
    let staging = tempfile::tempdir()?;
    let mut created = Vec::new();
    let geometries = [
        (
            "Telescope tube",
            "tube",
            json!({"command":"solid.cylinder","params":{"radius":30,"height":200,"name":"Tube"}}),
        ),
        (
            "Primary mirror",
            "primary_mirror",
            json!({"command":"solid.cylinder","params":{"radius":26,"height":8,"name":"Primary mirror"}}),
        ),
        (
            "Secondary mirror",
            "secondary_mirror",
            json!({"command":"solid.cylinder","params":{"radius":8,"height":5,"name":"Secondary mirror"}}),
        ),
        (
            "Spider",
            "spider",
            json!({"command":"solid.box","params":{"length":55,"width":3,"height":3,"name":"Spider"}}),
        ),
        (
            "Bracket",
            "bracket",
            json!({"command":"solid.box","params":{"length":20,"width":10,"height":8,"name":"Bracket"}}),
        ),
        (
            "Bolt",
            "bolt",
            json!({"command":"solid.cylinder","params":{"radius":2,"height":18,"name":"Bolt"}}),
        ),
        (
            "Nut",
            "nut",
            json!({"command":"solid.cylinder","params":{"radius":4,"height":5,"name":"Nut"}}),
        ),
    ];

    for (name, slug, geometry) in geometries {
        let number = project.next_part_number()?;
        let output = staging.path().join(format!("{slug}.sc"));
        let script = json!({"commands":[geometry, metadata_command(&number, name)]});
        run_script(
            &project.config.solidcraft_cli,
            staging.path(),
            &script,
            &output,
        )
        .with_context(|| format!("creating demo part {name}"))?;
        let stem = format!("{number}_{slug}");
        let part = project.create_part(
            name,
            PartKind::Part,
            &stem,
            &format!("Telescope {name}"),
            &[output],
        )?;
        ensure!(
            part.number == number,
            "project numbering changed while creating the demo"
        );
        created.push(part);
    }

    let assembly_number = project.next_part_number()?;
    let assembly_dir = project.revision_dir(&assembly_number, "A.1");
    fs::create_dir_all(&assembly_dir)?;
    let mut assembly_commands = Vec::<Value>::new();
    let placements = [
        (0, "Tube", [0, 0, 0]),
        (1, "Primary mirror", [0, 0, 0]),
        (2, "Secondary mirror", [0, 0, 190]),
        (3, "Spider", [0, 0, 185]),
        (4, "Bracket-1", [34, 0, 175]),
        (4, "Bracket-2", [-34, 0, 175]),
        (5, "Bolt-1", [34, 0, 175]),
        (5, "Bolt-2", [-34, 0, 175]),
        (5, "Bolt-3", [34, 0, 183]),
        (5, "Bolt-4", [-34, 0, 183]),
        (6, "Nut-1", [34, 0, 175]),
        (6, "Nut-2", [-34, 0, 175]),
        (6, "Nut-3", [34, 0, 183]),
        (6, "Nut-4", [-34, 0, 183]),
    ];
    for (index, name, translate) in placements {
        let part = created.get(index).context("demo part not found")?;
        assembly_commands.push(json!({
            "command":"component.insert_design",
            "params":{
                "path":project.revision_dir(&part.number, "A.1").join("model.sc").canonicalize()?.to_string_lossy(),
                "name":name,
                "translate":translate,
            }
        }));
    }
    assembly_commands.push(metadata_command(&assembly_number, "Telescope assembly"));
    let assembly_script = json!({"commands":assembly_commands});
    let assembly_source: PathBuf = staging.path().join("telescope_assembly.sc");
    run_script(
        &project.config.solidcraft_cli,
        &assembly_dir,
        &assembly_script,
        &assembly_source,
    )
    .context("creating telescope assembly")?;
    let stem = format!("{assembly_number}_telescope_assembly");
    let assembly = project.create_part(
        "Telescope assembly",
        PartKind::Assembly,
        &stem,
        "Sample telescope assembly with linked components",
        &[assembly_source],
    )?;
    ensure!(
        assembly.number == assembly_number,
        "project numbering changed while creating the assembly"
    );
    let mut link_targets = BTreeMap::new();
    for part in &created {
        let revision = project.latest_revision(&part.number)?;
        let model = revision
            .files
            .iter()
            .find(|file| file.name.eq_ignore_ascii_case("model.sc"))
            .context("demo part has no model.sc")?;
        link_targets.insert(
            part.number.clone(),
            super::scfile::LinkTarget {
                path: format!("../../{}/A.1/model.sc", part.number),
                sha256: model.sha256.clone(),
            },
        );
    }
    let assembly_model = project
        .revision_dir(&assembly.number, "A.1")
        .join("model.sc");
    super::scfile::rewrite_links(&assembly_model, &link_targets)?;
    let revision = project.latest_revision(&assembly.number)?;
    project.update_revision(&assembly.number, &revision)?;
    created.push(assembly);
    Ok(created)
}

fn metadata_command(number: &str, description: &str) -> Value {
    json!({
        "command":"document.metadata.set",
        "params":{"values":{"part_number":number,"revision":"A.1","description":description}}
    })
}
