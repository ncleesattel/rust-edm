use std::{
    collections::HashMap,
    fs::File,
    io::{BufReader, Read},
    path::Path,
};

use anyhow::{Context, Result};
use quick_xml::{
    Reader,
    events::{BytesStart, Event},
};
use zip::ZipArchive;

#[derive(Clone, Debug, Default)]
pub struct Mesh {
    pub vertices: Vec<[f32; 3]>,
    pub triangles: Vec<[usize; 3]>,
}

/// A 3MF affine transform, row-vector convention: `p' = [x y z 1] * M` with the 4×3 matrix
/// stored as `m00 m01 m02 m10 m11 m12 m20 m21 m22 m30 m31 m32`.
pub(crate) type Transform = [f32; 12];

pub(crate) const IDENTITY: Transform = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0];

fn apply(m: &Transform, p: [f32; 3]) -> [f32; 3] {
    [
        p[0] * m[0] + p[1] * m[3] + p[2] * m[6] + m[9],
        p[0] * m[1] + p[1] * m[4] + p[2] * m[7] + m[10],
        p[0] * m[2] + p[1] * m[5] + p[2] * m[8] + m[11],
    ]
}

/// `inner` applied first, then `outer`.
pub(crate) fn compose(inner: &Transform, outer: &Transform) -> Transform {
    let mut result = [0.0; 12];
    for row in 0..4 {
        for col in 0..3 {
            let mut value = if row == 3 { outer[9 + col] } else { 0.0 };
            for k in 0..3 {
                value += inner[row * 3 + k] * outer[k * 3 + col];
            }
            result[row * 3 + col] = value;
        }
    }
    result
}

#[derive(Default)]
struct Object {
    vertices: Vec<[f32; 3]>,
    triangles: Vec<[usize; 3]>,
    components: Vec<(String, Transform)>,
}

/// Loads every mesh of a 3MF file, placed as in its build section.
///
/// `triangle_limit` is only a safety limit against absurd files; models from SolidCraft can have
/// millions of triangles and must not be cut off, or whole bodies go missing from the view.
pub fn load_3mf(path: impl AsRef<Path>, triangle_limit: usize) -> Result<Mesh> {
    let file = File::open(path.as_ref())
        .with_context(|| format!("opening {}", path.as_ref().display()))?;
    let mut archive = ZipArchive::new(file).context("reading 3MF archive")?;
    let names = archive.file_names().map(str::to_string).collect::<Vec<_>>();
    // The main model is 3D/3dmodel.model; other .model parts are only referenced by it.
    let model_name = names
        .iter()
        .find(|name| name.eq_ignore_ascii_case("3D/3dmodel.model"))
        .or_else(|| names.iter().find(|name| name.ends_with(".model")))
        .context("3MF archive contains no .model file")?
        .clone();
    let model_file = archive.by_name(&model_name)?;
    parse_model(model_file, triangle_limit)
}

/// The `Application` metadata of a 3MF (who wrote it), read from the start of its model.
pub fn application(path: impl AsRef<Path>) -> Option<String> {
    let file = File::open(path.as_ref()).ok()?;
    let mut archive = ZipArchive::new(file).ok()?;
    let name = (0..archive.len())
        .filter_map(|index| archive.name_for_index(index).map(str::to_owned))
        .find(|name| name.to_ascii_lowercase().ends_with(".model"))?;
    let entry = archive.by_name(&name).ok()?;
    let mut head = Vec::new();
    entry.take(4096).read_to_end(&mut head).ok()?;
    let head = String::from_utf8_lossy(&head);
    head.split("<metadata").skip(1).find_map(|metadata| {
        let metadata = metadata.split("</metadata>").next().unwrap_or_default();
        let (attributes, value) = metadata.split_once('>')?;
        attributes
            .contains("\"Application\"")
            .then(|| value.trim().to_owned())
    })
}

pub fn parse_model_xml(xml: &str, triangle_limit: usize) -> Result<Mesh> {
    parse_model(xml.as_bytes(), triangle_limit)
}

fn attribute(element: &BytesStart, reader_name: &[u8]) -> Option<String> {
    element
        .attributes()
        .with_checks(false)
        .flatten()
        .find(|attribute| attribute.key.local_name().as_ref() == reader_name)
        .and_then(|attribute| attribute.unescape_value().ok().map(|value| value.into_owned()))
}

fn transform_of(element: &BytesStart) -> Result<Transform> {
    let Some(text) = attribute(element, b"transform") else {
        return Ok(IDENTITY);
    };
    let values = text
        .split_whitespace()
        .map(str::parse::<f32>)
        .collect::<Result<Vec<_>, _>>()
        .context("invalid 3MF transform")?;
    anyhow::ensure!(values.len() == 12, "3MF transform needs 12 numbers");
    Ok(values.try_into().unwrap())
}

fn parse_model<R: Read>(source: R, triangle_limit: usize) -> Result<Mesh> {
    let mut reader = Reader::from_reader(BufReader::with_capacity(1 << 20, source));
    reader.config_mut().trim_text(true);
    let mut objects: Vec<(String, Object)> = Vec::new();
    let mut items: Vec<(String, Transform)> = Vec::new();
    let mut current: Option<usize> = None;
    let mut total_triangles = 0usize;
    let mut buffer = Vec::new();
    loop {
        let event = reader.read_event_into(&mut buffer)?;
        let (element, is_start) = match &event {
            Event::Start(element) => (element, true),
            Event::Empty(element) => (element, false),
            Event::End(element) => {
                if element.local_name().as_ref() == b"object" {
                    current = None;
                }
                buffer.clear();
                continue;
            }
            Event::Eof => break,
            _ => {
                buffer.clear();
                continue;
            }
        };
        match element.local_name().as_ref() {
            b"object" => {
                let id = attribute(element, b"id").unwrap_or_default();
                objects.push((id, Object::default()));
                current = is_start.then_some(objects.len() - 1);
            }
            b"vertex" => {
                if let Some(index) = current {
                    let mut vertex = [0.0; 3];
                    for attribute in element.attributes().with_checks(false) {
                        let attribute = attribute?;
                        let axis = match attribute.key.local_name().as_ref() {
                            b"x" => 0,
                            b"y" => 1,
                            b"z" => 2,
                            _ => continue,
                        };
                        vertex[axis] = std::str::from_utf8(&attribute.value)?.trim().parse()?;
                    }
                    objects[index].1.vertices.push(vertex);
                }
            }
            b"triangle" => {
                if let Some(index) = current {
                    total_triangles += 1;
                    if total_triangles <= triangle_limit {
                        let mut triangle = [usize::MAX; 3];
                        for attribute in element.attributes().with_checks(false) {
                            let attribute = attribute?;
                            let corner = match attribute.key.local_name().as_ref() {
                                b"v1" => 0,
                                b"v2" => 1,
                                b"v3" => 2,
                                _ => continue,
                            };
                            triangle[corner] =
                                std::str::from_utf8(&attribute.value)?.trim().parse()?;
                        }
                        let object = &mut objects[index].1;
                        anyhow::ensure!(
                            triangle.iter().all(|corner| *corner < object.vertices.len()),
                            "3MF triangle references an invalid vertex"
                        );
                        object.triangles.push(triangle);
                    }
                }
            }
            b"component" => {
                if let Some(index) = current {
                    let id = attribute(element, b"objectid").unwrap_or_default();
                    objects[index].1.components.push((id, transform_of(element)?));
                }
            }
            b"item" => {
                let id = attribute(element, b"objectid").unwrap_or_default();
                items.push((id, transform_of(element)?));
            }
            _ => {}
        }
        buffer.clear();
    }
    let by_id: HashMap<&str, &Object> =
        objects.iter().map(|(id, object)| (id.as_str(), object)).collect();
    if items.is_empty() {
        // No build section: show every object where it is defined.
        items = objects.iter().map(|(id, _)| (id.clone(), IDENTITY)).collect();
    }
    let mut mesh = Mesh::default();
    for (id, transform) in &items {
        append_object(&mut mesh, &by_id, id, transform, 0);
    }
    Ok(mesh)
}

fn append_object(
    mesh: &mut Mesh,
    objects: &HashMap<&str, &Object>,
    id: &str,
    transform: &Transform,
    depth: usize,
) {
    // Components may nest; a depth limit protects against files that reference themselves.
    let Some(object) = objects.get(id) else { return };
    if depth > 32 {
        return;
    }
    let offset = mesh.vertices.len();
    if *transform == IDENTITY {
        mesh.vertices.extend_from_slice(&object.vertices);
    } else {
        mesh.vertices
            .extend(object.vertices.iter().map(|vertex| apply(transform, *vertex)));
    }
    mesh.triangles.extend(
        object
            .triangles
            .iter()
            .map(|t| [t[0] + offset, t[1] + offset, t[2] + offset]),
    );
    for (child, local) in &object.components {
        append_object(mesh, objects, child, &compose(local, transform), depth + 1);
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offsets_indices_across_multiple_3mf_objects_and_obeys_triangle_limit() -> Result<()> {
        let xml = r#"<model><resources>
            <object id="1"><mesh><vertices><vertex x="0" y="0" z="0"/><vertex x="1" y="0" z="0"/><vertex x="0" y="1" z="0"/></vertices><triangles><triangle v1="0" v2="1" v3="2"/></triangles></mesh></object>
            <object id="2"><mesh><vertices><vertex x="2" y="0" z="0"/><vertex x="3" y="0" z="0"/><vertex x="2" y="1" z="0"/></vertices><triangles><triangle v1="0" v2="1" v3="2"/></triangles></mesh></object>
        </resources></model>"#;
        let mesh = parse_model_xml(xml, 10)?;
        assert_eq!(mesh.vertices.len(), 6);
        assert_eq!(mesh.triangles, vec![[0, 1, 2], [3, 4, 5]]);
        assert_eq!(parse_model_xml(xml, 1)?.triangles.len(), 1);
        Ok(())
    }

    #[test]
    fn keeps_every_object_of_a_large_model() -> Result<()> {
        // Many bodies with many triangles each: the last body must still be there.
        let mut xml = String::from("<model><resources>");
        for object in 0..20 {
            xml.push_str(&format!(r#"<object id="{}"><mesh><vertices>"#, object + 1));
            for v in 0..3 {
                xml.push_str(&format!(r#"<vertex x="{}" y="{v}" z="0"/>"#, object * 10));
            }
            xml.push_str("</vertices><triangles>");
            for _ in 0..10_000 {
                xml.push_str(r#"<triangle v1="0" v2="1" v3="2"/>"#);
            }
            xml.push_str("</triangles></mesh></object>");
        }
        xml.push_str("</resources><build>");
        for object in 0..20 {
            xml.push_str(&format!(r#"<item objectid="{}"/>"#, object + 1));
        }
        xml.push_str("</build></model>");
        let mesh = parse_model_xml(&xml, usize::MAX)?;
        assert_eq!(mesh.triangles.len(), 200_000);
        assert!(mesh.vertices.iter().any(|v| v[0] == 190.0), "last body present");
        Ok(())
    }

    #[test]
    fn places_build_items_and_components_with_their_transforms() -> Result<()> {
        let xml = r#"<model unit="millimeter"><resources>
            <object id="1"><mesh><vertices><vertex x="0" y="0" z="0"/><vertex x="1" y="0" z="0"/><vertex x="0" y="1" z="0"/></vertices><triangles><triangle v1="0" v2="1" v3="2"/></triangles></mesh></object>
            <object id="2"><components><component objectid="1" transform="1 0 0 0 1 0 0 0 1 10 0 0"/><component objectid="1" transform="0 1 0 -1 0 0 0 0 1 0 0 0"/></components></object>
            <object id="3"><components><component objectid="3"/></components></object>
        </resources><build>
            <item objectid="2" transform="1 0 0 0 1 0 0 0 1 0 0 5"/>
            <item objectid="3"/>
            <item objectid="99"/>
        </build></model>"#;
        let mesh = parse_model_xml(xml, usize::MAX)?;
        assert_eq!(mesh.triangles, vec![[0, 1, 2], [3, 4, 5]]);
        // First copy shifted by x+10, both lifted z+5 by the item.
        assert_eq!(&mesh.vertices[0..3], &[[10.0, 0.0, 5.0], [11.0, 0.0, 5.0], [10.0, 1.0, 5.0]]);
        // Second copy rotated 90° about Z: (1,0,0) → (0,1,0), (0,1,0) → (-1,0,0).
        assert_eq!(&mesh.vertices[3..6], &[[0.0, 0.0, 5.0], [0.0, 1.0, 5.0], [-1.0, 0.0, 5.0]]);
        Ok(())
    }
}
