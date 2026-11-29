use eframe::egui::{self, Align, Color32, FontId, ImageSource, Layout, Rect, Sense, Vec2};

/// Ribbon icons: Tabler Icons (MIT, see `assets/icons/LICENSE`), recoloured and built into the binary.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    ProjectNew,
    ProjectOpen,
    Refresh,
    Baseline,
    PartNew,
    AssemblyNew,
    ImportStep,
    AddFiles,
    Addendum,
    Manufacturing,
    Slicer,
    Revise,
    RollBack,
    Release,
    Workspace,
    CheckOut,
    CheckIn,
    AddToWorkspace,
    RemoveFromWorkspace,
    Delete,
    Status,
    OpenSolidCraft,
    OpenFolder,
    ViewIso,
    View3d,
    ResetView,
    ExportCsv,
    Part,
    Assembly,
    Locked,
    Released,
    ReleaseForm,
    Verify,
    Settings,
    ExternalProject,
    SwitchRelease,
    Build,
    Document,
    Move,
    Wipe,
}

impl Icon {
    pub fn source(self) -> ImageSource<'static> {
        match self {
            Icon::ProjectNew => egui::include_image!("../../assets/icons/project-new.svg"),
            Icon::ProjectOpen => egui::include_image!("../../assets/icons/project-open.svg"),
            Icon::Refresh => egui::include_image!("../../assets/icons/refresh.svg"),
            Icon::Baseline => egui::include_image!("../../assets/icons/baseline.svg"),
            Icon::PartNew => egui::include_image!("../../assets/icons/part-new.svg"),
            Icon::ImportStep => egui::include_image!("../../assets/icons/import-step.svg"),
            Icon::AssemblyNew => egui::include_image!("../../assets/icons/assembly-new.svg"),
            Icon::AddFiles => egui::include_image!("../../assets/icons/add-files.svg"),
            Icon::Addendum => egui::include_image!("../../assets/icons/addendum.svg"),
            Icon::Manufacturing => egui::include_image!("../../assets/icons/manufacturing.svg"),
            Icon::Slicer => egui::include_image!("../../assets/icons/slicer.svg"),
            Icon::Revise => egui::include_image!("../../assets/icons/revise.svg"),
            Icon::RollBack => egui::include_image!("../../assets/icons/roll-back.svg"),
            Icon::Release => egui::include_image!("../../assets/icons/release.svg"),
            Icon::Workspace => egui::include_image!("../../assets/icons/workspace.svg"),
            Icon::CheckOut => egui::include_image!("../../assets/icons/check-out.svg"),
            Icon::CheckIn => egui::include_image!("../../assets/icons/check-in.svg"),
            Icon::AddToWorkspace => egui::include_image!("../../assets/icons/add-to-workspace.svg"),
            Icon::RemoveFromWorkspace => {
                egui::include_image!("../../assets/icons/remove-from-workspace.svg")
            }
            Icon::Delete => egui::include_image!("../../assets/icons/delete.svg"),
            Icon::Status => egui::include_image!("../../assets/icons/status.svg"),
            Icon::OpenSolidCraft => egui::include_image!("../../assets/icons/open-solidcraft.svg"),
            Icon::OpenFolder => egui::include_image!("../../assets/icons/open-folder.svg"),
            Icon::ViewIso => egui::include_image!("../../assets/icons/view-iso.svg"),
            Icon::View3d => egui::include_image!("../../assets/icons/view-3d.svg"),
            Icon::ResetView => egui::include_image!("../../assets/icons/reset-view.svg"),
            Icon::ExportCsv => egui::include_image!("../../assets/icons/export-csv.svg"),
            Icon::Part => egui::include_image!("../../assets/icons/part.svg"),
            Icon::Assembly => egui::include_image!("../../assets/icons/assembly.svg"),
            Icon::Locked => egui::include_image!("../../assets/icons/locked.svg"),
            Icon::Released => egui::include_image!("../../assets/icons/released.svg"),
            Icon::ReleaseForm => egui::include_image!("../../assets/icons/release-form.svg"),
            Icon::Verify => egui::include_image!("../../assets/icons/verify.svg"),
            Icon::Settings => egui::include_image!("../../assets/icons/settings.svg"),
            Icon::ExternalProject => egui::include_image!("../../assets/icons/external-project.svg"),
            Icon::SwitchRelease => egui::include_image!("../../assets/icons/switch-release.svg"),
            Icon::Build => egui::include_image!("../../assets/icons/build.svg"),
            Icon::Document => egui::include_image!("../../assets/icons/document.svg"),
            Icon::Move => egui::include_image!("../../assets/icons/move.svg"),
            Icon::Wipe => egui::include_image!("../../assets/icons/wipe.svg"),
        }
    }

    pub fn image(self, size: f32) -> egui::Image<'static> {
        egui::Image::new(self.source()).fit_to_exact_size(Vec2::splat(size))
    }
}

const LARGE_BUTTON: Vec2 = Vec2::new(72.0, 68.0);
const LARGE_ICON: f32 = 32.0;

/// A large ribbon button: icon on top, caption below. Returns true when clicked.
pub fn large_button(
    ui: &mut egui::Ui,
    icon: Icon,
    label: &str,
    enabled: bool,
    tooltip: &str,
) -> bool {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(LARGE_BUTTON, sense);
    if ui.is_rect_visible(rect) {
        if enabled && (response.hovered() || response.has_focus()) {
            let visuals = ui.style().interact(&response);
            ui.painter().rect(
                rect,
                4.0,
                visuals.weak_bg_fill,
                visuals.bg_stroke,
                egui::StrokeKind::Inside,
            );
        }
        let icon_rect = Rect::from_center_size(
            egui::pos2(rect.center().x, rect.top() + 6.0 + LARGE_ICON / 2.0),
            Vec2::splat(LARGE_ICON),
        );
        let tint = if enabled {
            Color32::WHITE
        } else {
            Color32::from_white_alpha(70)
        };
        egui::Image::new(icon.source())
            .tint(tint)
            .paint_at(ui, icon_rect);
        let color = if enabled {
            ui.visuals().text_color()
        } else {
            ui.visuals().weak_text_color()
        };
        let mut job = egui::text::LayoutJob::simple(
            label.to_owned(),
            FontId::proportional(11.5),
            color,
            LARGE_BUTTON.x - 4.0,
        );
        job.halign = Align::Center;
        let galley = ui.fonts(|fonts| fonts.layout_job(job));
        ui.painter().galley(
            egui::pos2(rect.center().x, icon_rect.bottom() + 3.0),
            galley,
            color,
        );
    }
    let response = response.on_hover_text(tooltip);
    enabled && response.clicked()
}

/// A small ribbon button with a 16 px icon and text beside it.
pub fn small_button(
    ui: &mut egui::Ui,
    icon: Icon,
    label: &str,
    enabled: bool,
    tooltip: &str,
) -> bool {
    ui.add_enabled(
        enabled,
        egui::Button::image_and_text(icon.image(16.0), label),
    )
    .on_hover_text(tooltip)
    .on_disabled_hover_text(tooltip)
    .clicked()
}

/// A labelled group of ribbon buttons, followed by a vertical separator.
pub fn group(ui: &mut egui::Ui, title: &str, add_contents: impl FnOnce(&mut egui::Ui)) {
    ui.vertical(|ui| {
        let width = ui
            .horizontal(|ui| {
                ui.set_min_height(LARGE_BUTTON.y);
                add_contents(ui);
            })
            .response
            .rect
            .width();
        ui.allocate_ui_with_layout(
            Vec2::new(width, 14.0),
            Layout::top_down(Align::Center),
            |ui| {
                ui.label(egui::RichText::new(title).small().weak());
            },
        );
    });
    ui.separator();
}
