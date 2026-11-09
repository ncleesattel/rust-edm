mod gui;

fn main() -> eframe::Result<()> {
    let icon = load_icon();
    let mut viewport = eframe::egui::ViewportBuilder::default()
        .with_title("Rust EDM")
        .with_inner_size([1280.0, 820.0]);
    if let Some(icon_data) = icon {
        viewport = viewport.with_icon(icon_data);
    }
    eframe::run_native(
        "Rust EDM",
        eframe::NativeOptions {
            viewport,
            ..Default::default()
        },
        Box::new(|context| Ok(Box::new(gui::app::EdmApp::new(context)))),
    )
}

fn load_icon() -> Option<eframe::egui::IconData> {
    use image::GenericImageView;
    let bytes = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/assets/app-icon.png")).ok()?;
    let img = image::load_from_memory(&bytes).ok()?;
    let (width, height) = img.dimensions();
    let rgba = img.into_rgba8().to_vec();
    Some(eframe::egui::IconData {
        rgba,
        width,
        height,
    })
}
