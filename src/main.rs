use std::{
    ffi::{OsStr, OsString},
    path::Path,
};

mod gui;

fn main() -> eframe::Result<()> {
    restore_appimage_dir();
    if let Some(args) = cli_args(std::env::args_os().collect(), std::env::var_os("ARGV0")) {
        rust_edm::cli::run_with_args(args);
        return Ok(());
    }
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

/// Inside an AppImage the launcher (AppRun) changes into the mounted image, so relative paths such
/// as `edm list Mirror` would point into it. The AppImage runtime keeps the folder it was started
/// from in `OWD`.
fn restore_appimage_dir() {
    if std::env::var_os("APPIMAGE").is_none() {
        return;
    }
    if let Some(dir) = std::env::var_os("OWD") {
        let _ = std::env::set_current_dir(dir);
    }
}

/// The arguments for the `edm` command line when this program was asked to run it: when the first
/// argument is `edm` (`rust-edm edm list Mirror`), or when it was started under the name `edm`,
/// e.g. through a link `edm -> rust-edm` or `edm -> rust-edm.AppImage` (the AppImage runtime puts
/// that name in `ARGV0`). `None` starts the desktop app.
fn cli_args(args: Vec<OsString>, argv0: Option<OsString>) -> Option<Vec<OsString>> {
    let named_edm = |name: &OsStr| Path::new(name).file_stem() == Some(OsStr::new("edm"));
    if args.get(1).is_some_and(|arg| arg == "edm") {
        return Some(args[1..].to_vec());
    }
    let started_as = argv0.filter(|name| !name.is_empty()).or_else(|| args.first().cloned());
    started_as.is_some_and(|name| named_edm(&name)).then_some(args)
}

fn load_icon() -> Option<eframe::egui::IconData> {
    use image::GenericImageView;
    let bytes = include_bytes!("../assets/app-icon.png");
    let img = image::load_from_memory(bytes).ok()?;
    let (width, height) = img.dimensions();
    let rgba = img.into_rgba8().to_vec();
    Some(eframe::egui::IconData {
        rgba,
        width,
        height,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    #[test]
    fn edm_as_first_argument_runs_the_command_line() {
        let args = cli_args(os(&["/usr/bin/rust-edm", "edm", "list", "Mirror"]), None);
        assert_eq!(args, Some(os(&["edm", "list", "Mirror"])));
    }

    #[test]
    fn a_link_named_edm_runs_the_command_line() {
        let args = cli_args(os(&["/home/me/bin/edm", "list", "Mirror"]), None);
        assert_eq!(args, Some(os(&["/home/me/bin/edm", "list", "Mirror"])));
        // AppImage: argv[0] is the binary inside the image, ARGV0 the name it was started as.
        let inside = os(&["/tmp/.mount_x/usr/bin/rust-edm", "status", "ws"]);
        assert!(cli_args(inside.clone(), Some("./edm".into())).is_some());
        assert!(cli_args(inside.clone(), Some("edm.AppImage".into())).is_some());
        assert!(cli_args(inside, Some("./rust-edm.AppImage".into())).is_none());
    }

    #[test]
    fn otherwise_the_desktop_app_starts() {
        assert!(cli_args(os(&["rust-edm"]), None).is_none());
        assert!(cli_args(os(&["rust-edm", "Mirror"]), Some("".into())).is_none());
        assert!(cli_args(os(&["target/debug/rust-edm", "--edm"]), None).is_none());
    }
}
