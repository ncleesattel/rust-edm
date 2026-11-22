---
sessionId: session-261120-112124-ytus
---

# Requirements

### Overview & Goals
All requested changes are **feasible** with the current files-and-TOML design and need no new dependencies:

| Request | Feasibility | Notes |
|---|---|---|
| Group Files + Manufacturing in the Files tab (as in `manu.png`) | Trivial | GUI-only: the Manufacturing detail tab is removed, and its content is shown below the engineering files |
| PrusaSlicer default `flatpak run com.prusa3d.PrusaSlicer` | Trivial | Used when the Settings field is empty, in `slicer.rs` |
| Ribbon `Project, Design, Make, Build, View` | High | Adds one `RibbonTab` and changes the left panel for each tab |
| Project tab with Specification / Technical Documents / Analysis Reports | High | New `docs/<category>/` folders with a `docs.toml` log, no release |
| Build with its own folder, STEP import, delete, replace, no release | High | `build/` is a nested rust-edm project with releasing turned off, so the existing import, delete and replace code is reused |
| Move existing `tool`/`rig` parts to Build | Medium | New "Move to Build" action and CLI command |

### Scope
**In scope**
- Merge the Files and Manufacturing detail tabs into **Files**.
- PrusaSlicer default command.
- Five ribbon tabs: Project, Design, Make, Build, View.
- Project documents in three fixed categories.
- A Build area with its own items, STEP import, new part, add/replace/remove files, delete, open in SolidCraft, viewer.
- A Move to Build command.
- The category tag is removed from the Design UI.
- CLI commands and `VIBE.md`.

**Out of scope**
- Versions and releases for project documents or Build items.
- Manufacturing data (Make) for Build items.
- Build items in Design BOMs, baselines or release configurations.
- Workspace check-out/in for Build items (they are edited in place).

### User Stories
- As a manufacturing engineer, I want engineering and manufacturing files on one Files tab, so that I see everything for a part in one place.
- As a user, I want PrusaSlicer to start through flatpak without any setup.
- As a project lead, I want to keep specifications, technical documents and analysis reports at project level, apart from the parts.
- As a builder, I want to import or create fixtures, protective plates and holding devices in a separate Build area without a release process, and to delete or replace them freely.
- As a user, I want to move parts I tagged as `tool`/`rig` into Build.

### Functional Requirements
- **Files tab**
  - The top area lists the engineering files and the addenda, unchanged.
  - Below a resizable separator, the former Manufacturing content follows: start/revise data, Open in PrusaSlicer, files with Open folder, order items, and addenda.
  - The "Manufacturing" detail tab is removed. Actions that used to switch to it (order items, check-in) now switch to Files.
- **PrusaSlicer**
  - If `prusaslicer` in `edm-project.toml` is empty, rust-edm runs `flatpak run com.prusa3d.PrusaSlicer <file>`.
  - The Settings field shows this default as its hint.
  - **Use found** still fills the field from the desktop entry or the PATH.
- **Ribbon**
  - **Project**
    - The left panel shows the three document categories instead of the part list. The centre shows the documents of the selected category: name, date, user, note, Open, Replace, Delete.
    - Ribbon groups: Project (new/open/refresh), Documents (Add, Replace, Delete, Open folder), Workspace (set, configuration, open folder, status, check in), Baselines, Settings.
    - The part-level buttons Check out, Add to workspace and Remove from workspace move to **Design → Workspace**, because no part can be selected on the Project tab.
  - **Design / Make**
    - These keep the part list and the detail tabs (Info, Files, History, BOM, Where used, Viewer).
    - Design gets **Move to Build** in its Edit group.
    - The category field, column and filter are removed.
  - **Build**
    - The left panel lists the Build items. The centre has the tabs Info, Files and Viewer.
    - Ribbon: New part, Import STEP, Add/Replace files, Remove file, Delete, Open in SolidCraft, Regenerate previews, Open folder.
    - There are no Release, Revise, Check out, BOM release or Make actions.
  - **View**: unchanged. It works on the shown item in Design, Make and Build.
- **Project documents**
  - Adding a file whose name already exists asks you to Replace it. The old file is kept under `docs/<category>/.replaced/`.
  - Deleting a document moves it to `deleted/docs/`.
  - Each action is logged in `docs.toml` (SHA-256, time, user, note).
- **Build**
  - The data is stored in `build/`, a nested project, created the first time it is needed. It has its own numbers `<prefix>-B0001` and no release states.
  - STEP import works there with the same dialog and options as in Design.
  - Replacing a file overwrites it in the item's single revision, and the previews are regenerated if the model changed.
  - Deleting an item moves it to `build/deleted/`.
- **Move to Build**
  - This copies the latest revision files of a Design part into a new Build item (name, description and files) and then deletes the part in Design (moved to `deleted/`).
  - It is refused if the part is used in an assembly, is checked out, comes from another project, or has released manufacturing data.
  - Also available on the CLI.

### Non-Functional Requirements
- Backward compatible: projects without `build/` or `docs/` open unchanged. The `category` field stays in `part.toml` and is still read.
- Release manifests and `verify` in `parts/` are not affected.

# Technical Design

### Current Implementation
- `src/gui/app.rs`:
  - `enum RibbonTab { Project, Design, Make, View }`; `ribbon()` draws the groups for each tab (from line ~1607).
  - `enum Tab { Info, Files, History, Bom, WhereUsed, Manufacturing, Viewer }`. `details()` draws the tabs, `Tab::Files` the file grid, and `manufacturing_tab()` the Manufacturing content.
  - `update()` always shows `SidePanel::left("parts")` with `part_list()`.
  - The Project tab contains part-level Check out / Add to workspace / Remove from workspace.
  - Category: `Action::SetCategory`, the filter in `part_list`, `SUGGESTED_CATEGORIES`.
- `src/core/slicer.rs`: `resolve_prusaslicer` uses the configured command, else `detect_prusaslicer()` (desktop entry/PATH), else an error.
- `src/core/project.rs`: `Project::initialize/open`, `parts/` and `baselines/`, `create_part`, `add_files`, `delete_part` (moves to `deleted/`), `ensure_own`, `release_tree`, `revise`.
- `src/core/step_import.rs`: `import_step(&Project, …)` uses only `Project` methods (`next_part_number`, `create_part`, `delete_part`). Pointing it at another `Project` is enough to import into Build.
- `src/core/model.rs`: `ProjectConfig` with serde defaults; `Part::category`.
- CLI: `src/bin/edm.rs` with a clap `Command` enum.

### Key Decisions
- **Build is a `build/` folder in the same project (user choice).** It is a nested `Project` with its own `edm-project.toml` and `ProjectConfig::build = true`, and it is never released. `import_step`, `create_part`, `add_files`, `delete_part`, previews and the viewer therefore work without changes. `release_tree`, `revise`, `create_mfg` and the workspace check-out refuse to run when `config.build` is set.
- **Build config is inherited.** The nested config takes `solidcraft_cli`, `solidcraft_app`, `user` and `prusaslicer` from the parent at open time, so Settings only has to be set once. Its prefix is `<prefix>-B` and its name is `<name> Build`.
- **Project documents are plain folders with a log (user choice).** They are in `docs/<category>/` with `docs.toml`, and replaced files are kept in `.replaced/`.
- **Tagged parts move with a Move to Build command (user choice).** The category UI is removed, and the field stays readable for compatibility.
- **The part-level workspace buttons move to Design**, because the Project tab no longer shows parts.
- **The PrusaSlicer default is a constant** `DEFAULT_PRUSASLICER = "flatpak run com.prusa3d.PrusaSlicer"`. It is used when the setting is empty, instead of desktop-entry detection, which stays behind **Use found**.

### Data Models / Contracts
```rust
// model.rs
pub struct ProjectConfig { /* … */
    /// A Build area: no release, revise, manufacturing or workspace check-out.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")] pub build: bool }

pub enum DocCategory { Specification, TechnicalDocuments, AnalysisReports }
// folder names: specification, technical-documents, analysis-reports; titles for the GUI

pub struct ProjectDocument { pub name: String, pub sha256: String, pub added: String,
    pub user: String, #[serde(default)] pub note: String,
    #[serde(default)] pub replaced: Vec<ReplacedDocument> }   // older versions in .replaced/
pub struct ReplacedDocument { pub stored_as: String, pub sha256: String, pub replaced: String, pub user: String }
```
```rust
// core/docs.rs
pub fn documents(project: &Project, category: DocCategory) -> Result<Vec<ProjectDocument>>;
pub fn add_documents(project, category, sources: &[PathBuf], note: &str) -> Result<Vec<ProjectDocument>>; // refuses existing names
pub fn replace_document(project, category, name: &str, source: &Path, note: &str) -> Result<ProjectDocument>;
pub fn delete_document(project, category, name: &str) -> Result<()>;   // -> deleted/docs/<category>/
pub fn document_path(project, category, name) -> PathBuf;

// core/build.rs
pub const BUILD_DIR: &str = "build";
pub fn build_project(project: &Project) -> Result<Project>;       // open or initialise build/, inherit tool settings
pub fn has_build(project: &Project) -> bool;
pub fn replace_file(build: &Project, number: &str, source: &Path) -> Result<Revision>; // overwrite + previews if .sc
pub fn move_to_build(project: &Project, number: &str) -> Result<Part>; // returns the new Build part

// core/slicer.rs
pub const DEFAULT_PRUSASLICER: &str = "flatpak run com.prusa3d.PrusaSlicer";
// resolve_prusaslicer("") -> DEFAULT_PRUSASLICER (no error any more)
```
Guards: `Project::release_tree`, `revise`, `roll_back`, `manufacturing::create_mfg` and `workspace::checkout` call `ensure_not_build()`, which gives the error "Build items have no release process".

### Proposed Changes
- **Files tab (`app.rs`)**: remove `Tab::Manufacturing` and its title. `Tab::Files` draws the existing file grid, then `ui.separator()` with a resizable area (`egui::TopBottomPanel::bottom` inside the central panel, or `egui::Resize`), then the existing `manufacturing_tab()` content. References to `Tab::Manufacturing` become `Tab::Files`.
- **Ribbon (`app.rs`)**: add `RibbonTab::Build` between Make and View, and change the groups as described in Requirements. In `update()`, the left panel depends on the tab: `docs_panel()` for Project, `part_list()` for Design/Make, `build_list()` for Build. The centre is `docs_view()`, `details()` or `build_details()` (Info/Files/Viewer, reusing the file grid and `viewer`).
- **App state**: new fields `build: Option<Project>`, `build_rows: Vec<PartRow>`, `build_selected`, `doc_category` and `docs`. `reload()` also loads them. New `Action`s:
  - `AddDocuments`, `ReplaceDocument(DocCategory, String)`, `DeleteDocument(..)`, `OpenDocsFolder`
  - `BuildNewPart`, `BuildImportStep`, `BuildAddFiles`, `BuildRemoveFile(String)`, `BuildDelete`, `BuildOpenInSolidCraft`, `BuildPreviews`, `BuildOpenFolder`
  - `MoveToBuild`
- **STEP import dialog**: it gets a target (`Design`/`Build`) and runs `import_step` on `self.project` or on the build project.
- **Category**: remove `Action::SetCategory`, the filter and the column in the GUI. CLI `category`/`list --category` stay for reading old tags.
- **CLI (`edm.rs`)**:
  - `doc list|add|replace|delete <project> <category> …`
  - `build list|new|import|add|remove|delete|previews <project> …`
  - `move-to-build <project> <number>`
- **Icons**: new Tabler SVGs `build` (hammer), `document` and `move` in `assets/icons/`, registered in `ribbon::Icon`.

### File Structure
```
src/core/model.rs      (modified: ProjectConfig::build, DocCategory, ProjectDocument)
src/core/docs.rs       (new)
src/core/build.rs      (new)
src/core/mod.rs        (modified)
src/core/project.rs    (modified: ensure_not_build guards)
src/core/manufacturing.rs, workspace.rs (modified: guards)
src/core/slicer.rs     (modified: DEFAULT_PRUSASLICER)
src/bin/edm.rs         (modified: doc, build, move-to-build)
src/gui/app.rs, ribbon.rs (modified)
assets/icons/*.svg     (new: build, document, move)
VIBE.md                (modified)
```
On-disk layout:
```
<project>/
  edm-project.toml
  parts/ … baselines/ … deleted/
  docs/specification/docs.toml + *.pdf (+ .replaced/)
  docs/technical-documents/…
  docs/analysis-reports/…
  build/edm-project.toml (build = true, prefix TEL-B)
  build/parts/TEL-B0001/A.1/model.sc, iso.png, model.3mf
  build/deleted/…
```

### Architecture Diagram
```mermaid
graph LR
  RT[RibbonTab] -->|Project| DP[docs_panel + docs_view]
  RT -->|Design Make| PL[part_list + details]
  RT -->|Build| BL[build_list + build_details]
  DP --> DOCS[core docs.rs]
  PL --> PRJ[Project parts/]
  BL --> BLD[core build.rs]
  BLD --> BP[nested Project build/]
  SI[step_import] --> PRJ
  SI --> BP
  PRJ -->|move_to_build| BP
```

### Risks
- **The nested project inside the root**: `Project::open` on the root must not treat `build/` as parts. It only scans `parts/`, so this is safe, and a test checks it. Opening `build/` directly in the GUI also works.
- **Replacing a model in Build**: there is no release, so the single revision is edited in place. `add_files` must accept the InWork revision, and its iteration behaviour is kept (an iteration bump is fine as history).
- **Move to Build** loses Design history. Mitigation: the part goes to `deleted/` (recoverable), and the Build item's description records "moved from TEL-0007 A.2".
- **Flatpak missing**: with an empty setting, the start fails with "flatpak not found — set the PrusaSlicer command in Settings".

# Testing

### Validation Approach
Unit tests with `tempfile::tempdir()` and fake `.sc` files / fake `solidcraft-cli` scripts, following the existing tests in `project.rs`, `manufacturing.rs` and `solidcraft.rs`. Then `cargo build` (no warnings) and `cargo test`, a CLI run on a temporary project, and starting the GUI on it.

### Key Scenarios
- `resolve_prusaslicer("")` returns `flatpak run com.prusa3d.PrusaSlicer`, and a configured value wins.
- Docs:
  - Adding a PDF to Specification writes `docs/specification/docs.toml` with SHA-256 and the user.
  - Replacing it keeps the old copy in `.replaced/`.
  - Deleting moves it to `deleted/docs/`.
  - Adding an existing name is refused.
- Build:
  - `build_project` creates `build/` with `build = true` and prefix `TEL-B`, and inherits the SolidCraft CLI.
  - `create_part` there gives `TEL-B0001`.
  - `release_tree`, `revise` and `create_mfg` on it are refused.
  - `delete_part` moves the item to `build/deleted/`.
  - `replace_file` overwrites the file and updates the hash.
- STEP import into the build project, using the existing STEP test fixture, creates `TEL-B…` items and nothing in `parts/`.
- `move_to_build`:
  - A free part is copied to Build and moved to `deleted/` in Design.
  - A part used in an assembly, a checked-out part, an external part, or a part with released manufacturing data is refused.

### Edge Cases
- An old project without `build/`/`docs/` opens, and `list_parts` is unchanged after `build/` is created.
- `part.toml` files with `category = "tool"` still load.
- Existing engineering, manufacturing and slicer tests still pass.

# Delivery Steps

### ✓ Step 1: Merge Files and Manufacturing tabs and set the PrusaSlicer default
The Files tab shows the engineering files on top and the manufacturing data below, as in `manu.png`, and PrusaSlicer starts via flatpak by default.
- In `app.rs`:
  - Remove `Tab::Manufacturing`.
  - Draw the `manufacturing_tab()` content below the file grid in `Tab::Files`, with a resizable separator.
  - Redirect `Tab::Manufacturing` uses to `Tab::Files`.
- In `slicer.rs`:
  - Add `DEFAULT_PRUSASLICER`.
  - `resolve_prusaslicer("")` returns it.
  - Add a clear error when `flatpak` is missing.
- Settings dialog: hint text shows the default; **Use found** is kept.
- Tests: default/configured resolution; existing slicer tests still pass.

### ✓ Step 2: Project documents core and Project tab view
The Project tab shows Specification, Technical Documents and Analysis Reports instead of the part list, and documents can be added, replaced, opened and deleted.
- `model.rs`: `DocCategory`, `ProjectDocument`, `ReplacedDocument`.
- New `src/core/docs.rs`:
  - `documents`, `add_documents`, `replace_document`, `delete_document`, `document_path`
  - Stored in `docs/<category>/docs.toml`, with `.replaced/` and `deleted/docs/`.
- `app.rs`:
  - `docs_panel()`/`docs_view()` replace the part list and details when `RibbonTab::Project` is active.
  - New Documents ribbon group and doc `Action`s.
  - Move Check out / Add to workspace / Remove from workspace to a Workspace group on Design.
- CLI: `edm doc list|add|replace|delete`.
- Tests: add, replace keeps old copy, delete, duplicate refused.

### ✓ Step 3: Build area core as a nested no-release project
A `build/` project with `TEL-B` numbers exists, where items can be created, STEP-imported, replaced and deleted but never released.
- `ProjectConfig::build` flag.
- `ensure_not_build()` guards in `project.rs` (release, revise, roll back), `manufacturing::create_mfg` and `workspace::checkout`.
- New `src/core/build.rs`:
  - `build_project` (open or initialise, inherit tool settings)
  - `has_build`
  - `replace_file` (overwrite + regenerate previews for `.sc`)
- `import_step` is reused on the build project, with no change to `step_import.rs`.
- CLI: `edm build list|new|import|add|remove|delete|previews`.
- Tests: init/inherit, numbering, guards, delete to `build/deleted/`, STEP import into build only, root `list_parts` unaffected.

### ✓ Step 4: Build ribbon tab and Build view in the GUI
The ribbon reads Project, Design, Make, Build, View, and the Build tab shows its own item list and details.
- Add `RibbonTab::Build` with the groups:
  - Create: New part, Import STEP
  - Edit: Add/Replace files, Remove file, Delete
  - Open: Open in SolidCraft, Regenerate previews, Open folder
- App state `build`, `build_rows` and `build_selected`, loaded in `reload()`. `build_list()` is the left panel and `build_details()` has the Info/Files/Viewer tabs, reusing the file grid and viewer.
- The STEP import and New part dialogs get a Design/Build target.
- View tab actions work on the shown Build item.
- New icons `build`, `document` and `move` in `assets/icons/` + `ribbon::Icon`.

### ✓ Step 5: Move to Build, category UI removal and documentation
Tagged tool/rig parts can be moved into Build, the category UI is gone, and `VIBE.md` describes the new layout.
- `build::move_to_build`:
  - Copies the latest revision files, name and description (noting "moved from <number> <rev>") into a new Build item.
  - Then `delete_part` in Design.
  - Refused for parts used in assemblies, checked-out, external or with released manufacturing data.
- GUI: **Move to Build** in the Design Edit group, with confirmation. Remove the category field, column, filter and `Action::SetCategory`.
- CLI: `edm move-to-build <project> <number>`.
- Tests: success and each refusal.
- Update `VIBE.md`: ribbon Project/Design/Make/Build/View, Files tab layout, docs and build disk layout, PrusaSlicer default, CLI table.