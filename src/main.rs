mod gui;

fn main() -> eframe::Result<()> {
    eframe::run_native(
        "Rust EDM",
        eframe::NativeOptions::default(),
        Box::new(|context| Ok(Box::new(gui::app::EdmApp::new(context)))),
    )
}
