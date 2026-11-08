use std::{fs::File, io::Read, path::Path};

use anyhow::{Context, Result};
use quick_xml::{Reader, events::Event};
use zip::ZipArchive;

#[derive(Clone, Debug, Default)]
pub struct Mesh {
    pub vertices: Vec<[f32; 3]>,
    pub triangles: Vec<[usize; 3]>,
}

pub fn load_3mf(path: impl AsRef<Path>, triangle_limit: usize) -> Result<Mesh> {
    let file = File::open(path.as_ref())
        .with_context(|| format!("opening {}", path.as_ref().display()))?;
    let mut archive = ZipArchive::new(file).context("reading 3MF archive")?;
    let model_index = (0..archive.len())
        .find(|&index| {
            archive
                .by_index(index)
                .map(|entry| entry.name().ends_with(".model"))
                .unwrap_or(false)
        })
        .context("3MF archive contains no .model file")?;
    let mut model_file = archive.by_index(model_index)?;
    let mut xml = String::new();
    model_file.read_to_string(&mut xml)?;
    parse_model_xml(&xml, triangle_limit)
}

pub fn parse_model_xml(xml: &str, triangle_limit: usize) -> Result<Mesh> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut mesh = Mesh::default();
    let mut mesh_vertex_offset = 0usize;
    loop {
        match reader.read_event()? {
            Event::Start(element) if element.local_name().as_ref() == b"mesh" => {
                mesh_vertex_offset = mesh.vertices.len();
            }
            Event::End(element) if element.local_name().as_ref() == b"mesh" => {
                mesh_vertex_offset = mesh.vertices.len();
            }
            Event::Empty(element) | Event::Start(element)
                if element.local_name().as_ref() == b"vertex" =>
            {
                let mut vertex = [0.0; 3];
                for attribute in element.attributes().with_checks(false) {
                    let attribute = attribute?;
                    let value = attribute
                        .decode_and_unescape_value(reader.decoder())?
                        .parse::<f32>()?;
                    match attribute.key.local_name().as_ref() {
                        b"x" => vertex[0] = value,
                        b"y" => vertex[1] = value,
                        b"z" => vertex[2] = value,
                        _ => {}
                    }
                }
                mesh.vertices.push(vertex);
            }
            Event::Empty(element) | Event::Start(element)
                if element.local_name().as_ref() == b"triangle" =>
            {
                if mesh.triangles.len() >= triangle_limit {
                    break;
                }
                let mut triangle = [usize::MAX; 3];
                for attribute in element.attributes().with_checks(false) {
                    let attribute = attribute?;
                    let value = attribute
                        .decode_and_unescape_value(reader.decoder())?
                        .parse::<usize>()?;
                    match attribute.key.local_name().as_ref() {
                        b"v1" => triangle[0] = value + mesh_vertex_offset,
                        b"v2" => triangle[1] = value + mesh_vertex_offset,
                        b"v3" => triangle[2] = value + mesh_vertex_offset,
                        _ => {}
                    }
                }
                anyhow::ensure!(
                    triangle.iter().all(|index| *index < mesh.vertices.len()),
                    "3MF triangle references an invalid vertex"
                );
                mesh.triangles.push(triangle);
            }
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(mesh)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offsets_indices_across_multiple_3mf_objects_and_obeys_triangle_limit() -> Result<()> {
        let xml = r#"<model><resources>
            <object><mesh><vertices><vertex x="0" y="0" z="0"/><vertex x="1" y="0" z="0"/><vertex x="0" y="1" z="0"/></vertices><triangles><triangle v1="0" v2="1" v3="2"/></triangles></mesh></object>
            <object><mesh><vertices><vertex x="2" y="0" z="0"/><vertex x="3" y="0" z="0"/><vertex x="2" y="1" z="0"/></vertices><triangles><triangle v1="0" v2="1" v3="2"/></triangles></mesh></object>
        </resources></model>"#;
        let mesh = parse_model_xml(xml, 10)?;
        assert_eq!(mesh.vertices.len(), 6);
        assert_eq!(mesh.triangles, vec![[0, 1, 2], [3, 4, 5]]);
        assert_eq!(parse_model_xml(xml, 1)?.triangles.len(), 1);
        Ok(())
    }
}
