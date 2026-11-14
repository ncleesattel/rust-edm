use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::SystemTime,
};

use eframe::egui;
use rust_edm::core::threemf::{self, Mesh};

/// Only a safety limit against broken files. Cutting real models off drops whole bodies from
/// the view (an assembly 3MF from SolidCraft can have several million triangles).
const TRIANGLE_LIMIT: usize = 50_000_000;

/// Triangles drawn per frame while dragging, so rotating stays responsive on huge assemblies.
const DRAG_TRIANGLES: usize = 400_000;

/// Start view: azimuth and elevation (radians) of an isometric-like view, and zoom.
pub const DEFAULT_ANGLE: f32 = 0.7;
pub const DEFAULT_TILT: f32 = 0.62;
pub const DEFAULT_ZOOM: f32 = 1.0;

/// The last requested 3MF file, kept so the file is not read and parsed again on every frame.
/// It is loaded on a background thread; `mesh` stays `None` until loading has finished.
struct CachedMesh {
    path: PathBuf,
    modified: Option<SystemTime>,
    mesh: Mutex<Option<Result<Arc<Mesh>, String>>>,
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
        mesh: Mutex::new(None),
    });
    context.data_mut(|data| data.insert_temp(id, cached.clone()));
    let (loading, context) = (cached.clone(), context.clone());
    std::thread::spawn(move || {
        let mesh = threemf::load_3mf(&loading.path, TRIANGLE_LIMIT)
            .map(Arc::new)
            .map_err(|error| format!("{error:#}"));
        *loading.mesh.lock().unwrap() = Some(mesh);
        context.request_repaint();
    });
    cached
}

/// Everything the rendered image depends on; it is only rendered again when this changes.
#[derive(Clone, PartialEq)]
struct ViewKey {
    path: PathBuf,
    modified: Option<SystemTime>,
    view: [u32; 3],
    size: [usize; 2],
    stride: usize,
}

#[derive(Clone)]
struct CachedView {
    key: ViewKey,
    texture: egui::TextureHandle,
}

pub fn show(ui: &mut egui::Ui, path: &Path, angle: &mut f32, tilt: &mut f32, zoom: &mut f32) {
    let (rect, response) =
        ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
    if response.dragged() {
        let delta = response.drag_delta();
        *angle += delta.x * 0.01;
        *tilt = (*tilt + delta.y * 0.01).clamp(-1.55, 1.55);
    }
    if response.double_clicked() {
        *angle = DEFAULT_ANGLE;
        *tilt = DEFAULT_TILT;
        *zoom = DEFAULT_ZOOM;
    }
    let scroll = ui.input(|input| input.raw_scroll_delta.y);
    if response.hovered() && scroll != 0.0 {
        *zoom = (*zoom * (scroll * 0.001).exp()).clamp(0.1, 8.0);
    }
    let cached = cached_mesh(ui.ctx(), path);
    let loaded = cached.mesh.lock().unwrap().clone();
    let mesh = match &loaded {
        None => {
            ui.put(
                egui::Rect::from_center_size(rect.center(), egui::vec2(220.0, 24.0)),
                egui::Label::new("Loading 3D model…"),
            );
            return;
        }
        Some(Ok(mesh)) => mesh.as_ref(),
        Some(Err(error)) => {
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
    // Full resolution when still; half resolution while dragging keeps rotation responsive.
    let resolution = ui.ctx().pixels_per_point() * if response.dragged() { 0.5 } else { 1.0 };
    let size = [
        (rect.width() * resolution).round().clamp(1.0, 8192.0) as usize,
        (rect.height() * resolution).round().clamp(1.0, 8192.0) as usize,
    ];
    // Very large models are thinned out while dragging or zooming and drawn completely once
    // the interaction stops (the extra repaint makes sure that final frame is drawn).
    let interacting = response.dragged() || (response.hovered() && scroll != 0.0);
    let stride = if interacting {
        mesh.triangles.len().div_ceil(DRAG_TRIANGLES).max(1)
    } else {
        1
    };
    if stride > 1 {
        ui.ctx().request_repaint();
    }
    let key = ViewKey {
        path: cached.path.clone(),
        modified: cached.modified,
        view: [angle.to_bits(), tilt.to_bits(), zoom.to_bits()],
        size,
        stride,
    };
    let id = egui::Id::new("edm-3mf-viewer-image");
    let previous = ui.ctx().data(|data| data.get_temp::<CachedView>(id));
    let texture = match previous {
        Some(view) if view.key == key => view.texture,
        previous => {
            let image = render_image(mesh, *angle, *tilt, *zoom, size, stride);
            let texture = match previous {
                Some(mut view) => {
                    view.texture.set(image, egui::TextureOptions::LINEAR);
                    view.texture
                }
                None => {
                    ui.ctx()
                        .load_texture("edm-3mf-view", image, egui::TextureOptions::LINEAR)
                }
            };
            ui.ctx().data_mut(|data| {
                data.insert_temp(
                    id,
                    CachedView {
                        key,
                        texture: texture.clone(),
                    },
                )
            });
            texture
        }
    };
    ui.painter_at(rect).image(
        texture.id(),
        rect,
        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
        egui::Color32::WHITE,
    );
    ui.painter().text(
        rect.left_top() + egui::vec2(8.0, 8.0),
        egui::Align2::LEFT_TOP,
        "Drag to rotate and tilt · scroll to zoom · double-click to reset",
        egui::FontId::proportional(12.0),
        egui::Color32::GRAY,
    );
}

/// Twice the signed area of the triangle `a b p` in screen space.
fn edge(a: [f32; 3], b: [f32; 3], p: [f32; 2]) -> f32 {
    (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0])
}

/// Renders the mesh into an image with a depth buffer: flat shaded faces, dark outlines at
/// silhouettes and depth steps, transparent background.
///
/// Triangles are filled per pixel, so thin slivers (threads, small holes) cover at most the
/// pixels they really touch; the egui polygon tessellator drew long spikes for them.
fn render_image(
    mesh: &Mesh,
    angle: f32,
    tilt: f32,
    zoom: f32,
    size: [usize; 2],
    stride: usize,
) -> egui::ColorImage {
    let [width, height] = size;
    let mut image = egui::ColorImage::new(size, egui::Color32::TRANSPARENT);
    if width == 0 || height == 0 || mesh.triangles.is_empty() {
        return image;
    }
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for vertex in mesh.vertices.iter().filter(|v| v.iter().all(|c| c.is_finite())) {
        for axis in 0..3 {
            min[axis] = min[axis].min(vertex[axis]);
            max[axis] = max[axis].max(vertex[axis]);
        }
    }
    if !min[0].is_finite() {
        return image;
    }
    let center = [0, 1, 2].map(|axis| (min[axis] + max[axis]) * 0.5);
    let radius = (0..3)
        .map(|axis| (max[axis] - min[axis]).powi(2))
        .sum::<f32>()
        .sqrt()
        .max(2e-6)
        * 0.5;
    // A bounding sphere keeps the size steady while rotating.
    let scale = width.min(height) as f32 * 0.5 / radius * 0.95 * zoom;
    let (sin_a, cos_a) = angle.sin_cos();
    let (sin_e, cos_e) = tilt.sin_cos();
    let (mid_x, mid_y) = (width as f32 * 0.5, height as f32 * 0.5);
    // View space: x to the right, y up, z towards the viewer. The model's Z axis points up.
    let view = mesh
        .vertices
        .iter()
        .map(|vertex| {
            let p = [0, 1, 2].map(|axis| vertex[axis] - center[axis]);
            let x = p[0] * cos_a - p[1] * sin_a;
            let depth = p[0] * sin_a + p[1] * cos_a;
            [x, p[2] * cos_e + depth * sin_e, p[2] * sin_e - depth * cos_e]
        })
        .collect::<Vec<_>>();
    let screen = view
        .iter()
        .map(|v| [mid_x + v[0] * scale, mid_y - v[1] * scale, v[2]])
        .collect::<Vec<_>>();
    let mut depth = vec![f32::NEG_INFINITY; width * height];
    // Horizontal bands are rasterized in parallel; each thread owns its rows of the buffers.
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).clamp(1, 16);
    let band_rows = height.div_ceil(threads).max(1);
    std::thread::scope(|scope| {
        let bands = depth
            .chunks_mut(band_rows * width)
            .zip(image.pixels.chunks_mut(band_rows * width))
            .enumerate();
        for (band, (depth_band, pixel_band)) in bands {
            let (screen, view) = (&screen, &view);
            scope.spawn(move || {
                rasterize(mesh, stride, screen, view, width, band * band_rows, depth_band, pixel_band)
            });
        }
    });
    // Outlines: a covered pixel next to background or to a clearly nearer surface.
    let step = radius * 0.02;
    let outline = egui::Color32::from_gray(30);
    let shaded = image.pixels.clone();
    for y in 0..height {
        for x in 0..width {
            let index = y * width + x;
            let z = depth[index];
            if z == f32::NEG_INFINITY {
                continue;
            }
            let neighbours = [
                (x > 0).then(|| index - 1),
                (x + 1 < width).then(|| index + 1),
                (y > 0).then(|| index - width),
                (y + 1 < height).then(|| index + width),
            ];
            let edge_pixel = neighbours.iter().any(|neighbour| match neighbour {
                Some(n) => depth[*n] == f32::NEG_INFINITY || depth[*n] - z > step,
                None => true,
            });
            image.pixels[index] = if edge_pixel { outline } else { shaded[index] };
        }
    }
    image
}

/// Fills the triangles into the rows `first_row..` covered by one band of the depth and
/// pixel buffers. Only every `stride`-th triangle is drawn (a quick preview while dragging).
fn rasterize(
    mesh: &Mesh,
    stride: usize,
    screen: &[[f32; 3]],
    view: &[[f32; 3]],
    width: usize,
    first_row: usize,
    depth: &mut [f32],
    pixels: &mut [egui::Color32],
) {
    let last_row = first_row + depth.len() / width - 1;
    for indices in mesh.triangles.iter().step_by(stride.max(1)) {
        let (Some(&a), Some(&b), Some(&c)) = (
            screen.get(indices[0]),
            screen.get(indices[1]),
            screen.get(indices[2]),
        ) else {
            continue;
        };
        if ![a, b, c].iter().flatten().all(|value| value.is_finite()) {
            continue;
        }
        let top = a[1].min(b[1]).min(c[1]).floor().max(first_row as f32);
        let bottom = a[1].max(b[1]).max(c[1]).ceil().min(last_row as f32);
        if top > bottom {
            continue;
        }
        let left = a[0].min(b[0]).min(c[0]).floor().max(0.0);
        let right = a[0].max(b[0]).max(c[0]).ceil().min(width as f32 - 1.0);
        if left > right {
            continue;
        }
        let area = edge(a, b, [c[0], c[1]]);
        if area.abs() < 1e-12 {
            continue;
        }
        let colour = shade_colour(face_light(
            view[indices[0]],
            view[indices[1]],
            view[indices[2]],
        ));
        for y in top as usize..=bottom as usize {
            for x in left as usize..=right as usize {
                let p = [x as f32 + 0.5, y as f32 + 0.5];
                let wa = edge(b, c, p) / area;
                let wb = edge(c, a, p) / area;
                let wc = edge(a, b, p) / area;
                if wa < -1e-5 || wb < -1e-5 || wc < -1e-5 {
                    continue;
                }
                let z = wa * a[2] + wb * b[2] + wc * c[2];
                let index = (y - first_row) * width + x;
                if z > depth[index] {
                    depth[index] = z;
                    pixels[index] = colour;
                }
            }
        }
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

    fn covered(image: &egui::ColorImage) -> usize {
        image.pixels.iter().filter(|p| p.a() > 0).count()
    }

    fn cube() -> Mesh {
        let vertices = (0..8)
            .map(|i| [(i & 1) as f32 * 10.0, (i >> 1 & 1) as f32 * 10.0, (i >> 2 & 1) as f32 * 10.0])
            .collect();
        let quads = [[0, 1, 3, 2], [4, 5, 7, 6], [0, 1, 5, 4], [2, 3, 7, 6], [0, 2, 6, 4], [1, 3, 7, 5]];
        let triangles = quads
            .iter()
            .flat_map(|q| [[q[0], q[1], q[2]], [q[0], q[2], q[3]]])
            .collect();
        Mesh { vertices, triangles }
    }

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
    fn renders_a_solid_centred_cube_with_outline_and_clear_background() {
        let image = render_image(&cube(), DEFAULT_ANGLE, DEFAULT_TILT, 1.0, [200, 160], 1);
        let pixel = |x: usize, y: usize| image.pixels[y * 200 + x];
        assert_eq!(pixel(100, 80).a(), 255, "the centre is covered");
        assert_eq!(pixel(1, 1), egui::Color32::TRANSPARENT, "the corner is background");
        assert!(image.pixels.iter().any(|p| *p == egui::Color32::from_gray(30)), "outline drawn");
        // The rotation keeps the size steady and the cube stays inside the image.
        for angle in 0..32 {
            let image = render_image(&cube(), angle as f32 * 0.2, DEFAULT_TILT, 1.0, [200, 160], 1);
            assert!(covered(&image) > 5_000);
            for x in 0..200 {
                assert_eq!(image.pixels[x].a(), 0);
                assert_eq!(image.pixels[159 * 200 + x].a(), 0);
            }
        }
    }

    #[test]
    fn thin_slivers_never_draw_spikes() {
        // A long, almost flat sliver like those on screw threads; egui's polygon drawer turned
        // these into long spikes. It may only cover pixels on the line it really lies on.
        let mut mesh = Mesh {
            vertices: vec![[0.0, 0.0, 0.0], [100.0, 0.0, 0.0], [50.0, 0.0001, 0.0001], [0.0, 0.0, 0.0001]],
            triangles: vec![[0, 1, 2], [0, 1, 3], [0, 0, 0], [0, 1, 99]],
        };
        let image = render_image(&mesh, 0.0, 0.0, 1.0, [400, 400], 1);
        assert!(covered(&image) <= 2 * 400, "covered {} pixels", covered(&image));
        mesh.vertices.push([f32::NAN, 0.0, 0.0]);
        mesh.triangles.push([0, 1, 4]);
        let _ = render_image(&mesh, 0.3, 0.3, 8.0, [50, 50], 1);
        let _ = render_image(&Mesh::default(), 0.0, 0.0, 1.0, [10, 10], 1);
        let _ = render_image(&mesh, 0.0, 0.0, 1.0, [0, 0], 1);
    }

    #[test]
    fn nearer_faces_hide_farther_ones() {
        // Two squares facing the viewer (tilt 0, looking along +Y): the front one is red-ish
        // lit the same, so compare depth via a smaller front square drawn first.
        let mesh = Mesh {
            vertices: vec![
                [-10.0, 5.0, -10.0], [10.0, 5.0, -10.0], [10.0, 5.0, 10.0], [-10.0, 5.0, 10.0],
                [-2.0, -5.0, -2.0], [2.0, -5.0, -2.0], [2.0, -5.0, 2.0], [-2.0, -5.0, 2.0],
            ],
            // The front square comes first, so a renderer without depth test would paint over it.
            triangles: vec![[4, 5, 6], [4, 6, 7], [0, 1, 2], [0, 2, 3]],
        };
        let image = render_image(&mesh, 0.0, 0.0, 1.0, [101, 101], 1);
        // Outlines around the front square prove it stayed visible in front of the back one.
        let centre_row = &image.pixels[50 * 101..51 * 101];
        let outlines = centre_row.iter().filter(|p| **p == egui::Color32::from_gray(30)).count();
        assert!(outlines >= 3, "front square outline missing ({outlines})");
    }

    /// Manual check: `EDM_RENDER_3MF=model.3mf cargo test render_real_file -- --ignored`
    /// writes `edm-render.png` into the temporary folder.
    #[test]
    #[ignore]
    fn render_real_file() {
        let path = std::env::var("EDM_RENDER_3MF").expect("EDM_RENDER_3MF");
        let started = std::time::Instant::now();
        let mesh = threemf::load_3mf(&path, TRIANGLE_LIMIT).unwrap();
        eprintln!("loaded in {:?}", started.elapsed());
        let started = std::time::Instant::now();
        let image = render_image(&mesh, DEFAULT_ANGLE, DEFAULT_TILT, 1.0, [1200, 900], 1);
        eprintln!("{} triangles rendered in {:?}", mesh.triangles.len(), started.elapsed());
        let bytes = image.pixels.iter().flat_map(|p| p.to_srgba_unmultiplied()).collect();
        image::RgbaImage::from_raw(1200, 900, bytes)
            .unwrap()
            .save(std::env::temp_dir().join("edm-render.png"))
            .unwrap();
    }
}
