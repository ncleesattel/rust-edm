use std::path::PathBuf;

use anyhow::Context;
use eframe::egui;
use rust_edm::core::{
    Part, PartKind, Project, ProjectConfig, Revision,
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
    project_path: Option<PathBuf>,
    project: Option<Project>,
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
    new_project_open: bool,
    new_project_name: String,
    new_project_parent: Option<PathBuf>,
    new_project_folder: String,
    new_project_prefix: String,
    new_project_digits: usize,
    new_project_solidcraft: String,
}

impl EdmApp {
    pub fn new(_context: &eframe::CreationContext<'_>) -> Self {
        let mut app = Self {
            project_path: std::env::var_os("EDM_PROJECT").map(PathBuf::from),
            project: None,
            parts: Vec::new(),
            selected: None,
            tab: Tab::Info,
            message: "Create a new project or open an existing project folder to begin".to_owned(),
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
            new_project_open: false,
            new_project_name: String::new(),
            new_project_parent: None,
            new_project_folder: String::new(),
            new_project_prefix: ProjectConfig::default().number_prefix,
            new_project_digits: ProjectConfig::default().number_digits,
            new_project_solidcraft: ProjectConfig::default().solidcraft_cli,
        };
        if let Some(path) = app.project_path.clone() {
            app.load_project(path);
        }
        app
    }

    fn load_project(&mut self, path: PathBuf) {
        match Project::open(&path).and_then(|project| {
            let parts = project.list_parts()?;
            Ok((project, parts))
        }) {
            Ok((project, parts)) => {
                self.selected = parts.first().map(|part| part.number.clone());
                self.parts = parts;
                self.project = Some(project);
                self.project_path = Some(path.clone());
                self.message = format!("Opened {}", path.display());
                self.image_path = None;
                self.image = None;
            }
            Err(error) => self.message = format!("Could not open project: {error:#}"),
        }
    }

    fn new_project_target(&self) -> Option<PathBuf> {
        let folder = if self.new_project_folder.trim().is_empty() {
            folder_name_from(&self.new_project_name)
        } else {
            self.new_project_folder.trim().to_owned()
        };
        if folder.is_empty() || folder == "." || folder == ".." || folder.contains(['/', '\\']) {
            return None;
        }
        Some(self.new_project_parent.as_ref()?.join(folder))
    }

    fn create_project(&mut self) {
        let result = self
            .new_project_target()
            .context("choose a parent folder and a valid project folder name")
            .and_then(|target| {
                let config = ProjectConfig {
                    name: self.new_project_name.trim().to_owned(),
                    number_prefix: self.new_project_prefix.trim().to_owned(),
                    number_digits: self.new_project_digits,
                    solidcraft_cli: self.new_project_solidcraft.trim().to_owned(),
                };
                Project::initialize(&target, config)?;
                Ok(target)
            });
        match result {
            Ok(target) => {
                self.new_project_open = false;
                self.load_project(target.clone());
                self.message = format!("Created project {}", target.display());
            }
            Err(error) => self.message = format!("Could not create project: {error:#}"),
        }
    }

    fn selected_part(&self) -> Option<&Part> {
        let number = self.selected.as_deref()?;
        self.parts.iter().find(|part| part.number == number)
    }

    fn latest(&self, number: &str) -> Option<Revision> {
        self.project.as_ref()?.latest_revision(number).ok()
    }

    fn draw_preview(
        &mut self,
        ui: &mut egui::Ui,
        context: &egui::Context,
        number: &str,
        revision: &Revision,
    ) {
        let Some(project) = self.project.as_ref() else {
            return;
        };
        let dir = project.revision_dir(number, &revision.id);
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
                if ui.button("New project…").clicked() {
                    self.new_project_open = true;
                }
                if ui.button("Open project…").clicked() {
                    if let Some(path) = rfd::FileDialog::new().pick_folder() {
                        self.load_project(path);
                    }
                }
                if ui.button("Refresh").clicked() {
                    if let Some(path) = self.project_path.clone() {
                        self.load_project(path);
                    }
                }
                if ui.button("New part…").clicked() {
                    self.new_part_open = true;
                }
                if ui.button("Add files…").clicked() {
                    if let (Some(project), Some(number)) = (&self.project, self.selected.clone()) {
                        if let Some(files) = rfd::FileDialog::new().pick_files() {
                            match project.add_files(&number, &files) {
                                Ok(_) => self.message = format!("Added files to {number}"),
                                Err(error) => {
                                    self.message = format!("Could not add files: {error:#}")
                                }
                            }
                            if let Some(path) = self.project_path.clone() {
                                self.load_project(path);
                            }
                        }
                    }
                }
                if ui.button("Revise").clicked() {
                    if let (Some(project), Some(number)) = (&self.project, self.selected.clone()) {
                        match project.revise(&number, "Started from GUI") {
                            Ok(revision) => {
                                self.message = format!("Started {} {}", number, revision.id)
                            }
                            Err(error) => self.message = format!("Could not revise: {error:#}"),
                        }
                        if let Some(path) = self.project_path.clone() {
                            self.load_project(path);
                        }
                    }
                }
                if ui.button("Release latest").clicked() {
                    if let (Some(project), Some(number)) = (&self.project, self.selected.clone()) {
                        let result = project
                            .latest_revision(&number)
                            .and_then(|revision| project.release(&number, &revision.id));
                        match result {
                            Ok(revision) => {
                                self.message = format!("Released {} {}", number, revision.id)
                            }
                            Err(error) => self.message = format!("Could not release: {error:#}"),
                        }
                        if let Some(path) = self.project_path.clone() {
                            self.load_project(path);
                        }
                    }
                }
                if ui.button("Check out selected…").clicked() {
                    if let (Some(project), Some(part)) = (&self.project, self.selected_part()) {
                        if let Some(workspace) = rfd::FileDialog::new().pick_folder() {
                            match checkout(project, &part.number, workspace, "latest") {
                                Ok(_) => self.message = format!("Checked out {}", part.number),
                                Err(error) => self.message = format!("Checkout failed: {error:#}"),
                            }
                        }
                    }
                }
                if ui.button("Check in workspace…").clicked() {
                    if let (Some(project), Some(workspace)) =
                        (&self.project, rfd::FileDialog::new().pick_folder())
                    {
                        match checkin(project, workspace) {
                            Ok(revisions) => {
                                self.message = format!("Checked in {} part(s)", revisions.len())
                            }
                            Err(error) => self.message = format!("Check-in failed: {error:#}"),
                        }
                    }
                }
                ui.separator();
                ui.label(
                    self.project_path
                        .as_ref()
                        .map_or("No project open".to_owned(), |path| {
                            path.display().to_string()
                        }),
                );
            });
        });
        egui::TopBottomPanel::bottom("status").show(context, |ui| {
            ui.label(&self.message);
        });
        let mut create_project = false;
        if self.new_project_open {
            let target = self.new_project_target();
            let mut open = self.new_project_open;
            egui::Window::new("Create project")
                .open(&mut open)
                .collapsible(false)
                .show(context, |ui| {
                    egui::Grid::new("new-project")
                        .num_columns(2)
                        .spacing([12.0, 6.0])
                        .show(ui, |ui| {
                            ui.label("Project name");
                            ui.text_edit_singleline(&mut self.new_project_name);
                            ui.end_row();
                            ui.label("Location");
                            ui.horizontal(|ui| {
                                ui.label(
                                    self.new_project_parent
                                        .as_ref()
                                        .map_or("(not chosen)".to_owned(), |path| {
                                            path.display().to_string()
                                        }),
                                );
                                if ui.button("Browse…").clicked() {
                                    if let Some(path) = rfd::FileDialog::new().pick_folder() {
                                        self.new_project_parent = Some(path);
                                    }
                                }
                            });
                            ui.end_row();
                            ui.label("Folder name");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.new_project_folder)
                                    .hint_text(folder_name_from(&self.new_project_name)),
                            );
                            ui.end_row();
                            ui.label("Part number prefix");
                            ui.text_edit_singleline(&mut self.new_project_prefix);
                            ui.end_row();
                            ui.label("Number digits");
                            ui.add(egui::DragValue::new(&mut self.new_project_digits).range(1..=9));
                            ui.end_row();
                            ui.label("SolidCraft CLI");
                            ui.text_edit_singleline(&mut self.new_project_solidcraft);
                            ui.end_row();
                        });
                    ui.separator();
                    ui.label(format!(
                        "First part number: {}-{:0width$}",
                        self.new_project_prefix.trim(),
                        1,
                        width = self.new_project_digits
                    ));
                    ui.label(target.as_ref().map_or(
                        "Choose a location and a name to see the project folder".to_owned(),
                        |path| format!("Project folder: {}", path.display()),
                    ));
                    let ready = target.is_some() && !self.new_project_name.trim().is_empty();
                    if ui.add_enabled(ready, egui::Button::new("Create")).clicked() {
                        create_project = true;
                    }
                });
            self.new_project_open = open && self.new_project_open;
        }
        if create_project {
            self.create_project();
        }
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
                .project
                .as_ref()
                .context("open a project first")
                .and_then(|project| {
                    project.create_part(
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
                    if let Some(path) = self.project_path.clone() {
                        self.load_project(path);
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
            if self.project.is_none() {
                ui.vertical_centered(|ui| {
                    ui.add_space(ui.available_height() * 0.3);
                    ui.heading("No project open");
                    ui.add_space(8.0);
                    if ui.button("Create a new project…").clicked() {
                        self.new_project_open = true;
                    }
                    if ui.button("Open an existing project…").clicked() {
                        if let Some(path) = rfd::FileDialog::new().pick_folder() {
                            self.load_project(path);
                        }
                    }
                });
                return;
            }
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
                    if let Some(project) = &self.project {
                        if let Ok(revisions) = project.revisions(&part.number) {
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
                    let has_mesh = self.project.as_ref().is_some_and(|project| {
                        project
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
                        if let Some(project) = &self.project {
                            let path = project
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

fn folder_name_from(name: &str) -> String {
    let mut folder = String::new();
    for character in name.trim().chars() {
        if character.is_alphanumeric() || character == '-' || character == '_' {
            folder.push(character);
        } else if !folder.ends_with('_') && !folder.is_empty() {
            folder.push('_');
        }
    }
    folder.trim_end_matches('_').to_owned()
}

#[cfg(test)]
mod tests {
    use super::folder_name_from;

    #[test]
    fn derives_safe_project_folder_names() {
        assert_eq!(
            folder_name_from("  Telescope 200/1000 "),
            "Telescope_200_1000"
        );
        assert_eq!(folder_name_from("../.."), "");
        assert_eq!(folder_name_from("TEL-Main"), "TEL-Main");
    }
}
