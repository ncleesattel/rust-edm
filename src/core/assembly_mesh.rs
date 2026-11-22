//! An assembly's `model.3mf` assembled from its parts' meshes, for when SolidCraft's 3MF export
//! of the assembly fails or does not finish. The links and placements come from the assembly's
//! `.sc`; each part's mesh is the `model.3mf` next to its model (made by SolidCraft or the
//! FreeCAD fallback), and sub-assemblies without a mesh are assembled the same way. The 3MF
//! names `rust-edm` as its application, which is how the Files view tells it apart (see
//! [`assembled_from_parts`]).

use std::{
    collections::BTreeMap,
    fs,
    io::{BufWriter, Read, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use serde_json::Value;

use super::{
    project::Project,
    scfile::PartResolver,
    threemf::{self, IDENTITY, Transform, compose},
};

/// The `Application` of an assembled 3MF.
pub const APPLICATION: &str = "rust-edm";

/// Sub-assembly nesting limit (protects against links that point back at an assembly).
const MAX_DEPTH: usize = 16;

/// A linked component placed in the assembly.
struct Occurrence {
    name: String,
    link: String,
    transform: Transform,
}

/// The linked components of an assembly, how many bodies of its own it has, and moves of
/// linked bodies that could not be applied.
struct Assembly {
    occurrences: Vec<Occurrence>,
    own_bodies: usize,
    notes: Vec<String>,
}

/// Whether `model` is a SolidCraft assembly (it places at least one linked design).
pub fn is_assembly(model: &Path) -> bool {
    read_assembly(model).is_ok_and(|assembly| !assembly.occurrences.is_empty())
}

/// Whether a 3MF was assembled from part meshes by rust-edm.
pub fn assembled_from_parts(path: impl AsRef<Path>) -> bool {
    threemf::application(path).is_some_and(|application| application == APPLICATION)
}

/// Writes `model_3mf` of the assembly `model` from its parts' meshes. Returns the parts that
/// are left out (no mesh found) and other notes; an error means nothing was written.
pub fn join_part_meshes(model: &Path, model_3mf: &Path) -> Result<Vec<String>> {
    let lookup = Lookup::new(model);
    let mut placed = Vec::new();
    let mut notes = Vec::new();
    collect(model, &IDENTITY, 0, &lookup, &mut placed, &mut notes)?;
    // One object per distinct part mesh, placed once per occurrence.
    let mut objects: Vec<(String, threemf::Mesh)> = Vec::new();
    let mut index: BTreeMap<PathBuf, Option<usize>> = BTreeMap::new();
    let mut items = Vec::new();
    for (name, mesh_path, transform) in placed {
        let object = *index.entry(mesh_path.clone()).or_insert_with(|| {
            match threemf::load_3mf(&mesh_path, usize::MAX) {
                Ok(mesh) if !mesh.triangles.is_empty() => {
                    let label = name.split(':').next().unwrap_or(&name).to_owned();
                    objects.push((label, mesh));
                    Some(objects.len() - 1)
                }
                _ => None,
            }
        });
        match object {
            Some(object) => items.push((object, transform)),
            None => notes.push(format!("{name} (unreadable or empty mesh {})", mesh_path.display())),
        }
    }
    notes.sort();
    notes.dedup();
    ensure!(
        !items.is_empty(),
        "none of its parts has a usable model.3mf{}",
        if notes.is_empty() { String::new() } else { format!(": {}", notes.join("; ")) }
    );
    if let Err(error) = write_3mf(model_3mf, &objects, &items) {
        let _ = fs::remove_file(model_3mf);
        return Err(error);
    }
    Ok(notes)
}

/// Collects `(name, mesh, placement)` of every part below `model`.
fn collect(
    model: &Path,
    outer: &Transform,
    depth: usize,
    lookup: &Lookup,
    placed: &mut Vec<(String, PathBuf, Transform)>,
    notes: &mut Vec<String>,
) -> Result<()> {
    let assembly = read_assembly(model)?;
    let directory = model.parent().unwrap_or(Path::new("."));
    let file_name = model.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    if assembly.own_bodies > 0 {
        notes.push(format!("the own bodies of {file_name} (only linked parts are included)"));
    }
    notes.extend(assembly.notes.into_iter().map(|note| format!("{note} in {file_name}")));
    for occurrence in assembly.occurrences {
        let transform = compose(&occurrence.transform, outer);
        match lookup.find(directory, &occurrence.link) {
            Some(Found::Mesh(mesh)) => placed.push((occurrence.name, mesh, transform)),
            Some(Found::Assembly(sub)) if depth < MAX_DEPTH => {
                if let Err(error) = collect(&sub, &transform, depth + 1, lookup, placed, notes) {
                    notes.push(format!("{} ({error:#})", occurrence.name));
                }
            }
            _ => notes.push(format!("{} (no model.3mf for {})", occurrence.name, occurrence.link)),
        }
    }
    Ok(())
}

enum Found {
    Mesh(PathBuf),
    Assembly(PathBuf),
}

/// Finds part meshes: next to the linked file, else through the project the assembly is in
/// (an assembly made by the STEP import still links its parts by their import names).
struct Lookup {
    project: Option<(Project, PartResolver)>,
}

impl Lookup {
    fn new(model: &Path) -> Self {
        let project = model
            .parent()
            .and_then(|directory| directory.ancestors().find(|directory| Project::is_project(directory)))
            .and_then(|root| Project::open(root).ok())
            .and_then(|project| {
                let resolver = project.part_resolver().ok()?;
                Some((project, resolver))
            });
        Self { project }
    }

    fn find(&self, directory: &Path, link: &str) -> Option<Found> {
        let direct = directory.join(link);
        if direct.is_file() {
            if let Some(found) = beside(&direct) {
                return Some(found);
            }
        }
        let (project, resolver) = self.project.as_ref()?;
        let number = resolver.resolve(link)?;
        let revision = project.latest_revision(&number).ok()?;
        beside(&project.revision_dir(&number, &revision.id).join("model.sc"))
    }
}

/// The mesh stored next to a model (`model.3mf` in a revision, `<stem>_model.3mf` in a
/// workspace, or `<stem>.3mf`), or the model itself when it is an assembly without one.
fn beside(model: &Path) -> Option<Found> {
    let directory = model.parent()?;
    let stem = model.file_stem()?.to_str()?;
    let mut candidates = Vec::new();
    if model.file_name().is_some_and(|name| name == "model.sc") {
        candidates.push(directory.join("model.3mf"));
    }
    candidates.push(directory.join(format!("{stem}_model.3mf")));
    candidates.push(directory.join(format!("{stem}.3mf")));
    if let Some(mesh) = candidates.into_iter().find(|candidate| candidate.is_file()) {
        return Some(Found::Mesh(mesh));
    }
    (model.is_file() && is_assembly(model)).then(|| Found::Assembly(model.to_owned()))
}

fn read_assembly(model: &Path) -> Result<Assembly> {
    let file = fs::File::open(model).with_context(|| format!("opening {}", model.display()))?;
    let mut archive = zip::ZipArchive::new(file).with_context(|| format!("reading {}", model.display()))?;
    let mut text = String::new();
    archive
        .by_name("document.json")
        .context("the model has no document.json")?
        .read_to_string(&mut text)?;
    let document: Value = serde_json::from_str(&text).context("reading document.json")?;
    let key = |value: &Value| match value {
        Value::String(value) => Some(value.clone()),
        Value::Number(value) => Some(value.to_string()),
        _ => None,
    };
    let links = document["links"].as_object();
    let link_path = |occurrence: &Value| -> Option<String> {
        let link = links?.get(&key(&occurrence["component"])?)?;
        link["path"].as_str().or_else(|| link["file"].as_str()).map(str::to_owned)
    };
    let empty = Vec::new();
    let all = document["occurrences"].as_array().unwrap_or(&empty);
    let by_id: BTreeMap<String, &Value> = all
        .iter()
        .filter_map(|occurrence| Some((key(&occurrence["id"])?, occurrence)))
        .collect();
    let features: Vec<&Value> = document["features"]
        .as_array()
        .map(|features| features.iter().filter(|feature| feature["suppressed"] != Value::Bool(true)).collect())
        .unwrap_or_default();
    let (moves, mut notes) = body_moves(&features, &key);
    let mut occurrences = Vec::new();
    'occurrences: for occurrence in all {
        let Some(link) = link_path(occurrence) else {
            continue;
        };
        // Placed inside its parent occurrences; one inside a linked design is part of that
        // design's own mesh already.
        let mut transform = sc_transform(&occurrence["transform"]);
        let mut parent = key(&occurrence["parent"]);
        for _ in 0..MAX_DEPTH {
            let Some(outer) = parent.as_deref().filter(|id| *id != "0").and_then(|id| by_id.get(id)) else {
                break;
            };
            if link_path(outer).is_some() {
                continue 'occurrences;
            }
            transform = compose(&transform, &sc_transform(&outer["transform"]));
            parent = key(&outer["parent"]);
        }
        // Move features of the assembly act on the placed bodies, in assembly coordinates.
        if let Some(offset) = key(&occurrence["component"]).and_then(|component| moves.get(&component)) {
            for axis in 0..3 {
                transform[9 + axis] += offset[axis];
            }
        }
        occurrences.push(Occurrence {
            name: occurrence["name"].as_str().unwrap_or(&link).to_owned(),
            link,
            transform,
        });
    }
    let own_bodies = features
        .iter()
        .filter(|feature| feature["type"] != "move")
        .filter(|feature| {
            !feature["file"]
                .as_str()
                .is_some_and(|file| file.to_ascii_lowercase().ends_with(".sc"))
        })
        .count();
    if occurrences.is_empty() {
        notes.clear();
    }
    let own_bodies = if occurrences.is_empty() { 0 } else { own_bodies };
    Ok(Assembly { occurrences, own_bodies, notes })
}

/// The translation each linked component gets from the assembly's `move` features (bodies are
/// named by the `body_names` of the feature that inserted the design), and notes about moves
/// that can't be applied to whole part meshes.
fn body_moves(
    features: &[&Value],
    key: &impl Fn(&Value) -> Option<String>,
) -> (BTreeMap<String, [f32; 3]>, Vec<String>) {
    let mut bodies: BTreeMap<String, String> = BTreeMap::new();
    let mut body_counts: BTreeMap<String, usize> = BTreeMap::new();
    for feature in features {
        let (Some(component), Some(names)) = (key(&feature["component"]), feature["body_names"].as_array()) else {
            continue;
        };
        if !feature["file"].as_str().is_some_and(|file| file.to_ascii_lowercase().ends_with(".sc")) {
            continue;
        }
        for name in names.iter().filter_map(Value::as_str) {
            bodies.insert(name.to_owned(), component.clone());
            *body_counts.entry(component.clone()).or_default() += 1;
        }
    }
    let mut moves: BTreeMap<String, [f32; 3]> = BTreeMap::new();
    let mut notes = Vec::new();
    for feature in features.iter().filter(|feature| feature["type"] == "move") {
        let name = feature["name"].as_str().unwrap_or("move");
        let unsupported = feature.as_object().is_some_and(|fields| {
            fields.keys().any(|field| {
                !matches!(
                    field.as_str(),
                    "bodies" | "component" | "id" | "name" | "param_names" | "suppressed" | "translate" | "type"
                )
            })
        });
        let translate: Option<Vec<f32>> = feature["translate"]
            .as_array()
            .and_then(|values| values.iter().map(length_mm).collect());
        let Some(translate) = translate.filter(|values| values.len() == 3 && !unsupported) else {
            notes.push(format!("the {name} feature (only plain translations are applied)"));
            continue;
        };
        let mut moved: BTreeMap<String, usize> = BTreeMap::new();
        for body in feature["bodies"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            if let Some(component) = bodies.get(body) {
                *moved.entry(component.clone()).or_default() += 1;
            }
        }
        for (component, count) in moved {
            if count < body_counts.get(&component).copied().unwrap_or_default() {
                notes.push(format!("the {name} feature (it moves only some bodies of a linked design)"));
                continue;
            }
            let offset = moves.entry(component).or_default();
            for axis in 0..3 {
                offset[axis] += translate[axis];
            }
        }
    }
    (moves, notes)
}

/// A SolidCraft length (`"-75 mm"`, `"2 in"`, a plain number in mm) in mm.
fn length_mm(value: &Value) -> Option<f32> {
    if let Some(number) = value.as_f64() {
        return Some(number as f32);
    }
    let text = value.as_str()?.trim();
    let split = text
        .find(|c: char| !(c.is_ascii_digit() || matches!(c, '-' | '+' | '.' | 'e' | 'E')))
        .unwrap_or(text.len());
    let number: f64 = text[..split].trim().parse().ok()?;
    let factor = match text[split..].trim() {
        "" | "mm" => 1.0,
        "cm" => 10.0,
        "m" => 1000.0,
        "in" | "\"" => 25.4,
        "ft" => 304.8,
        "um" | "µm" => 0.001,
        _ => return None,
    };
    Some((number * factor) as f32)
}

/// A SolidCraft occurrence transform: 4×4 rows in the row-vector convention (rows 0–2 the
/// rotated axes, row 3 the translation), i.e. the 3MF transform with its last column dropped.
fn sc_transform(value: &Value) -> Transform {
    let rows: Option<Vec<Vec<f32>>> = value.as_array().and_then(|rows| {
        rows.iter()
            .map(|row| row.as_array()?.iter().map(|value| value.as_f64().map(|value| value as f32)).collect())
            .collect()
    });
    match rows {
        Some(rows) if rows.len() >= 4 && rows.iter().take(4).all(|row| row.len() >= 3) => {
            let mut transform = [0.0; 12];
            for row in 0..4 {
                transform[row * 3..row * 3 + 3].copy_from_slice(&rows[row][..3]);
            }
            transform
        }
        _ => IDENTITY,
    }
}

fn write_3mf(path: &Path, objects: &[(String, threemf::Mesh)], items: &[(usize, Transform)]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let file = fs::File::create(path).with_context(|| format!("writing {}", path.display()))?;
    let mut zip = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default();
    zip.start_file("[Content_Types].xml", options)?;
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="model" ContentType="application/vnd.ms-package.3dmanufacturing-3dmodel+xml"/></Types>
"#,
    )?;
    zip.start_file("_rels/.rels", options)?;
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Target="/3D/3dmodel.model" Id="rel0" Type="http://schemas.microsoft.com/3dmanufacturing/2013/01/3dmodel"/></Relationships>
"#,
    )?;
    zip.start_file("3D/3dmodel.model", options)?;
    {
        let mut out = BufWriter::new(&mut zip);
        writeln!(out, r#"<?xml version="1.0" encoding="UTF-8"?>"#)?;
        writeln!(
            out,
            r#"<model unit="millimeter" xml:lang="en-US" xmlns="http://schemas.microsoft.com/3dmanufacturing/core/2015/02">"#
        )?;
        writeln!(out, r#" <metadata name="Application">{APPLICATION}</metadata>"#)?;
        writeln!(out, r#" <metadata name="Description">Assembled from the part meshes</metadata>"#)?;
        writeln!(out, " <resources>")?;
        for (index, (name, mesh)) in objects.iter().enumerate() {
            writeln!(
                out,
                r#"  <object id="{}" type="model" name="{}"><mesh><vertices>"#,
                index + 1,
                quick_xml::escape::escape(name.as_str())
            )?;
            for [x, y, z] in &mesh.vertices {
                writeln!(out, r#"   <vertex x="{x}" y="{y}" z="{z}"/>"#)?;
            }
            writeln!(out, "  </vertices><triangles>")?;
            for [a, b, c] in &mesh.triangles {
                writeln!(out, r#"   <triangle v1="{a}" v2="{b}" v3="{c}"/>"#)?;
            }
            writeln!(out, "  </triangles></mesh></object>")?;
        }
        writeln!(out, " </resources>")?;
        writeln!(out, " <build>")?;
        for (object, transform) in items {
            let numbers: Vec<String> = transform.iter().map(f32::to_string).collect();
            writeln!(out, r#"  <item objectid="{}" transform="{}"/>"#, object + 1, numbers.join(" "))?;
        }
        writeln!(out, " </build>")?;
        writeln!(out, "</model>")?;
        out.flush()?;
    }
    zip.finish()?;
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use std::io::Write;

    use super::*;

    /// A SolidCraft-like `.sc` with `document.json` only.
    pub(crate) fn write_sc(path: &Path, document: &Value) -> Result<()> {
        let mut zip = zip::ZipWriter::new(fs::File::create(path)?);
        zip.start_file("document.json", zip::write::SimpleFileOptions::default())?;
        zip.write_all(serde_json::to_string(document)?.as_bytes())?;
        zip.finish()?;
        Ok(())
    }

    /// A 3MF with one triangle at the origin.
    pub(crate) fn write_triangle_3mf(path: &Path) -> Result<()> {
        let mesh = threemf::Mesh {
            vertices: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            triangles: vec![[0, 1, 2]],
        };
        write_3mf(path, &[("triangle".to_owned(), mesh)], &[(0, IDENTITY)])
    }

    fn rows(transform: [[f64; 4]; 4]) -> Value {
        serde_json::json!(transform)
    }

    const ID: [[f64; 4]; 4] = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];

    #[test]
    fn joins_part_meshes_placed_as_in_the_assembly_and_recurses_into_sub_assemblies() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path();
        // A workspace: part.sc with part_model.3mf, sub.sc (no mesh) placing the part twice,
        // missing.sc nowhere.
        write_sc(&dir.join("part.sc"), &serde_json::json!({"features":[{"type":"import"}]}))?;
        write_triangle_3mf(&dir.join("part_model.3mf"))?;
        let turned = [[0.0, 1.0, 0.0, 0.0], [-1.0, 0.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [100.0, 20.0, 5.0, 1.0]];
        write_sc(
            &dir.join("sub.sc"),
            &serde_json::json!({
                "links": {"1": {"path": "part.sc"}},
                "occurrences": [
                    {"id": 2, "component": 1, "name": "part:1", "parent": 0, "transform": rows(ID)},
                    {"id": 3, "component": 1, "name": "part:2", "parent": 0, "transform": rows(turned)},
                ],
                "features": [{"type": "import", "file": "part.sc"}],
            }),
        )?;
        let lifted = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 50.0, 1.0]];
        let top = dir.join("top.sc");
        write_sc(
            &top,
            &serde_json::json!({
                "links": {"1": {"path": "sub.sc"}, "4": {"path": "missing.sc"}},
                "occurrences": [
                    {"id": 2, "component": 1, "name": "sub:1", "parent": 0, "transform": rows(lifted)},
                    {"id": 5, "component": 4, "name": "missing:1", "parent": 0, "transform": rows(ID)},
                ],
            }),
        )?;
        assert!(is_assembly(&top));
        assert!(!is_assembly(&dir.join("part.sc")));
        let out = dir.join("top_model.3mf");
        let notes = join_part_meshes(&top, &out)?;
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].contains("missing:1"), "{notes:?}");
        assert!(assembled_from_parts(&out));
        assert!(!crate::core::freecad::made_by_freecad(&out));
        let mesh = threemf::load_3mf(&out, usize::MAX)?;
        assert_eq!(mesh.triangles.len(), 2);
        assert_eq!(&mesh.vertices[0..3], &[[0.0, 0.0, 50.0], [1.0, 0.0, 50.0], [0.0, 1.0, 50.0]]);
        // As SolidCraft places it: (1,0,0) → (100, 21, 55).
        assert_eq!(mesh.vertices[4], [100.0, 21.0, 55.0]);
        // A move feature of the top assembly shifts the whole sub-assembly; a partial or
        // rotating one is reported.
        write_sc(
            &top,
            &serde_json::json!({
                "links": {"1": {"path": "sub.sc"}},
                "occurrences": [{"id": 2, "component": 1, "name": "sub:1", "parent": 0, "transform": rows(ID)}],
                "features": [
                    {"type": "import", "file": "sub.sc", "component": 1, "body_names": ["a", "b"]},
                    {"type": "move", "name": "Move1", "component": 1, "bodies": ["a", "b"], "translate": ["-7.5 mm", "1 cm", "0"]},
                    {"type": "move", "name": "Move2", "bodies": ["a"], "translate": ["1 mm", "0 mm", "0 mm"]},
                    {"type": "move", "name": "Turn", "bodies": ["a", "b"], "rotate": "90 deg"},
                ],
            }),
        )?;
        let moved = join_part_meshes(&top, &out)?;
        assert_eq!(moved.len(), 2, "{moved:?}");
        assert!(moved.iter().any(|note| note.contains("Move2")) && moved.iter().any(|note| note.contains("Turn")));
        let mesh = threemf::load_3mf(&out, usize::MAX)?;
        assert_eq!(mesh.vertices[0], [-7.5, 10.0, 0.0]);
        assert_eq!(length_mm(&serde_json::json!("2 in")), Some(50.8));
        assert_eq!(length_mm(&serde_json::json!("2 parsec")), None);
        // Only one object for the part used twice.
        let mut text = String::new();
        zip::ZipArchive::new(fs::File::open(&out)?)?.by_name("3D/3dmodel.model")?.read_to_string(&mut text)?;
        assert_eq!(text.matches("<object ").count(), 1);
        // Nothing to place: an error, no file.
        fs::remove_file(dir.join("part_model.3mf"))?;
        fs::remove_file(&out)?;
        assert!(join_part_meshes(&top, &out).is_err());
        assert!(!out.exists());
        Ok(())
    }

    #[test]
    fn an_imported_assembly_gets_its_3mf_from_the_project_parts_when_solidcraft_fails() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;

        use crate::core::{PartKind, ProjectConfig};

        let temp = tempfile::tempdir()?;
        let triangle = temp.path().join("triangle.3mf");
        write_triangle_3mf(&triangle)?;
        let fake = |name: &str, run: &str| -> Result<PathBuf> {
            let cli = temp.path().join(name);
            fs::write(
                &cli,
                format!("#!/bin/sh\nif [ \"$1\" = snapshot ]; then echo png > \"$5\"; exit 0; fi\n{run}\n"),
            )?;
            fs::set_permissions(&cli, fs::Permissions::from_mode(0o755))?;
            Ok(cli)
        };
        let working = fake("working-cli", &format!("cp '{}' \"$5\"", triangle.display()))?;
        let failing = fake("failing-cli", "echo 'mesh export failed' >&2; exit 1")?;
        let mut project = Project::initialize(
            temp.path().join("project"),
            ProjectConfig {
                solidcraft_cli: working.display().to_string(),
                freecad_fallback: false,
                ..ProjectConfig::default()
            },
        )?;
        let source = temp.path().join("TEL-0001_part.sc");
        write_sc(&source, &serde_json::json!({"features":[{"type":"import"}]}))?;
        let part = project.create_part("part", PartKind::Part, "TEL-0001_part", "", &[source])?;
        assert!(project.revision_dir(&part.number, "A.1").join("model.3mf").is_file());
        // As the STEP import leaves it: linked by the import name, which is not next to it.
        project.config.solidcraft_cli = failing.display().to_string();
        let source = temp.path().join("staging").join("TEL-0002_top.sc");
        fs::create_dir_all(source.parent().unwrap())?;
        let moved = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [10.0, 0.0, 0.0, 1.0]];
        write_sc(
            &source,
            &serde_json::json!({
                "links": {"1": {"path": "TEL-0001_part.sc"}},
                "occurrences": [
                    {"id": 2, "component": 1, "name": "TEL-0001_part:1", "parent": 0, "transform": rows(ID)},
                    {"id": 3, "component": 1, "name": "TEL-0001_part:2", "parent": 0, "transform": rows(moved)},
                ],
            }),
        )?;
        let top = project.create_part("top", PartKind::Assembly, "TEL-0002_top", "", &[source])?;
        let directory = project.revision_dir(&top.number, "A.1");
        let revision = project.revision(&top.number, "A.1")?;
        assert!(revision.files.iter().any(|file| file.name == "model.3mf"), "{:?}", revision.files);
        assert!(assembled_from_parts(directory.join("model.3mf")));
        let mesh = threemf::load_3mf(directory.join("model.3mf"), usize::MAX)?;
        assert_eq!(mesh.triangles.len(), 2);
        assert_eq!(mesh.vertices[3], [10.0, 0.0, 0.0]);
        Ok(())
    }
}
