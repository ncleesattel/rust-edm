use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};

use eframe::egui;
use rust_edm::core::threemf::{self, Mesh};

const TRIANGLE_LIMIT: usize = 120_000;

/// The last loaded 3MF file, kept so the file is not read and parsed again on every frame.
struct CachedMesh {
    path: PathBuf,
    modified: Option<SystemTime>,
    mesh: Result<Mesh, String>,
}

fn cached_mesh(context: &egui::Context, path: &Path) -> Arc<CachedMesh> {
    let id = egui::Id::new("edm-3mf-viewer-mesh");
    let modified = std::fs::metadata(path).and_then(|meta| meta.modified()).ok();
    if let Some(cached) = context.data(|data| data.get_temp::<Arc<CachedMesh>>(id)) {
        if cached.path == path && cached.modified == modified {
            return cached;
        }
    }
    let cached = Arc::new(CachedMesh {
        path: path.to_path_buf(),
        modified,
        mesh: threemf::load_3mf(path, TRIANGLE_LIMIT).map_err(|error| format!("{error:#}")),
    });
    context.data_mut(|data| data.insert_temp(id, cached.clone()));
    cached
}

pub fn show(ui: &mut egui::Ui, path: &Path, angle: &mut f32, zoom: &mut f32) {
    let (rect, response) = ui.allocate_exact_size(ui.available_size(), egui::Sense::drag());
    if response.dragged() {
        *angle += response.drag_delta().x * 0.01;
    }
    let scroll = ui.input(|input| input.raw_scroll_delta.y);
    if response.hovered() && scroll != 0.0 {
        *zoom = (*zoom * (scroll * 0.001).exp()).clamp(0.1, 8.0);
    }
    let cached = cached_mesh(ui.ctx(), path);
    let mesh = match &cached.mesh {
        Ok(mesh) => mesh,
        Err(error) => {
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                format!("Could not load 3MF: {error}"),
                egui::FontId::default(),
                egui::Color32::LIGHT_RED,
            );
            return;
        }
    };
    paint_mesh(&ui.painter_at(rect), rect, mesh, *angle, *zoom);
    ui.painter().text(
        rect.left_top() + egui::vec2(8.0, 8.0),
        egui::Align2::LEFT_TOP,
        "Drag to rotate · scroll to zoom",
        egui::FontId::proportional(12.0),
        egui::Color32::GRAY,
    );
}

fn paint_mesh(painter: &egui::Painter, rect: egui::Rect, mesh: &Mesh, angle: f32, zoom: f32) {
    if mesh.vertices.is_empty() || mesh.triangles.is_empty() {
        return;
    }
    let (sin_y, cos_y) = angle.sin_cos();
    let (sin_x, cos_x) = 0.62f32.sin_cos();
    let transformed = mesh
        .vertices
        .iter()
        .map(|vertex| {
            let x = vertex[0] * cos_y - vertex[1] * sin_y;
            let y0 = vertex[0] * sin_y + vertex[1] * cos_y;
            let y = y0 * cos_x - vertex[2] * sin_x;
            let z = y0 * sin_x + vertex[2] * cos_x;
            [x, y, z]
        })
        .collect::<Vec<_>>();
    let min_x = transformed
        .iter()
        .map(|v| v[0])
        .fold(f32::INFINITY, f32::min);
    let max_x = transformed
        .iter()
        .map(|v| v[0])
        .fold(f32::NEG_INFINITY, f32::max);
    let min_y = transformed
        .iter()
        .map(|v| v[1])
        .fold(f32::INFINITY, f32::min);
    let max_y = transformed
        .iter()
        .map(|v| v[1])
        .fold(f32::NEG_INFINITY, f32::max);
    let width = (max_x - min_x).max(0.001);
    let height = (max_y - min_y).max(0.001);
    let scale = (rect.width() / width).min(rect.height() / height) * 0.82 * zoom;
    let center = egui::pos2((min_x + max_x) * 0.5, (min_y + max_y) * 0.5);
    let points = transformed
        .iter()
        .map(|v| rect.center() + egui::vec2((v[0] - center.x) * scale, -(v[1] - center.y) * scale))
        .collect::<Vec<_>>();
    let mut triangles = mesh
        .triangles
        .iter()
        .filter_map(|indices| {
            let a = *transformed.get(indices[0])?;
            let b = *transformed.get(indices[1])?;
            let c = *transformed.get(indices[2])?;
            Some(((a[2] + b[2] + c[2]) / 3.0, *indices, a, b, c))
        })
        .collect::<Vec<_>>();
    triangles.sort_by(|a, b| a.0.total_cmp(&b.0));
    for (_, indices, a, b, c) in triangles {
        let fill = shade_colour(face_light(a, b, c));
        painter.add(egui::Shape::convex_polygon(
            vec![points[indices[0]], points[indices[1]], points[indices[2]]],
            fill,
            egui::Stroke::new(0.4_f32, egui::Color32::from_gray(38)),
        ));
    }
}

/// Brightness from 0 to 1 of a triangle in view space, lit from the upper left front.
/// The winding order of 3MF triangles is not trusted, so both sides are lit alike.
fn face_light(a: [f32; 3], b: [f32; 3], c: [f32; 3]) -> f32 {
    let u = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
    let v = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
    let normal = [
        u[1] * v[2] - u[2] * v[1],
        u[2] * v[0] - u[0] * v[2],
        u[0] * v[1] - u[1] * v[0],
    ];
    let length = (normal[0] * normal[0] + normal[1] * normal[1] + normal[2] * normal[2]).sqrt();
    if !length.is_finite() || length < 1e-12 {
        return 0.5;
    }
    let light = [-0.35_f32, 0.45, 0.82];
    let light_length = (light[0] * light[0] + light[1] * light[1] + light[2] * light[2]).sqrt();
    let dot = (normal[0] * light[0] + normal[1] * light[1] + normal[2] * light[2])
        / (length * light_length);
    (0.25 + 0.75 * dot.abs()).clamp(0.0, 1.0)
}

/// Steel-blue colour for a brightness from 0 to 1; computed in floats so it cannot overflow.
fn shade_colour(light: f32) -> egui::Color32 {
    let light = if light.is_finite() { light.clamp(0.0, 1.0) } else { 0.5 };
    let shade = 70.0 + 185.0 * light;
    let channel = |factor: f32| (shade * factor).round().clamp(0.0, 255.0) as u8;
    egui::Color32::from_rgb(channel(0.5), channel(0.75), channel(1.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shade_colour_never_overflows() {
        for step in 0..=1000 {
            let colour = shade_colour(step as f32 / 1000.0);
            assert!(colour.r() <= colour.g() && colour.g() <= colour.b());
        }
        assert_eq!(shade_colour(1.0), egui::Color32::from_rgb(128, 191, 255));
        let _ = shade_colour(f32::NAN);
        let _ = shade_colour(-5.0);
        let _ = shade_colour(f32::INFINITY);
    }

    #[test]
    fn face_light_is_two_sided_and_handles_degenerate_triangles() {
        let a = [0.0, 0.0, 0.0];
        let b = [1.0, 0.0, 0.0];
        let c = [0.0, 1.0, 0.0];
        let front = face_light(a, b, c);
        assert!((front - face_light(a, c, b)).abs() < 1e-6);
        assert!((0.25..=1.0).contains(&front));
        assert_eq!(face_light(a, a, b), 0.5);
    }

    #[test]
    fn paints_a_mesh_without_panicking() {
        let mesh = Mesh {
            vertices: vec![
                [0.0, 0.0, 0.0],
                [10.0, 0.0, 0.0],
                [0.0, 10.0, 0.0],
                [0.0, 0.0, 10.0],
                [5.0, 5.0, 5.0],
            ],
            triangles: vec![[0, 1, 2], [0, 1, 3], [0, 2, 3], [1, 2, 3], [4, 4, 4], [0, 1, 99]],
        };
        let context = egui::Context::default();
        let _ = context.run(egui::RawInput::default(), |context| {
            egui::CentralPanel::default().show(context, |ui| {
                let rect = ui.max_rect();
                for step in 0..64 {
                    paint_mesh(ui.painter(), rect, &mesh, step as f32 * 0.1, 1.0);
                }
            });
        });
    }
}
