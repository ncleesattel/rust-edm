mod gui;

fn main() -> eframe::Result<()> {
    eframe::run_native(
        "Rust EDM",
        eframe::NativeOptions {
            viewport: eframe::egui::ViewportBuilder::default()
                .with_title("Rust EDM")
                .with_inner_size([1280.0, 820.0]),
            ..Default::default()
        },
        Box::new(|context| Ok(Box::new(gui::app::EdmApp::new(context)))),
    )
}
