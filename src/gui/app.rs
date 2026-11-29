use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::mpsc,
};

use anyhow::{Context, Result};
use eframe::egui;
use rust_edm::core::{
    BomEntry, DocCategory, MfgRevision, OrderItem, ParentUpdate, Part, PartKind, Project,
    ProjectConfig, ProjectDocument, ReleaseItem, ReleaseOutcome, Revision, RevisionFile,
    RevisionState, DeleteTreePlan,
    addenda, assembly_mesh, build, docs, external, freecad,
    manufacturing as mfg, slicer,
    history::local_time,
    release::{self, SignatureCheck, VerifyReport},
    solidcraft::{detect_app, open_in_app, open_with_default, resolve_app},
    step_import::{ImportOptions, ImportReport, import_step, read_structure},
    stepfile::{StepStructure, step_schema},
    workspace::{
        add_to_workspace, baselines, checkin_report, checkout, default_view_dir, delete_part, delete_tree,
        is_workspace, new_assembly, open_read_only_view, read_manifest, release_configurations,
        remove_from_workspace, revision_letter, save_baseline, select_revision, slug, status,
        WipePreview, wipe_preview, wipe_workspace,
        ReleaseConfiguration,
    },
};

use super::{
    ribbon::{self, Icon},
    viewer,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Info,
    Files,
    History,
    Bom,
    WhereUsed,
    Viewer,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RibbonTab {
    /// Project, workspace, baselines and settings.
    Project,
    /// Engineering: parts, assemblies and their revisions.
    Design,
    /// Manufacturing & procuring.
    Make,
    /// Fixtures, protective plates and holding devices (`build/`, no release).
    Build,
    View,
}

/// Everything the ribbon, the part list menus and the panels can ask for.
#[derive(Clone, PartialEq, Eq)]
enum Action {
    NewProject,
    OpenProject,
    Refresh,
    SaveBaseline,
    NewPart,
    NewAssembly,
    ImportStep,
    AddFiles,
    /// Add files to the shown released revision, marked "added after release".
    AddAddendum,
    /// Move the selected part into the Build area (asks first).
    MoveToBuild,
    /// Start manufacturing data (or its next revision) on a released engineering revision.
    MfgNew,
    MfgAddFiles,
    MfgRemoveFile(String),
    /// Show the order items of the selected part (Manufacturing tab).
    MfgOrderItems,
    MfgSaveOrders(Vec<OrderItem>),
    /// Check the manufacturing data out to its work folder and open the 3MF in PrusaSlicer.
    MfgOpenSlicer,
    MfgCheckIn,
    MfgOpenWorkFolder,
    MfgRelease,
    MfgVerify,
    MfgReleaseForm,
    /// Add files to the shown released manufacturing revision.
    MfgAddAddendum,
    Revise,
    /// Bring back an older revision as a new one; `Some` preselects that revision.
    RollBack(Option<String>),
    Release,
    UpdateParts,
    ChooseWorkspace,
    CheckOut,
    AddToWorkspace,
    CheckIn,
    /// Empty the workspace (asks first, listing what would be deleted).
    WipeWorkspace,
    RemoveFromWorkspace,
    Delete,
    Status,
    OpenInSolidCraft,
    OpenWorkspaceFolder,
    OpenFile(PathBuf),
    ShowIso,
    Show3d,
    ResetView,
    ExportBomCsv,
    ReleaseForm,
    Verify,
    ProjectSettings,
    /// Use a released part or assembly of another project.
    UseFromProject,
    /// Choose another release of a part from another project.
    SwitchRelease,
    /// Let copies from other projects follow the release states there.
    SyncExternal,
    /// Add files to the chosen document category (existing names are offered for replacing).
    AddDocuments,
    ReplaceDocument(DocCategory, String),
    DeleteDocument(DocCategory, String),
    OpenDocsFolder,
    /// Build area: create, import, change and remove items (no release).
    BuildNewPart,
    BuildImportStep,
    BuildAddFiles,
    BuildRemoveFile(String),
    BuildDelete,
    BuildOpenInSolidCraft,
    BuildPreviews,
    BuildOpenFolder,
}

#[derive(Clone)]
struct PartRow {
    part: Part,
    /// The newest revision; the part actions (revise, release) work on it.
    latest: Option<Revision>,
    /// The revision the chosen configuration uses (latest, latest released or a baseline); the
    /// structure, BOM, details and viewer show this one. `None` when the configuration has none.
    shown: Option<Revision>,
    lock: Option<PathBuf>,
    /// Parts list of the shown revision.
    bom: Vec<BomEntry>,
    /// The latest manufacturing revision, if any.
    mfg: Option<MfgRevision>,
    /// The work folder that has the manufacturing data checked out for PrusaSlicer.
    mfg_lock: Option<PathBuf>,
}

/// One entry of the product structure shown in the part list.
#[derive(Debug, PartialEq, Eq)]
struct TreeNode {
    number: String,
    /// Quantity in the parent assembly; `None` at the top level.
    qty: Option<u32>,
    children: Vec<TreeNode>,
}

/// One row of the indented (multi-level) parts list.
#[derive(Debug, Clone, PartialEq, Eq)]
struct BomLine {
    /// 0 for the assembly itself, 1 for its direct children, and so on.
    level: usize,
    number: String,
    name: String,
    /// "Part", "Assembly", or empty when the part is not in the project.
    kind: &'static str,
    revision: String,
    state: String,
    /// Quantity in the parent assembly.
    qty: u32,
    /// Quantity in the whole top assembly: the quantities on the way down multiplied.
    total: u32,
}

/// What the part list rows need to draw themselves.
struct PartListView<'a> {
    rows: BTreeMap<&'a str, &'a PartRow>,
    selected: Option<&'a str>,
    workspace_parts: &'a BTreeSet<String>,
    /// Rows of the Build area: Build actions in the menu, no release or workspace actions.
    build: bool,
}

/// Which ribbon actions apply to the current selection.
#[derive(Default)]
struct Enabled {
    project: bool,
    part: bool,
    in_work: bool,
    revisable: bool,
    /// The selected part has older revisions and is not checked out.
    rollable: bool,
    workspace: bool,
    checked_out_here: bool,
    locked: bool,
    in_workspace: bool,
    /// The selected part has a parts list.
    bom: bool,
    /// The revision shown for the selected part is released.
    released: bool,
    /// The selected part comes from another project.
    external: bool,
    /// Files can be added after the release of the shown revision (released or obsolete, own part).
    addendum: bool,
    /// Manufacturing data can be started or revised (own part, not checked out, none in work).
    mfg_new: bool,
    /// The latest manufacturing revision is in work and not checked out.
    mfg_in_work: bool,
    /// The manufacturing data can go to PrusaSlicer (own part).
    mfg_slicer: bool,
    /// The manufacturing data is checked out to a work folder.
    mfg_checked_out: bool,
    /// The shown manufacturing revision is released.
    mfg_released: bool,
}

/// Starts manufacturing data, or its next revision, on a released engineering revision.
struct MfgNewDialog {
    number: String,
    /// Released engineering revisions, oldest first.
    releases: Vec<String>,
    engineering: String,
    comment: String,
    /// A manufacturing revision exists already: this starts the next one.
    revise: bool,
    error: Option<String>,
}

/// Adds files to a released revision without revising it (see `core::addenda`).
struct AddendumDialog {
    number: String,
    revision: String,
    /// `revision` is a manufacturing revision.
    mfg: bool,
    files: Vec<PathBuf>,
    note: String,
    error: Option<String>,
}

/// Adds project documents, or replaces one (`replace`): the files, a note, and which of them
/// replace a document of the same name.
struct DocumentDialog {
    category: DocCategory,
    files: Vec<PathBuf>,
    /// Replace this document with the (single) file, whatever its name.
    replace: Option<String>,
    note: String,
    error: Option<String>,
}

/// Confirms moving a part into the Build area.
struct MoveToBuildDialog {
    number: String,
    title: String,
    /// The part's old category tag (e.g. `tool`), shown as a hint.
    category: String,
    blockers: Vec<String>,
}

/// A part of another project offered by the "Use from project" window.
struct UseFromRow {
    number: String,
    name: String,
    kind: PartKind,
    /// Its released revisions, oldest first.
    releases: Vec<String>,
    /// Already used in this project (copied before).
    used: bool,
}

/// Picks a released part or assembly of another project to use in this one.
struct UseFromDialog {
    source: Option<PathBuf>,
    source_name: String,
    rows: Vec<UseFromRow>,
    filter: String,
    chosen: Option<String>,
    revision: String,
    /// Other known projects, offered in the project list.
    known: Vec<(PathBuf, String)>,
    error: Option<String>,
}

impl UseFromDialog {
    fn load(&mut self, source: PathBuf, here: &Project) {
        self.chosen = None;
        self.revision.clear();
        self.rows.clear();
        self.error = None;
        let loaded = (|| -> Result<(String, Vec<UseFromRow>)> {
            let other = Project::open(&source)?;
            let same = other.root().canonicalize()? == here.root().canonicalize()?;
            anyhow::ensure!(!same, "that is the project that is open; choose another one");
            let mut rows = Vec::new();
            for part in other.list_parts()? {
                if part.is_external() {
                    // Use it from the project it comes from.
                    continue;
                }
                let releases: Vec<String> = external::released_revisions(&other, &part.number)?
                    .into_iter()
                    .map(|revision| revision.id)
                    .collect();
                if releases.is_empty() {
                    continue;
                }
                rows.push(UseFromRow {
                    used: here.is_external(&part.number),
                    number: part.number,
                    name: part.name,
                    kind: part.kind,
                    releases,
                });
            }
            // Assemblies first: they are what is usually brought in.
            rows.sort_by(|a, b| (a.kind != PartKind::Assembly, &a.number).cmp(&(b.kind != PartKind::Assembly, &b.number)));
            Ok((other.config.name.clone(), rows))
        })();
        match loaded {
            Ok((name, rows)) => {
                self.source_name = name;
                self.rows = rows;
                self.source = Some(source);
            }
            Err(error) => {
                self.source = None;
                self.source_name.clear();
                self.error = Some(format!("{error:#}"));
            }
        }
    }
}

/// Chooses which release of a part from another project is used here.
struct SwitchReleaseDialog {
    number: String,
    title: String,
    source_name: String,
    releases: Vec<external::ExternalRelease>,
    chosen: String,
    error: Option<String>,
}

/// Project settings: the recorded user name, the signing key and the programs to start.
struct SettingsDialog {
    user: String,
    gpg_key: String,
    /// SolidCraft desktop application command line; found through its desktop entry when empty.
    solidcraft_app: String,
    /// What the desktop entry gives.
    solidcraft_found: Option<String>,
    /// SolidCraft command line tool (previews, assemblies).
    solidcraft_cli: String,
    /// PrusaSlicer command line; found automatically when empty.
    prusaslicer: String,
    /// What automatic detection finds.
    prusaslicer_found: Option<String>,
    /// FreeCAD makes `model.3mf` when SolidCraft's export fails; its command line tool.
    freecad_fallback: bool,
    freecad_cli: String,
    /// Parts the STEP import makes at the same time; 0 is automatic.
    import_jobs: usize,
    /// `(fingerprint, user id)` of the secret keys gpg knows, or why they couldn't be listed.
    keys: Result<Vec<(String, String)>, String>,
    error: Option<String>,
}

/// Messages from the thread that runs a STEP import.
enum ImportMessage {
    Progress(usize, usize, String),
    Done(Result<ImportReport, String>),
}

/// The STEP import window: the structure found in the file, then the progress of the import.
struct StepImportDialog {
    path: PathBuf,
    /// Import into the Build area instead of the project's parts.
    build: bool,
    merge_identical: bool,
    split_bodies: bool,
    structure: Result<StepStructure, String>,
    /// Import only this node of `structure` and what is below it; `None` imports the whole file.
    root: Option<usize>,
    running: Option<mpsc::Receiver<ImportMessage>>,
    progress: (usize, usize, String),
    error: Option<String>,
}

impl StepImportDialog {
    fn new(path: PathBuf, build: bool) -> Self {
        let mut dialog = Self {
            path,
            build,
            merge_identical: true,
            split_bodies: true,
            structure: Err(String::new()),
            root: None,
            running: None,
            progress: (0, 0, String::new()),
            error: None,
        };
        dialog.read();
        dialog
    }

    fn read(&mut self) {
        let options = ImportOptions {
            merge_identical: self.merge_identical,
            split_bodies: self.split_bodies,
            root: None,
        };
        // Node indices change with merging, so a chosen sub-assembly is chosen again by name.
        let chosen = match (&self.structure, self.root) {
            (Ok(structure), Some(root)) => structure.nodes.get(root).map(|node| node.name.clone()),
            _ => None,
        };
        self.structure = read_structure(&self.path, &options).map_err(|error| format!("{error:#}"));
        self.root = match (&self.structure, chosen) {
            (Ok(structure), Some(name)) => structure.find(&name),
            _ => None,
        };
    }
}

/// Confirmation for deleting a part from the project or removing it from the workspace.
struct RemovalDialog {
    number: String,
    title: String,
    delete: bool,
    discard: bool,
    blockers: Vec<String>,
    notes: Vec<String>,
    error: Option<String>,
    /// For an assembly: what deleting it with its contents would do.
    contents: Option<Result<DeleteTreePlan, String>>,
    with_contents: bool,
}

/// Shows what deleting an assembly with its contents deletes and keeps.
fn delete_tree_preview(ui: &mut egui::Ui, plan: &Result<DeleteTreePlan, String>) {
    match plan {
        Ok(plan) => {
            ui.label(format!("Deleted: {}", plan.delete.join(", ")));
            for (number, reason) in &plan.kept {
                ui.label(egui::RichText::new(format!("Kept {number}: {reason}")).small());
            }
        }
        Err(error) => {
            ui.label(egui::RichText::new(error).color(egui::Color32::from_rgb(198, 40, 40)));
        }
    }
}

/// The result message of deleting an assembly with its contents.
fn delete_tree_message(deleted: &[(String, PathBuf)], kept: &[(String, String)], folder: &str) -> String {
    let numbers: Vec<&str> = deleted.iter().map(|(number, _)| number.as_str()).collect();
    let mut message = format!("Deleted {} (moved to {folder})", numbers.join(", "));
    if !kept.is_empty() {
        let kept: Vec<String> = kept.iter().map(|(number, reason)| format!("{number} ({reason})")).collect();
        message.push_str(&format!("; kept {}", kept.join(", ")));
    }
    message
}

/// Asks whether to release an assembly together with its unreleased parts and sub-assemblies.
struct ReleaseDialog {
    number: String,
    revision: String,
    title: String,
    /// Unreleased revisions below the assembly, children first.
    items: Vec<ReleaseItem>,
    error: Option<String>,
}

/// Brings back an older revision (e.g. C.1) as a new revision (e.g. F.1), optionally released.
struct RollBackDialog {
    number: String,
    title: String,
    /// Older revisions that can be brought back: (id, state, comment), newest first.
    revisions: Vec<(String, RevisionState, String)>,
    latest: String,
    /// The id the new revision will get.
    target: String,
    source: String,
    comment: String,
    release: bool,
    error: Option<String>,
}

pub struct EdmApp {
    project_path: Option<PathBuf>,
    project: Option<Project>,
    parts: Vec<PartRow>,
    selected: Option<String>,
    tab: Tab,
    ribbon_tab: RibbonTab,
    message: String,
    workspace: Option<PathBuf>,
    /// Part numbers recorded in the current workspace.
    workspace_parts: BTreeSet<String>,
    /// Show the part list in number order instead of as a product structure.
    flat_list: bool,
    /// The same for the Build list.
    build_flat_list: bool,
    configuration: String,
    /// The configuration `parts` was read with; a different `configuration` triggers a reload.
    shown_configuration: String,
    baselines: Vec<String>,
    /// Released revisions of the top-level assemblies, usable as `release:` configurations.
    releases: Vec<ReleaseConfiguration>,
    image_path: Option<PathBuf>,
    image: Option<egui::TextureHandle>,
    viewer_angle: f32,
    viewer_tilt: f32,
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
    new_project_app: String,
    new_assembly_open: bool,
    new_assembly_name: String,
    new_assembly_description: String,
    new_assembly_parts: BTreeMap<String, u32>,
    new_assembly_launch: bool,
    baseline_name: Option<String>,
    open_choice: Option<String>,
    removal: Option<RemovalDialog>,
    release: Option<ReleaseDialog>,
    roll_back: Option<RollBackDialog>,
    addendum: Option<AddendumDialog>,
    mfg_new: Option<MfgNewDialog>,
    /// The manufacturing revision chosen on the Manufacturing tab: `(part number, id)`.
    mfg_view: Option<(String, String)>,
    /// Order items being edited: `(part number, manufacturing revision, items)`.
    order_edit: Option<(String, String, Vec<OrderItem>)>,
    use_from: Option<UseFromDialog>,
    switch_release: Option<SwitchReleaseDialog>,
    /// Where-used report of a part, kept until the next reload.
    where_used: Option<(String, Result<Vec<external::WhereUsedLine>, String>)>,
    step_import: Option<StepImportDialog>,
    status_rows: Option<Vec<(String, bool)>>,
    settings: Option<SettingsDialog>,
    verify_report: Option<VerifyReport>,
    /// The document category shown on the Project tab, its documents and the chosen one.
    doc_category: DocCategory,
    docs: Vec<ProjectDocument>,
    doc_counts: BTreeMap<DocCategory, usize>,
    doc_selected: Option<String>,
    doc_dialog: Option<DocumentDialog>,
    /// Asks before deleting a document.
    doc_delete: Option<(DocCategory, String)>,
    /// The area the panels show: the last ribbon tab other than View.
    area: RibbonTab,
    /// The Build area (`build/`), once it exists, its items and the chosen one.
    build: Option<Project>,
    build_rows: Vec<PartRow>,
    build_selected: Option<String>,
    build_tab: Tab,
    /// Asks before deleting a Build item.
    build_delete: Option<String>,
    /// For a Build assembly: "also delete its contents" and what that would do.
    build_delete_contents: Option<(bool, Result<DeleteTreePlan, String>)>,
    /// The New part dialog creates a Build item.
    new_part_build: bool,
    move_to_build: Option<MoveToBuildDialog>,
    /// The Wipe workspace confirmation: the workspace and what would be deleted.
    wipe: Option<(PathBuf, WipePreview)>,
}

impl EdmApp {
    pub fn new(context: &eframe::CreationContext<'_>) -> Self {
        egui_extras::install_image_loaders(&context.egui_ctx);
        let mut app = Self {
            project_path: std::env::var_os("EDM_PROJECT").map(PathBuf::from),
            project: None,
            parts: Vec::new(),
            selected: None,
            tab: Tab::Info,
            ribbon_tab: RibbonTab::Project,
            message: "Create a new project or open an existing project folder to begin".to_owned(),
            workspace: None,
            workspace_parts: BTreeSet::new(),
            flat_list: false,
            build_flat_list: false,
            configuration: "latest".to_owned(),
            shown_configuration: "latest".to_owned(),
            baselines: Vec::new(),
            releases: Vec::new(),
            image_path: None,
            image: None,
            viewer_angle: viewer::DEFAULT_ANGLE,
            viewer_tilt: viewer::DEFAULT_TILT,
            viewer_zoom: viewer::DEFAULT_ZOOM,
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
            new_project_app: detect_app().unwrap_or_default(),
            new_assembly_open: false,
            new_assembly_name: String::new(),
            new_assembly_description: String::new(),
            new_assembly_parts: BTreeMap::new(),
            new_assembly_launch: true,
            baseline_name: None,
            open_choice: None,
            removal: None,
            release: None,
            roll_back: None,
            addendum: None,
            mfg_new: None,
            mfg_view: None,
            order_edit: None,
            use_from: None,
            switch_release: None,
            where_used: None,
            step_import: None,
            status_rows: None,
            settings: None,
            verify_report: None,
            doc_category: DocCategory::Specification,
            docs: Vec::new(),
            doc_counts: BTreeMap::new(),
            doc_selected: None,
            doc_dialog: None,
            doc_delete: None,
            area: RibbonTab::Project,
            build: None,
            build_rows: Vec::new(),
            build_selected: None,
            build_tab: Tab::Info,
            build_delete: None,
            build_delete_contents: None,
            new_part_build: false,
            move_to_build: None,
            wipe: None,
        };
        if let Some(path) = app.project_path.clone() {
            app.load_project(path);
        }
        app
    }

    fn load_project(&mut self, path: PathBuf) {
        let switching = self.project_path.as_ref() != Some(&path) || self.project.is_none();
        match Project::open(&path) {
            Ok(project) => {
                self.project = Some(project);
                self.project_path = Some(path.clone());
                if switching {
                    self.selected = None;
                    self.workspace = None;
                    self.configuration = "latest".to_owned();
                    self.message = format!("Opened {}", path.display());
                    external::remember_project(&path);
                    if let Some(note) = self.sync_external() {
                        self.message = format!("{}. {note}", self.message);
                    }
                }
                self.reload();
                if self.workspace.is_none() {
                    if let Some(project) = &self.project {
                        self.workspace = project
                            .locked_workspaces()
                            .ok()
                            .and_then(|workspaces| workspaces.into_iter().next())
                            .or_else(|| remembered_workspace(project.root()));
                    }
                }
                self.reload_workspace_parts();
            }
            Err(error) => self.message = format!("Could not open project: {error:#}"),
        }
    }

    /// Re-reads parts, revisions, locks and baselines from the project folder.
    fn reload(&mut self) {
        self.image_path = None;
        self.image = None;
        self.where_used = None;
        self.shown_configuration = self.configuration.clone();
        let Some(project) = &self.project else {
            return;
        };
        let configuration = self.configuration.as_str();
        let rows = project.list_parts().map(|parts| {
            parts
                .into_iter()
                .map(|part| {
                    let latest = project.latest_revision(&part.number).ok();
                    let shown = select_revision(project, &part.number, configuration).ok();
                    let bom = shown
                        .as_ref()
                        .and_then(|revision| project.effective_bom(&part.number, revision).ok())
                        .unwrap_or_default();
                    PartRow {
                        lock: project.lock_owner(&part.number).ok().flatten(),
                        mfg: mfg::latest_mfg(project, &part.number).ok().flatten(),
                        mfg_lock: mfg::mfg_lock_owner(project, &part.number),
                        latest,
                        shown,
                        bom,
                        part,
                    }
                })
                .collect::<Vec<_>>()
        });
        match rows {
            Ok(rows) => self.parts = rows,
            Err(error) => self.message = format!("Could not read parts: {error:#}"),
        }
        self.baselines = baselines(project).unwrap_or_default();
        self.releases = release_configurations(project).unwrap_or_default();
        self.reload_workspace_parts();
        self.reload_docs();
        self.reload_build();
        if !self
            .selected
            .as_ref()
            .is_some_and(|number| self.parts.iter().any(|row| &row.part.number == number))
        {
            self.selected = self.parts.first().map(|row| row.part.number.clone());
        }
    }

    /// Re-reads the Build area (it is only opened here, never created).
    fn reload_build(&mut self) {
        self.build = None;
        self.build_rows.clear();
        let Some(project) = &self.project else {
            return;
        };
        match build::existing_build(project) {
            None => {}
            Some(Ok(area)) => self.set_build(area),
            Some(Err(error)) => self.message = format!("Could not open the Build area: {error:#}"),
        }
    }

    fn set_build(&mut self, area: Project) {
        self.build_rows = area
            .list_parts()
            .unwrap_or_default()
            .into_iter()
            .map(|part| {
                let latest = area.latest_revision(&part.number).ok();
                PartRow {
                    lock: None,
                    mfg: None,
                    mfg_lock: None,
                    shown: latest.clone(),
                    bom: latest.as_ref().map(|revision| revision.bom.clone()).unwrap_or_default(),
                    latest,
                    part,
                }
            })
            .collect();
        self.build = Some(area);
        if !self
            .build_selected
            .as_ref()
            .is_some_and(|number| self.build_rows.iter().any(|row| &row.part.number == number))
        {
            self.build_selected = self.build_rows.first().map(|row| row.part.number.clone());
        }
    }

    /// The Build area, created the first time it is needed.
    fn build_area(&mut self) -> Result<Project> {
        if let Some(area) = &self.build {
            return Ok(area.clone());
        }
        let project = self.project.as_ref().context("open a project first")?;
        let area = build::build_project(project)?;
        self.set_build(area.clone());
        Ok(area)
    }

    fn build_row(&self) -> Option<&PartRow> {
        let number = self.build_selected.as_deref()?;
        self.build_rows.iter().find(|row| row.part.number == number)
    }

    /// The tab whose panels are shown: View keeps those of the area before it.
    fn shown_area(&self) -> RibbonTab {
        if self.ribbon_tab == RibbonTab::View { self.area } else { self.ribbon_tab }
    }

    /// Re-reads the project documents (all category counts, the documents of the shown one).
    fn reload_docs(&mut self) {
        self.docs.clear();
        self.doc_counts.clear();
        let Some(project) = &self.project else {
            return;
        };
        for category in DocCategory::ALL {
            match docs::documents(project, category) {
                Ok(documents) => {
                    self.doc_counts.insert(category, documents.len());
                    if category == self.doc_category {
                        self.docs = documents;
                    }
                }
                Err(error) => self.message = format!("Could not read the {}: {error:#}", category.title()),
            }
        }
        if !self
            .doc_selected
            .as_ref()
            .is_some_and(|name| self.docs.iter().any(|document| &document.name == name))
        {
            self.doc_selected = None;
        }
    }

    fn reload_workspace_parts(&mut self) {
        self.workspace_parts = self
            .workspace
            .as_ref()
            .filter(|workspace| is_workspace(workspace))
            .and_then(|workspace| read_manifest(workspace).ok())
            .map(|manifest| manifest.entries.into_iter().map(|entry| entry.number).collect())
            .unwrap_or_default();
    }

    /// Prepares the confirmation for deleting (`delete`) or removing the part from the workspace.
    fn ask_removal(&mut self, number: &str, delete: bool) {
        let (Some(project), Some(row)) = (
            &self.project,
            self.parts.iter().find(|row| row.part.number == number),
        ) else {
            return;
        };
        let kind = match row.part.kind {
            PartKind::Part => "part",
            PartKind::Assembly => "assembly",
        };
        let mut blockers = Vec::new();
        let mut notes = Vec::new();
        let in_workspace = self.workspace_parts.contains(number);
        if delete {
            match project.delete_blockers(number) {
                Ok(found) => blockers = found,
                Err(error) => blockers.push(format!("the project could not be checked: {error:#}")),
            }
            let revisions = project.revisions(number).unwrap_or_default();
            notes.push(format!(
                "All {} revision(s) are moved to {}; move the folder back to parts/ to restore it. Its number is not reused.",
                revisions.len(),
                project.root().join("deleted").display()
            ));
            let released: Vec<&str> = revisions
                .iter()
                .filter(|revision| revision.state == RevisionState::Released)
                .map(|revision| revision.id.as_str())
                .collect();
            if !released.is_empty() {
                notes.push(format!("Warning: released revision(s) {} are deleted too.", released.join(", ")));
            }
            if let Some(lock) = row.lock.as_ref().filter(|lock| Some(*lock) != self.workspace.as_ref()) {
                notes.push(format!("It is checked out to {}; its copy there is removed too.", lock.display()));
            }
            if in_workspace {
                notes.push("Its files in the current workspace are removed too.".to_owned());
            }
        } else {
            notes.push(format!(
                "Its files are removed from {} and its lock is released. The {kind} stays in the project, and parts it uses stay in the workspace.",
                self.workspace.as_ref().map_or("the workspace".to_owned(), |path| path.display().to_string())
            ));
        }
        let contents = (delete && blockers.is_empty() && row.part.kind == PartKind::Assembly)
            .then(|| project.delete_tree_plan(number).map_err(|error| format!("{error:#}")));
        self.removal = Some(RemovalDialog {
            number: number.to_owned(),
            title: format!("{number} {} ({kind})", row.part.name),
            delete,
            discard: false,
            blockers,
            notes,
            error: None,
            contents,
            with_contents: false,
        });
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
                    solidcraft_app: self.new_project_app.trim().to_owned(),
                    ..ProjectConfig::default()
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

    /// Asks for a file name and saves the indented parts list of the selected part as CSV.
    fn export_bom_csv(&mut self) {
        let Some(top) = self.selected_row() else {
            return;
        };
        let lines = bom_lines(top, &self.parts);
        let number = top.part.number.clone();
        let revision = top.shown.as_ref().map_or(String::new(), |r| format!("_{}", r.id));
        let file_name = format!("{}{revision}_bom.csv", top.part.file_stem);
        let Some(path) = rfd::FileDialog::new()
            .set_title(format!("Export the BOM of {number} as CSV"))
            .set_file_name(&file_name)
            .add_filter("CSV", &["csv"])
            .save_file()
        else {
            return;
        };
        self.message = match std::fs::write(&path, bom_csv(&lines)) {
            Ok(()) => format!(
                "Exported the BOM of {number} ({} line(s)) to {}",
                lines.len().saturating_sub(1),
                path.display()
            ),
            Err(error) => format!("Could not write {}: {error}", path.display()),
        };
    }

    /// The project, part and id of the manufacturing revision shown on the Manufacturing tab
    /// (the one chosen there, else the latest).
    fn shown_mfg(&self) -> Option<(Project, String, String)> {
        let project = self.project.clone()?;
        let row = self.selected_row()?;
        let id = self
            .mfg_view
            .as_ref()
            .filter(|(number, _)| number == &row.part.number)
            .map(|(_, id)| id.clone())
            .or_else(|| row.mfg.as_ref().map(|revision| revision.id.clone()))?;
        Some((project, row.part.number.clone(), id))
    }


    fn selected_row(&self) -> Option<&PartRow> {
        let number = self.selected.as_deref()?;
        self.parts.iter().find(|row| row.part.number == number)
    }

    fn enabled(&self) -> Enabled {
        let mut enabled = Enabled {
            project: self.project.is_some(),
            workspace: self.project.is_some() && self.workspace.is_some(),
            ..Enabled::default()
        };
        if let Some(row) = self.selected_row() {
            enabled.part = true;
            enabled.locked = row.lock.is_some();
            enabled.checked_out_here = row.lock.is_some() && row.lock == self.workspace;
            enabled.in_workspace =
                self.workspace.is_some() && self.workspace_parts.contains(&row.part.number);
            enabled.bom = !row.bom.is_empty();
            enabled.released = row
                .shown
                .as_ref()
                .is_some_and(|revision| revision.state == RevisionState::Released);
            enabled.external = row.part.is_external();
            enabled.addendum = !enabled.external
                && row
                    .shown
                    .as_ref()
                    .is_some_and(|revision| revision.state != RevisionState::InWork);
            if !enabled.external {
                let in_work = row.mfg.as_ref().is_some_and(|revision| revision.state == RevisionState::InWork);
                enabled.mfg_checked_out = row.mfg_lock.is_some();
                enabled.mfg_new = row.mfg_lock.is_none() && !in_work && row.latest.is_some();
                enabled.mfg_in_work = row.mfg_lock.is_none() && in_work;
                enabled.mfg_slicer = row.latest.is_some();
                let viewed = self
                    .mfg_view
                    .as_ref()
                    .filter(|(number, _)| number == &row.part.number)
                    .map(|(_, id)| id.as_str());
                enabled.mfg_released = match (viewed, &row.mfg) {
                    (Some(id), Some(latest)) if id != latest.id => true,
                    (_, Some(latest)) => latest.state != RevisionState::InWork,
                    _ => false,
                };
            }
            if let Some(latest) = row.latest.as_ref().filter(|_| !enabled.external) {
                enabled.in_work = latest.state == RevisionState::InWork && row.lock.is_none();
                enabled.revisable = latest.state != RevisionState::InWork && row.lock.is_none();
                enabled.rollable = latest.id != "A.1" && row.lock.is_none();
            }
        }
        enabled
    }

    /// Uses the current workspace, or asks for a folder and makes it the current workspace.
    fn workspace_or_pick(&mut self) -> Option<PathBuf> {
        if self.workspace.is_none() {
            self.choose_workspace();
        }
        self.workspace.clone()
    }

    fn choose_workspace(&mut self) {
        let Some(folder) = rfd::FileDialog::new()
            .set_title("Choose a workspace folder (new, empty or an existing workspace)")
            .pick_folder()
        else {
            return;
        };
        let folder = folder.canonicalize().unwrap_or(folder);
        if is_workspace(&folder) {
            let belongs = read_manifest(&folder).ok().is_some_and(|manifest| {
                self.project
                    .as_ref()
                    .and_then(|project| project.root().canonicalize().ok())
                    .is_some_and(|root| manifest.project == root.to_string_lossy())
            });
            if !belongs {
                self.message = format!(
                    "{} is a workspace of a different project",
                    folder.display()
                );
                return;
            }
        }
        if let Some(project) = &self.project {
            remember_workspace(project.root(), &folder);
        }
        self.message = format!("Workspace: {}", folder.display());
        self.workspace = Some(folder);
        self.reload_workspace_parts();
    }

    /// Switches the shown area (Design/Make or Build) to its Viewer tab.
    fn show_viewer(&mut self) {
        if self.shown_area() == RibbonTab::Build {
            self.build_tab = Tab::Viewer;
        } else {
            self.tab = Tab::Viewer;
        }
    }

    fn launch(&mut self, path: &Path) {
        let result = self
            .project
            .as_ref()
            .context("open a project first")
            .and_then(|project| resolve_app(&project.config.solidcraft_app))
            .and_then(|app| open_in_app(&app, path));
        self.message = match result {
            Ok(()) => format!("Opened {} in SolidCraft", path.display()),
            Err(error) => format!("Could not start SolidCraft: {error:#}"),
        };
    }

    /// Opens the editable workspace copy when there is one, otherwise asks what to do.
    fn open_part(&mut self, number: &str) {
        let found = (|| -> Result<Option<PathBuf>> {
            let project = self.project.as_ref().context("open a project first")?;
            if let Some(workspace) = project.lock_owner(number)? {
                return Ok(read_manifest(&workspace)?.model_path(&workspace, number));
            }
            if let Some(workspace) = self.workspace.as_ref().filter(|ws| is_workspace(ws)) {
                return Ok(read_manifest(workspace)?.model_path(workspace, number));
            }
            Ok(None)
        })();
        match found {
            Ok(Some(path)) if path.is_file() => self.launch(&path),
            Ok(_) => self.open_choice = Some(number.to_owned()),
            Err(error) => self.message = format!("Could not open {number}: {error:#}"),
        }
    }

    fn open_read_only(&mut self, number: &str) {
        let view = self.project.as_ref().context("open a project first").and_then(|project| {
            open_read_only_view(
                project,
                number,
                &self.configuration,
                default_view_dir(project, number)?,
            )
        });
        match view {
            Ok(path) => self.launch(&path),
            Err(error) => self.message = format!("Could not prepare a read-only copy: {error:#}"),
        }
    }

    fn check_out(&mut self, number: &str) -> Option<PathBuf> {
        let workspace = self.workspace_or_pick()?;
        let project = self.project.as_ref()?;
        let result = checkout(project, number, &workspace, &self.configuration);
        let path = match result {
            Ok(manifest) => {
                self.message = format!(
                    "Checked out {number}; the workspace holds {} part(s)",
                    manifest.entries.len()
                );
                manifest.model_path(&workspace, number)
            }
            Err(error) => {
                self.message = format!("Check-out failed: {error:#}");
                None
            }
        };
        self.reload();
        path
    }

    fn perform(&mut self, action: Action) {
        let number = self.selected.clone();
        match action {
            Action::NewProject => self.new_project_open = true,
            Action::OpenProject => {
                if let Some(path) = rfd::FileDialog::new()
                    .set_title("Open an EDM project folder")
                    .pick_folder()
                {
                    self.load_project(path);
                }
            }
            Action::Refresh => {
                let note = self.sync_external();
                self.reload();
                self.message = match note {
                    Some(note) => format!("Refreshed. {note}"),
                    None => "Refreshed".to_owned(),
                };
            }
            Action::SaveBaseline => self.baseline_name = Some(String::new()),
            Action::NewPart => {
                self.new_part_build = false;
                self.new_part_open = true;
            }
            Action::NewAssembly => {
                self.new_assembly_parts.clear();
                if let Some(row) = self.selected_row() {
                    let number = row.part.number.clone();
                    self.new_assembly_parts.insert(number, 1);
                }
                self.new_assembly_open = true;
            }
            Action::ImportStep => {
                if self.step_import.as_ref().is_some_and(|dialog| dialog.running.is_some()) {
                    return;
                }
                if let Some(path) = rfd::FileDialog::new()
                    .set_title("Import a STEP assembly")
                    .add_filter("STEP", &["step", "stp", "STEP", "STP"])
                    .pick_file()
                {
                    self.step_import = Some(StepImportDialog::new(path, false));
                }
            }
            Action::AddFiles => {
                let (Some(project), Some(number)) = (&self.project, number) else {
                    return;
                };
                if let Some(files) = rfd::FileDialog::new().pick_files() {
                    self.message = match project.add_files(&number, &files) {
                        Ok(_) => format!("Added files to {number}"),
                        Err(error) => format!("Could not add files: {error:#}"),
                    };
                    self.reload();
                }
            }
            Action::AddAddendum => {
                let Some(row) = self.selected_row() else {
                    return;
                };
                let Some(revision) = row.shown.as_ref() else {
                    return;
                };
                self.addendum = Some(AddendumDialog {
                    number: row.part.number.clone(),
                    revision: revision.id.clone(),
                    mfg: false,
                    files: Vec::new(),
                    note: String::new(),
                    error: None,
                });
            }
            Action::MfgNew => {
                let (Some(project), Some(row)) = (&self.project, self.selected_row()) else {
                    return;
                };
                let releases: Vec<String> = project
                    .revisions(&row.part.number)
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|revision| revision.state == RevisionState::Released)
                    .map(|revision| revision.id)
                    .collect();
                let Some(newest) = releases.last().cloned() else {
                    self.message = format!(
                        "{} has no released engineering revision; manufacturing starts from a release",
                        row.part.number
                    );
                    return;
                };
                let engineering = row
                    .mfg
                    .as_ref()
                    .map(|revision| revision.engineering.clone())
                    .filter(|id| id == &newest)
                    .unwrap_or(newest);
                self.mfg_new = Some(MfgNewDialog {
                    number: row.part.number.clone(),
                    revise: row.mfg.is_some(),
                    releases,
                    engineering,
                    comment: String::new(),
                    error: None,
                });
            }
            Action::MfgAddFiles => {
                let (Some(project), Some(number)) = (&self.project, number) else {
                    return;
                };
                if let Some(files) = rfd::FileDialog::new()
                    .set_title("Add manufacturing files (STL, GCODE, 3MF, STEP, …)")
                    .pick_files()
                {
                    self.message = match mfg::add_mfg_files(project, &number, &files) {
                        Ok(revision) => format!("Added {} file(s) to {number} {}", files.len(), revision.id),
                        Err(error) => format!("Could not add the files: {error:#}"),
                    };
                    self.reload();
                }
            }
            Action::MfgRemoveFile(name) => {
                let (Some(project), Some(number)) = (&self.project, number) else {
                    return;
                };
                self.message = match mfg::remove_mfg_file(project, &number, &name) {
                    Ok(revision) => format!("Removed {name} from {number} {}", revision.id),
                    Err(error) => format!("Could not remove {name}: {error:#}"),
                };
                self.reload();
            }
            Action::MfgOrderItems => self.tab = Tab::Files,
            Action::MfgSaveOrders(items) => {
                let (Some(project), Some(number)) = (&self.project, number) else {
                    return;
                };
                self.message = match mfg::set_order_items(project, &number, items) {
                    Ok(revision) => {
                        self.order_edit = None;
                        format!("Saved {} order item(s) of {number} {}", revision.order_items.len(), revision.id)
                    }
                    Err(error) => format!("Could not save the order items: {error:#}"),
                };
                self.reload();
            }
            Action::MfgOpenSlicer => {
                let (Some(project), Some(row)) = (&self.project, self.selected_row()) else {
                    return;
                };
                let number = row.part.number.clone();
                let locked = row.mfg_lock.clone();
                let opened = (|| -> Result<PathBuf> {
                    let model = match &locked {
                        Some(folder) => folder.join(slicer::read_mfg_workspace(folder)?.model),
                        None => slicer::mfg_checkout(project, &number, &slicer::default_mfg_dir(project, &number)?)?,
                    };
                    slicer::open_in_prusaslicer(project, &model)?;
                    Ok(model)
                })();
                self.message = match opened {
                    Ok(model) => format!(
                        "Opened {} in PrusaSlicer. Save the project and export the G-code into {}, then Check in",
                        model.display(),
                        model.parent().map(|folder| folder.display().to_string()).unwrap_or_default()
                    ),
                    Err(error) => format!("Could not open in PrusaSlicer: {error:#}"),
                };
                self.reload();
                self.tab = Tab::Files;
            }
            Action::MfgCheckIn => {
                let (Some(project), Some(row)) = (&self.project, self.selected_row()) else {
                    return;
                };
                let Some(folder) = row.mfg_lock.clone() else {
                    return;
                };
                self.message = match slicer::mfg_checkin(project, &folder) {
                    Ok(checkin) => {
                        let stored = match &checkin.revision {
                            Some(revision) => format!(
                                "Stored {} {}: {}",
                                checkin.number,
                                revision.id,
                                checkin.stored.join(", ")
                            ),
                            None => format!("Nothing changed in {}; nothing stored", folder.display()),
                        };
                        if checkin.hints.is_empty() {
                            stored
                        } else {
                            format!("{stored}. Hint: {}", checkin.hints.join("; "))
                        }
                    }
                    Err(error) => format!("Check-in failed: {error:#}"),
                };
                self.reload();
            }
            Action::MfgOpenWorkFolder => {
                let (Some(project), Some(row)) = (&self.project, self.selected_row()) else {
                    return;
                };
                let folder = row
                    .mfg_lock
                    .clone()
                    .or_else(|| slicer::default_mfg_dir(project, &row.part.number).ok());
                if let Some(folder) = folder {
                    if !folder.is_dir() {
                        self.message = format!("{} does not exist yet; use Open in PrusaSlicer first", folder.display());
                    } else if let Err(error) = open_with_default(&folder) {
                        self.message = format!("Could not open folder: {error:#}");
                    }
                }
            }
            Action::MfgRelease => {
                let (Some(project), Some(row)) = (&self.project, self.selected_row()) else {
                    return;
                };
                let Some(revision) = row.mfg.clone() else {
                    return;
                };
                let number = row.part.number.clone();
                self.message = match mfg::release_mfg(project, &number, &revision.id) {
                    Ok(outcome) => {
                        let mut text = format!(
                            "Released {number} {} (based on {})",
                            outcome.revision.id, outcome.revision.engineering
                        );
                        match &outcome.record {
                            Ok(record) => text.push_str(&format!("; {}", record.signing.describe())),
                            Err(error) => text.push_str(&format!("; no release form: {error}")),
                        }
                        for warning in &outcome.warnings {
                            text.push_str(&format!(". Warning: {warning}"));
                        }
                        text
                    }
                    Err(error) => format!("Could not release: {error:#}"),
                };
                self.mfg_view = None;
                self.reload();
            }
            Action::MfgVerify => {
                let Some((project, number, id)) = self.shown_mfg() else {
                    return;
                };
                match release::verify_mfg_release(&project, &number, &id) {
                    Ok(report) => {
                        self.message = report.summary();
                        self.verify_report = Some(report);
                    }
                    Err(error) => self.message = format!("Could not verify: {error:#}"),
                }
            }
            Action::MfgReleaseForm => {
                let Some((project, number, id)) = self.shown_mfg() else {
                    return;
                };
                let form = mfg::mfg_revision_dir(&project, &number, &id).join(mfg::MFG_FORM_FILE);
                if !form.is_file() {
                    if let Err(error) = release::write_mfg_release_record(&project, &number, &id) {
                        self.message = format!("Could not write the release form: {error:#}");
                        return;
                    }
                }
                self.message = match open_with_default(&form) {
                    Ok(()) => format!("Opened {}", form.display()),
                    Err(error) => format!("Could not open {}: {error:#}", form.display()),
                };
            }
            Action::MfgAddAddendum => {
                let Some((_, number, id)) = self.shown_mfg() else {
                    return;
                };
                self.addendum = Some(AddendumDialog {
                    number,
                    revision: id,
                    mfg: true,
                    files: Vec::new(),
                    note: String::new(),
                    error: None,
                });
            }
            Action::MoveToBuild => {
                let (Some(project), Some(number)) = (&self.project, number) else {
                    return;
                };
                let blockers = build::move_blockers(project, &number)
                    .unwrap_or_else(|error| vec![format!("the project could not be checked: {error:#}")]);
                let part = project.part(&number).ok();
                self.move_to_build = Some(MoveToBuildDialog {
                    title: part.as_ref().map_or(number.clone(), |part| format!("{number} {}", part.name)),
                    category: part.map(|part| part.category).unwrap_or_default(),
                    number,
                    blockers,
                });
            }
            Action::UpdateParts => {
                let (Some(project), Some(number)) = (&self.project, number) else {
                    return;
                };
                self.message = match project.refresh_assemblies(std::slice::from_ref(&number)) {
                    Ok(refreshed) if refreshed.is_empty() => {
                        format!("{number} has no in-work assembly revision to update")
                    }
                    Ok(refreshed) => {
                        let problems: Vec<String> = refreshed
                            .iter()
                            .filter_map(|(number, revision, problem)| {
                                problem.as_ref().map(|problem| format!("{number} {revision}: {problem}"))
                            })
                            .collect();
                        format!(
                            "Updated the parts of {}{}",
                            refreshed
                                .iter()
                                .map(|(number, revision, _)| format!("{number} {revision}"))
                                .collect::<Vec<_>>()
                                .join(", "),
                            if problems.is_empty() {
                                String::new()
                            } else {
                                format!(". Warning: {}", problems.join("; "))
                            }
                        )
                    }
                    Err(error) => format!("Could not update the parts: {error:#}"),
                };
                self.reload();
            }
            Action::Revise => {
                let (Some(project), Some(number)) = (&self.project, number) else {
                    return;
                };
                self.message = match project.revise_with_parents(&number, "Started from GUI") {
                    Ok((revision, parents)) => format!(
                        "Started {number} {}{}",
                        revision.id,
                        parent_updates_text(&parents)
                    ),
                    Err(error) => format!("Could not revise: {error:#}"),
                };
                self.reload();
            }
            Action::Release => {
                let (Some(project), Some(number)) = (&self.project, number) else {
                    return;
                };
                let revision = match project.latest_revision(&number) {
                    Ok(revision) => revision,
                    Err(error) => {
                        self.message = format!("Could not release: {error:#}");
                        return;
                    }
                };
                // Unreleased parts below an assembly: ask whether to release the whole tree.
                match project.unreleased_children(&number, &revision.id) {
                    Ok(items) if !items.is_empty() => {
                        let name = project.part(&number).map(|part| part.name).unwrap_or_default();
                        self.release = Some(ReleaseDialog {
                            title: format!("{number} {name} {}", revision.id),
                            number,
                            revision: revision.id,
                            items,
                            error: None,
                        });
                        return;
                    }
                    Ok(_) => {}
                    Err(error) => {
                        self.message = format!("Could not release: {error:#}");
                        return;
                    }
                }
                self.message = match project.release_tree(&number, &revision.id, false) {
                    Ok(outcome) => release_text(&outcome),
                    Err(error) => format!("Could not release: {error:#}"),
                };
                self.reload();
            }
            Action::RollBack(source) => {
                let (Some(project), Some(number)) = (&self.project, number) else {
                    return;
                };
                let prepared = (|| -> Result<RollBackDialog> {
                    let part = project.part(&number)?;
                    let mut revisions = project.revisions(&number)?;
                    let latest = revisions.pop().context("the part has no revisions")?;
                    anyhow::ensure!(!revisions.is_empty(), "{number} has no older revision to roll back to");
                    let target = project.roll_back_target(&number)?;
                    let revisions: Vec<(String, RevisionState, String)> = revisions
                        .into_iter()
                        .rev()
                        .map(|revision| (revision.id, revision.state, revision.comment))
                        .collect();
                    // Preselect the asked-for revision, else the newest released older one.
                    let source = source
                        .filter(|id| revisions.iter().any(|(r, _, _)| r == id))
                        .or_else(|| {
                            revisions
                                .iter()
                                .find(|(_, state, _)| *state == RevisionState::Released)
                                .map(|(id, _, _)| id.clone())
                        })
                        .unwrap_or_else(|| revisions[0].0.clone());
                    Ok(RollBackDialog {
                        title: format!("{number} {}", part.name),
                        number: number.clone(),
                        revisions,
                        latest: latest.id,
                        target,
                        source,
                        comment: String::new(),
                        release: true,
                        error: None,
                    })
                })();
                match prepared {
                    Ok(dialog) => self.roll_back = Some(dialog),
                    Err(error) => self.message = format!("Could not roll back: {error:#}"),
                }
            }
            Action::ReleaseForm => self.open_release_form(),
            Action::UseFromProject => {
                let Some(project) = &self.project else {
                    return;
                };
                let here = project.root().canonicalize().unwrap_or_else(|_| project.root().to_path_buf());
                let known = external::known_projects()
                    .into_iter()
                    .filter(|path| path.canonicalize().map_or(true, |path| path != here))
                    .filter_map(|path| Project::open(&path).ok().map(|other| (path, other.config.name)))
                    .collect();
                self.use_from = Some(UseFromDialog {
                    source: None,
                    source_name: String::new(),
                    rows: Vec::new(),
                    filter: String::new(),
                    chosen: None,
                    revision: String::new(),
                    known,
                    error: None,
                });
            }
            Action::SwitchRelease => {
                let (Some(project), Some(number)) = (&self.project, number) else {
                    return;
                };
                let prepared = (|| -> Result<SwitchReleaseDialog> {
                    let part = project.part(&number)?;
                    let origin = part.origin.clone().context("the part belongs to this project")?;
                    let releases = external::available_releases(project, &number)?;
                    Ok(SwitchReleaseDialog {
                        title: format!("{number} {}", part.name),
                        number: number.clone(),
                        source_name: origin.project_name,
                        chosen: origin.revision,
                        releases,
                        error: None,
                    })
                })();
                match prepared {
                    Ok(dialog) => self.switch_release = Some(dialog),
                    Err(error) => self.message = format!("Could not list the releases: {error:#}"),
                }
            }
            Action::SyncExternal => {
                let note = self.sync_external();
                self.reload();
                self.message = note.unwrap_or_else(|| "Parts from other projects are up to date".to_owned());
            }
            Action::Verify => {
                let (Some(project), Some(row)) = (&self.project, self.selected_row()) else {
                    return;
                };
                let Some(revision) = &row.shown else {
                    return;
                };
                match release::verify_release(project, &row.part.number, &revision.id) {
                    Ok(report) => {
                        self.message = report.summary();
                        self.verify_report = Some(report);
                    }
                    Err(error) => self.message = format!("Could not verify: {error:#}"),
                }
            }
            Action::ProjectSettings => {
                let Some(project) = &self.project else {
                    return;
                };
                self.settings = Some(SettingsDialog {
                    user: project.config.user.clone(),
                    gpg_key: project.config.gpg_key.clone(),
                    solidcraft_app: project.config.solidcraft_app.clone(),
                    solidcraft_found: detect_app(),
                    solidcraft_cli: project.config.solidcraft_cli.clone(),
                    prusaslicer: project.config.prusaslicer.clone(),
                    prusaslicer_found: slicer::detect_prusaslicer(),
                    freecad_fallback: project.config.freecad_fallback,
                    freecad_cli: project.config.freecad_cli.clone(),
                    import_jobs: project.config.import_jobs,
                    keys: release::secret_keys().map_err(|error| format!("{error:#}")),
                    error: None,
                });
            }
            Action::ChooseWorkspace => self.choose_workspace(),
            Action::CheckOut => {
                if let Some(number) = number {
                    self.check_out(&number);
                }
            }
            Action::AddToWorkspace => {
                let Some(number) = number else {
                    return;
                };
                let Some(workspace) = self.workspace_or_pick() else {
                    return;
                };
                let Some(project) = &self.project else {
                    return;
                };
                self.message = match add_to_workspace(project, &number, &workspace, &self.configuration) {
                    Ok(manifest) => format!(
                        "Added {number} to the workspace ({} part(s), not checked out)",
                        manifest.entries.len()
                    ),
                    Err(error) => format!("Could not add to workspace: {error:#}"),
                };
                self.reload();
            }
            Action::CheckIn => {
                let Some(workspace) = self.workspace_or_pick() else {
                    return;
                };
                let Some(project) = &self.project else {
                    return;
                };
                let cleanup = |report: &rust_edm::core::workspace::CheckinReport| {
                    let mut text = String::new();
                    if !report.cleaned.is_empty() {
                        text.push_str(&format!(". Removed from the workspace: {}", report.cleaned.join(", ")));
                    }
                    if !report.left_over.is_empty() {
                        text.push_str(&format!(
                            ". Not tracked, left in the workspace: {}",
                            report.left_over.iter().map(|file| file.display().to_string()).collect::<Vec<_>>().join(", ")
                        ));
                    }
                    text
                };
                self.message = match checkin_report(project, &workspace) {
                    Ok(report) if report.revisions.is_empty() => {
                        format!("Nothing to check in{}", cleanup(&report))
                    }
                    Ok(report) => format!(
                        "Checked in {} revision(s): {}{}{}{}",
                        report.revisions.len(),
                        report
                            .revisions
                            .iter()
                            .map(|(number, revision)| format!("{number} {}", revision.id))
                            .collect::<Vec<_>>()
                            .join(", "),
                        report.notes.iter().map(|note| format!(". Note: {note}")).collect::<String>(),
                        parent_updates_text(&report.parents),
                        cleanup(&report)
                    ),
                    Err(error) => format!("Check-in failed: {error:#}"),
                };
                self.reload();
            }
            Action::WipeWorkspace => {
                let Some(workspace) = self.workspace_or_pick() else {
                    return;
                };
                let Some(project) = &self.project else {
                    return;
                };
                match wipe_preview(project, &workspace) {
                    Ok(preview) if preview.is_empty() => {
                        self.message = format!("The workspace {} is already empty", workspace.display());
                    }
                    Ok(preview) => self.wipe = Some((workspace, preview)),
                    Err(error) => self.message = format!("Cannot wipe the workspace: {error:#}"),
                }
            }
            Action::RemoveFromWorkspace => {
                if let Some(number) = number {
                    self.ask_removal(&number, false);
                }
            }
            Action::Delete => {
                if let Some(number) = number {
                    self.ask_removal(&number, true);
                }
            }
            Action::Status => {
                let Some(workspace) = self.workspace.clone() else {
                    return;
                };
                match status(&workspace) {
                    Ok(rows) => self.status_rows = Some(rows),
                    Err(error) => self.message = format!("Could not read workspace: {error:#}"),
                }
            }
            Action::OpenInSolidCraft => {
                if let Some(number) = number {
                    self.open_part(&number);
                }
            }
            Action::OpenWorkspaceFolder => {
                if let Some(workspace) = self.workspace.clone() {
                    if let Err(error) = open_with_default(&workspace) {
                        self.message = format!("Could not open folder: {error:#}");
                    }
                }
            }
            Action::AddDocuments => {
                if self.project.is_none() {
                    return;
                }
                let category = self.doc_category;
                if let Some(files) = rfd::FileDialog::new()
                    .set_title(format!("Add to {}", category.title()))
                    .pick_files()
                {
                    self.doc_dialog = Some(DocumentDialog {
                        category,
                        files,
                        replace: None,
                        note: String::new(),
                        error: None,
                    });
                }
            }
            Action::ReplaceDocument(category, name) => {
                if let Some(file) = rfd::FileDialog::new()
                    .set_title(format!("Replace {name} with"))
                    .pick_file()
                {
                    self.doc_dialog = Some(DocumentDialog {
                        category,
                        files: vec![file],
                        replace: Some(name),
                        note: String::new(),
                        error: None,
                    });
                }
            }
            Action::DeleteDocument(category, name) => self.doc_delete = Some((category, name)),
            Action::BuildNewPart => {
                self.new_part_build = true;
                self.new_part_open = true;
            }
            Action::BuildImportStep => {
                if self.step_import.as_ref().is_some_and(|dialog| dialog.running.is_some()) {
                    return;
                }
                if let Some(path) = rfd::FileDialog::new()
                    .set_title("Import a STEP file into Build")
                    .add_filter("STEP", &["step", "stp", "STEP", "STP"])
                    .pick_file()
                {
                    self.step_import = Some(StepImportDialog::new(path, true));
                }
            }
            Action::BuildAddFiles => {
                let (Some(area), Some(number)) = (self.build.clone(), self.build_selected.clone()) else {
                    return;
                };
                if let Some(files) = rfd::FileDialog::new()
                    .set_title(format!("Add or replace files of {number} (a .sc replaces its model)"))
                    .pick_files()
                {
                    self.message = match build::replace_files(&area, &number, &files) {
                        Ok(revision) => format!("Updated {number}; it has {} file(s)", revision.files.len()),
                        Err(error) => format!("Could not add the files: {error:#}"),
                    };
                    self.image_path = None;
                    self.image = None;
                    self.reload_build();
                }
            }
            Action::BuildRemoveFile(name) => {
                let (Some(area), Some(number)) = (self.build.clone(), self.build_selected.clone()) else {
                    return;
                };
                self.message = match build::remove_file(&area, &number, &name) {
                    Ok(_) => format!("Removed {name} from {number}"),
                    Err(error) => format!("Could not remove {name}: {error:#}"),
                };
                self.reload_build();
            }
            Action::BuildDelete => {
                self.build_delete = self.build_selected.clone();
                self.build_delete_contents = match (&self.build, &self.build_delete) {
                    (Some(area), Some(number))
                        if area.part(number).is_ok_and(|part| part.kind == PartKind::Assembly)
                            && area.delete_blockers(number).is_ok_and(|blockers| blockers.is_empty()) =>
                    {
                        Some((false, area.delete_tree_plan(number).map_err(|error| format!("{error:#}"))))
                    }
                    _ => None,
                };
            }
            Action::BuildOpenInSolidCraft => {
                let (Some(area), Some(number)) = (self.build.clone(), self.build_selected.clone()) else {
                    return;
                };
                match build::item_dir(&area, &number) {
                    Ok(directory) => {
                        let model = directory.join("model.sc");
                        self.launch(&model);
                        if !self.message.starts_with("Could not") {
                            self.message = format!(
                                "Opened {number} in SolidCraft; it is edited in place. Save it, then use Regenerate previews"
                            );
                        }
                    }
                    Err(error) => self.message = format!("Could not open {number}: {error:#}"),
                }
            }
            Action::BuildPreviews => {
                let (Some(area), Some(number)) = (self.build.clone(), self.build_selected.clone()) else {
                    return;
                };
                self.message = match build::regenerate_previews(&area, &number) {
                    Ok(_) => format!("Made the previews of {number} again"),
                    Err(error) => format!("Could not make the previews: {error:#}"),
                };
                self.image_path = None;
                self.image = None;
                self.reload_build();
            }
            Action::BuildOpenFolder => {
                let folder = match (&self.build, &self.build_selected) {
                    (Some(area), Some(number)) => build::item_dir(area, number).ok(),
                    (Some(area), None) => Some(area.root().to_path_buf()),
                    _ => None,
                };
                if let Some(folder) = folder {
                    if let Err(error) = open_with_default(&folder) {
                        self.message = format!("Could not open {}: {error:#}", folder.display());
                    }
                }
            }
            Action::OpenDocsFolder => {
                let Some(project) = &self.project else {
                    return;
                };
                let folder = docs::category_dir(project, self.doc_category);
                if let Err(error) = std::fs::create_dir_all(&folder).map_err(anyhow::Error::from).and_then(|()| open_with_default(&folder)) {
                    self.message = format!("Could not open {}: {error:#}", folder.display());
                }
            }
            Action::OpenFile(path) => {
                if let Err(error) = open_with_default(&path) {
                    self.message = format!("Could not open {}: {error:#}", path.display());
                }
            }
            Action::ShowIso => {
                self.show_viewer();
                self.show_3d = false;
            }
            Action::Show3d => {
                self.show_viewer();
                self.show_3d = true;
            }
            Action::ExportBomCsv => self.export_bom_csv(),
            Action::ResetView => {
                self.viewer_angle = viewer::DEFAULT_ANGLE;
                self.viewer_tilt = viewer::DEFAULT_TILT;
                self.viewer_zoom = viewer::DEFAULT_ZOOM;
            }
        }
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
        self.draw_preview_in(ui, context, &dir);
    }

    /// Shows the `iso.png` of a revision folder.
    fn draw_preview_in(&mut self, ui: &mut egui::Ui, context: &egui::Context, dir: &Path) {
        let png_path = dir.join("iso.png");
        if png_path.is_file() && self.image_path.as_ref() != Some(&png_path) {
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
        if let Some(texture) = &self.image {
            let available = ui.available_size();
            let size = texture.size_vec2().min(available);
            ui.image((texture.id(), size));
        } else {
            ui.label("No ISO PNG preview is available yet. Check in a model or use `edm preview`.");
        }
    }

    fn ribbon(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        ui.horizontal(|ui| {
            for (tab, title) in [
                (RibbonTab::Project, "Project"),
                (RibbonTab::Design, "Design"),
                (RibbonTab::Make, "Make"),
                (RibbonTab::Build, "Build"),
                (RibbonTab::View, "View"),
            ] {
                let text = egui::RichText::new(title).size(14.0);
                if ui.selectable_label(self.ribbon_tab == tab, text).clicked() {
                    self.ribbon_tab = tab;
                    if tab != RibbonTab::View {
                        self.area = tab;
                    }
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let title = match (&self.project, &self.project_path) {
                    (Some(project), Some(path)) => {
                        format!("{} — {}", project.config.name, path.display())
                    }
                    _ => "No project open".to_owned(),
                };
                ui.label(egui::RichText::new(title).weak());
            });
        });
        ui.separator();
        let on = self.enabled();
        let build_item = self.build_row().is_some();
        let build_exists = self.build.is_some();
        let preview_on = if self.shown_area() == RibbonTab::Build { build_item } else { on.part };
        let mut push = |condition: bool, action: Action| {
            if condition {
                actions.push(action);
            }
        };
        ui.horizontal(|ui| match self.ribbon_tab {
            RibbonTab::Project => {
                ribbon::group(ui, "Project", |ui| {
                    push(
                        ribbon::large_button(ui, Icon::ProjectNew, "New project", true, "Create a new project in a new or empty folder"),
                        Action::NewProject,
                    );
                    push(
                        ribbon::large_button(ui, Icon::ProjectOpen, "Open project", true, "Open an existing project folder"),
                        Action::OpenProject,
                    );
                    push(
                        ribbon::large_button(ui, Icon::Refresh, "Refresh", on.project, "Re-read parts, revisions, locks and documents from disk"),
                        Action::Refresh,
                    );
                });
                let category = self.doc_category;
                let chosen = self.doc_selected.clone();
                ribbon::group(ui, "Documents", |ui| {
                    push(
                        ribbon::large_button(ui, Icon::AddFiles, "Add", on.project, &format!("Add files to {}; a file with the name of a document there replaces it", category.title())),
                        Action::AddDocuments,
                    );
                    push(
                        ribbon::large_button(ui, Icon::Revise, "Replace", on.project && chosen.is_some(), "Replace the chosen document with a new file; the old one is kept in .replaced/"),
                        Action::ReplaceDocument(category, chosen.clone().unwrap_or_default()),
                    );
                    push(
                        ribbon::large_button(ui, Icon::Delete, "Delete", on.project && chosen.is_some(), "Delete the chosen document (moved to deleted/docs/)"),
                        Action::DeleteDocument(category, chosen.clone().unwrap_or_default()),
                    );
                    ui.vertical(|ui| {
                        push(
                            ribbon::small_button(ui, Icon::OpenFolder, "Open folder", on.project, "Show the folder of this category in the file manager"),
                            Action::OpenDocsFolder,
                        );
                    });
                });
                ribbon::group(ui, "Workspace", |ui| {
                    push(
                        ribbon::large_button(ui, Icon::Workspace, "Set workspace", on.project, "Choose the workspace folder that SolidCraft works in"),
                        Action::ChooseWorkspace,
                    );
                    ui.vertical(|ui| {
                        ui.label(egui::RichText::new("Configuration").small());
                        configuration_combo(
                            ui,
                            "configuration",
                            180.0,
                            &mut self.configuration,
                            &self.baselines,
                            &self.releases,
                        );
                        push(
                            ribbon::small_button(ui, Icon::OpenFolder, "Open folder", on.workspace, "Show the workspace folder in the file manager"),
                            Action::OpenWorkspaceFolder,
                        );
                        push(
                            ribbon::small_button(ui, Icon::Status, "Status", on.workspace, "List modified and new files in the workspace"),
                            Action::Status,
                        );
                    });
                });
                ribbon::group(ui, "Baselines", |ui| {
                    push(
                        ribbon::large_button(ui, Icon::Baseline, "Save baseline", on.workspace, "Freeze the revisions in the current workspace under a name"),
                        Action::SaveBaseline,
                    );
                });
                ribbon::group(ui, "Settings", |ui| {
                    push(
                        ribbon::large_button(ui, Icon::Settings, "Settings", on.project, "Your name for the history and release forms, the GPG key that signs releases, and the SolidCraft and PrusaSlicer commands"),
                        Action::ProjectSettings,
                    );
                });
                ui.vertical(|ui| {
                    ui.add_space(4.0);
                    ui.label(egui::RichText::new("Current workspace").small().weak());
                    ui.label(
                        self.workspace
                            .as_ref()
                            .map_or("(none chosen)".to_owned(), |path| path.display().to_string()),
                    );
                    if on.locked && !on.checked_out_here {
                        ui.label(egui::RichText::new("Selected part is checked out to another workspace").small().color(egui::Color32::from_rgb(230, 81, 0)));
                    }
                });
            }
            RibbonTab::Design => {
                ribbon::group(ui, "Create", |ui| {
                    push(
                        ribbon::large_button(ui, Icon::PartNew, "New part", on.project, "Create a part from a SolidCraft file and optional documents"),
                        Action::NewPart,
                    );
                    push(
                        ribbon::large_button(ui, Icon::AssemblyNew, "New assembly", on.project, "Create an assembly from project parts and open it in SolidCraft"),
                        Action::NewAssembly,
                    );
                    push(
                        ribbon::large_button(ui, Icon::ImportStep, "Import STEP", on.project, "Import a STEP assembly: its parts become parts and its assemblies assemblies, placed as in the file"),
                        Action::ImportStep,
                    );
                });
                ribbon::group(ui, "Edit", |ui| {
                    push(
                        ribbon::large_button(ui, Icon::AddFiles, "Add files", on.in_work, "Add a drawing, report or new model to the in-work revision"),
                        Action::AddFiles,
                    );
                    push(
                        ribbon::large_button(ui, Icon::Addendum, "Add after release", on.addendum, "Add a report or other file to the shown released revision without revising it; it is marked as added after release"),
                        Action::AddAddendum,
                    );
                    push(
                        ribbon::large_button(ui, Icon::Revise, "Revise", on.revisable, "Start the next revision (e.g. B.1) of a released part"),
                        Action::Revise,
                    );
                    push(
                        ribbon::large_button(ui, Icon::RollBack, "Roll back", on.rollable, "Bring back an older revision (e.g. C) as the next revision (e.g. F), ready to release"),
                        Action::RollBack(None),
                    );
                    push(
                        ribbon::large_button(ui, Icon::Release, "Release", on.in_work, "Release the in-work revision; it becomes read-only"),
                        Action::Release,
                    );
                    push(
                        ribbon::large_button(ui, Icon::Refresh, "Update parts", on.in_work, "Reload the current geometry of the parts an in-work assembly (and its in-work sub-assemblies) links to, and make its 3MF and PNG again"),
                        Action::UpdateParts,
                    );
                    push(
                        ribbon::large_button(ui, Icon::Move, "Move to Build", on.part && !on.external, "Move a fixture, rig or other building aid into the Build area (no release); the part is deleted here"),
                        Action::MoveToBuild,
                    );
                });
                ribbon::group(ui, "Workspace", |ui| {
                    push(
                        ribbon::large_button(ui, Icon::Wipe, "Wipe workspace", on.workspace, "Empty the workspace before checking out: delete its files (also changes never checked in) and unlock its parts; asks first"),
                        Action::WipeWorkspace,
                    );
                    push(
                        ribbon::large_button(ui, Icon::CheckOut, "Check out", on.part && !on.checked_out_here, "Copy the part and its children to the workspace and lock it for editing"),
                        Action::CheckOut,
                    );
                    push(
                        ribbon::large_button(ui, Icon::CheckIn, "Check in", on.workspace, "Store changed files and register new SolidCraft files as parts"),
                        Action::CheckIn,
                    );
                    push(
                        ribbon::large_button(ui, Icon::AddToWorkspace, "Add to workspace", on.part, "Copy the part to the workspace without locking it, e.g. to use it in a new assembly"),
                        Action::AddToWorkspace,
                    );
                    push(
                        ribbon::large_button(ui, Icon::RemoveFromWorkspace, "Remove from workspace", on.in_workspace, "Remove the part's files from the workspace and release its lock; it stays in the project"),
                        Action::RemoveFromWorkspace,
                    );
                });
                ribbon::group(ui, "Other projects", |ui| {
                    push(
                        ribbon::large_button(ui, Icon::ExternalProject, "Use from project", on.project, "Use a released part or assembly of another project here; that project keeps owning it and its releases"),
                        Action::UseFromProject,
                    );
                    push(
                        ribbon::large_button(ui, Icon::SwitchRelease, "Switch release", on.external, "Use another release of the selected part from another project; the assemblies here follow"),
                        Action::SwitchRelease,
                    );
                    push(
                        ribbon::large_button(ui, Icon::Refresh, "Sync states", on.project, "Let the parts from other projects follow the release states there (e.g. made obsolete) and look for newer releases"),
                        Action::SyncExternal,
                    );
                });
                ribbon::group(ui, "Remove", |ui| {
                    push(
                        ribbon::large_button(ui, Icon::Delete, "Delete", on.part, "Delete the part or assembly from the project (moved to the deleted folder)"),
                        Action::Delete,
                    );
                });
                ribbon::group(ui, "SolidCraft", |ui| {
                    push(
                        ribbon::large_button(ui, Icon::OpenSolidCraft, "Open in SolidCraft", on.part, "Open the workspace copy, or check out / open read-only"),
                        Action::OpenInSolidCraft,
                    );
                });
            }
            RibbonTab::Make => {
                ribbon::group(ui, "Manufacturing data", |ui| {
                    push(
                        ribbon::large_button(ui, Icon::Manufacturing, "New mfg revision", on.mfg_new, "Start manufacturing data (M1.1), or its next revision, on a released engineering revision"),
                        Action::MfgNew,
                    );
                    push(
                        ribbon::large_button(ui, Icon::AddFiles, "Add files", on.mfg_in_work, "Add STL, GCODE, 3MF, STEP or other files to the in-work manufacturing revision"),
                        Action::MfgAddFiles,
                    );
                    push(
                        ribbon::large_button(ui, Icon::ExportCsv, "Order items", on.part, "Standard parts and supplier order numbers (Reichelt, Febrotec, …) of the manufacturing revision"),
                        Action::MfgOrderItems,
                    );
                });
                ribbon::group(ui, "PrusaSlicer", |ui| {
                    push(
                        ribbon::large_button(ui, Icon::Slicer, "Open in PrusaSlicer", on.mfg_slicer, "Check the manufacturing 3MF (or the engineering model.3mf) out to the work folder and open it in PrusaSlicer; save the project and export the G-code there"),
                        Action::MfgOpenSlicer,
                    );
                    push(
                        ribbon::large_button(ui, Icon::CheckIn, "Check in", on.mfg_checked_out, "Store the new or changed 3MF/GCODE/STL files of the work folder as the next manufacturing iteration"),
                        Action::MfgCheckIn,
                    );
                    ui.vertical(|ui| {
                        push(
                            ribbon::small_button(ui, Icon::OpenFolder, "Work folder", on.mfg_slicer, "Show the PrusaSlicer work folder in the file manager"),
                            Action::MfgOpenWorkFolder,
                        );
                    });
                });
                ribbon::group(ui, "Release", |ui| {
                    push(
                        ribbon::large_button(ui, Icon::Release, "Release", on.mfg_in_work, "Release the in-work manufacturing revision; its engineering revision must still be released"),
                        Action::MfgRelease,
                    );
                    push(
                        ribbon::large_button(ui, Icon::Revise, "Revise", on.mfg_new && on.mfg_released, "Start the next manufacturing revision (e.g. M2.1), optionally on a newer engineering release"),
                        Action::MfgNew,
                    );
                    push(
                        ribbon::large_button(ui, Icon::Verify, "Verify", on.mfg_released, "Check the files of the shown released manufacturing revision against its manifest and signature"),
                        Action::MfgVerify,
                    );
                    push(
                        ribbon::large_button(ui, Icon::ReleaseForm, "Mfg release form", on.mfg_released, "Open the manufacturing release form (PDF) of the shown released manufacturing revision"),
                        Action::MfgReleaseForm,
                    );
                    push(
                        ribbon::large_button(ui, Icon::Addendum, "Add after release", on.mfg_released, "Add a file to the shown released manufacturing revision, marked as added after release"),
                        Action::MfgAddAddendum,
                    );
                });
            }
            RibbonTab::Build => {
                ribbon::group(ui, "Create", |ui| {
                    push(
                        ribbon::large_button(ui, Icon::PartNew, "New part", on.project, "Create a Build item (fixture, protective plate, holding device) from a SolidCraft file and optional documents"),
                        Action::BuildNewPart,
                    );
                    push(
                        ribbon::large_button(ui, Icon::ImportStep, "Import STEP", on.project, "Import a STEP file into Build: its parts and assemblies become Build items"),
                        Action::BuildImportStep,
                    );
                });
                ribbon::group(ui, "Edit", |ui| {
                    push(
                        ribbon::large_button(ui, Icon::AddFiles, "Add / replace files", build_item, "Add files or replace files of the same name; a .sc replaces the model and makes new previews"),
                        Action::BuildAddFiles,
                    );
                    push(
                        ribbon::large_button(ui, Icon::Delete, "Delete", build_item, "Delete the Build item (moved to build/deleted/)"),
                        Action::BuildDelete,
                    );
                });
                ribbon::group(ui, "Open", |ui| {
                    push(
                        ribbon::large_button(ui, Icon::OpenSolidCraft, "Open in SolidCraft", build_item, "Open the model in SolidCraft; it is changed in place (there is no release)"),
                        Action::BuildOpenInSolidCraft,
                    );
                    push(
                        ribbon::large_button(ui, Icon::Refresh, "Regenerate previews", build_item, "Make the 3MF and ISO PNG again and record the checksums, e.g. after saving in SolidCraft"),
                        Action::BuildPreviews,
                    );
                    ui.vertical(|ui| {
                        push(
                            ribbon::small_button(ui, Icon::OpenFolder, "Open folder", build_exists, "Show the item's files in the file manager"),
                            Action::BuildOpenFolder,
                        );
                    });
                });
                ui.vertical(|ui| {
                    ui.add_space(4.0);
                    ui.label(egui::RichText::new("Build items have no release; they are changed in place.").small().weak());
                });
            }
            RibbonTab::View => {
                ribbon::group(ui, "Preview", |ui| {
                    push(
                        ribbon::large_button(ui, Icon::ViewIso, "ISO image", preview_on, "Show the rendered ISO PNG"),
                        Action::ShowIso,
                    );
                    push(
                        ribbon::large_button(ui, Icon::View3d, "3D viewer", preview_on, "Rotate and zoom the 3MF model"),
                        Action::Show3d,
                    );
                    push(
                        ribbon::large_button(ui, Icon::ResetView, "Reset view", preview_on, "Back to the isometric start view"),
                        Action::ResetView,
                    );
                });
                ribbon::group(ui, "Parts list", |ui| {
                    push(
                        ribbon::large_button(ui, Icon::ExportCsv, "Export BOM", on.bom, "Save the indented multi-level BOM of the selected assembly as a CSV file"),
                        Action::ExportBomCsv,
                    );
                });
                ribbon::group(ui, "Release", |ui| {
                    push(
                        ribbon::large_button(ui, Icon::ReleaseForm, "Release form", on.released, "Open the PDF release form of the shown released revision (it is created if missing)"),
                        Action::ReleaseForm,
                    );
                    push(
                        ribbon::large_button(ui, Icon::Verify, "Verify", on.released, "Check the files of the released tree against the release manifest and its GPG signature"),
                        Action::Verify,
                    );
                });
            }
        });
    }

    fn part_list(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        ui.horizontal(|ui| {
            ui.heading("Parts");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.selectable_value(&mut self.flat_list, true, "List")
                    .on_hover_text("All parts and assemblies in number order");
                ui.selectable_value(&mut self.flat_list, false, "Structure").on_hover_text(
                    "Assemblies with their sub-assemblies and parts, in the revisions of the configuration chosen below",
                );
            });
        });
        ui.horizontal(|ui| {
            ui.label("Show");
            configuration_combo(
                ui,
                "configuration-parts",
                ui.available_width() - 8.0,
                &mut self.configuration,
                &self.baselines,
                &self.releases,
            );
        });
        ui.separator();
        let mut clicked = None;
        // A release shows only its own tree; parts made later or left out are not part of it.
        let release_only = self.configuration.starts_with("release:");
        let tree_rows: Vec<PartRow> = if release_only {
            self.parts.iter().filter(|row| row.shown.is_some()).cloned().collect()
        } else {
            Vec::new()
        };
        let view = PartListView {
            rows: self
                .parts
                .iter()
                .map(|row| (row.part.number.as_str(), row))
                .collect(),
            selected: self.selected.as_deref(),
            workspace_parts: &self.workspace_parts,
            build: false,
        };
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            if self.flat_list {
                for row in &self.parts {
                    ui.horizontal(|ui| part_row(ui, row, None, &view, &mut clicked, actions));
                }
            } else {
                let rows = if release_only { &tree_rows } else { &self.parts };
                for node in &part_tree(rows) {
                    tree_node(ui, egui::Id::new("part-tree"), node, &view, &mut clicked, actions);
                }
            }
        });
        if let Some(number) = clicked {
            if self.selected.as_ref() != Some(&number) {
                self.image_path = None;
                self.image = None;
            }
            self.selected = Some(number);
        }
    }

    fn details(&mut self, ui: &mut egui::Ui, context: &egui::Context, actions: &mut Vec<Action>) {
        if self.project.is_none() {
            ui.vertical_centered(|ui| {
                ui.add_space(ui.available_height() * 0.3);
                ui.heading("No project open");
                ui.add_space(8.0);
                if ui
                    .add(egui::Button::image_and_text(Icon::ProjectNew.image(24.0), "Create a new project…"))
                    .clicked()
                {
                    actions.push(Action::NewProject);
                }
                if ui
                    .add(egui::Button::image_and_text(Icon::ProjectOpen.image(24.0), "Open an existing project…"))
                    .clicked()
                {
                    actions.push(Action::OpenProject);
                }
            });
            return;
        }
        let Some(row) = self.selected_row().cloned() else {
            ui.centered_and_justified(|ui| ui.label("Create a part to begin"));
            return;
        };
        let part = row.part;
        ui.heading(format!("{} — {}", part.number, part.name));
        ui.horizontal(|ui| {
            for (title, tab) in [
                ("Info", Tab::Info),
                ("Files", Tab::Files),
                ("History", Tab::History),
                ("BOM", Tab::Bom),
                ("Where used", Tab::WhereUsed),
                ("Viewer", Tab::Viewer),
            ] {
                if ui.selectable_label(self.tab == tab, title).clicked() {
                    self.tab = tab;
                }
            }
        });
        ui.separator();
        let Some(revision) = row.shown else {
            if row.latest.is_some() {
                ui.label(format!(
                    "No revision in the configuration \"{}\"; choose Latest above the parts list to see it",
                    configuration_label(&self.configuration)
                ));
            } else {
                ui.label("No revision yet — check in the workspace to create A.1");
            }
            return;
        };
        let latest_note = row
            .latest
            .as_ref()
            .filter(|latest| latest.id != revision.id)
            .map(|latest| format!("{} ({:?})", latest.id, latest.state));
        let Some(project) = self.project.clone() else {
            return;
        };
        let revision_dir = project.revision_dir(&part.number, &revision.id);
        match self.tab {
            Tab::Info => {
                egui::Grid::new("info").num_columns(2).spacing([16.0, 6.0]).show(ui, |ui| {
                    let kind = match part.kind {
                        PartKind::Part => "Part",
                        PartKind::Assembly => "Assembly",
                    };
                    for (label, value) in [
                        ("Type", kind.to_owned()),
                        ("Description", part.description.clone()),
                        ("Workspace file", format!("{}.sc", part.file_stem)),
                        (
                            "Revision",
                            format!(
                                "{} ({:?}), {}",
                                revision.id,
                                revision.state,
                                configuration_label(&self.configuration)
                            ),
                        ),
                        ("Latest revision", latest_note.clone().unwrap_or_else(|| "the same".to_owned())),
                        ("Created", revision.created.clone()),
                        ("Comment", revision.comment.clone()),
                        (
                            "Checked out",
                            row.lock.as_ref().map_or("no".to_owned(), |path| format!("to {}", path.display())),
                        ),
                    ] {
                        ui.label(egui::RichText::new(label).strong());
                        ui.label(value);
                        ui.end_row();
                    }
                    if let Some(origin) = &part.origin {
                        ui.label(egui::RichText::new("From project").strong());
                        ui.horizontal(|ui| {
                            ui.add(Icon::ExternalProject.image(16.0));
                            ui.label(format!("{} ({})", origin.project_name, origin.project));
                        });
                        ui.end_row();
                        ui.label(egui::RichText::new("Release in use").strong());
                        ui.horizontal(|ui| {
                            ui.label(format!("{} — its release state is set by {}", origin.revision, origin.project_name));
                            if ui
                                .add(egui::Button::image_and_text(Icon::SwitchRelease.image(16.0), "Switch release…"))
                                .clicked()
                            {
                                actions.push(Action::SwitchRelease);
                            }
                        });
                        ui.end_row();
                    }
                });
            }
            Tab::Files => {
                // Manufacturing below a draggable separator, the engineering files above it.
                let height = ui.available_height();
                egui::TopBottomPanel::bottom("files-manufacturing")
                    .resizable(true)
                    .default_height(height * 0.55)
                    .height_range(80.0..=(height - 80.0).max(80.0))
                    .show_inside(ui, |ui| {
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.add(Icon::Manufacturing.image(16.0));
                            ui.label(egui::RichText::new("Manufacturing").strong());
                        });
                        self.manufacturing_tab(ui, &project, &part, actions);
                    });
                egui::CentralPanel::default().show_inside(ui, |ui| {
                    ui.label(egui::RichText::new("Engineering").strong());
                    egui::ScrollArea::vertical().id_salt("engineering-files").auto_shrink(false).show(ui, |ui| {
                        egui::Grid::new("files").num_columns(3).spacing([16.0, 6.0]).show(ui, |ui| {
                            for file in &revision.files {
                                file_name_label(ui, &revision_dir, file);
                                ui.label(
                                    egui::RichText::new(format!("SHA-256 {}", &file.sha256[..file.sha256.len().min(12)]))
                                        .monospace()
                                        .weak(),
                                );
                                if file.name.to_ascii_lowercase().ends_with(".sc") {
                                    if ui
                                        .add(egui::Button::image_and_text(Icon::OpenSolidCraft.image(16.0), "Open in SolidCraft"))
                                        .clicked()
                                    {
                                        actions.push(Action::OpenInSolidCraft);
                                    }
                                } else if ui.button("Open").clicked() {
                                    actions.push(Action::OpenFile(revision_dir.join(&file.name)));
                                }
                                ui.end_row();
                            }
                        });
                        let addenda = addenda::addenda(&project, &part.number, &revision.id).unwrap_or_default();
                        if !addenda.is_empty() || revision.state != RevisionState::InWork {
                            ui.add_space(10.0);
                            ui.horizontal(|ui| {
                                ui.add(Icon::Addendum.image(16.0));
                                ui.label(egui::RichText::new("Added after release").strong());
                                if !part.is_external()
                                    && revision.state != RevisionState::InWork
                                    && ui.small_button("Add…").on_hover_text("Add files to this released revision without revising it").clicked()
                                {
                                    actions.push(Action::AddAddendum);
                                }
                            });
                            if addenda.is_empty() {
                                ui.label(egui::RichText::new("None").weak());
                            }
                            let marker = egui::Color32::from_rgb(230, 81, 0);
                            let addenda_dir = addenda::addenda_dir(&project, &part.number, &revision.id);
                            egui::Grid::new("addenda").num_columns(4).spacing([16.0, 6.0]).show(ui, |ui| {
                                for item in &addenda {
                                    ui.label(&item.name);
                                    ui.label(egui::RichText::new("ADDED AFTER RELEASE").small().strong().color(marker));
                                    ui.label(format!("{} · {}", local_time(&item.added), item.user))
                                        .on_hover_text(format!("SHA-256 {}", item.sha256));
                                    if ui.button("Open").clicked() {
                                        actions.push(Action::OpenFile(addenda_dir.join(&item.name)));
                                    }
                                    ui.end_row();
                                    if !item.note.is_empty() {
                                        ui.label("");
                                        ui.label(egui::RichText::new(&item.note).italics());
                                        ui.end_row();
                                    }
                                }
                            });
                        }
                    });
                });
            }
            Tab::History => {
                egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                    ui.label(egui::RichText::new("Revisions").strong());
                    if let Ok(revisions) = project.revisions(&part.number) {
                        let latest = revisions.last().map(|revision| revision.id.clone());
                        let can_roll_back = self.selected_row().is_some_and(|row| row.lock.is_none());
                        egui::Grid::new("history").num_columns(5).striped(true).spacing([16.0, 4.0]).show(ui, |ui| {
                            for item in revisions.into_iter().rev() {
                                ui.label(egui::RichText::new(&item.id).strong());
                                ui.label(format!("{:?}", item.state));
                                ui.label(local_time(&item.created));
                                ui.label(&item.comment);
                                if Some(&item.id) != latest.as_ref()
                                    && ui
                                        .add_enabled(
                                            can_roll_back,
                                            egui::Button::image_and_text(Icon::RollBack.image(14.0), "Roll back…").small(),
                                        )
                                        .on_hover_text(format!("Bring {} back as the next revision", item.id))
                                        .on_disabled_hover_text("Check the part in first")
                                        .clicked()
                                {
                                    actions.push(Action::RollBack(Some(item.id.clone())));
                                }
                                ui.end_row();
                            }
                        });
                    }
                    ui.add_space(8.0);
                    ui.label(egui::RichText::new("History log").strong());
                    let events = project.history(&part.number).unwrap_or_default();
                    if events.is_empty() {
                        ui.label(egui::RichText::new("No events recorded yet (parts made by older versions start logging now)").weak());
                    }
                    egui::Grid::new("history-log").num_columns(5).striped(true).spacing([12.0, 4.0]).show(ui, |ui| {
                        for heading in ["Time", "User", "Action", "Rev", "Details"] {
                            ui.label(egui::RichText::new(heading).strong());
                        }
                        ui.end_row();
                        for event in events.iter().rev() {
                            ui.label(local_time(&event.time));
                            ui.label(&event.user);
                            ui.label(event.action.label());
                            ui.label(&event.revision);
                            let mut details = event.comment.clone();
                            if !event.workspace.is_empty() {
                                details = format!("{details} [{}]", event.workspace).trim().to_owned();
                            }
                            let response = ui.label(details);
                            if !event.files.is_empty() {
                                response.on_hover_text(
                                    event
                                        .files
                                        .iter()
                                        .map(|file| format!("{}  {}", file.name, file.sha256))
                                        .collect::<Vec<_>>()
                                        .join("\n"),
                                );
                            }
                            ui.end_row();
                        }
                    });
                });
            }
            Tab::Bom => {
                let lines = self
                    .selected_row()
                    .map(|top| bom_lines(top, &self.parts))
                    .unwrap_or_default();
                let mut select = None;
                if lines.len() <= 1 {
                    ui.label("No BOM entries");
                } else {
                    ui.horizontal(|ui| {
                        let depth = lines.iter().map(|line| line.level).max().unwrap_or(0);
                        ui.label(format!("{} line(s), {depth} level(s)", lines.len() - 1));
                        if ui
                            .add(egui::Button::image_and_text(Icon::ExportCsv.image(16.0), "Export CSV…"))
                            .on_hover_text("Save this indented BOM as a CSV file")
                            .clicked()
                        {
                            actions.push(Action::ExportBomCsv);
                        }
                    });
                    ui.add_space(4.0);
                    egui::ScrollArea::both().auto_shrink(false).show(ui, |ui| {
                        egui::Grid::new("bom").num_columns(6).striped(true).spacing([16.0, 4.0]).show(ui, |ui| {
                            for title in ["Level", "Number", "Name", "Revision", "Qty", "Total"] {
                                ui.label(egui::RichText::new(title).strong());
                            }
                            ui.end_row();
                            for line in lines.iter().skip(1) {
                                ui.label(line.level.to_string());
                                ui.horizontal(|ui| {
                                    ui.add_space(18.0 * (line.level - 1) as f32);
                                    let icon = if line.kind == "Assembly" { Icon::Assembly } else { Icon::Part };
                                    ui.add(icon.image(16.0));
                                    if line.kind.is_empty() {
                                        ui.label(&line.number);
                                    } else if ui.link(&line.number).on_hover_text("Select this part").clicked() {
                                        select = Some(line.number.clone());
                                    }
                                });
                                ui.label(&line.name);
                                ui.label(if line.state.is_empty() {
                                    line.revision.clone()
                                } else {
                                    format!("{} ({})", line.revision, line.state)
                                });
                                ui.label(format!("× {}", line.qty));
                                ui.label(line.total.to_string());
                                ui.end_row();
                            }
                        });
                    });
                }
                if let Some(number) = select {
                    self.selected = Some(number);
                    self.image_path = None;
                    self.image = None;
                }
            }
            Tab::WhereUsed => {
                if self.where_used.as_ref().is_none_or(|(number, _)| number != &part.number) {
                    let report = external::where_used_report(&project, &part.number, &external::known_projects())
                        .map_err(|error| format!("{error:#}"));
                    self.where_used = Some((part.number.clone(), report));
                }
                let here = project.root().canonicalize().unwrap_or_else(|_| project.root().to_path_buf());
                let mut select = None;
                match self.where_used.as_ref().map(|(_, report)| report) {
                    Some(Err(error)) => {
                        ui.label(format!("Could not search: {error}"));
                    }
                    Some(Ok(lines)) if lines.is_empty() => {
                        ui.label("No assembly uses this part, here or in the other known projects.");
                    }
                    Some(Ok(lines)) => {
                        ui.label(
                            egui::RichText::new(
                                "Assemblies using this part at every level, here and in the other projects opened on this computer. Faded: only older revisions use it.",
                            )
                            .small()
                            .weak(),
                        );
                        ui.add_space(4.0);
                        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                            egui::Grid::new("where-used").num_columns(3).striped(true).spacing([16.0, 4.0]).show(ui, |ui| {
                                for line in lines {
                                    let in_this_project = line.project.canonicalize().is_ok_and(|path| path == here);
                                    ui.horizontal(|ui| {
                                        ui.add_space(18.0 * line.level as f32);
                                        if line.copy {
                                            ui.add(Icon::ExternalProject.image(16.0));
                                            ui.label(egui::RichText::new(&line.project_name).strong())
                                                .on_hover_text(line.project.display().to_string());
                                        } else {
                                            ui.add(Icon::Assembly.image(16.0));
                                        }
                                        let mut text = egui::RichText::new(format!("{}  {}", line.number, line.name));
                                        if !line.latest {
                                            text = text.weak();
                                        }
                                        if in_this_project && !line.copy {
                                            if ui.link(text).on_hover_text("Select it").clicked() {
                                                select = Some(line.number.clone());
                                            }
                                        } else {
                                            ui.label(text);
                                        }
                                    });
                                    ui.label(if line.copy {
                                        if line.revisions.is_empty() {
                                            "original".to_owned()
                                        } else {
                                            format!("copy, uses {}", line.revisions.join(", "))
                                        }
                                    } else {
                                        line.revisions.join(", ")
                                    });
                                    ui.label(egui::RichText::new(&line.project_name).weak());
                                    ui.end_row();
                                }
                            });
                        });
                    }
                    None => {}
                }
                if let Some(number) = select {
                    self.selected = Some(number);
                    self.image_path = None;
                    self.image = None;
                }
            }
            Tab::Viewer => {
                let mesh = revision_dir.join("model.3mf");
                let has_mesh = mesh.is_file();
                ui.horizontal(|ui| {
                    if ui.selectable_label(!self.show_3d, "ISO PNG").clicked() {
                        self.show_3d = false;
                    }
                    if has_mesh && ui.selectable_label(self.show_3d, "Interactive 3D").clicked() {
                        self.show_3d = true;
                    }
                });
                if has_mesh && self.show_3d {
                    viewer::show(
                        ui,
                        &mesh,
                        &mut self.viewer_angle,
                        &mut self.viewer_tilt,
                        &mut self.viewer_zoom,
                    );
                } else {
                    self.draw_preview(ui, context, &part.number, &revision);
                }
            }
        }
    }

    fn dialogs(&mut self, context: &egui::Context) {
        self.new_project_dialog(context);
        self.new_part_dialog(context);
        self.new_assembly_dialog(context);
        self.step_import_dialog(context);
        self.baseline_dialog(context);
        self.open_choice_dialog(context);
        self.removal_dialog(context);
        self.release_dialog(context);
        self.roll_back_dialog(context);
        self.use_from_dialog(context);
        self.switch_release_dialog(context);
        self.status_window(context);
        self.settings_dialog(context);
        self.verify_window(context);
        self.addendum_dialog(context);
        self.mfg_new_dialog(context);
        self.document_dialog(context);
        self.document_delete_dialog(context);
        self.build_delete_dialog(context);
        self.move_to_build_dialog(context);
        self.wipe_dialog(context);
    }

    fn wipe_dialog(&mut self, context: &egui::Context) {
        let Some((workspace, preview)) = self.wipe.take() else {
            return;
        };
        let mut open = true;
        let mut confirm = false;
        let mut cancel = false;
        let warning = egui::Color32::from_rgb(198, 40, 40);
        egui::Window::new("Wipe workspace")
            .open(&mut open)
            .collapsible(false)
            .default_width(520.0)
            .show(context, |ui| {
                ui.label(egui::RichText::new(workspace.display().to_string()).strong());
                ui.label(format!(
                    "Deletes {} tracked file(s) and unlocks {} part(s): {}. The project is not changed.",
                    preview.tracked,
                    preview.parts.len(),
                    preview.parts.join(", ")
                ));
                let list = |ui: &mut egui::Ui, title: &str, files: &[PathBuf]| {
                    if files.is_empty() {
                        return;
                    }
                    ui.add_space(4.0);
                    ui.label(egui::RichText::new(title).color(warning));
                    egui::ScrollArea::vertical().id_salt(title).max_height(140.0).show(ui, |ui| {
                        for file in files {
                            let name = file.display().to_string();
                            let text = if name.to_ascii_lowercase().ends_with(".sc") {
                                egui::RichText::new(format!("{name}  (SolidCraft model)")).strong()
                            } else {
                                egui::RichText::new(name)
                            };
                            ui.label(text);
                        }
                    });
                };
                list(ui, "Changes that were never checked in (they are lost):", &preview.changed);
                list(ui, "Files rust-edm doesn't track (new models included):", &preview.untracked);
                ui.add_space(6.0);
                ui.label(egui::RichText::new("Close SolidCraft first, or it may save the files back.").weak());
                ui.horizontal(|ui| {
                    if ui.add(egui::Button::image_and_text(Icon::Wipe.image(16.0), "Wipe")).clicked() {
                        confirm = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
        if !open || cancel {
            return;
        }
        if !confirm {
            self.wipe = Some((workspace, preview));
            return;
        }
        let Some(project) = &self.project else {
            return;
        };
        self.message = match wipe_workspace(project, &workspace) {
            Ok(wiped) => format!(
                "Wiped {}: {} file(s) deleted, {} part(s) unlocked",
                workspace.display(),
                wiped.tracked + wiped.untracked.len(),
                wiped.parts.len()
            ),
            Err(error) => format!("Could not wipe the workspace: {error:#}"),
        };
        self.reload();
    }

    fn move_to_build_dialog(&mut self, context: &egui::Context) {
        let Some(dialog) = self.move_to_build.take() else {
            return;
        };
        let mut open = true;
        let mut confirm = false;
        let mut cancel = false;
        let warning = egui::Color32::from_rgb(198, 40, 40);
        egui::Window::new("Move to Build")
            .open(&mut open)
            .collapsible(false)
            .default_width(460.0)
            .show(context, |ui| {
                ui.label(egui::RichText::new(&dialog.title).strong());
                if !dialog.category.is_empty() {
                    ui.label(format!("Tagged as {}.", dialog.category));
                }
                if dialog.blockers.is_empty() {
                    ui.label("Its latest revision's files, name and description become a new Build item, which has no release. The part is then deleted here (moved to deleted/, where it can be restored); its history stays there.");
                } else {
                    for blocker in &dialog.blockers {
                        ui.label(egui::RichText::new(format!("Cannot move: {blocker}.")).color(warning));
                    }
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(dialog.blockers.is_empty(), egui::Button::image_and_text(Icon::Move.image(16.0), "Move to Build"))
                        .clicked()
                    {
                        confirm = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
        if !open || cancel {
            return;
        }
        if !confirm {
            self.move_to_build = Some(dialog);
            return;
        }
        let Some(project) = &self.project else {
            return;
        };
        match build::move_to_build(project, &dialog.number) {
            Ok(item) => {
                self.message = format!("Moved {} to Build as {} {}", dialog.number, item.number, item.name);
                self.build_selected = Some(item.number);
                self.reload();
            }
            Err(error) => {
                self.message = format!("Could not move {}: {error:#}", dialog.number);
                self.reload();
            }
        }
    }

    /// The Build tab's left panel: the Build items.
    fn build_list(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        ui.horizontal(|ui| {
            ui.add(Icon::Build.image(20.0));
            ui.heading("Build");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.selectable_value(&mut self.build_flat_list, true, "List")
                    .on_hover_text("All Build items in number order");
                ui.selectable_value(&mut self.build_flat_list, false, "Structure")
                    .on_hover_text("Build assemblies with their sub-assemblies and parts");
            });
        });
        ui.label(egui::RichText::new("Fixtures, protective plates, holding devices").small().weak());
        ui.separator();
        if self.build_rows.is_empty() {
            ui.label("No Build items yet.");
            ui.add_space(6.0);
            if ui.add(egui::Button::image_and_text(Icon::PartNew.image(16.0), "New part…")).clicked() {
                actions.push(Action::BuildNewPart);
            }
            if ui.add(egui::Button::image_and_text(Icon::ImportStep.image(16.0), "Import STEP…")).clicked() {
                actions.push(Action::BuildImportStep);
            }
            return;
        }
        let mut clicked = None;
        let view = PartListView {
            rows: self.build_rows.iter().map(|row| (row.part.number.as_str(), row)).collect(),
            selected: self.build_selected.as_deref(),
            workspace_parts: &self.workspace_parts,
            build: true,
        };
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            if self.build_flat_list {
                for row in &self.build_rows {
                    ui.horizontal(|ui| part_row(ui, row, None, &view, &mut clicked, actions));
                }
            } else {
                for node in &part_tree(&self.build_rows) {
                    tree_node(ui, egui::Id::new("build-tree"), node, &view, &mut clicked, actions);
                }
            }
        });
        if let Some(number) = clicked {
            if self.build_selected.as_ref() != Some(&number) {
                self.image_path = None;
                self.image = None;
            }
            self.build_selected = Some(number);
        }
    }

    /// The Build tab's centre: Info, Files and Viewer of the chosen Build item.
    fn build_details(&mut self, ui: &mut egui::Ui, context: &egui::Context, actions: &mut Vec<Action>) {
        let (Some(area), Some(row)) = (self.build.clone(), self.build_row().cloned()) else {
            ui.centered_and_justified(|ui| {
                ui.label("Create a Build item or import a STEP file to begin. Build items have no release process.")
            });
            return;
        };
        let part = row.part;
        ui.heading(format!("{} — {}", part.number, part.name));
        ui.horizontal(|ui| {
            for (title, tab) in [("Info", Tab::Info), ("Files", Tab::Files), ("Viewer", Tab::Viewer)] {
                if ui.selectable_label(self.build_tab == tab, title).clicked() {
                    self.build_tab = tab;
                }
            }
        });
        ui.separator();
        let Some(revision) = row.latest else {
            ui.label("This item has no files yet.");
            return;
        };
        let directory = area.revision_dir(&part.number, &revision.id);
        match self.build_tab {
            Tab::Files => {
                egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                    egui::Grid::new("build-files").num_columns(4).spacing([16.0, 6.0]).show(ui, |ui| {
                        for file in &revision.files {
                            file_name_label(ui, &directory, file);
                            ui.label(
                                egui::RichText::new(format!("SHA-256 {}", &file.sha256[..file.sha256.len().min(12)]))
                                    .monospace()
                                    .weak(),
                            );
                            if file.name.to_ascii_lowercase().ends_with(".sc") {
                                if ui
                                    .add(egui::Button::image_and_text(Icon::OpenSolidCraft.image(16.0), "Open in SolidCraft"))
                                    .clicked()
                                {
                                    actions.push(Action::BuildOpenInSolidCraft);
                                }
                            } else if ui.button("Open").clicked() {
                                actions.push(Action::OpenFile(directory.join(&file.name)));
                            }
                            let generated = matches!(file.name.as_str(), "model.sc" | "model.3mf" | "iso.png");
                            if !generated
                                && ui
                                    .add(egui::Button::image_and_text(Icon::Delete.image(14.0), "Remove").small())
                                    .on_hover_text("Remove this file from the Build item")
                                    .clicked()
                            {
                                actions.push(Action::BuildRemoveFile(file.name.clone()));
                            } else if generated {
                                ui.label("");
                            }
                            ui.end_row();
                        }
                    });
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.add(egui::Button::image_and_text(Icon::AddFiles.image(16.0), "Add / replace files…")).clicked() {
                            actions.push(Action::BuildAddFiles);
                        }
                        if ui.add(egui::Button::image_and_text(Icon::OpenFolder.image(16.0), "Open folder")).clicked() {
                            actions.push(Action::BuildOpenFolder);
                        }
                    });
                });
            }
            Tab::Viewer => {
                let mesh = directory.join("model.3mf");
                let has_mesh = mesh.is_file();
                ui.horizontal(|ui| {
                    if ui.selectable_label(!self.show_3d, "ISO PNG").clicked() {
                        self.show_3d = false;
                    }
                    if has_mesh && ui.selectable_label(self.show_3d, "Interactive 3D").clicked() {
                        self.show_3d = true;
                    }
                });
                if has_mesh && self.show_3d {
                    viewer::show(ui, &mesh, &mut self.viewer_angle, &mut self.viewer_tilt, &mut self.viewer_zoom);
                } else {
                    self.draw_preview_in(ui, context, &directory);
                }
            }
            _ => {
                egui::Grid::new("build-info").num_columns(2).spacing([16.0, 6.0]).show(ui, |ui| {
                    let kind = match part.kind {
                        PartKind::Part => "Part",
                        PartKind::Assembly => "Assembly",
                    };
                    for (label, value) in [
                        ("Type", kind.to_owned()),
                        ("Description", part.description.clone()),
                        ("Created", local_time(&revision.created)),
                        ("Files", revision.files.len().to_string()),
                        ("Release", "none (Build items are changed in place)".to_owned()),
                        ("Folder", directory.display().to_string()),
                    ] {
                        ui.label(egui::RichText::new(label).strong());
                        ui.label(value);
                        ui.end_row();
                    }
                    if !revision.bom.is_empty() {
                        ui.label(egui::RichText::new("Uses").strong());
                        ui.label(
                            revision
                                .bom
                                .iter()
                                .map(|entry| format!("{} ×{}", entry.number, entry.qty))
                                .collect::<Vec<_>>()
                                .join(", "),
                        );
                        ui.end_row();
                    }
                });
            }
        }
    }

    fn build_delete_dialog(&mut self, context: &egui::Context) {
        let Some(number) = self.build_delete.clone() else {
            return;
        };
        let blockers = self
            .build
            .as_ref()
            .and_then(|area| area.delete_blockers(&number).ok())
            .unwrap_or_default();
        let mut open = true;
        let mut confirm = false;
        let mut cancel = false;
        egui::Window::new("Delete Build item")
            .open(&mut open)
            .collapsible(false)
            .show(context, |ui| {
                ui.label(format!("Delete {number}?"));
                if blockers.is_empty() {
                    ui.label(egui::RichText::new("It is moved to build/deleted/ in the project folder; its number is not reused.").small());
                } else {
                    ui.label(
                        egui::RichText::new(format!("It cannot be deleted because {}.", blockers.join(" and ")))
                            .color(egui::Color32::from_rgb(198, 40, 40)),
                    );
                }
                if let Some((with_contents, plan)) = &mut self.build_delete_contents {
                    ui.checkbox(with_contents, "Also delete the parts and sub-assemblies it contains")
                        .on_hover_text("Items that are used by other assemblies stay");
                    if *with_contents {
                        delete_tree_preview(ui, plan);
                    }
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(blockers.is_empty(), egui::Button::image_and_text(Icon::Delete.image(16.0), "Delete"))
                        .clicked()
                    {
                        confirm = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
        if !open || cancel {
            self.build_delete = None;
            self.build_delete_contents = None;
            return;
        }
        if !confirm {
            return;
        }
        self.build_delete = None;
        let with_contents = self.build_delete_contents.take().is_some_and(|(with_contents, _)| with_contents);
        let Some(area) = self.build.clone() else {
            return;
        };
        self.message = if with_contents {
            match area.delete_tree(&number) {
                Ok((deleted, kept)) => delete_tree_message(&deleted, &kept, "build/deleted/"),
                Err(error) => format!("Could not delete {number}: {error:#}"),
            }
        } else {
            match area.delete_part(&number) {
                Ok(target) => format!("Deleted {number}; it was moved to {}", target.display()),
                Err(error) => format!("Could not delete {number}: {error:#}"),
            }
        };
        self.image_path = None;
        self.image = None;
        self.reload_build();
    }

    /// The Project tab's left panel: the document categories.
    fn docs_panel(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.add(Icon::Document.image(20.0));
            ui.heading("Documents");
        });
        ui.separator();
        for category in DocCategory::ALL {
            let count = self.doc_counts.get(&category).copied().unwrap_or(0);
            let text = egui::RichText::new(format!("{}  ({count})", category.title())).size(15.0);
            if ui.selectable_label(self.doc_category == category, text).clicked() && self.doc_category != category {
                self.doc_category = category;
                self.doc_selected = None;
                self.reload_docs();
            }
            ui.add_space(2.0);
        }
        ui.add_space(8.0);
        ui.label(egui::RichText::new("Project-level files without revisions or release. Parts and assemblies are on the Design, Make and Build tabs.").small().weak());
    }

    /// The Project tab's centre: the documents of the chosen category.
    fn docs_view(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        let Some(project) = &self.project else {
            return;
        };
        let category = self.doc_category;
        ui.horizontal(|ui| {
            ui.heading(category.title());
            if ui.add(egui::Button::image_and_text(Icon::AddFiles.image(16.0), "Add…")).clicked() {
                actions.push(Action::AddDocuments);
            }
            if ui
                .add(egui::Button::image_and_text(Icon::OpenFolder.image(16.0), "Open folder"))
                .on_hover_text("Show the folder of this category in the file manager (it is created if missing)")
                .clicked()
            {
                actions.push(Action::OpenDocsFolder);
            }
        });
        ui.label(egui::RichText::new(docs::category_dir(project, category).display().to_string()).small().weak());
        ui.separator();
        if self.docs.is_empty() {
            ui.label("No documents yet. Use Add to copy files here (PDF, office documents, reports, …).");
            return;
        }
        let mut chosen = None;
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            egui::Grid::new("documents").num_columns(6).striped(true).spacing([14.0, 6.0]).show(ui, |ui| {
                for heading in ["Name", "Date", "User", "Note", "", ""] {
                    ui.label(egui::RichText::new(heading).strong());
                }
                ui.end_row();
                for document in &self.docs {
                    let selected = self.doc_selected.as_ref() == Some(&document.name);
                    let response = ui.selectable_label(selected, &document.name).on_hover_text(format!("SHA-256 {}", document.sha256));
                    if response.clicked() {
                        chosen = Some(document.name.clone());
                    }
                    if response.double_clicked() {
                        actions.push(Action::OpenFile(docs::document_path(project, category, &document.name)));
                    }
                    ui.label(if document.added.is_empty() { String::new() } else { local_time(&document.added) });
                    ui.label(&document.user);
                    let mut note = egui::RichText::new(&document.note);
                    if document.user.is_empty() {
                        note = note.weak().italics();
                    }
                    let note = ui.label(note);
                    if !document.replaced.is_empty() {
                        note.on_hover_text(format!("Replaced {} time(s); older versions are in .replaced/", document.replaced.len()));
                    }
                    ui.horizontal(|ui| {
                        if ui.button("Open").clicked() {
                            actions.push(Action::OpenFile(docs::document_path(project, category, &document.name)));
                        }
                        if ui
                            .add(egui::Button::image(Icon::OpenFolder.image(14.0)))
                            .on_hover_text("Open folder: show the file in the file manager, e.g. when no app opens this file type")
                            .clicked()
                        {
                            actions.push(Action::OpenDocsFolder);
                        }
                        if ui.button("Replace…").clicked() {
                            actions.push(Action::ReplaceDocument(category, document.name.clone()));
                        }
                    });
                    if ui.add(egui::Button::image_and_text(Icon::Delete.image(14.0), "Delete")).clicked() {
                        actions.push(Action::DeleteDocument(category, document.name.clone()));
                    }
                    ui.end_row();
                }
            });
        });
        if let Some(name) = chosen {
            self.doc_selected = Some(name);
        }
    }

    fn document_dialog(&mut self, context: &egui::Context) {
        let Some(mut dialog) = self.doc_dialog.take() else {
            return;
        };
        let Some(project) = &self.project else {
            return;
        };
        let existing: BTreeSet<String> = docs::documents(project, dialog.category)
            .unwrap_or_default()
            .into_iter()
            .map(|document| document.name)
            .collect();
        let file_name = |path: &PathBuf| path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        let mut open = true;
        let mut confirm = false;
        let mut cancel = false;
        let warning = egui::Color32::from_rgb(230, 81, 0);
        let title = match &dialog.replace {
            Some(name) => format!("Replace {name}"),
            None => format!("Add to {}", dialog.category.title()),
        };
        egui::Window::new(title)
            .open(&mut open)
            .collapsible(false)
            .default_width(480.0)
            .show(context, |ui| {
                let mut replacing = 0;
                for file in &dialog.files {
                    let name = file_name(file);
                    ui.horizontal(|ui| {
                        ui.label(file.display().to_string());
                        if let Some(target) = &dialog.replace {
                            ui.label(egui::RichText::new(format!("replaces {target}")).color(warning));
                            replacing += 1;
                        } else if existing.contains(&name) {
                            ui.label(egui::RichText::new("exists already: replaces it").color(warning));
                            replacing += 1;
                        }
                    });
                }
                if replacing > 0 {
                    ui.label(egui::RichText::new("Replaced documents keep their older file in .replaced/.").small());
                }
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label("Note");
                    ui.add(egui::TextEdit::singleline(&mut dialog.note).desired_width(360.0).hint_text("e.g. customer revision 3"));
                });
                if let Some(error) = &dialog.error {
                    ui.label(egui::RichText::new(error).color(egui::Color32::from_rgb(198, 40, 40)));
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let label = if replacing == dialog.files.len() { "Replace" } else if replacing > 0 { "Add and replace" } else { "Add" };
                    if ui.button(label).clicked() {
                        confirm = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
        if !open || cancel {
            return;
        }
        if !confirm {
            self.doc_dialog = Some(dialog);
            return;
        }
        let category = dialog.category;
        let result = (|| -> Result<usize> {
            if let Some(target) = &dialog.replace {
                docs::replace_document(project, category, target, &dialog.files[0], &dialog.note)?;
                return Ok(1);
            }
            let (replace, add): (Vec<PathBuf>, Vec<PathBuf>) =
                dialog.files.iter().cloned().partition(|file| existing.contains(&file_name(file)));
            if !add.is_empty() {
                docs::add_documents(project, category, &add, &dialog.note)?;
            }
            for file in &replace {
                docs::replace_document(project, category, &file_name(file), file, &dialog.note)?;
            }
            Ok(dialog.files.len())
        })();
        match result {
            Ok(count) => {
                self.message = format!("Stored {count} document(s) in {}", category.title());
                self.doc_selected = dialog.replace.clone().or_else(|| dialog.files.first().map(file_name));
                self.reload_docs();
            }
            Err(error) => {
                dialog.error = Some(format!("{error:#}"));
                self.doc_dialog = Some(dialog);
                self.reload_docs();
            }
        }
    }

    fn document_delete_dialog(&mut self, context: &egui::Context) {
        let Some((category, name)) = self.doc_delete.clone() else {
            return;
        };
        let mut open = true;
        let mut confirm = false;
        let mut cancel = false;
        egui::Window::new("Delete document")
            .open(&mut open)
            .collapsible(false)
            .show(context, |ui| {
                ui.label(format!("Delete {name} from {}?", category.title()));
                ui.label(egui::RichText::new("It is moved, with its older versions, to deleted/docs/ in the project folder.").small());
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.add(egui::Button::image_and_text(Icon::Delete.image(16.0), "Delete")).clicked() {
                        confirm = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
        if !open || cancel {
            self.doc_delete = None;
            return;
        }
        if !confirm {
            return;
        }
        self.doc_delete = None;
        let Some(project) = &self.project else {
            return;
        };
        self.message = match docs::delete_document(project, category, &name) {
            Ok(target) => format!("Deleted {name}; it was moved to {}", target.display()),
            Err(error) => format!("Could not delete {name}: {error:#}"),
        };
        self.reload_docs();
    }

    /// Opens the release form of the shown released revision, writing it first when missing
    /// (revisions released before release forms existed).
    fn open_release_form(&mut self) {
        let (Some(project), Some(row)) = (&self.project, self.selected_row()) else {
            return;
        };
        let Some(revision) = row.shown.as_ref().filter(|r| r.state == RevisionState::Released) else {
            self.message = "Only released revisions have a release form".to_owned();
            return;
        };
        let number = row.part.number.clone();
        let form = project.revision_dir(&number, &revision.id).join(release::FORM_FILE);
        let mut note = String::new();
        if !form.is_file() {
            match release::write_release_record(project, &number, &revision.id) {
                Ok(record) => {
                    note = format!(" (created now; {})", record.signing.describe());
                }
                Err(error) => {
                    self.message = format!("Could not write the release form: {error:#}");
                    return;
                }
            }
        }
        self.message = match open_with_default(&form) {
            Ok(()) => format!("Opened {}{note}", form.display()),
            Err(error) => format!("Could not open {}: {error:#}", form.display()),
        };
    }

    fn settings_dialog(&mut self, context: &egui::Context) {
        let Some(mut dialog) = self.settings.take() else {
            return;
        };
        let mut open = true;
        let mut save = false;
        let mut cancel = false;
        let login = rust_edm::core::history::current_user("");
        egui::Window::new("Project settings")
            .open(&mut open)
            .collapsible(false)
            .default_width(520.0)
            .show(context, |ui| {
                egui::Grid::new("settings").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                    ui.label("Your name");
                    ui.add(egui::TextEdit::singleline(&mut dialog.user).hint_text(&login).desired_width(320.0))
                        .on_hover_text("Recorded in the history log and as 'released by' on release forms; your login name when empty");
                    ui.end_row();
                    ui.label("GPG signing key");
                    ui.vertical(|ui| {
                        let selected = if dialog.gpg_key.is_empty() {
                            "None (unsigned release forms)".to_owned()
                        } else {
                            dialog.gpg_key.clone()
                        };
                        egui::ComboBox::from_id_salt("gpg-key")
                            .width(320.0)
                            .selected_text(selected)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut dialog.gpg_key, String::new(), "None (unsigned release forms)");
                                if let Ok(keys) = &dialog.keys {
                                    for (fingerprint, uid) in keys {
                                        ui.selectable_value(&mut dialog.gpg_key, fingerprint.clone(), format!("{uid}  {fingerprint}"));
                                    }
                                }
                            });
                        match &dialog.keys {
                            Ok(keys) if keys.is_empty() => {
                                ui.label(egui::RichText::new("gpg has no secret keys; create one with gpg --full-generate-key").small().weak());
                            }
                            Ok(_) => {}
                            Err(error) => {
                                ui.label(egui::RichText::new(format!("Could not list GPG keys: {error}")).small().weak());
                            }
                        }
                    });
                    ui.end_row();
                    ui.label("SolidCraft app");
                    ui.vertical(|ui| {
                        let hint = dialog.solidcraft_found.clone().unwrap_or_else(|| "solidcraft %F".to_owned());
                        ui.horizontal(|ui| {
                            ui.add(egui::TextEdit::singleline(&mut dialog.solidcraft_app).hint_text(hint).desired_width(260.0))
                                .on_hover_text("Command that starts the SolidCraft desktop application (e.g. a new AppImage version); the file is added at the end. Found through its desktop entry when empty");
                            if ui.button("Choose…").clicked() {
                                if let Some(path) = rfd::FileDialog::new().set_title("SolidCraft program").pick_file() {
                                    dialog.solidcraft_app = path.display().to_string();
                                }
                            }
                            if ui
                                .add_enabled(dialog.solidcraft_found.is_some(), egui::Button::new("Use found"))
                                .on_hover_text("Take the command of the installed desktop entry")
                                .clicked()
                            {
                                dialog.solidcraft_app = dialog.solidcraft_found.clone().unwrap_or_default();
                            }
                        });
                        let found = match &dialog.solidcraft_found {
                            Some(found) => format!("Found: {found}"),
                            None => "No SolidCraft desktop entry found".to_owned(),
                        };
                        ui.label(egui::RichText::new(found).small().weak());
                    });
                    ui.end_row();
                    ui.label("SolidCraft CLI");
                    ui.horizontal(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut dialog.solidcraft_cli).hint_text("solidcraft-cli").desired_width(260.0))
                            .on_hover_text("Command line tool that renders previews and builds assemblies; solidcraft-cli when empty");
                        if ui.button("Choose…").clicked() {
                            if let Some(path) = rfd::FileDialog::new().set_title("SolidCraft command line tool").pick_file() {
                                dialog.solidcraft_cli = path.display().to_string();
                            }
                        }
                    });
                    ui.end_row();
                    ui.label("PrusaSlicer");
                    ui.vertical(|ui| {
                        ui.horizontal(|ui| {
                            ui.add(egui::TextEdit::singleline(&mut dialog.prusaslicer).hint_text(slicer::DEFAULT_PRUSASLICER).desired_width(260.0))
                                .on_hover_text(format!("Program (command line) that opens 3MF files for the manufacturing work folder; the file is added at the end. {} when empty", slicer::DEFAULT_PRUSASLICER));
                            if ui.button("Choose…").clicked() {
                                if let Some(path) = rfd::FileDialog::new().set_title("PrusaSlicer program").pick_file() {
                                    dialog.prusaslicer = path.display().to_string();
                                }
                            }
                            if ui
                                .add_enabled(dialog.prusaslicer_found.is_some(), egui::Button::new("Use found"))
                                .on_hover_text("Take the command of the installed desktop entry or of prusa-slicer on the PATH")
                                .clicked()
                            {
                                dialog.prusaslicer = dialog.prusaslicer_found.clone().unwrap_or_default();
                            }
                        });
                        let found = match &dialog.prusaslicer_found {
                            Some(found) => format!("Found: {found}"),
                            None => "No desktop entry or prusa-slicer on the PATH found".to_owned(),
                        };
                        ui.label(egui::RichText::new(found).small().weak());
                    });
                    ui.end_row();
                    ui.label("FreeCAD fallback");
                    ui.vertical(|ui| {
                        ui.checkbox(&mut dialog.freecad_fallback, "Make model.3mf with FreeCAD when SolidCraft's 3MF export fails or times out")
                            .on_hover_text("Only for parts that are one imported STEP body; the Files tab marks such a model.3mf \"made with FreeCAD\"");
                        ui.horizontal(|ui| {
                            ui.add_enabled(
                                dialog.freecad_fallback,
                                egui::TextEdit::singleline(&mut dialog.freecad_cli).hint_text(freecad::DEFAULT_FREECAD_CLI).desired_width(260.0),
                            )
                            .on_hover_text(format!("FreeCAD command line tool (FreeCADCmd) that runs headless; {} when empty", freecad::DEFAULT_FREECAD_CLI));
                            if ui.add_enabled(dialog.freecad_fallback, egui::Button::new("Choose…")).clicked() {
                                if let Some(path) = rfd::FileDialog::new().set_title("FreeCAD command line tool (FreeCADCmd)").pick_file() {
                                    dialog.freecad_cli = path.display().to_string();
                                }
                            }
                        });
                    });
                    ui.end_row();
                    ui.label("STEP import jobs");
                    ui.horizontal(|ui| {
                        ui.add(egui::DragValue::new(&mut dialog.import_jobs).range(0..=64))
                            .on_hover_text("Parts imported at the same time, each with its own SolidCraft / FreeCAD run; 1 imports them one after another. The EDM_IMPORT_JOBS environment variable overrides this.");
                        let automatic = std::thread::available_parallelism()
                            .map_or(1, |cores| cores.get())
                            .min(rust_edm::core::step_import::MAX_AUTO_JOBS);
                        ui.label(egui::RichText::new(if dialog.import_jobs == 0 {
                            format!("automatic: {automatic} (CPU cores, at most {})", rust_edm::core::step_import::MAX_AUTO_JOBS)
                        } else {
                            "0 = automatic".to_owned()
                        }).small().weak());
                    });
                    ui.end_row();
                });
                ui.add_space(4.0);
                ui.label(egui::RichText::new("With a key, every release signs its release manifest; gpg asks for your passphrase in its usual window. Without a key the release form is unsigned.").small());
                if let Some(error) = &dialog.error {
                    ui.label(egui::RichText::new(error).color(egui::Color32::from_rgb(198, 40, 40)));
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button("Save").clicked() {
                        save = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
        if !open || cancel {
            return;
        }
        if !save {
            self.settings = Some(dialog);
            return;
        }
        let Some(project) = &mut self.project else {
            return;
        };
        let mut config = project.config.clone();
        config.user = dialog.user.trim().to_owned();
        config.gpg_key = dialog.gpg_key.trim().to_owned();
        config.prusaslicer = dialog.prusaslicer.trim().to_owned();
        config.freecad_fallback = dialog.freecad_fallback;
        config.freecad_cli = dialog.freecad_cli.trim().to_owned();
        config.import_jobs = dialog.import_jobs;
        config.solidcraft_app = dialog.solidcraft_app.trim().to_owned();
        config.solidcraft_cli = match dialog.solidcraft_cli.trim() {
            "" => ProjectConfig::default().solidcraft_cli,
            command => command.to_owned(),
        };
        match project.save_config(config) {
            Ok(()) => self.message = format!("Saved the project settings; recording changes as {}", project.user()),
            Err(error) => {
                dialog.error = Some(format!("{error:#}"));
                self.settings = Some(dialog);
            }
        }
    }

    fn verify_window(&mut self, context: &egui::Context) {
        let Some(report) = &self.verify_report else {
            return;
        };
        let mut open = true;
        let mut close = false;
        let good = egui::Color32::from_rgb(46, 125, 50);
        let bad = egui::Color32::from_rgb(198, 40, 40);
        egui::Window::new(format!("Verify {} {}", report.number, report.revision))
            .open(&mut open)
            .collapsible(false)
            .default_width(560.0)
            .show(context, |ui| {
                if report.problems.is_empty() {
                    ui.label(egui::RichText::new(format!(
                        "All {} files of {} revisions match the release manifest.",
                        report.files, report.items
                    )).color(good));
                } else {
                    egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                        for problem in &report.problems {
                            ui.label(egui::RichText::new(problem).color(bad));
                        }
                    });
                }
                if !report.info.is_empty() {
                    ui.add_space(4.0);
                    ui.label(egui::RichText::new("Added after release (not part of the signed release):").strong());
                    for info in &report.info {
                        ui.label(info);
                    }
                }
                ui.add_space(4.0);
                match &report.signature {
                    SignatureCheck::NotSigned => {
                        ui.label("The release manifest is not signed.");
                    }
                    SignatureCheck::Good { fingerprint, signer } => {
                        ui.label(egui::RichText::new(format!("Good signature by {signer}")).color(good));
                        ui.label(egui::RichText::new(fingerprint).monospace().small());
                    }
                    SignatureCheck::Bad(problem) => {
                        ui.label(egui::RichText::new(format!("Bad signature: {problem}")).color(bad));
                    }
                }
                ui.add_space(6.0);
                if ui.button("Close").clicked() {
                    close = true;
                }
            });
        if !open || close {
            self.verify_report = None;
        }
    }

    fn addendum_dialog(&mut self, context: &egui::Context) {
        let Some(mut dialog) = self.addendum.take() else {
            return;
        };
        let mut open = true;
        let mut confirm = false;
        let mut cancel = false;
        egui::Window::new(format!("Add after release: {} {}", dialog.number, dialog.revision))
            .open(&mut open)
            .collapsible(false)
            .default_width(480.0)
            .show(context, |ui| {
                ui.label("The files are kept beside the released revision and marked as added after release. The release itself and its signed manifest stay unchanged.");
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button("Choose files…").clicked() {
                        if let Some(files) = rfd::FileDialog::new().pick_files() {
                            dialog.files = files;
                        }
                    }
                    ui.label(format!("{} file(s)", dialog.files.len()));
                });
                for file in &dialog.files {
                    ui.label(egui::RichText::new(file.display().to_string()).small());
                }
                ui.add_space(4.0);
                ui.label("Note");
                ui.add(egui::TextEdit::multiline(&mut dialog.note).desired_rows(2).desired_width(f32::INFINITY));
                if let Some(error) = &dialog.error {
                    ui.label(egui::RichText::new(error).color(egui::Color32::from_rgb(198, 40, 40)));
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(!dialog.files.is_empty(), egui::Button::image_and_text(Icon::Addendum.image(18.0), "Add"))
                        .clicked()
                    {
                        confirm = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
        if !open || cancel {
            return;
        }
        if !confirm {
            self.addendum = Some(dialog);
            return;
        }
        let Some(project) = &self.project else {
            return;
        };
        let added = if dialog.mfg {
            mfg::add_mfg_addenda(project, &dialog.number, &dialog.revision, &dialog.files, &dialog.note)
        } else {
            addenda::add_addenda(project, &dialog.number, &dialog.revision, &dialog.files, &dialog.note)
        };
        match added {
            Ok(added) => {
                self.message = format!(
                    "Added {} to {} {} (added after release)",
                    added.iter().map(|item| item.name.as_str()).collect::<Vec<_>>().join(", "),
                    dialog.number,
                    dialog.revision
                );
                self.reload();
            }
            Err(error) => {
                dialog.error = Some(format!("{error:#}"));
                self.addendum = Some(dialog);
            }
        }
    }

    /// The Manufacturing tab: manufacturing revisions with their engineering base, files,
    /// addenda, order items and warnings.
    fn manufacturing_tab(&mut self, ui: &mut egui::Ui, project: &Project, part: &Part, actions: &mut Vec<Action>) {
        let warning = egui::Color32::from_rgb(230, 81, 0);
        if part.is_external() {
            ui.label("This part comes from another project; its manufacturing data is kept there.");
            return;
        }
        let revisions = mfg::mfg_revisions(project, &part.number).unwrap_or_default();
        let Some(latest) = revisions.last().cloned() else {
            ui.label("No manufacturing data yet. Once engineering has released a revision, manufacturing can add print files (STL, 3MF, G-code), STEP files for CNC shops and order items here.");
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.add(egui::Button::image_and_text(Icon::Manufacturing.image(18.0), "Start manufacturing data…")).clicked() {
                    actions.push(Action::MfgNew);
                }
                if ui.add(egui::Button::image_and_text(Icon::Slicer.image(18.0), "Open in PrusaSlicer")).clicked() {
                    actions.push(Action::MfgOpenSlicer);
                }
            });
            return;
        };
        let shown_id = self
            .mfg_view
            .as_ref()
            .filter(|(number, id)| number == &part.number && revisions.iter().any(|revision| &revision.id == id))
            .map(|(_, id)| id.clone())
            .unwrap_or_else(|| latest.id.clone());
        let shown = revisions
            .iter()
            .find(|revision| revision.id == shown_id)
            .cloned()
            .unwrap_or_else(|| latest.clone());
        let lock = mfg::mfg_lock_owner(project, &part.number);
        let editable = shown.id == latest.id && shown.state == RevisionState::InWork && lock.is_none();

        let mut chosen = shown.id.clone();
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("Mfg revision").strong());
            egui::ComboBox::from_id_salt("mfg-revision")
                .selected_text(&chosen)
                .show_ui(ui, |ui| {
                    for revision in revisions.iter().rev() {
                        ui.selectable_value(
                            &mut chosen,
                            revision.id.clone(),
                            format!("{} ({:?}, based on {})", revision.id, revision.state, revision.engineering),
                        );
                    }
                });
            ui.label(format!("{:?}", shown.state));
            if shown.state == RevisionState::Released {
                ui.add(Icon::Released.image(14.0));
            }
        });
        if chosen != shown.id {
            self.mfg_view = Some((part.number.clone(), chosen));
        }
        egui::Grid::new("mfg-info").num_columns(2).spacing([16.0, 4.0]).show(ui, |ui| {
            let engineering_state = project
                .revision(&part.number, &shown.engineering)
                .map(|revision| format!("{:?}", revision.state))
                .unwrap_or_else(|_| "missing".to_owned());
            ui.label(egui::RichText::new("Based on").strong());
            ui.label(format!("engineering {} ({engineering_state})", shown.engineering));
            ui.end_row();
            ui.label(egui::RichText::new("Created").strong());
            ui.label(local_time(&shown.created));
            ui.end_row();
            ui.label(egui::RichText::new("Comment").strong());
            ui.label(&shown.comment);
            ui.end_row();
            if let Some(folder) = &lock {
                ui.label(egui::RichText::new("Checked out").strong());
                ui.label(format!("to {} (PrusaSlicer work folder)", folder.display()));
                ui.end_row();
            }
        });
        // Warnings.
        if project
            .revision(&part.number, &shown.engineering)
            .is_ok_and(|revision| revision.state != RevisionState::Released)
        {
            ui.label(egui::RichText::new(format!(
                "⚠ Engineering {} is no longer released; it cannot be released for manufacturing. Revise onto a newer engineering release.",
                shown.engineering
            )).color(warning));
        }
        if part.kind == PartKind::Assembly {
            if let Ok(missing) = mfg::children_without_mfg_release(project, &part.number, &shown.engineering) {
                if !missing.is_empty() {
                    ui.label(egui::RichText::new(format!(
                        "⚠ No released manufacturing data yet (bought parts may not need any): {}",
                        missing.join(", ")
                    )).color(warning));
                }
            }
        }
        ui.separator();

        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            let directory = mfg::mfg_revision_dir(project, &part.number, &shown.id);
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Files").strong());
                if ui
                    .add_enabled(directory.is_dir(), egui::Button::image_and_text(Icon::OpenFolder.image(14.0), "Open folder"))
                    .on_hover_text("Show the files in the file manager, e.g. to upload a .bgcode to the printer")
                    .clicked()
                {
                    actions.push(Action::OpenFile(directory.clone()));
                }
            });
            if shown.files.is_empty() {
                ui.label(egui::RichText::new("None yet — add files or use Open in PrusaSlicer").weak());
            }
            egui::Grid::new("mfg-files").num_columns(4).spacing([16.0, 6.0]).show(ui, |ui| {
                for file in &shown.files {
                    ui.label(&file.name);
                    ui.label(egui::RichText::new(format!("SHA-256 {}", &file.sha256[..file.sha256.len().min(12)])).monospace().weak());
                    if ui.button("Open").clicked() {
                        actions.push(Action::OpenFile(directory.join(&file.name)));
                    }
                    if editable && ui.small_button("Remove").clicked() {
                        actions.push(Action::MfgRemoveFile(file.name.clone()));
                    }
                    ui.end_row();
                }
            });

            if shown.state != RevisionState::InWork {
                let addenda = addenda::addenda(project, &part.number, &shown.id).unwrap_or_default();
                ui.add_space(8.0);
                let folder = addenda::addenda_dir(project, &part.number, &shown.id);
                ui.horizontal(|ui| {
                    ui.add(Icon::Addendum.image(16.0));
                    ui.label(egui::RichText::new("Added after release").strong());
                    if ui.small_button("Add…").clicked() {
                        actions.push(Action::MfgAddAddendum);
                    }
                    if folder.is_dir() && ui.small_button("Open folder").clicked() {
                        actions.push(Action::OpenFile(folder.clone()));
                    }
                });
                egui::Grid::new("mfg-addenda").num_columns(4).spacing([16.0, 6.0]).show(ui, |ui| {
                    for item in &addenda {
                        ui.label(&item.name);
                        ui.label(egui::RichText::new("ADDED AFTER RELEASE").small().strong().color(warning));
                        ui.label(format!("{} · {}{}", local_time(&item.added), item.user, if item.note.is_empty() { String::new() } else { format!(" · {}", item.note) }));
                        if ui.button("Open").clicked() {
                            actions.push(Action::OpenFile(folder.join(&item.name)));
                        }
                        ui.end_row();
                    }
                });
            }

            ui.add_space(8.0);
            ui.label(egui::RichText::new("Order items").strong());
            let fresh = !self
                .order_edit
                .as_ref()
                .is_some_and(|(number, id, _)| number == &part.number && id == &shown.id);
            if fresh {
                self.order_edit = Some((part.number.clone(), shown.id.clone(), shown.order_items.clone()));
            }
            let Some((_, _, items)) = self.order_edit.as_mut() else {
                return;
            };
            let mut remove = None;
            egui::Grid::new("mfg-orders").num_columns(7).striped(true).spacing([8.0, 4.0]).show(ui, |ui| {
                for heading in ["Qty", "Standard", "Supplier", "Order number", "URL", "Note", ""] {
                    ui.label(egui::RichText::new(heading).strong());
                }
                ui.end_row();
                for (index, item) in items.iter_mut().enumerate() {
                    if editable {
                        ui.add(egui::DragValue::new(&mut item.qty).range(0..=100_000));
                        ui.add(egui::TextEdit::singleline(&mut item.standard).desired_width(110.0).hint_text("DIN 912 M3x8"));
                        ui.add(egui::TextEdit::singleline(&mut item.supplier).desired_width(90.0).hint_text("Reichelt"));
                        ui.add(egui::TextEdit::singleline(&mut item.order_number).desired_width(100.0));
                        ui.add(egui::TextEdit::singleline(&mut item.url).desired_width(120.0));
                        ui.add(egui::TextEdit::singleline(&mut item.note).desired_width(120.0));
                        if ui.small_button("Remove").clicked() {
                            remove = Some(index);
                        }
                    } else {
                        ui.label(item.qty.to_string());
                        ui.label(&item.standard);
                        ui.label(&item.supplier);
                        ui.label(&item.order_number);
                        if item.url.is_empty() {
                            ui.label("");
                        } else {
                            ui.hyperlink_to("link", &item.url);
                        }
                        ui.label(&item.note);
                        ui.label("");
                    }
                    ui.end_row();
                }
            });
            if let Some(index) = remove {
                items.remove(index);
            }
            if items.is_empty() && !editable {
                ui.label(egui::RichText::new("None").weak());
            }
            if editable {
                let changed = *items != shown.order_items;
                ui.horizontal(|ui| {
                    if ui.button("+ Add item").clicked() {
                        items.push(OrderItem {
                            qty: 1,
                            ..OrderItem::default()
                        });
                    }
                    if ui.add_enabled(changed, egui::Button::new("Save order items")).clicked() {
                        actions.push(Action::MfgSaveOrders(items.clone()));
                    }
                    if ui.add_enabled(changed, egui::Button::new("Undo changes")).clicked() {
                        *items = shown.order_items.clone();
                    }
                });
            } else if shown.state == RevisionState::InWork {
                ui.label(egui::RichText::new("Check the work folder in to edit the order items").small().weak());
            } else {
                ui.label(egui::RichText::new("Released order items are fixed; revise to change them").small().weak());
            }
        });
    }

    fn mfg_new_dialog(&mut self, context: &egui::Context) {
        let Some(mut dialog) = self.mfg_new.take() else {
            return;
        };
        let mut open = true;
        let mut confirm = false;
        let mut cancel = false;
        let title = if dialog.revise {
            format!("Next manufacturing revision of {}", dialog.number)
        } else {
            format!("Start manufacturing data of {}", dialog.number)
        };
        egui::Window::new(title)
            .open(&mut open)
            .collapsible(false)
            .default_width(440.0)
            .show(context, |ui| {
                ui.label(if dialog.revise {
                    "The files and order items of the latest manufacturing revision are copied into the new one."
                } else {
                    "Manufacturing data is always based on a released engineering revision."
                });
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label("Engineering release");
                    egui::ComboBox::from_id_salt("mfg-engineering")
                        .selected_text(&dialog.engineering)
                        .show_ui(ui, |ui| {
                            for release in dialog.releases.iter().rev() {
                                ui.selectable_value(&mut dialog.engineering, release.clone(), release);
                            }
                        });
                });
                ui.label("Comment");
                ui.text_edit_singleline(&mut dialog.comment);
                if let Some(error) = &dialog.error {
                    ui.label(egui::RichText::new(error).color(egui::Color32::from_rgb(198, 40, 40)));
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.add(egui::Button::image_and_text(Icon::Manufacturing.image(18.0), if dialog.revise { "Revise" } else { "Start" })).clicked() {
                        confirm = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
        if !open || cancel {
            return;
        }
        if !confirm {
            self.mfg_new = Some(dialog);
            return;
        }
        let Some(project) = &self.project else {
            return;
        };
        let result = if dialog.revise {
            mfg::revise_mfg(project, &dialog.number, Some(&dialog.engineering), &dialog.comment)
        } else {
            mfg::create_mfg(project, &dialog.number, &dialog.engineering, &dialog.comment)
        };
        match result {
            Ok(revision) => {
                self.message = format!(
                    "Started {} {} based on {}",
                    dialog.number, revision.id, revision.engineering
                );
                self.mfg_view = None;
                self.tab = Tab::Files;
                self.reload();
            }
            Err(error) => {
                dialog.error = Some(format!("{error:#}"));
                self.mfg_new = Some(dialog);
            }
        }
    }

    fn release_dialog(&mut self, context: &egui::Context) {
        let Some(mut dialog) = self.release.take() else {
            return;
        };
        let mut open = true;
        let mut confirm = false;
        let mut cancel = false;
        let warning = egui::Color32::from_rgb(198, 40, 40);
        let problems: Vec<String> = dialog.items.iter().filter_map(ReleaseItem::problem).collect();
        egui::Window::new("Release")
            .open(&mut open)
            .collapsible(false)
            .default_width(520.0)
            .show(context, |ui| {
                ui.label(egui::RichText::new(&dialog.title).strong());
                ui.add_space(4.0);
                ui.label("An assembly can only be released when all its parts and sub-assemblies are released. These are not released yet:");
                ui.add_space(4.0);
                egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                    egui::Grid::new("release-items")
                        .num_columns(4)
                        .striped(true)
                        .spacing([12.0, 4.0])
                        .show(ui, |ui| {
                            for heading in ["Number", "Name", "Revision", "State"] {
                                ui.label(egui::RichText::new(heading).strong());
                            }
                            ui.end_row();
                            for item in &dialog.items {
                                ui.label(&item.number);
                                ui.label(&item.name);
                                ui.label(&item.revision);
                                let state = match (&item.state, item.locked) {
                                    (RevisionState::Obsolete, _) => "Obsolete",
                                    (_, true) => "In work, checked out",
                                    _ => "In work",
                                };
                                if item.problem().is_some() {
                                    ui.label(egui::RichText::new(state).color(warning));
                                } else {
                                    ui.label(state);
                                }
                                ui.end_row();
                            }
                        });
                });
                ui.add_space(4.0);
                for problem in &problems {
                    ui.label(egui::RichText::new(format!("Cannot release: {problem}.")).color(warning));
                }
                if problems.is_empty() {
                    ui.label("Release all of them, children first, and then the assembly? Released revisions become read-only.");
                }
                if let Some(error) = &dialog.error {
                    ui.label(egui::RichText::new(error).color(warning));
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let label = format!("Release all ({})", dialog.items.len() + 1);
                    if ui
                        .add_enabled(problems.is_empty(), egui::Button::image_and_text(Icon::Release.image(18.0), label))
                        .clicked()
                    {
                        confirm = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
        if !open || cancel {
            return;
        }
        if !confirm {
            self.release = Some(dialog);
            return;
        }
        let Some(project) = &self.project else {
            return;
        };
        match project.release_tree(&dialog.number, &dialog.revision, true) {
            Ok(outcome) => {
                self.message = release_text(&outcome);
                self.reload();
            }
            Err(error) => {
                self.message = format!("Could not release: {error:#}");
                dialog.error = Some(format!("{error:#}"));
                self.release = Some(dialog);
            }
        }
    }

    /// Lets copies from other projects follow the release states there; returns a note for the
    /// status line when something changed or a newer release is available.
    fn sync_external(&mut self) -> Option<String> {
        let project = self.project.as_ref()?;
        let mut notes = Vec::new();
        match external::sync_states(project) {
            Ok((changes, unreachable)) => {
                if !changes.is_empty() {
                    notes.push(format!(
                        "Release states from other projects: {}",
                        changes
                            .iter()
                            .map(|(number, revision, state)| format!("{number} {revision} {state:?}"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ));
                }
                if !unreachable.is_empty() {
                    notes.push(format!("Could not open {}", unreachable.join(", ")));
                }
            }
            Err(error) => notes.push(format!("Could not check the parts from other projects: {error:#}")),
        }
        if let Ok(newer) = external::newer_releases(project) {
            if !newer.is_empty() {
                notes.push(format!(
                    "Newer releases available: {} (Part tab → Switch release)",
                    newer
                        .iter()
                        .map(|(number, in_use, newest)| format!("{number} {newest} (using {in_use})"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
        }
        (!notes.is_empty()).then(|| notes.join(". "))
    }

    fn use_from_dialog(&mut self, context: &egui::Context) {
        let Some(mut dialog) = self.use_from.take() else {
            return;
        };
        let Some(project) = self.project.clone() else {
            return;
        };
        let mut open = true;
        let mut confirm = false;
        let mut cancel = false;
        let mut load: Option<PathBuf> = None;
        let warning = egui::Color32::from_rgb(198, 40, 40);
        egui::Window::new("Use from another project")
            .open(&mut open)
            .collapsible(false)
            .default_width(600.0)
            .show(context, |ui| {
                ui.label("The released tree of the chosen part or assembly is copied into this project, read-only. Its own project keeps owning it: its releases and their states come from there, and you can switch to another release later.");
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label("Project");
                    let selected = if dialog.source_name.is_empty() {
                        "choose a project".to_owned()
                    } else {
                        dialog.source_name.clone()
                    };
                    egui::ComboBox::from_id_salt("use-from-project")
                        .width(260.0)
                        .selected_text(selected)
                        .show_ui(ui, |ui| {
                            for (path, name) in &dialog.known {
                                if ui
                                    .selectable_label(dialog.source.as_ref() == Some(path), name)
                                    .on_hover_text(path.display().to_string())
                                    .clicked()
                                {
                                    load = Some(path.clone());
                                }
                            }
                        });
                    if ui.add(egui::Button::image_and_text(Icon::ProjectOpen.image(16.0), "Browse…")).clicked() {
                        load = rfd::FileDialog::new().set_title("Choose another EDM project folder").pick_folder();
                    }
                });
                if let Some(source) = &dialog.source {
                    ui.label(egui::RichText::new(source.display().to_string()).small().weak());
                }
                if dialog.source.is_some() {
                    ui.horizontal(|ui| {
                        ui.label("Filter");
                        ui.text_edit_singleline(&mut dialog.filter);
                    });
                    let filter = dialog.filter.to_lowercase();
                    egui::ScrollArea::vertical().max_height(300.0).auto_shrink([false, true]).show(ui, |ui| {
                        if dialog.rows.is_empty() {
                            ui.label("This project has no released parts or assemblies yet.");
                        }
                        for row in &dialog.rows {
                            if !filter.is_empty()
                                && !row.number.to_lowercase().contains(&filter)
                                && !row.name.to_lowercase().contains(&filter)
                            {
                                continue;
                            }
                            ui.horizontal(|ui| {
                                let icon = if row.kind == PartKind::Assembly { Icon::Assembly } else { Icon::Part };
                                ui.add(icon.image(16.0));
                                let chosen = dialog.chosen.as_ref() == Some(&row.number);
                                let mut text = format!("{}  {}", row.number, row.name);
                                if row.used {
                                    text.push_str("  (used here)");
                                }
                                if ui.selectable_label(chosen, text).clicked() {
                                    dialog.chosen = Some(row.number.clone());
                                    dialog.revision = row.releases.last().cloned().unwrap_or_default();
                                }
                                ui.label(
                                    egui::RichText::new(
                                        row.releases.iter().map(|id| revision_letter(id)).collect::<Vec<_>>().join(" "),
                                    )
                                    .weak(),
                                );
                            });
                        }
                    });
                    if let Some(row) = dialog.chosen.as_ref().and_then(|number| dialog.rows.iter().find(|row| &row.number == number)) {
                        ui.horizontal(|ui| {
                            ui.label("Release");
                            egui::ComboBox::from_id_salt("use-from-release")
                                .selected_text(format!("Release {} ({})", revision_letter(&dialog.revision), dialog.revision))
                                .show_ui(ui, |ui| {
                                    for id in row.releases.iter().rev() {
                                        ui.selectable_value(&mut dialog.revision, id.clone(), format!("Release {} ({id})", revision_letter(id)));
                                    }
                                });
                        });
                    }
                }
                if let Some(error) = &dialog.error {
                    ui.label(egui::RichText::new(error).color(warning));
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let ready = dialog.chosen.is_some() && !dialog.revision.is_empty();
                    let label = match &dialog.chosen {
                        Some(number) => format!("Use {number} {}", dialog.revision),
                        None => "Use".to_owned(),
                    };
                    if ui
                        .add_enabled(ready, egui::Button::image_and_text(Icon::ExternalProject.image(18.0), label))
                        .clicked()
                    {
                        confirm = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
        if !open || cancel {
            return;
        }
        if let Some(path) = load {
            dialog.load(path, &project);
            self.use_from = Some(dialog);
            return;
        }
        if !confirm {
            self.use_from = Some(dialog);
            return;
        }
        let (Some(source), Some(number)) = (dialog.source.clone(), dialog.chosen.clone()) else {
            self.use_from = Some(dialog);
            return;
        };
        match external::import_from_project(&project, &source, &number, Some(&dialog.revision)) {
            Ok(outcome) => {
                external::remember_project(&source);
                let (top, revision) = &outcome.top;
                self.message = format!(
                    "Using {top} {revision} from {}: {} revision(s) copied{}",
                    dialog.source_name,
                    outcome.copied.len(),
                    parent_updates_text(&outcome.parents)
                );
                self.selected = Some(top.clone());
                self.reload();
            }
            Err(error) => {
                self.message = format!("Could not use {number}: {error:#}");
                dialog.error = Some(format!("{error:#}"));
                self.use_from = Some(dialog);
            }
        }
    }

    fn switch_release_dialog(&mut self, context: &egui::Context) {
        let Some(mut dialog) = self.switch_release.take() else {
            return;
        };
        let mut open = true;
        let mut confirm = false;
        let mut cancel = false;
        let warning = egui::Color32::from_rgb(198, 40, 40);
        egui::Window::new("Switch release")
            .open(&mut open)
            .collapsible(false)
            .default_width(520.0)
            .show(context, |ui| {
                ui.label(egui::RichText::new(&dialog.title).strong());
                ui.label(format!(
                    "Comes from project {}, which releases it. Choose the release to use here; the assemblies of this project that use it get new revisions linking to it, up to the top. Their released revisions stay as they are.",
                    dialog.source_name
                ));
                ui.add_space(6.0);
                egui::Grid::new("switch-release").num_columns(4).striped(true).spacing([12.0, 4.0]).show(ui, |ui| {
                    for release in &dialog.releases {
                        let usable = release.state == RevisionState::Released;
                        ui.add_enabled_ui(usable, |ui| {
                            ui.radio_value(&mut dialog.chosen, release.revision.clone(), release.label());
                        });
                        ui.label(format!("{:?}", release.state));
                        ui.label(if release.in_use {
                            "in use"
                        } else if release.copied {
                            "copied"
                        } else {
                            ""
                        });
                        ui.label(egui::RichText::new(&release.comment).weak());
                        ui.end_row();
                    }
                });
                if let Some(error) = &dialog.error {
                    ui.label(egui::RichText::new(error).color(warning));
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let in_use = dialog.releases.iter().any(|r| r.in_use && r.revision == dialog.chosen);
                    if ui
                        .add_enabled(
                            !in_use,
                            egui::Button::image_and_text(Icon::SwitchRelease.image(18.0), format!("Use {}", dialog.chosen)),
                        )
                        .clicked()
                    {
                        confirm = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
        if !open || cancel {
            return;
        }
        if !confirm {
            self.switch_release = Some(dialog);
            return;
        }
        let Some(project) = &self.project else {
            return;
        };
        match external::use_release(project, &dialog.number, &dialog.chosen) {
            Ok(outcome) => {
                self.message = format!(
                    "{} now uses {} ({} revision(s) copied){}",
                    dialog.number,
                    outcome.top.1,
                    outcome.copied.len(),
                    parent_updates_text(&outcome.parents)
                );
                self.reload();
            }
            Err(error) => {
                self.message = format!("Could not switch the release: {error:#}");
                dialog.error = Some(format!("{error:#}"));
                self.switch_release = Some(dialog);
            }
        }
    }

    fn roll_back_dialog(&mut self, context: &egui::Context) {
        let Some(mut dialog) = self.roll_back.take() else {
            return;
        };
        let mut open = true;
        let mut confirm = false;
        let mut cancel = false;
        let warning = egui::Color32::from_rgb(198, 40, 40);
        egui::Window::new("Roll back")
            .open(&mut open)
            .collapsible(false)
            .default_width(520.0)
            .show(context, |ui| {
                ui.label(egui::RichText::new(&dialog.title).strong());
                ui.add_space(4.0);
                ui.label(format!(
                    "The files and parts list of the chosen revision are copied into a new revision {}. The latest revision {} and all others stay unchanged in the history.",
                    dialog.target, dialog.latest
                ));
                ui.add_space(6.0);
                egui::Grid::new("roll-back").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                    ui.label("Bring back");
                    egui::ComboBox::from_id_salt("roll-back-source")
                        .width(300.0)
                        .selected_text(&dialog.source)
                        .show_ui(ui, |ui| {
                            for (id, state, comment) in &dialog.revisions {
                                let label = format!("{id}  ({state:?})  {comment}");
                                ui.selectable_value(&mut dialog.source, id.clone(), label);
                            }
                        });
                    ui.end_row();
                    ui.label("New revision");
                    ui.label(egui::RichText::new(format!("{}  (copy of {})", dialog.target, dialog.source)).strong());
                    ui.end_row();
                    ui.label("Comment");
                    ui.text_edit_singleline(&mut dialog.comment);
                    ui.end_row();
                });
                ui.add_space(4.0);
                ui.checkbox(
                    &mut dialog.release,
                    format!("Release {} right away (with any unreleased parts below it)", dialog.target),
                );
                ui.label(
                    egui::RichText::new(
                        "Assemblies that use this part get new revisions linking to it, up to the top assembly.",
                    )
                    .small()
                    .weak(),
                );
                if let Some(error) = &dialog.error {
                    ui.label(egui::RichText::new(error).color(warning));
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let label = format!("Roll back to {}", dialog.source);
                    if ui.add(egui::Button::image_and_text(Icon::RollBack.image(18.0), label)).clicked() {
                        confirm = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
        if !open || cancel {
            return;
        }
        if !confirm {
            self.roll_back = Some(dialog);
            return;
        }
        let Some(project) = &self.project else {
            return;
        };
        let comment = if dialog.comment.trim().is_empty() {
            "Rolled back from GUI".to_owned()
        } else {
            dialog.comment.clone()
        };
        match project.roll_back_with_parents(&dialog.number, &dialog.source, &comment) {
            Ok((revision, parents)) => {
                let mut message = format!(
                    "Rolled back {} to {} as {}{}",
                    dialog.number,
                    dialog.source,
                    revision.id,
                    parent_updates_text(&parents)
                );
                if dialog.release {
                    match project.release_tree(&dialog.number, &revision.id, true) {
                        Ok(outcome) => message = format!("{message}. {}", release_text(&outcome)),
                        Err(error) => {
                            message = format!("{message}. Could not release {}: {error:#}", revision.id)
                        }
                    }
                }
                self.message = message;
                self.reload();
            }
            Err(error) => {
                self.message = format!("Could not roll back: {error:#}");
                dialog.error = Some(format!("{error:#}"));
                self.roll_back = Some(dialog);
            }
        }
    }

    fn removal_dialog(&mut self, context: &egui::Context) {
        let Some(mut dialog) = self.removal.take() else {
            return;
        };
        let mut open = true;
        let mut confirm = false;
        let mut cancel = false;
        let title = if dialog.delete { "Delete" } else { "Remove from workspace" };
        let warning = egui::Color32::from_rgb(198, 40, 40);
        egui::Window::new(title)
            .open(&mut open)
            .collapsible(false)
            .default_width(460.0)
            .show(context, |ui| {
                ui.label(egui::RichText::new(&dialog.title).strong());
                ui.add_space(4.0);
                for blocker in &dialog.blockers {
                    ui.label(egui::RichText::new(format!("Cannot delete: {blocker}.")).color(warning));
                }
                if !dialog.blockers.is_empty() {
                    ui.label("Remove it from those assemblies (check them in without it) or delete the baselines first.");
                }
                for note in &dialog.notes {
                    ui.label(note);
                }
                if let Some(plan) = &dialog.contents {
                    ui.checkbox(&mut dialog.with_contents, "Also delete the parts and sub-assemblies it contains")
                        .on_hover_text("Parts that are used by other assemblies or named in a baseline stay in the project");
                    if dialog.with_contents {
                        delete_tree_preview(ui, plan);
                    }
                }
                ui.checkbox(&mut dialog.discard, "Discard workspace changes that were not checked in");
                if let Some(error) = &dialog.error {
                    ui.label(egui::RichText::new(error).color(warning));
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let (icon, label) = if dialog.delete {
                        (Icon::Delete, "Delete")
                    } else {
                        (Icon::RemoveFromWorkspace, "Remove")
                    };
                    if ui
                        .add_enabled(dialog.blockers.is_empty(), egui::Button::image_and_text(icon.image(18.0), label))
                        .clicked()
                    {
                        confirm = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
        if !open || cancel {
            return;
        }
        if !confirm {
            self.removal = Some(dialog);
            return;
        }
        let Some(project) = &self.project else {
            return;
        };
        let number = dialog.number.clone();
        let result = if dialog.delete && dialog.with_contents && dialog.contents.is_some() {
            delete_tree(project, &number, self.workspace.as_deref(), dialog.discard).map(|(deleted, kept)| {
                delete_tree_message(&deleted, &kept, &project.root().join("deleted").display().to_string())
            })
        } else if dialog.delete {
            delete_part(project, &number, self.workspace.as_deref(), dialog.discard).map(|moved| {
                format!("Deleted {}; its files were moved to {}", dialog.title, moved.display())
            })
        } else {
            match &self.workspace {
                Some(workspace) => remove_from_workspace(project, &number, workspace, dialog.discard)
                    .map(|()| format!("Removed {} from the workspace", dialog.title)),
                None => Err(anyhow::anyhow!("choose a workspace first")),
            }
        };
        match result {
            Ok(message) => {
                self.message = message;
                self.reload();
            }
            Err(error) => {
                self.message = format!("{title} failed: {error:#}");
                dialog.error = Some(format!("{error:#}"));
                self.removal = Some(dialog);
            }
        }
    }

    fn new_project_dialog(&mut self, context: &egui::Context) {
        if !self.new_project_open {
            return;
        }
        let mut create_project = false;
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
                                    .map_or("(not chosen)".to_owned(), |path| path.display().to_string()),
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
                        ui.label("SolidCraft app");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.new_project_app)
                                .hint_text("found from the desktop entry when empty"),
                        );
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
        if create_project {
            self.create_project();
        }
    }

    fn new_part_dialog(&mut self, context: &egui::Context) {
        if !self.new_part_open {
            return;
        }
        let mut create_part = false;
        let to_build = self.new_part_build;
        let title = if to_build { "Create Build item" } else { "Create part" };
        egui::Window::new(title)
            .open(&mut self.new_part_open)
            .collapsible(false)
            .show(context, |ui| {
                if to_build {
                    ui.label(egui::RichText::new("A fixture, protective plate or holding device in build/; it has no release.").small());
                }
                ui.label("Name");
                ui.text_edit_singleline(&mut self.new_part_name);
                if to_build {
                    ui.label("File stem (optional; made from the number and name when empty)");
                } else {
                    ui.label("Workspace file stem (for example TEL-0001_tube)");
                }
                ui.text_edit_singleline(&mut self.new_part_stem);
                ui.label("Description");
                ui.text_edit_singleline(&mut self.new_part_description);
                ui.checkbox(&mut self.new_part_assembly, "Assembly");
                if ui.button("Select CAD model and optional documents…").clicked() {
                    if let Some(files) = rfd::FileDialog::new().pick_files() {
                        self.new_part_files = files;
                    }
                }
                ui.label(format!("{} file(s) selected", self.new_part_files.len()));
                if ui.button("Create").clicked() {
                    create_part = true;
                }
            });
        if !create_part {
            return;
        }
        if to_build {
            let result = self.build_area().and_then(|area| {
                let stem = match self.new_part_stem.trim() {
                    "" => format!("{}_{}", area.next_part_number()?, slug(&self.new_part_name, "item")),
                    stem => stem.to_owned(),
                };
                area.create_part(
                    &self.new_part_name,
                    if self.new_part_assembly { PartKind::Assembly } else { PartKind::Part },
                    &stem,
                    &self.new_part_description,
                    &self.new_part_files,
                )
            });
            match result {
                Ok(part) => {
                    self.message = format!("Created Build item {} {}", part.number, part.name);
                    self.new_part_open = false;
                    self.new_part_name.clear();
                    self.new_part_stem.clear();
                    self.new_part_description.clear();
                    self.new_part_files.clear();
                    self.build_selected = Some(part.number);
                    self.reload_build();
                }
                Err(error) => self.message = format!("Could not create the Build item: {error:#}"),
            }
            return;
        }
        let result = self.project.as_ref().context("open a project first").and_then(|project| {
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
                self.selected = Some(part.number);
                self.reload();
            }
            Err(error) => self.message = format!("Could not create part: {error:#}"),
        }
    }

    fn step_import_dialog(&mut self, context: &egui::Context) {
        let Some(mut dialog) = self.step_import.take() else {
            return;
        };
        let mut finished = None;
        if let Some(receiver) = &dialog.running {
            while let Ok(message) = receiver.try_recv() {
                match message {
                    ImportMessage::Progress(index, count, name) => dialog.progress = (index, count, name),
                    ImportMessage::Done(result) => finished = Some(result),
                }
            }
            context.request_repaint_after(std::time::Duration::from_millis(200));
        }
        if let Some(result) = finished {
            dialog.running = None;
            match result {
                Ok(report) => {
                    self.message = format!(
                        "Imported {} part(s) and assemblies from {}; top level {}{}",
                        report.created.len(),
                        dialog.path.display(),
                        report.top.join(", "),
                        if report.warnings.is_empty() {
                            String::new()
                        } else {
                            format!(" ({} warning(s))", report.warnings.len())
                        }
                    );
                    if dialog.build {
                        self.build_selected = report.top.first().cloned();
                    } else {
                        self.selected = report.top.first().cloned();
                    }
                    self.reload();
                    return;
                }
                Err(error) => {
                    self.message = format!("STEP import failed: {error}");
                    dialog.error = Some(error);
                    self.reload();
                }
            }
        }
        let running = dialog.running.is_some();
        let mut open = true;
        let mut start = false;
        let mut reread = false;
        let warning = egui::Color32::from_rgb(198, 40, 40);
        let next = if dialog.build {
            match &self.build {
                Some(area) => area.next_part_number().unwrap_or_default(),
                None => self
                    .project
                    .as_ref()
                    .map(|project| format!("{}-B{:0width$}", project.config.number_prefix, 1, width = project.config.number_digits))
                    .unwrap_or_default(),
            }
        } else {
            self.project.as_ref().and_then(|project| project.next_part_number().ok()).unwrap_or_default()
        };
        egui::Window::new(if dialog.build { "Import STEP into Build" } else { "Import STEP assembly" })
            .open(&mut open)
            .collapsible(false)
            .default_width(520.0)
            .show(context, |ui| {
                ui.label(egui::RichText::new(dialog.path.display().to_string()).strong());
                ui.add_enabled_ui(!running, |ui| {
                    if ui
                        .checkbox(&mut dialog.merge_identical, "Merge identical copies (e.g. Wippe_Assy, Wippe_Assy_1, Wippe_Assy_2)")
                        .on_hover_text("Products that only differ by a _1, _2 suffix and have the same geometry or the same components in the same places become one part with a quantity")
                        .changed()
                    {
                        reread = true;
                    }
                    if ui
                        .checkbox(&mut dialog.split_bodies, "Split multi-body parts into separate parts")
                        .on_hover_text("A part with several solid bodies (as Fusion writes a design with several bodies) becomes a sub-assembly with one part per body, named after the body")
                        .changed()
                    {
                        reread = true;
                    }
                });
                ui.separator();
                match &dialog.structure {
                    Err(error) => {
                        ui.label(egui::RichText::new(format!("Cannot read this file: {error}")).color(warning));
                    }
                    Ok(structure) => {
                        let selected = dialog.root.and_then(|root| structure.subtree(root).ok());
                        let counted = selected.as_ref().unwrap_or(structure);
                        // Nodes in the chosen subtree; the others are shown faded.
                        let mut inside = BTreeSet::new();
                        if let Some(root) = dialog.root {
                            let mut stack = vec![root];
                            while let Some(node) = stack.pop() {
                                if inside.insert(node) {
                                    stack.extend(structure.nodes[node].children.iter().map(|child| child.node));
                                }
                            }
                        }
                        ui.horizontal(|ui| {
                            ui.add_enabled_ui(!running, |ui| {
                                ui.label("Import");
                                if ui.radio(dialog.root.is_none(), "the whole file").clicked() {
                                    dialog.root = None;
                                }
                                let label = match dialog.root {
                                    Some(root) => format!("only {}", structure.nodes[root].name),
                                    None => "only a sub-assembly (click one below)".to_owned(),
                                };
                                let _ = ui.radio(dialog.root.is_some(), label);
                            });
                        });
                        ui.label(format!(
                            "{} part(s) and {} assembly(ies) will be created as revision A.1, numbered from {next}",
                            counted.part_count(),
                            counted.assembly_count()
                        ));
                        egui::ScrollArea::vertical().max_height(320.0).auto_shrink([false, true]).show(ui, |ui| {
                            for (level, index, qty) in structure.outline() {
                                let node = &structure.nodes[index];
                                let included = dialog.root.is_none() || inside.contains(&index);
                                ui.horizontal(|ui| {
                                    ui.add_space(18.0 * level as f32);
                                    let icon = if node.is_assembly() { Icon::Assembly } else { Icon::Part };
                                    ui.add(icon.image(16.0));
                                    let text = if included {
                                        egui::RichText::new(&node.name)
                                    } else {
                                        egui::RichText::new(&node.name).weak()
                                    };
                                    if node.is_assembly() && !running {
                                        if ui
                                            .selectable_label(dialog.root == Some(index), text)
                                            .on_hover_text("Import only this sub-assembly and its parts; click again for the whole file")
                                            .clicked()
                                        {
                                            dialog.root = if dialog.root == Some(index) { None } else { Some(index) };
                                        }
                                    } else {
                                        ui.label(text);
                                    }
                                    if qty > 1 {
                                        ui.label(egui::RichText::new(format!("×{qty}")).weak());
                                    }
                                });
                            }
                        });
                        if !structure.warnings.is_empty() {
                            ui.collapsing(format!("{} warning(s)", structure.warnings.len()), |ui| {
                                for line in &structure.warnings {
                                    ui.label(line);
                                }
                            });
                        }
                    }
                }
                if let Some(error) = &dialog.error {
                    ui.label(egui::RichText::new(error).color(warning));
                }
                ui.separator();
                if running {
                    let (done, count, running) = &dialog.progress;
                    let fraction = if *count == 0 { 0.0 } else { *done as f32 / *count as f32 };
                    let text = if running.is_empty() {
                        format!("{done} of {count} done")
                    } else {
                        format!("{done} of {count} done; now: {running}")
                    };
                    ui.add(egui::ProgressBar::new(fraction).show_percentage().text(text));
                    ui.label("SolidCraft imports several parts at the same time, then builds the assemblies level by level; this can take a few minutes.");
                } else {
                    let ready = dialog.structure.is_ok() && self.project.is_some();
                    if ui
                        .add_enabled(ready, egui::Button::image_and_text(Icon::ImportStep.image(18.0), "Import"))
                        .clicked()
                    {
                        start = true;
                    }
                }
            });
        if reread {
            dialog.read();
        }
        if start {
            let target = if dialog.build {
                match self.build_area() {
                    Ok(area) => Some(area),
                    Err(error) => {
                        dialog.error = Some(format!("{error:#}"));
                        None
                    }
                }
            } else {
                self.project.clone()
            };
            if let Some(project) = target {
                let (sender, receiver) = mpsc::channel();
                let path = dialog.path.clone();
                let options = ImportOptions {
                    merge_identical: dialog.merge_identical,
                    split_bodies: dialog.split_bodies,
                    root: dialog.root,
                };
                let repaint = context.clone();
                std::thread::spawn(move || {
                    let progress_sender = sender.clone();
                    let progress_repaint = repaint.clone();
                    let result = import_step(&project, &path, &options, |index, count, name| {
                        let _ = progress_sender.send(ImportMessage::Progress(index, count, name.to_owned()));
                        progress_repaint.request_repaint();
                    })
                    .map_err(|error| format!("{error:#}"));
                    let _ = sender.send(ImportMessage::Done(result));
                    repaint.request_repaint();
                });
                dialog.error = None;
                dialog.running = Some(receiver);
                self.message = format!("Importing {}…", dialog.path.display());
            }
        }
        // A running import keeps its window, so its result is not lost.
        if open || dialog.running.is_some() {
            self.step_import = Some(dialog);
        }
    }

    fn new_assembly_dialog(&mut self, context: &egui::Context) {
        if !self.new_assembly_open {
            return;
        }
        let mut create = false;
        let mut choose_workspace = false;
        let mut open = self.new_assembly_open;
        let next_number = self
            .project
            .as_ref()
            .and_then(|project| project.next_part_number().ok())
            .unwrap_or_default();
        egui::Window::new("New assembly")
            .open(&mut open)
            .collapsible(false)
            .default_width(460.0)
            .show(context, |ui| {
                egui::Grid::new("new-assembly").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                    ui.label("Name");
                    ui.text_edit_singleline(&mut self.new_assembly_name);
                    ui.end_row();
                    ui.label("Description");
                    ui.text_edit_singleline(&mut self.new_assembly_description);
                    ui.end_row();
                    ui.label("Workspace");
                    ui.horizontal(|ui| {
                        ui.label(
                            self.workspace
                                .as_ref()
                                .map_or("(none chosen)".to_owned(), |path| path.display().to_string()),
                        );
                        if ui.button("Choose…").clicked() {
                            choose_workspace = true;
                        }
                    });
                    ui.end_row();
                });
                ui.separator();
                ui.label(egui::RichText::new("Parts to insert (each copy is placed at the origin)").strong());
                egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                    egui::Grid::new("assembly-parts").num_columns(3).spacing([12.0, 4.0]).show(ui, |ui| {
                        for row in &self.parts {
                            if row.latest.is_none() {
                                continue;
                            }
                            let number = &row.part.number;
                            let mut included = self.new_assembly_parts.contains_key(number);
                            if ui.checkbox(&mut included, format!("{number}  {}", row.part.name)).changed() {
                                if included {
                                    self.new_assembly_parts.insert(number.clone(), 1);
                                } else {
                                    self.new_assembly_parts.remove(number);
                                }
                            }
                            if let Some(qty) = self.new_assembly_parts.get_mut(number) {
                                ui.add(egui::DragValue::new(qty).range(1..=999).prefix("× "));
                            } else {
                                ui.label("");
                            }
                            ui.label(egui::RichText::new(format!("{:?}", row.part.kind)).weak());
                            ui.end_row();
                        }
                    });
                });
                ui.separator();
                ui.checkbox(&mut self.new_assembly_launch, "Open in SolidCraft afterwards");
                let stem = rust_edm::core::workspace::slug(&self.new_assembly_name, "assembly");
                ui.label(format!("New file: {next_number}_{stem}.sc (revision A.1, checked out)"));
                let ready = !self.new_assembly_name.trim().is_empty();
                if ui
                    .add_enabled(ready, egui::Button::image_and_text(Icon::AssemblyNew.image(18.0), "Create assembly"))
                    .clicked()
                {
                    create = true;
                }
            });
        self.new_assembly_open = open && self.new_assembly_open;
        if choose_workspace {
            self.choose_workspace();
        }
        if !create {
            return;
        }
        let Some(workspace) = self.workspace_or_pick() else {
            return;
        };
        let components: Vec<(String, u32)> = self
            .new_assembly_parts
            .iter()
            .map(|(number, qty)| (number.clone(), *qty))
            .collect();
        let result = self.project.as_ref().context("open a project first").and_then(|project| {
            new_assembly(
                project,
                &self.new_assembly_name,
                &self.new_assembly_description,
                &components,
                &workspace,
            )
        });
        match result {
            Ok((part, path)) => {
                self.message = format!("Created {} {} in {}", part.number, part.name, workspace.display());
                self.new_assembly_open = false;
                self.new_assembly_name.clear();
                self.new_assembly_description.clear();
                self.selected = Some(part.number);
                self.reload();
                if self.new_assembly_launch {
                    self.launch(&path);
                }
            }
            Err(error) => self.message = format!("Could not create assembly: {error:#}"),
        }
    }

    fn baseline_dialog(&mut self, context: &egui::Context) {
        let Some(mut name) = self.baseline_name.take() else {
            return;
        };
        let mut open = true;
        let mut save = false;
        egui::Window::new("Save baseline")
            .open(&mut open)
            .collapsible(false)
            .show(context, |ui| {
                ui.label("Freezes the revision of every part in the current workspace.");
                ui.horizontal(|ui| {
                    ui.label("Name");
                    ui.text_edit_singleline(&mut name);
                });
                if ui.add_enabled(!name.trim().is_empty(), egui::Button::new("Save")).clicked() {
                    save = true;
                }
            });
        if save {
            let result = match (&self.project, &self.workspace) {
                (Some(project), Some(workspace)) => save_baseline(project, name.trim(), workspace),
                _ => Err(anyhow::anyhow!("choose a workspace first")),
            };
            match result {
                Ok(baseline) => {
                    self.message = format!(
                        "Saved baseline {} with {} part(s)",
                        baseline.name,
                        baseline.parts.len()
                    );
                    self.reload();
                }
                Err(error) => {
                    self.message = format!("Could not save baseline: {error:#}");
                    self.baseline_name = Some(name);
                }
            }
        } else if open {
            self.baseline_name = Some(name);
        }
    }

    fn open_choice_dialog(&mut self, context: &egui::Context) {
        let Some(number) = self.open_choice.clone() else {
            return;
        };
        let mut open = true;
        let mut choice = None;
        egui::Window::new("Open in SolidCraft")
            .open(&mut open)
            .collapsible(false)
            .show(context, |ui| {
                ui.label(format!("{number} is not in your workspace."));
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui
                        .add(egui::Button::image_and_text(Icon::CheckOut.image(18.0), "Check out & open"))
                        .on_hover_text("Copy it to the workspace and lock it, so you can save changes and check them in")
                        .clicked()
                    {
                        choice = Some(true);
                    }
                    if ui
                        .add(egui::Button::image_and_text(Icon::ViewIso.image(18.0), "Open read-only"))
                        .on_hover_text("Open a temporary read-only copy (in ~/.cache/rust-edm/views)")
                        .clicked()
                    {
                        choice = Some(false);
                    }
                    if ui.button("Cancel").clicked() {
                        self.open_choice = None;
                    }
                });
            });
        if !open {
            self.open_choice = None;
        }
        if let Some(check_out) = choice {
            self.open_choice = None;
            if check_out {
                if let Some(path) = self.check_out(&number) {
                    self.launch(&path);
                }
            } else {
                self.open_read_only(&number);
            }
        }
    }

    fn status_window(&mut self, context: &egui::Context) {
        let Some(rows) = &self.status_rows else {
            return;
        };
        let mut open = true;
        egui::Window::new("Workspace status")
            .open(&mut open)
            .default_width(480.0)
            .show(context, |ui| {
                if let Some(workspace) = &self.workspace {
                    ui.label(egui::RichText::new(workspace.display().to_string()).weak());
                }
                if rows.iter().all(|(_, changed)| !changed) {
                    ui.label("Workspace is clean");
                }
                egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                    egui::Grid::new("status").num_columns(2).spacing([16.0, 4.0]).show(ui, |ui| {
                        for (file, changed) in rows {
                            let (state, color, name) = match file.strip_prefix("new:") {
                                Some(name) => ("new", egui::Color32::from_rgb(21, 101, 192), name),
                                None if *changed => ("modified", egui::Color32::from_rgb(230, 81, 0), file.as_str()),
                                None => ("clean", ui.visuals().weak_text_color(), file.as_str()),
                            };
                            ui.label(egui::RichText::new(state).color(color));
                            ui.label(name);
                            ui.end_row();
                        }
                    });
                });
            });
        if !open {
            self.status_rows = None;
        }
    }
}

impl eframe::App for EdmApp {
    fn update(&mut self, context: &egui::Context, _frame: &mut eframe::Frame) {
        if self.configuration != self.shown_configuration {
            self.reload();
        }
        let mut actions = Vec::new();
        egui::TopBottomPanel::top("ribbon").show(context, |ui| {
            ui.add_space(2.0);
            self.ribbon(ui, &mut actions);
            ui.add_space(2.0);
        });
        egui::TopBottomPanel::bottom("status").show(context, |ui| {
            ui.label(&self.message);
        });
        if self.shown_area() == RibbonTab::Build && self.project.is_some() {
            egui::SidePanel::left("build")
                .resizable(true)
                .default_width(260.0)
                .show(context, |ui| self.build_list(ui, &mut actions));
            egui::CentralPanel::default().show(context, |ui| self.build_details(ui, context, &mut actions));
        } else if self.shown_area() == RibbonTab::Project && self.project.is_some() {
            egui::SidePanel::left("documents")
                .resizable(true)
                .default_width(260.0)
                .show(context, |ui| self.docs_panel(ui));
            egui::CentralPanel::default().show(context, |ui| self.docs_view(ui, &mut actions));
        } else {
            egui::SidePanel::left("parts")
                .resizable(true)
                .default_width(260.0)
                .show(context, |ui| self.part_list(ui, &mut actions));
            egui::CentralPanel::default().show(context, |ui| self.details(ui, context, &mut actions));
        }
        self.dialogs(context);
        for action in actions {
            self.perform(action);
        }
    }
}

/// The last workspace per project is kept in `$XDG_CONFIG_HOME/rust-edm/workspaces.toml`,
/// outside the project, so the project stays plain part folders.
fn workspaces_file() -> Option<PathBuf> {
    let config = match std::env::var_os("XDG_CONFIG_HOME") {
        Some(path) if !path.is_empty() => PathBuf::from(path),
        _ => PathBuf::from(std::env::var_os("HOME")?).join(".config"),
    };
    Some(config.join("rust-edm").join("workspaces.toml"))
}

fn read_workspaces(file: &Path) -> BTreeMap<String, String> {
    std::fs::read_to_string(file)
        .ok()
        .and_then(|content| toml::from_str(&content).ok())
        .unwrap_or_default()
}

fn project_key(project: &Path) -> String {
    project
        .canonicalize()
        .unwrap_or_else(|_| project.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

fn remembered_workspace(project: &Path) -> Option<PathBuf> {
    let workspaces = read_workspaces(&workspaces_file()?);
    let workspace = PathBuf::from(workspaces.get(&project_key(project))?);
    workspace.is_dir().then_some(workspace)
}

fn remember_workspace(project: &Path, workspace: &Path) {
    let Some(file) = workspaces_file() else {
        return;
    };
    let mut workspaces = read_workspaces(&file);
    workspaces.insert(project_key(project), workspace.to_string_lossy().into_owned());
    if let (Some(parent), Ok(content)) = (file.parent(), toml::to_string_pretty(&workspaces)) {
        let _ = std::fs::create_dir_all(parent);
        let _ = std::fs::write(&file, content);
    }
}

/// "Released TEL-0001 A.1, TEL-0002 A.1. Release form: …, not signed" for the status line.
fn release_text(outcome: &ReleaseOutcome) -> String {
    let released = outcome
        .released
        .iter()
        .map(|(number, revision)| format!("{number} {}", revision.id))
        .collect::<Vec<_>>()
        .join(", ");
    match &outcome.record {
        Ok(record) => format!(
            "Released {released}. Release form {} written; {}",
            record.form.display(),
            record.signing.describe()
        ),
        Err(error) => format!("Released {released}, but the release form could not be written: {error}"),
    }
}

/// ". Assemblies updated: TEL-0008 A.2 → B.1, …" for the status line; empty when nothing happened.
fn parent_updates_text(parents: &[ParentUpdate]) -> String {
    let updated: Vec<String> = parents
        .iter()
        .filter_map(|parent| {
            let revision = parent.revision.as_ref()?;
            Some(format!("{} {} → {revision}", parent.number, parent.from))
        })
        .collect();
    let problems = |updated: bool| -> Vec<&str> {
        parents
            .iter()
            .filter(|parent| parent.revision.is_some() == updated)
            .filter_map(|parent| parent.problem.as_deref())
            .collect()
    };
    let (warnings, not_updated) = (problems(true), problems(false));
    let mut text = String::new();
    if !updated.is_empty() {
        text.push_str(&format!(". Assemblies updated: {}", updated.join(", ")));
    }
    if !warnings.is_empty() {
        text.push_str(&format!(". Warning: {}", warnings.join("; ")));
    }
    if !not_updated.is_empty() {
        text.push_str(&format!(". Not updated: {}", not_updated.join("; ")));
    }
    text
}

fn configuration_label(configuration: &str) -> String {
    match configuration {
        "latest" => "Latest".to_owned(),
        "released" => "Latest released".to_owned(),
        other => {
            if let Some((number, revision)) =
                other.strip_prefix("release:").and_then(|release| release.rsplit_once(':'))
            {
                format!("{number} Release {}", revision_letter(revision))
            } else {
                other
                    .strip_prefix("baseline:")
                    .map_or(other.to_owned(), |name| format!("Baseline {name}"))
            }
        }
    }
}

/// Chooses the configuration: Latest, Latest released, every release of a top-level assembly
/// (the tree exactly as released) and the saved baselines.
fn configuration_combo(
    ui: &mut egui::Ui,
    id: &str,
    width: f32,
    configuration: &mut String,
    baselines: &[String],
    releases: &[ReleaseConfiguration],
) {
    let selected = releases
        .iter()
        .find(|release| release.key() == *configuration)
        .map_or_else(|| configuration_label(configuration), ReleaseConfiguration::label);
    egui::ComboBox::from_id_salt(id)
        .width(width.max(120.0))
        .selected_text(selected)
        .show_ui(ui, |ui| {
            ui.selectable_value(configuration, "latest".to_owned(), "Latest")
                .on_hover_text("The newest revision of every part, in work or released");
            ui.selectable_value(configuration, "released".to_owned(), "Latest released")
                .on_hover_text("The newest released revision of every part");
            if !releases.is_empty() {
                ui.separator();
                ui.label(egui::RichText::new("Releases").small().weak());
                for release in releases {
                    ui.selectable_value(configuration, release.key(), release.label())
                        .on_hover_text(format!(
                            "{} {} and every part below it exactly as released",
                            release.number, release.revision
                        ));
                }
            }
            if !baselines.is_empty() {
                ui.separator();
                ui.label(egui::RichText::new("Baselines").small().weak());
                for name in baselines {
                    let value = format!("baseline:{name}");
                    let label = configuration_label(&value);
                    ui.selectable_value(configuration, value, label);
                }
            }
        });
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

/// Parts before assemblies, then by part number.
fn structure_order(a: &PartRow, b: &PartRow) -> Ordering {
    (a.part.kind == PartKind::Assembly, &a.part.number)
        .cmp(&(b.part.kind == PartKind::Assembly, &b.part.number))
}

/// The product structure, from the latest parts list of every assembly. Parts that no other part
/// uses are at the top level, and a part used by several assemblies appears under each of them.
fn part_tree(rows: &[PartRow]) -> Vec<TreeNode> {
    let by_number: BTreeMap<&str, &PartRow> = rows
        .iter()
        .map(|row| (row.part.number.as_str(), row))
        .collect();
    let used: BTreeSet<&str> = rows
        .iter()
        .flat_map(|row| {
            row.bom
                .iter()
                .filter(|child| child.number != row.part.number)
                .map(|child| child.number.as_str())
        })
        .collect();
    let mut order: Vec<&PartRow> = rows.iter().collect();
    order.sort_by(|a, b| structure_order(a, b));
    let mut visited = BTreeSet::new();
    let mut roots = Vec::new();
    for row in order.iter().filter(|row| !used.contains(row.part.number.as_str())) {
        roots.push(subtree(row, None, &by_number, &mut Vec::new(), &mut visited));
    }
    // Assemblies that only use each other in a loop have no top level; show them anyway.
    for row in &order {
        if !visited.contains(row.part.number.as_str()) {
            roots.push(subtree(row, None, &by_number, &mut Vec::new(), &mut visited));
        }
    }
    roots
}

fn subtree<'a>(
    row: &'a PartRow,
    qty: Option<u32>,
    rows: &BTreeMap<&'a str, &'a PartRow>,
    ancestors: &mut Vec<&'a str>,
    visited: &mut BTreeSet<&'a str>,
) -> TreeNode {
    let number = row.part.number.as_str();
    visited.insert(number);
    let mut node = TreeNode {
        number: number.to_owned(),
        qty,
        children: Vec::new(),
    };
    if ancestors.contains(&number) {
        return node;
    }
    let mut quantities: BTreeMap<&str, u32> = BTreeMap::new();
    for child in &row.bom {
        if rows.contains_key(child.number.as_str()) {
            *quantities.entry(child.number.as_str()).or_default() += child.qty;
        }
    }
    let mut children: Vec<(&'a PartRow, u32)> = quantities
        .into_iter()
        .map(|(child, qty)| (rows[child], qty))
        .collect();
    children.sort_by(|a, b| structure_order(a.0, b.0));
    ancestors.push(number);
    node.children = children
        .into_iter()
        .map(|(child, qty)| subtree(child, Some(qty), rows, ancestors, visited))
        .collect();
    ancestors.pop();
    node
}

fn kind_label(kind: &PartKind) -> &'static str {
    match kind {
        PartKind::Part => "Part",
        PartKind::Assembly => "Assembly",
    }
}

fn bom_line(number: &str, row: Option<&PartRow>, level: usize, qty: u32, total: u32) -> BomLine {
    BomLine {
        level,
        number: number.to_owned(),
        name: row.map_or("(not in project)".to_owned(), |row| row.part.name.clone()),
        kind: row.map_or("", |row| kind_label(&row.part.kind)),
        revision: row
            .and_then(|row| row.shown.as_ref())
            .map_or(String::new(), |revision| revision.id.clone()),
        state: row
            .and_then(|row| row.shown.as_ref())
            .map_or(String::new(), |revision| format!("{:?}", revision.state)),
        qty,
        total,
    }
}

/// The indented parts list of `top` (first line, level 0): each sub-assembly is followed by its
/// own parts one level deeper. Like the structure view it follows the latest revision of every
/// assembly. Repeated entries are added up, and an assembly that contains itself is listed but
/// not opened again.
fn bom_lines(top: &PartRow, rows: &[PartRow]) -> Vec<BomLine> {
    let by_number: BTreeMap<&str, &PartRow> = rows
        .iter()
        .map(|row| (row.part.number.as_str(), row))
        .collect();
    let mut lines = vec![bom_line(&top.part.number, Some(top), 0, 1, 1)];
    let mut ancestors = vec![top.part.number.as_str()];
    expand_bom(top, 1, 1, &by_number, &mut ancestors, &mut lines);
    lines
}

fn expand_bom<'a>(
    row: &'a PartRow,
    level: usize,
    parent_total: u32,
    rows: &BTreeMap<&'a str, &'a PartRow>,
    ancestors: &mut Vec<&'a str>,
    lines: &mut Vec<BomLine>,
) {
    let mut quantities: BTreeMap<&'a str, u32> = BTreeMap::new();
    for child in &row.bom {
        let qty = quantities.entry(child.number.as_str()).or_default();
        *qty = qty.saturating_add(child.qty);
    }
    let mut children: Vec<(&'a str, Option<&'a PartRow>, u32)> = quantities
        .into_iter()
        .map(|(number, qty)| (number, rows.get(number).copied(), qty))
        .collect();
    children.sort_by_key(|(number, child, _)| {
        (
            child.is_none(),
            child.is_none_or(|child| child.part.kind != PartKind::Assembly),
            *number,
        )
    });
    for (number, child, qty) in children {
        let total = parent_total.saturating_mul(qty);
        lines.push(bom_line(number, child, level, qty, total));
        if let Some(child) = child.filter(|_| !ancestors.contains(&number)) {
            ancestors.push(number);
            expand_bom(child, level + 1, total, rows, ancestors, lines);
            ancestors.pop();
        }
    }
}

fn csv_field(value: &str) -> String {
    if value.contains([',', '"', '\n', '\r']) || value.starts_with(' ') || value.ends_with(' ') {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_owned()
    }
}

/// The indented parts list as CSV: one header line, then the assembly itself at level 0.
fn bom_csv(lines: &[BomLine]) -> String {
    let mut csv = String::from("Level,Structure,Number,Name,Type,Revision,State,Qty,Total qty\n");
    for line in lines {
        let structure = format!("{}{}", "..".repeat(line.level), line.number);
        let fields = [
            line.level.to_string(),
            structure,
            line.number.clone(),
            line.name.clone(),
            line.kind.to_owned(),
            line.revision.clone(),
            line.state.clone(),
            line.qty.to_string(),
            line.total.to_string(),
        ];
        let fields: Vec<String> = fields.iter().map(|field| csv_field(field)).collect();
        csv.push_str(&fields.join(","));
        csv.push('\n');
    }
    csv
}

/// The name of a revision file; STEP files also show their schema (AP203, AP214, AP242, …),
/// and a 3MF that FreeCAD made instead of SolidCraft says so.
fn file_name_label(ui: &mut egui::Ui, directory: &Path, file: &RevisionFile) {
    match file_remark(&directory.join(&file.name), &file.sha256) {
        Some((short, long)) => {
            ui.horizontal(|ui| {
                ui.label(&file.name);
                ui.label(egui::RichText::new(short).small().weak()).on_hover_text(long);
            });
        }
        None => {
            ui.label(&file.name);
        }
    }
}

/// `(short, hover text)` remark of a file, read once per content (SHA-256): the schema of a
/// `.step`/`.stp` file, or that a `.3mf` was made with FreeCAD or assembled from part meshes.
fn file_remark(path: &Path, sha256: &str) -> Option<(String, String)> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    if !matches!(extension.as_str(), "step" | "stp" | "3mf") {
        return None;
    }
    thread_local! {
        static LABELS: std::cell::RefCell<HashMap<String, Option<(String, String)>>> = Default::default();
    }
    let key = if sha256.is_empty() { path.display().to_string() } else { sha256.to_owned() };
    LABELS.with(|labels| {
        labels
            .borrow_mut()
            .entry(key)
            .or_insert_with(|| {
                if extension == "3mf" {
                    if assembly_mesh::assembled_from_parts(path) {
                        return Some((
                            "assembled from part meshes".to_owned(),
                            "SolidCraft's 3MF export of the assembly failed or timed out, so rust-edm placed its parts' model.3mf meshes as in the assembly".to_owned(),
                        ));
                    }
                    return freecad::made_by_freecad(path).then(|| {
                        (
                            "made with FreeCAD".to_owned(),
                            "SolidCraft's 3MF export failed or timed out, so FreeCAD meshed the imported STEP body".to_owned(),
                        )
                    });
                }
                step_schema(path).map(|schema| {
                    let short = schema.protocol.map_or_else(|| "STEP".to_owned(), |protocol| format!("STEP {protocol}"));
                    (short, format!("{}; the original STEP geometry of the body", schema.label()))
                })
            })
            .clone()
    })
}

/// A structure entry: collapsible when it has children, indented like one when it has none.
fn tree_node(
    ui: &mut egui::Ui,
    parent: egui::Id,
    node: &TreeNode,
    view: &PartListView,
    clicked: &mut Option<String>,
    actions: &mut Vec<Action>,
) {
    let Some(row) = view.rows.get(node.number.as_str()) else {
        return;
    };
    let id = parent.with(&node.number);
    if node.children.is_empty() {
        ui.horizontal(|ui| {
            let size = egui::vec2(ui.spacing().indent, ui.spacing().icon_width);
            ui.allocate_exact_size(size, egui::Sense::hover());
            part_row(ui, row, node.qty, view, clicked, actions);
        });
    } else {
        egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, true)
            .show_header(ui, |ui| part_row(ui, row, node.qty, view, clicked, actions))
            .body(|ui| {
                for child in &node.children {
                    tree_node(ui, id, child, view, clicked, actions);
                }
            });
    }
}


/// Icon, number, name, revision, quantity and lock of one part, with its right-click menu.
fn part_row(
    ui: &mut egui::Ui,
    row: &PartRow,
    qty: Option<u32>,
    view: &PartListView,
    clicked: &mut Option<String>,
    actions: &mut Vec<Action>,
) {
    let icon = match row.part.kind {
        PartKind::Part => Icon::Part,
        PartKind::Assembly => Icon::Assembly,
    };
    ui.add(icon.image(16.0));
    let revision = match (&row.shown, &row.latest) {
        (Some(revision), _) => format!("  {}", revision.id),
        (None, Some(_)) => "  —".to_owned(),
        (None, None) => String::new(),
    };
    let quantity = qty
        .filter(|qty| *qty > 1)
        .map_or(String::new(), |qty| format!("  ×{qty}"));
    let mut text = egui::RichText::new(format!(
        "{}  {}{revision}{quantity}",
        row.part.number, row.part.name
    ));
    if row.shown.is_none() {
        text = text.weak();
    }
    let response = ui.selectable_label(view.selected == Some(row.part.number.as_str()), text);
    let response = if row.shown.is_none() && row.latest.is_some() {
        response.on_hover_text("Not in the chosen configuration")
    } else {
        response
    };
    if let Some(shown) = row.shown.as_ref().filter(|r| r.state == RevisionState::Released) {
        ui.add(Icon::Released.image(14.0))
            .on_hover_text(format!("{} is released", shown.id));
    }
    if let Some(lock) = &row.lock {
        ui.add(Icon::Locked.image(14.0))
            .on_hover_text(format!("Checked out to {}", lock.display()));
    }
    if let Some(revision) = &row.mfg {
        let mut text = format!("Manufacturing {} ({:?}, based on {})", revision.id, revision.state, revision.engineering);
        if let Some(folder) = &row.mfg_lock {
            text.push_str(&format!("; checked out to {}", folder.display()));
        }
        let tint = if revision.state == RevisionState::Released {
            egui::Color32::WHITE
        } else {
            egui::Color32::from_white_alpha(120)
        };
        ui.add(Icon::Manufacturing.image(14.0).tint(tint)).on_hover_text(text);
    }
    if let Some(origin) = &row.part.origin {
        ui.add(Icon::ExternalProject.image(14.0)).on_hover_text(format!(
            "From project {}; release {} in use",
            origin.project_name, origin.revision
        ));
    }
    if response.clicked() || response.secondary_clicked() {
        *clicked = Some(row.part.number.clone());
    }
    if response.double_clicked() {
        *clicked = Some(row.part.number.clone());
        actions.push(if view.build { Action::BuildOpenInSolidCraft } else { Action::OpenInSolidCraft });
    }
    response.context_menu(|ui| {
        let own = !row.part.is_external();
        let build_items = [
            (Icon::OpenSolidCraft, "Open in SolidCraft", Action::BuildOpenInSolidCraft, true),
            (Icon::AddFiles, "Add or replace files…", Action::BuildAddFiles, true),
            (Icon::Refresh, "Regenerate previews", Action::BuildPreviews, true),
            (Icon::OpenFolder, "Open folder", Action::BuildOpenFolder, true),
            (Icon::Delete, "Delete…", Action::BuildDelete, true),
        ];
        let items = [
            (Icon::OpenSolidCraft, "Open in SolidCraft", Action::OpenInSolidCraft, true),
            (Icon::SwitchRelease, "Switch release…", Action::SwitchRelease, !own),
            (Icon::CheckOut, "Check out", Action::CheckOut, row.lock.is_none()),
            (Icon::AddToWorkspace, "Add to workspace", Action::AddToWorkspace, true),
            (Icon::AssemblyNew, "New assembly with this part", Action::NewAssembly, true),
            (Icon::Revise, "Revise", Action::Revise, own && row.lock.is_none() && row.latest.as_ref().is_some_and(|r| r.state != RevisionState::InWork)),
            (Icon::RollBack, "Roll back…", Action::RollBack(None), own && row.lock.is_none() && row.latest.as_ref().is_some_and(|r| r.id != "A.1")),
            (Icon::Release, "Release", Action::Release, own && row.lock.is_none() && row.latest.as_ref().is_some_and(|r| r.state == RevisionState::InWork)),
            (Icon::RemoveFromWorkspace, "Remove from workspace", Action::RemoveFromWorkspace, view.workspace_parts.contains(&row.part.number)),
            (Icon::Delete, "Delete…", Action::Delete, true),
        ];
        let items: Vec<_> = if view.build { build_items.into() } else { items.into() };
        for (icon, label, action, enabled) in items {
            if ui
                .add_enabled(enabled, egui::Button::image_and_text(icon.image(16.0), label))
                .clicked()
            {
                *clicked = Some(row.part.number.clone());
                actions.push(action);
                ui.close_menu();
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::{
        PartRow, TreeNode, bom_csv, bom_lines, configuration_label, folder_name_from, part_tree,
    };
    use rust_edm::core::{BomEntry, Part, PartKind};

    fn row(number: &str, kind: PartKind, bom: &[(&str, u32)]) -> PartRow {
        PartRow {
            part: Part {
                number: number.to_owned(),
                name: number.to_owned(),
                kind,
                file_stem: number.to_owned(),
                description: String::new(),
                category: String::new(),
                origin: None,
            },
            latest: None,
            shown: None,
            lock: None,
            mfg: None,
            mfg_lock: None,
            bom: bom
                .iter()
                .map(|(number, qty)| BomEntry {
                    number: (*number).to_owned(),
                    qty: *qty,
                })
                .collect(),
        }
    }

    /// One line per node, indented by depth, with the quantity in the parent.
    fn outline(nodes: &[TreeNode]) -> Vec<String> {
        fn walk(nodes: &[TreeNode], depth: usize, lines: &mut Vec<String>) {
            for node in nodes {
                let qty = node.qty.map_or(String::new(), |qty| format!(" x{qty}"));
                lines.push(format!("{}{}{qty}", "  ".repeat(depth), node.number));
                walk(&node.children, depth + 1, lines);
            }
        }
        let mut lines = Vec::new();
        walk(nodes, 0, &mut lines);
        lines
    }

    #[test]
    fn builds_the_product_structure_from_parts_lists() {
        let rows = [
            row("TEL-0001", PartKind::Part, &[]),
            row("TEL-0002", PartKind::Part, &[]),
            row("TEL-0003", PartKind::Part, &[]),
            row("TEL-0004", PartKind::Assembly, &[("TEL-0002", 1), ("TEL-0001", 4)]),
            row("TEL-0005", PartKind::Assembly, &[("TEL-0003", 2), ("TEL-0004", 1), ("TEL-0404", 1)]),
            row("TEL-0006", PartKind::Part, &[]),
            row("TEL-0007", PartKind::Assembly, &[("TEL-0003", 1), ("TEL-0003", 2)]),
        ];
        assert_eq!(
            outline(&part_tree(&rows)),
            [
                "TEL-0006",
                "TEL-0005",
                "  TEL-0003 x2",
                "  TEL-0004 x1",
                "    TEL-0001 x4",
                "    TEL-0002 x1",
                "TEL-0007",
                "  TEL-0003 x3",
            ]
        );
    }

    #[test]
    fn assemblies_using_each_other_still_show_once_at_the_top() {
        let rows = [
            row("TEL-0001", PartKind::Assembly, &[("TEL-0002", 1)]),
            row("TEL-0002", PartKind::Assembly, &[("TEL-0001", 1)]),
            row("TEL-0003", PartKind::Assembly, &[("TEL-0003", 1)]),
        ];
        assert_eq!(
            outline(&part_tree(&rows)),
            [
                "TEL-0003",
                "  TEL-0003 x1",
                "TEL-0001",
                "  TEL-0002 x1",
                "    TEL-0001 x1",
            ]
        );
    }

    /// One line per BOM line: indented number, quantity in the parent and total.
    fn bom_outline(top: &PartRow, rows: &[PartRow]) -> Vec<String> {
        bom_lines(top, rows)
            .iter()
            .map(|line| format!("{}{} x{} ={}", "  ".repeat(line.level), line.number, line.qty, line.total))
            .collect()
    }

    #[test]
    fn lists_parts_inside_sub_assemblies_indented() {
        let rows = [
            row("TEL-0001", PartKind::Part, &[]),
            row("TEL-0002", PartKind::Part, &[]),
            row("TEL-0003", PartKind::Part, &[]),
            row("TEL-0004", PartKind::Assembly, &[("TEL-0002", 1), ("TEL-0001", 4)]),
            row("TEL-0005", PartKind::Assembly, &[("TEL-0004", 1), ("TEL-0001", 2)]),
            row("TEL-0006", PartKind::Assembly, &[("TEL-0003", 1), ("TEL-0005", 2), ("TEL-0003", 1), ("TEL-0404", 1)]),
        ];
        assert_eq!(
            bom_outline(&rows[5], &rows),
            [
                "TEL-0006 x1 =1",
                "  TEL-0005 x2 =2",
                "    TEL-0004 x1 =2",
                "      TEL-0001 x4 =8",
                "      TEL-0002 x1 =2",
                "    TEL-0001 x2 =4",
                "  TEL-0003 x2 =2",
                "  TEL-0404 x1 =1",
            ]
        );
        assert_eq!(bom_outline(&rows[0], &rows), ["TEL-0001 x1 =1"]);
    }

    #[test]
    fn bom_of_assemblies_containing_themselves_ends() {
        let rows = [
            row("TEL-0001", PartKind::Assembly, &[("TEL-0002", 1)]),
            row("TEL-0002", PartKind::Assembly, &[("TEL-0001", 3)]),
        ];
        assert_eq!(
            bom_outline(&rows[0], &rows),
            ["TEL-0001 x1 =1", "  TEL-0002 x1 =1", "    TEL-0001 x3 =3"]
        );
    }

    #[test]
    fn exports_the_bom_as_csv() {
        let mut rows = vec![
            row("TEL-0001", PartKind::Part, &[]),
            row("TEL-0002", PartKind::Assembly, &[("TEL-0001", 2)]),
            row("TEL-0003", PartKind::Assembly, &[("TEL-0002", 3)]),
        ];
        rows[0].part.name = "Bolt M4, \"long\"".to_owned();
        assert_eq!(
            bom_csv(&bom_lines(&rows[2], &rows)),
            "Level,Structure,Number,Name,Type,Revision,State,Qty,Total qty\n\
             0,TEL-0003,TEL-0003,TEL-0003,Assembly,,,1,1\n\
             1,..TEL-0002,TEL-0002,TEL-0002,Assembly,,,3,3\n\
             2,....TEL-0001,TEL-0001,\"Bolt M4, \"\"long\"\"\",Part,,,2,6\n"
        );
    }

    #[test]
    fn derives_safe_project_folder_names() {
        assert_eq!(
            folder_name_from("  Telescope 200/1000 "),
            "Telescope_200_1000"
        );
        assert_eq!(folder_name_from("../.."), "");
        assert_eq!(folder_name_from("TEL-Main"), "TEL-Main");
    }

    #[test]
    fn labels_configurations() {
        assert_eq!(configuration_label("released"), "Latest released");
        assert_eq!(configuration_label("baseline:v1"), "Baseline v1");
        assert_eq!(configuration_label("release:TEL-0008:B.2"), "TEL-0008 Release B");
    }
}
