use std::path::Path;

use eframe::egui;
use rust_edm::core::threemf::{self, Mesh};

pub fn show(ui: &mut egui::Ui, path: &Path, angle: &mut f32, zoom: &mut f32) {
    let (rect, response) = ui.allocate_exact_size(ui.available_size(), egui::Sense::drag());
    if response.dragged() {
        *angle += response.drag_delta().x * 0.01;
    }
    let scroll = ui.input(|input| input.raw_scroll_delta.y);
    if response.hovered() && scroll != 0.0 {
        *zoom = (*zoom * (scroll * 0.001).exp()).clamp(0.1, 8.0);
    }
    let mesh = match threemf::load_3mf(path, 120_000) {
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
    paint_mesh(ui.painter(), rect, &mesh, *angle, *zoom);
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
        let ux = b[0] - a[0];
        let uy = b[1] - a[1];
        let vx = c[0] - a[0];
        let vy = c[1] - a[1];
        let light = ((ux * vy - uy * vx).abs() / (ux.hypot(uy) * vx.hypot(vy)).max(0.0001))
            .clamp(0.15, 1.0);
        let shade = (110.0 + 100.0 * light) as u8;
        let fill = egui::Color32::from_rgb(shade / 2, shade * 3 / 4, shade);
        painter.add(egui::Shape::convex_polygon(
            vec![points[indices[0]], points[indices[1]], points[indices[2]]],
            fill,
            egui::Stroke::new(0.4_f32, egui::Color32::from_gray(38)),
        ));
    }
}
