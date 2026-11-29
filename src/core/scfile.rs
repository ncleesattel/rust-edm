use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{Read, Write},
    path::Path,
};

use anyhow::{Context, Result};
use serde::Deserialize;
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

#[derive(Clone, Debug)]
pub struct LinkTarget {
    pub path: String,
    pub sha256: String,
}

#[derive(Clone, Debug, Default)]
pub struct ScDocument {
    pub part_number: Option<String>,
    pub revision: Option<String>,
    pub description: Option<String>,
    pub bom: Vec<super::model::BomEntry>,
    /// Every linked file path, including files without a part number.
    pub links: Vec<String>,
    /// The `file_sha256` recorded for each linked path (when SolidCraft stored one).
    pub link_hashes: BTreeMap<String, String>,
}

#[derive(Deserialize, Default)]
struct Document {
    #[serde(default)]
    metadata: Metadata,
    #[serde(default)]
    links: BTreeMap<String, Link>,
    #[serde(default)]
    occurrences: Vec<Occurrence>,
    #[serde(default)]
    features: Vec<Feature>,
}

#[derive(Deserialize, Default)]
struct Metadata {
    part_number: Option<String>,
    revision: Option<String>,
    description: Option<String>,
}

#[derive(Deserialize, Default)]
struct Link {
    path: Option<String>,
    file: Option<String>,
    file_sha256: Option<String>,
}

#[derive(Deserialize, Default)]
struct Occurrence {
    component: Option<serde_json::Value>,
}

#[derive(Deserialize, Default)]
struct Feature {
    #[serde(rename = "type")]
    kind: Option<String>,
    file: Option<String>,
}

/// Maps SolidCraft link paths to the numbers of existing project parts. File names are not
/// required to start with the part number: a part's file stem (e.g. `Cube.sc`) and the project
/// revision folders (`../../TEL-0001/A.1/model.sc`) are recognised as well.
#[derive(Clone, Debug, Default)]
pub struct PartResolver {
    files: BTreeMap<String, String>,
    numbers: BTreeSet<String>,
}

impl PartResolver {
    /// Registers a part and its model file name `<file_stem>.sc`.
    pub fn add_part(&mut self, number: &str, file_stem: &str) {
        self.numbers.insert(number.to_owned());
        self.add_file(&format!("{file_stem}.sc"), number);
    }

    /// Registers another file name (e.g. a workspace copy) for a part.
    pub fn add_file(&mut self, file_name: &str, number: &str) {
        self.numbers.insert(number.to_owned());
        self.files.insert(file_name.to_owned(), number.to_owned());
    }

    pub fn contains(&self, number: &str) -> bool {
        self.numbers.contains(number)
    }

    /// The part number a link path points to, if it is a project part.
    pub fn resolve(&self, link: &str) -> Option<String> {
        let path = Path::new(link);
        let component_name = |path: Option<&Path>| {
            path.and_then(|path| path.file_name())
                .and_then(|name| name.to_str())
                .map(str::to_owned)
        };
        // A project revision folder: <number>/<revision>/model.sc
        if let Some(number) = component_name(path.parent().and_then(Path::parent)) {
            if self.numbers.contains(&number) {
                return Some(number);
            }
        }
        if let Some(number) = component_name(Some(path)).and_then(|name| self.files.get(&name)) {
            return Some(number.clone());
        }
        for component in path.components().rev() {
            if let Some(value) = component.as_os_str().to_str() {
                if self.numbers.contains(value) {
                    return Some(value.to_owned());
                }
            }
        }
        part_number_from_path(link).filter(|number| self.numbers.contains(number))
    }
}

/// Reads a SolidCraft file; part numbers of links are guessed from their file names.
pub fn read_sc(path: impl AsRef<Path>) -> Result<ScDocument> {
    read_sc_with(path, part_number_from_path)
}

/// Reads a SolidCraft file, mapping links to part numbers with the project's parts.
pub fn read_sc_resolved(path: impl AsRef<Path>, parts: &PartResolver) -> Result<ScDocument> {
    read_sc_with(path, |link| parts.resolve(link))
}

fn read_sc_with(
    path: impl AsRef<Path>,
    resolve: impl Fn(&str) -> Option<String>,
) -> Result<ScDocument> {
    let file = File::open(path.as_ref())
        .with_context(|| format!("opening {}", path.as_ref().display()))?;
    let mut archive = ZipArchive::new(file).context("reading SolidCraft archive")?;
    let mut document_file = archive
        .by_name("document.json")
        .context("SolidCraft archive has no document.json")?;
    let mut contents = String::new();
    document_file.read_to_string(&mut contents)?;
    let document: Document =
        serde_json::from_str(&contents).context("parsing SolidCraft document.json")?;
    let links = document
        .links
        .values()
        .filter_map(|link| link.path.clone().or_else(|| link.file.clone()))
        .collect();
    let link_hashes = document
        .links
        .values()
        .filter_map(|link| Some((link.path.clone().or_else(|| link.file.clone())?, link.file_sha256.clone()?)))
        .collect();
    let mut quantities = BTreeMap::<String, u32>::new();
    let mut count_file = |file_name: &str| {
        if let Some(number) = resolve(file_name) {
            *quantities.entry(number).or_default() += 1;
        }
    };
    for occurrence in document.occurrences {
        if let Some(component) = occurrence.component {
            let component = match component {
                serde_json::Value::String(value) => value,
                serde_json::Value::Number(value) => value.to_string(),
                _ => continue,
            };
            if let Some(link) = document.links.get(&component) {
                if let Some(path) = link.path.as_deref().or(link.file.as_deref()) {
                    count_file(path);
                }
            } else {
                count_file(&component);
            }
        }
    }
    drop(count_file);
    if quantities.is_empty() {
        // Inserted designs written as import features; imported geometry (STEP, STL, ...) is
        // part of the design itself, not a component.
        for feature in &document.features {
            if feature.kind.as_deref() == Some("import") {
                if let Some(path) = feature.file.as_deref().filter(|path| is_design_file(path)) {
                    if let Some(number) = resolve(path) {
                        *quantities.entry(number).or_default() += 1;
                    }
                }
            }
        }
    }
    // A design is never a component of itself.
    if let Some(own) = &document.metadata.part_number {
        quantities.remove(own);
    }
    Ok(ScDocument {
        part_number: document.metadata.part_number,
        revision: document.metadata.revision,
        description: document.metadata.description,
        bom: quantities
            .into_iter()
            .map(|(number, qty)| super::model::BomEntry { number, qty })
            .collect(),
        links,
        link_hashes,
    })
}

fn is_design_file(path: &str) -> bool {
    Path::new(path)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("sc"))
}

/// Rewrites links whose path contains a part number found in `targets`.
pub fn rewrite_links(
    path: impl AsRef<Path>,
    targets: &BTreeMap<String, LinkTarget>,
) -> Result<usize> {
    rewrite_links_with(path, |old_path| {
        part_number_from_path(old_path).and_then(|number| targets.get(&number).cloned())
    })
}

/// Rewrites links that point to a project part found in `targets`.
pub fn rewrite_part_links(
    path: impl AsRef<Path>,
    parts: &PartResolver,
    targets: &BTreeMap<String, LinkTarget>,
) -> Result<usize> {
    rewrite_links_with(path, |old_path| {
        parts
            .resolve(old_path)
            .and_then(|number| targets.get(&number).cloned())
    })
}

/// Rewrites every link for which `target` returns a new path and hash.
pub fn rewrite_links_with(
    path: impl AsRef<Path>,
    mut target: impl FnMut(&str) -> Option<LinkTarget>,
) -> Result<usize> {
    let path = path.as_ref();
    let file = File::open(path)?;
    let mut archive = ZipArchive::new(file).context("reading SolidCraft archive")?;
    let mut entries = Vec::new();
    let mut rewritten = 0;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        let name = entry.name().to_owned();
        let is_dir = entry.is_dir();
        let compression = entry.compression();
        let mut content = Vec::new();
        entry.read_to_end(&mut content)?;
        if name == "document.json" {
            let mut document: serde_json::Value = serde_json::from_slice(&content)?;
            if let Some(links) = document
                .get_mut("links")
                .and_then(serde_json::Value::as_object_mut)
            {
                for link in links.values_mut() {
                    let old_path = link
                        .get("path")
                        .and_then(serde_json::Value::as_str)
                        .or_else(|| link.get("file").and_then(serde_json::Value::as_str));
                    let Some(target) = old_path.and_then(&mut target) else {
                        continue;
                    };
                    let Some(link) = link.as_object_mut() else {
                        continue;
                    };
                    let unchanged = link.get("path").and_then(serde_json::Value::as_str)
                        == Some(target.path.as_str())
                        && link.get("file_sha256").and_then(serde_json::Value::as_str)
                            == Some(target.sha256.as_str());
                    if unchanged {
                        continue;
                    }
                    link.insert("path".to_owned(), target.path.clone().into());
                    link.insert("file_sha256".to_owned(), target.sha256.clone().into());
                    rewritten += 1;
                }
            }
            content = serde_json::to_vec(&document)?;
        }
        entries.push((name, content, compression, is_dir));
    }
    if rewritten == 0 {
        return Ok(0);
    }
    let temporary = path.with_extension("sc-link-rewrite.tmp");
    let mut writer = ZipWriter::new(File::create(&temporary)?);
    for (name, content, compression, is_dir) in entries {
        let options = SimpleFileOptions::default().compression_method(compression);
        if is_dir {
            writer.add_directory(name, options)?;
        } else {
            writer.start_file(name, options)?;
            writer.write_all(&content)?;
        }
    }
    writer.finish()?;
    fs::rename(temporary, path)?;
    Ok(rewritten)
}

pub fn part_number_from_path(value: &str) -> Option<String> {
    for component in Path::new(value).components().rev() {
        let value = component.as_os_str().to_str()?;
        let candidate = value.split(['_', '.']).next()?;
        if let Some((prefix, digits)) = candidate.split_once('-') {
            if prefix.len() >= 2
                && prefix.chars().all(|c| c.is_ascii_alphabetic())
                && !digits.is_empty()
                && digits.chars().all(|c| c.is_ascii_digit())
            {
                return Some(candidate.to_owned());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use std::{fs::File, io::Write};
    use zip::{ZipWriter, write::SimpleFileOptions};

    use super::*;

    #[test]
    fn resolver_maps_links_to_existing_parts_only() {
        let mut parts = PartResolver::default();
        parts.add_part("TEL-0001", "Cube-0001");
        parts.add_part("TEL-0002", "Cube");
        parts.add_part("TEL-0003", "TEL-0003_bracket");
        parts.add_file("ball copy.sc", "TEL-0002");
        assert_eq!(parts.resolve("Cube-0001.sc").as_deref(), Some("TEL-0001"));
        assert_eq!(parts.resolve("/home/me/ws/Cube.sc").as_deref(), Some("TEL-0002"));
        assert_eq!(parts.resolve("ball copy.sc").as_deref(), Some("TEL-0002"));
        assert_eq!(
            parts.resolve("../../TEL-0001/A.2/model.sc").as_deref(),
            Some("TEL-0001")
        );
        assert_eq!(parts.resolve("TEL-0003_bracket.sc").as_deref(), Some("TEL-0003"));
        assert_eq!(parts.resolve("TEL-0003_old_name.sc").as_deref(), Some("TEL-0003"));
        assert_eq!(parts.resolve("TEL-0009_unknown.sc"), None);
        assert_eq!(parts.resolve("Sphere-0001.sc"), None);
    }

    #[test]
    fn reads_metadata_and_counts_assembly_occurrences() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("assembly.sc");
        let file = File::create(&path)?;
        let mut archive = ZipWriter::new(file);
        archive.start_file("document.json", SimpleFileOptions::default())?;
        archive.write_all(br#"{"metadata":{"part_number":"TEL-1000","revision":"A.1"},"links":{"1":{"path":"../../TEL-0001/A.1/model.sc"}},"occurrences":[{"component":1},{"component":1}]}"#)?;
        archive.finish()?;
        let doc = read_sc(&path)?;
        assert_eq!(doc.part_number.as_deref(), Some("TEL-1000"));
        assert_eq!(
            doc.bom,
            vec![super::super::model::BomEntry {
                number: "TEL-0001".to_owned(),
                qty: 2
            }]
        );
        let targets = BTreeMap::from([(
            "TEL-0001".to_owned(),
            LinkTarget {
                path: "TEL-0001_tube.sc".to_owned(),
                sha256: "abc123".to_owned(),
            },
        )]);
        assert_eq!(rewrite_links(&path, &targets)?, 1);
        assert_eq!(read_sc(&path)?.bom, doc.bom);
        assert_eq!(rewrite_links(&path, &targets)?, 0, "same targets: nothing to rewrite");
        Ok(())
    }

    #[test]
    fn imported_geometry_and_the_design_itself_are_not_components() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let write = |name: &str, json: &[u8]| -> Result<std::path::PathBuf> {
            let path = temp.path().join(name);
            let mut archive = ZipWriter::new(File::create(&path)?);
            archive.start_file("document.json", SimpleFileOptions::default())?;
            archive.write_all(json)?;
            archive.finish()?;
            Ok(path)
        };
        let mut parts = PartResolver::default();
        parts.add_part("MIR-0005", "MIR-0005_wippe_haut");
        parts.add_part("MIR-0006", "MIR-0006_wippe_fullung");
        // A part made by the STEP importer: its geometry comes from a STEP file named after it.
        let part = write(
            "MIR-0005_wippe_haut.sc",
            br#"{"metadata":{"part_number":"MIR-0005","revision":"A.1"},"occurrences":[{"component":1,"name":"Wippe_Haut:1"}],"features":[{"type":"import","file":"MIR-0005_wippe_haut.step","component":1}]}"#,
        )?;
        assert!(read_sc_resolved(&part, &parts)?.bom.is_empty());
        assert!(read_sc(&part)?.bom.is_empty());
        // An inserted design written as an import feature still counts, but never the design itself.
        let assembly = write(
            "MIR-0005_self.sc",
            br#"{"metadata":{"part_number":"MIR-0005"},"features":[{"type":"import","file":"MIR-0006_wippe_fullung.sc"},{"type":"import","file":"MIR-0005_wippe_haut.sc"}]}"#,
        )?;
        assert_eq!(
            read_sc_resolved(&assembly, &parts)?.bom,
            vec![super::super::model::BomEntry {
                number: "MIR-0006".to_owned(),
                qty: 1
            }]
        );
        Ok(())
    }

    #[test]
    fn rewriting_links_keeps_placement_numbers_exact() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("assembly.sc");
        let mut archive = ZipWriter::new(File::create(&path)?);
        archive.start_file("document.json", SimpleFileOptions::default())?;
        archive.write_all(br#"{"links":{"1":{"path":"a.sc","file_sha256":"x"}},"occurrences":[{"component":1,"transform":[[2.7755575615628858e-17,-4.807406715958894e-17,1.0,0.0],[-69.2820323027551,-40.0,0.0,1.0]]}]}"#)?;
        archive.finish()?;
        let target = |sha: &str| {
            BTreeMap::from([(
                "TEL-0001".to_owned(),
                LinkTarget {
                    path: "TEL-0001_a.sc".to_owned(),
                    sha256: sha.to_owned(),
                },
            )])
        };
        let mut parts = PartResolver::default();
        parts.add_part("TEL-0001", "TEL-0001_a");
        parts.add_file("a.sc", "TEL-0001");
        assert_eq!(rewrite_part_links(&path, &parts, &target("y"))?, 1);
        let once = fs::read(&path)?;
        assert_eq!(rewrite_part_links(&path, &parts, &target("z"))?, 1);
        assert_eq!(rewrite_part_links(&path, &parts, &target("y"))?, 1);
        assert_eq!(fs::read(&path)?, once, "a round trip leaves the file byte for byte");
        let text = String::from_utf8(ZipArchive::new(File::open(&path)?)?.by_name("document.json")?.bytes().collect::<std::io::Result<Vec<u8>>>()?)?;
        assert!(text.contains("-4.807406715958894e-17"), "{text}");
        Ok(())
    }
}
