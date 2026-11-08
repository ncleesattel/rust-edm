use std::path::PathBuf;

use anyhow::Context;
use eframe::egui;
use rust_edm::core::{
    Part, PartKind, Revision, Vault,
    workspace::{checkin, checkout},
};

use super::viewer;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Info,
    Files,
    History,
    Bom,
    Viewer,
}

pub struct EdmApp {
    vault_path: Option<PathBuf>,
    vault: Option<Vault>,
    parts: Vec<Part>,
    selected: Option<String>,
    tab: Tab,
    message: String,
    image_path: Option<PathBuf>,
    image: Option<egui::TextureHandle>,
    viewer_angle: f32,
    viewer_zoom: f32,
    show_3d: bool,
    new_part_open: bool,
    new_part_name: String,
    new_part_stem: String,
    new_part_description: String,
    new_part_assembly: bool,
    new_part_files: Vec<PathBuf>,
}

impl EdmApp {
    pub fn new(_context: &eframe::CreationContext<'_>) -> Self {
        let mut app = Self {
            vault_path: std::env::var_os("EDM_VAULT").map(PathBuf::from),
            vault: None,
            parts: Vec::new(),
            selected: None,
            tab: Tab::Info,
            message: "Open a vault folder to begin".to_owned(),
            image_path: None,
            image: None,
            viewer_angle: 0.7,
            viewer_zoom: 1.0,
            show_3d: false,
            new_part_open: false,
            new_part_name: String::new(),
            new_part_stem: String::new(),
            new_part_description: String::new(),
            new_part_assembly: false,
            new_part_files: Vec::new(),
        };
        if let Some(path) = app.vault_path.clone() {
            app.load_vault(path);
        }
        app
    }

    fn load_vault(&mut self, path: PathBuf) {
        match Vault::open(&path).and_then(|vault| {
            let parts = vault.list_parts()?;
            Ok((vault, parts))
        }) {
            Ok((vault, parts)) => {
                self.selected = parts.first().map(|part| part.number.clone());
                self.parts = parts;
                self.vault = Some(vault);
                self.vault_path = Some(path.clone());
                self.message = format!("Opened {}", path.display());
                self.image_path = None;
                self.image = None;
            }
            Err(error) => self.message = format!("Could not open vault: {error:#}"),
        }
    }

    fn selected_part(&self) -> Option<&Part> {
        let number = self.selected.as_deref()?;
        self.parts.iter().find(|part| part.number == number)
    }

    fn latest(&self, number: &str) -> Option<Revision> {
        self.vault.as_ref()?.latest_revision(number).ok()
    }

    fn draw_preview(
        &mut self,
        ui: &mut egui::Ui,
        context: &egui::Context,
        number: &str,
        revision: &Revision,
    ) {
        let Some(vault) = self.vault.as_ref() else {
            return;
        };
        let dir = vault.revision_dir(number, &revision.id);
        let png_path = dir.join("iso.png");
        if png_path.is_file() {
            if self.image_path.as_ref() != Some(&png_path) {
                if let Ok(image) = image::open(&png_path) {
                    let rgba = image.to_rgba8();
                    let size = [rgba.width() as usize, rgba.height() as usize];
                    self.image = Some(context.load_texture(
                        "iso-preview",
                        egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()),
                        Default::default(),
                    ));
                    self.image_path = Some(png_path);
                }
            }
        }
        if let Some(texture) = &self.image {
            let available = ui.available_size();
            let size = texture.size_vec2().min(available);
            ui.image((texture.id(), size));
        } else {
            ui.label("No ISO PNG preview is available yet. Check in a model or use `edm preview`.");
        }
    }
}

impl eframe::App for EdmApp {
    fn update(&mut self, context: &egui::Context, _frame: &mut eframe::Frame) {
        egui::TopBottomPanel::top("toolbar").show(context, |ui| {
            ui.horizontal(|ui| {
                if ui.button("Open vault").clicked() {
                    if let Some(path) = rfd::FileDialog::new().pick_folder() {
                        self.load_vault(path);
                    }
                }
                if ui.button("Refresh").clicked() {
                    if let Some(path) = self.vault_path.clone() {
                        self.load_vault(path);
                    }
                }
                if ui.button("New part…").clicked() {
                    self.new_part_open = true;
                }
                if ui.button("Add files…").clicked() {
                    if let (Some(vault), Some(number)) = (&self.vault, self.selected.clone()) {
                        if let Some(files) = rfd::FileDialog::new().pick_files() {
                            match vault.add_files(&number, &files) {
                                Ok(_) => self.message = format!("Added files to {number}"),
                                Err(error) => {
                                    self.message = format!("Could not add files: {error:#}")
                                }
                            }
                            if let Some(path) = self.vault_path.clone() {
                                self.load_vault(path);
                            }
                        }
                    }
                }
                if ui.button("Revise").clicked() {
                    if let (Some(vault), Some(number)) = (&self.vault, self.selected.clone()) {
                        match vault.revise(&number, "Started from GUI") {
                            Ok(revision) => {
                                self.message = format!("Started {} {}", number, revision.id)
                            }
                            Err(error) => self.message = format!("Could not revise: {error:#}"),
                        }
                        if let Some(path) = self.vault_path.clone() {
                            self.load_vault(path);
                        }
                    }
                }
                if ui.button("Release latest").clicked() {
                    if let (Some(vault), Some(number)) = (&self.vault, self.selected.clone()) {
                        let result = vault
                            .latest_revision(&number)
                            .and_then(|revision| vault.release(&number, &revision.id));
                        match result {
                            Ok(revision) => {
                                self.message = format!("Released {} {}", number, revision.id)
                            }
                            Err(error) => self.message = format!("Could not release: {error:#}"),
                        }
                        if let Some(path) = self.vault_path.clone() {
                            self.load_vault(path);
                        }
                    }
                }
                if ui.button("Check out selected…").clicked() {
                    if let (Some(vault), Some(part)) = (&self.vault, self.selected_part()) {
                        if let Some(workspace) = rfd::FileDialog::new().pick_folder() {
                            match checkout(vault, &part.number, workspace, "latest") {
                                Ok(_) => self.message = format!("Checked out {}", part.number),
                                Err(error) => self.message = format!("Checkout failed: {error:#}"),
                            }
                        }
                    }
                }
                if ui.button("Check in workspace…").clicked() {
                    if let (Some(vault), Some(workspace)) =
                        (&self.vault, rfd::FileDialog::new().pick_folder())
                    {
                        match checkin(vault, workspace) {
                            Ok(revisions) => {
                                self.message = format!("Checked in {} part(s)", revisions.len())
                            }
                            Err(error) => self.message = format!("Check-in failed: {error:#}"),
                        }
                    }
                }
                ui.separator();
                ui.label(
                    self.vault_path
                        .as_ref()
                        .map_or("No vault open".to_owned(), |path| {
                            path.display().to_string()
                        }),
                );
            });
        });
        egui::TopBottomPanel::bottom("status").show(context, |ui| {
            ui.label(&self.message);
        });
        let mut create_part = false;
        if self.new_part_open {
            egui::Window::new("Create part")
                .open(&mut self.new_part_open)
                .show(context, |ui| {
                    ui.label("Name");
                    ui.text_edit_singleline(&mut self.new_part_name);
                    ui.label("Workspace file stem (for example TEL-0001_tube)");
                    ui.text_edit_singleline(&mut self.new_part_stem);
                    ui.label("Description");
                    ui.text_edit_singleline(&mut self.new_part_description);
                    ui.checkbox(&mut self.new_part_assembly, "Assembly");
                    if ui
                        .button("Select CAD model and optional documents…")
                        .clicked()
                    {
                        if let Some(files) = rfd::FileDialog::new().pick_files() {
                            self.new_part_files = files;
                        }
                    }
                    ui.label(format!("{} file(s) selected", self.new_part_files.len()));
                    if ui.button("Create").clicked() {
                        create_part = true;
                    }
                });
        }
        if create_part {
            let result = self
                .vault
                .as_ref()
                .context("open a vault first")
                .and_then(|vault| {
                    vault.create_part(
                        &self.new_part_name,
                        if self.new_part_assembly {
                            PartKind::Assembly
                        } else {
                            PartKind::Part
                        },
                        &self.new_part_stem,
                        &self.new_part_description,
                        &self.new_part_files,
                    )
                });
            match result {
                Ok(part) => {
                    self.message = format!("Created {} {} at A.1", part.number, part.name);
                    self.new_part_open = false;
                    self.new_part_name.clear();
                    self.new_part_stem.clear();
                    self.new_part_description.clear();
                    self.new_part_files.clear();
                    if let Some(path) = self.vault_path.clone() {
                        self.load_vault(path);
                    }
                    self.selected = Some(part.number);
                }
                Err(error) => self.message = format!("Could not create part: {error:#}"),
            }
        }
        egui::SidePanel::left("parts")
            .resizable(true)
            .default_width(210.0)
            .show(context, |ui| {
                ui.heading("Parts");
                egui::ScrollArea::vertical().show(ui, |ui| {
                    for part in &self.parts {
                        let label = format!("{}  {}", part.number, part.name);
                        if ui
                            .selectable_label(self.selected.as_deref() == Some(&part.number), label)
                            .clicked()
                        {
                            self.selected = Some(part.number.clone());
                            self.image_path = None;
                            self.image = None;
                        }
                    }
                });
            });
        egui::CentralPanel::default().show(context, |ui| {
            let Some(part) = self.selected_part().cloned() else {
                ui.centered_and_justified(|ui| ui.label("Choose or open a part"));
                return;
            };
            ui.heading(format!("{} — {}", part.number, part.name));
            ui.horizontal(|ui| {
                for (title, tab) in [
                    ("Info", Tab::Info),
                    ("Files", Tab::Files),
                    ("History", Tab::History),
                    ("BOM", Tab::Bom),
                    ("Viewer", Tab::Viewer),
                ] {
                    if ui.selectable_label(self.tab == tab, title).clicked() {
                        self.tab = tab;
                    }
                }
            });
            ui.separator();
            let Some(revision) = self.latest(&part.number) else {
                ui.label("No revision metadata found");
                return;
            };
            match self.tab {
                Tab::Info => {
                    ui.label(format!("Type: {:?}", part.kind));
                    ui.label(format!("Description: {}", part.description));
                    ui.label(format!("File stem: {}", part.file_stem));
                    ui.label(format!("Latest: {} ({:?})", revision.id, revision.state));
                    ui.label(format!("Created: {}", revision.created));
                    ui.label(format!("Comment: {}", revision.comment));
                }
                Tab::Files => {
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        for file in &revision.files {
                            ui.horizontal(|ui| {
                                ui.label(&file.name);
                                ui.label(format!(
                                    "SHA-256 {}",
                                    &file.sha256[..file.sha256.len().min(12)]
                                ));
                            });
                        }
                    });
                }
                Tab::History => {
                    if let Some(vault) = &self.vault {
                        if let Ok(revisions) = vault.revisions(&part.number) {
                            for item in revisions.into_iter().rev() {
                                ui.label(format!(
                                    "{} — {:?} — {}",
                                    item.id, item.state, item.comment
                                ));
                            }
                        }
                    }
                }
                Tab::Bom => {
                    if revision.bom.is_empty() {
                        ui.label("No BOM entries");
                    }
                    for child in &revision.bom {
                        ui.label(format!("{}  × {}", child.number, child.qty));
                    }
                }
                Tab::Viewer => {
                    let has_mesh = self.vault.as_ref().is_some_and(|vault| {
                        vault
                            .revision_dir(&part.number, &revision.id)
                            .join("model.3mf")
                            .is_file()
                    });
                    ui.horizontal(|ui| {
                        if ui.selectable_label(!self.show_3d, "ISO PNG").clicked() {
                            self.show_3d = false;
                        }
                        if has_mesh
                            && ui
                                .selectable_label(self.show_3d, "Interactive 3D")
                                .clicked()
                        {
                            self.show_3d = true;
                        }
                    });
                    if has_mesh && self.show_3d {
                        if let Some(vault) = &self.vault {
                            let path = vault
                                .revision_dir(&part.number, &revision.id)
                                .join("model.3mf");
                            viewer::show(ui, &path, &mut self.viewer_angle, &mut self.viewer_zoom);
                        }
                    } else {
                        self.draw_preview(ui, context, &part.number, &revision);
                    }
                }
            }
        });
    }
}
