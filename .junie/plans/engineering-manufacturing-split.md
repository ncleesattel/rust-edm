---
sessionId: session-261120-112124-ytus
---

# Requirements

### Overview & Goals
All four requests are **feasible**. None of them needs a new crate: `image` is already a dependency.

| Request | Feasibility | Size | Notes |
|---|---|---|---|
| List / Structure switch in the Build part list | High | Small | Build rows already carry their BOM, so `part_tree`/`tree_node` from Design are reused |
| Preferred CAD tool SolidCraft or FreeCAD for STEP import | High (bodies only, user choice) | Large | Tested: FreeCAD 1.1.4 flatpak (`FreeCADCmd`) imported `rut.step`, saved a valid `.FCStd` and wrote a 3MF in **1.6 s**, where SolidCraft hangs |
| Generated files `.sc/.png/.3mf` or `.FCStd/.png/.3mf` | High | Medium | Headless FreeCAD cannot render images, so rust-edm renders `iso.png` itself from the 3MF (user choice) |
| Keep the original STEP geometry with its version | High | Small | The importer already writes one STEP per body with the original header. `FILE_SCHEMA` gives AP203/AP214/AP242 (`rut.step` is AP242) |

### Scope
**In scope**
- List/Structure toggle in the Build tab.
- Project setting **CAD tool**: SolidCraft (default) or FreeCAD, plus FreeCAD command lines.
- STEP import with FreeCAD: each body becomes a part with `model.FCStd`, `model.3mf` and `iso.png`.
- Opening FreeCAD parts in FreeCAD (Design and Build), with previews made again on check-in or Regenerate previews.
- Rust ISO PNG renderer, also used when SolidCraft's PNG step fails.
- `model.step` (the original body geometry) stored with every imported part, and the STEP AP/schema shown in the Files tab and `edm show`.

**Out of scope (user choice: FreeCAD for single bodies only)**
- FreeCAD assemblies: no `.FCStd` assemblies, App::Link rewriting or BOMs read from FreeCAD files. Assemblies still need SolidCraft.
- Converting existing `.sc` parts to FreeCAD or the other way round.
- Starting the FreeCAD window off-screen to take screenshots.

### User Stories
- As a builder, I want the Build list to show List and Structure like Design, so that imported fixture assemblies are not confusing.
- As a user, I want to choose FreeCAD as my CAD tool, so that STEP imports produce `.FCStd` files I can edit in FreeCAD.
- As an engineer, I want the original STEP of each body kept in Files with its AP version, so that I can pass on the exact source geometry.

### Functional Requirements
- **Build list**
  - The Build header has the same `List` / `Structure` buttons as Design.
  - Structure shows Build assemblies with their children (from the latest revision's BOM). List shows all items in number order.
  - The choice is kept separately from the Design list.
- **CAD tool setting**
  - Settings and `edm settings --cad-tool solidcraft|freecad` choose the tool.
  - FreeCAD has two commands:
    - FreeCAD CLI: default `flatpak run --command=FreeCADCmd org.freecad.FreeCAD`.
    - FreeCAD app: default `flatpak run org.freecad.FreeCAD`.
  - Build inherits the setting from the parent project, like the SolidCraft settings.
  - The tool for an existing part follows its model file (`model.sc` → SolidCraft, `model.FCStd` → FreeCAD). The setting only decides new imports, so mixed projects keep working.
- **STEP import with FreeCAD**
  - Every body gets `model.FCStd`, `model.3mf`, `iso.png` and `model.step`. Metadata (number, revision, description) goes into the FreeCAD document's label and properties.
  - If the file contains assemblies, the import dialog says "FreeCAD: assemblies are not supported; the bodies are imported as separate parts". The import then creates only the leaf parts, merging identical ones, and reports a warning.
  - Creating or building a new assembly from FreeCAD parts is refused with a clear message.
  - The 2-minute preview time limit also applies to FreeCAD.
- **Open / previews**
  - "Open in SolidCraft" becomes "Open in CAD" and opens the part's model in its tool.
  - Workspace check-out/check-in of FreeCAD parts copies `<stem>.FCStd`. On check-in, a changed file gets a new 3MF and PNG.
- **ISO PNG renderer**
  - It renders the 3MF mesh at 512×512 px from an isometric view: flat-shaded, light background, z-buffered.
  - It is used for FreeCAD parts, and for SolidCraft parts whose PNG step failed or timed out (with a warning).
- **Original STEP**
  - Each imported part stores `model.step`, the body as written by `StepFile::write_part` with the original header. The top-level item of an import also stores the original file under its own name, unless it is a single body (then `model.step` is enough).
  - In the Files tab, `.step`/`.stp` files (including manually added ones) show e.g. "STEP AP242 – managed model based 3D engineering" or "STEP AP214 – automotive design", plus the originating system from `FILE_NAME`.
  - Build items may remove or replace `model.step`.

### Non-Functional Requirements
- Backward compatible: the new config fields use serde defaults, and existing `.sc` projects behave exactly as today.
- FreeCAD runs headless and never opens a window during import.
- Existing release manifests and `verify` are not affected.


# Technical Design

### Current Implementation
- **Build list** (`src/gui/app.rs`):
  - `build_list()` (~line 2781) draws a flat list of `build_rows`.
  - Design's `part_list()` has the `flat_list` toggle and uses `part_tree(rows)` + `tree_node()` with a `PartListView`.
  - `reload_build()` already fills `PartRow::bom`/`shown` from the latest revision, so the tree works on Build rows.
- **STEP import** (`src/core/step_import.rs`):
  - `import_nodes` uses `StepFile::write_part(node.definition, staging/<stem>.step)` for each body.
  - It then runs `solidcraft::run_script` (`file.insert_step`, `component.insert_design`, `occurrence.move`, `metadata_command`) into `<stem>.sc` and calls `project.create_part(...)`.
  - `point_links_at_project` rewrites `.sc` links (`scfile.rs`).
  - The per-body STEP is deleted with the staging folder.
- **STEP header**: `src/core/stepfile.rs` `StepFile` keeps the raw `header` (with `FILE_DESCRIPTION`/`FILE_NAME`/`FILE_SCHEMA`), but it is not parsed.
- **Previews**: `solidcraft::generate_previews(cli, model, dir)` makes `iso.png` first, then `model.3mf`, with `EDM_PREVIEW_TIMEOUT` (120 s). `threemf::load_3mf` gives a `Mesh` for the viewer.
- **`.sc` assumptions**:
  - `Project::store_iteration` requires `model.sc` for `A.1` (project.rs:498).
  - `build.rs` protects `model.sc|model.3mf|iso.png`.
  - `workspace.rs` (check-out names `<stem>.sc`, check-in reads `scfile`), `demo.rs`, `external.rs`.
  - The GUI's "Open in SolidCraft" uses `solidcraft::open_in_app`.
- **Config** (`model.rs` `ProjectConfig`): `solidcraft_cli`, `solidcraft_app`, `prusaslicer`, `build`. `build::build_project` copies the tool settings into `build/`.
- **FreeCAD**: `org.freecad.FreeCAD` 1.1.4 (flatpak, system) is installed. `flatpak run --command=FreeCADCmd --filesystem=<dir> org.freecad.FreeCAD script.py` ran `Part.Shape().read(step)`, `doc.saveAs(.FCStd)` and `MeshPart.meshFromShape(...).write(.3mf)`.

### Key Decisions
- **FreeCAD handles single bodies only (user choice).** Assemblies, BOM parsing and link rewriting stay SolidCraft-only. A FreeCAD import of an assembly STEP makes the leaf bodies as separate parts, with a warning.
- **A `CadTool` trait with two implementations (user choice).**
  - `SolidCraft` wraps today's `solidcraft.rs` functions, with no behaviour change. `FreeCad` is new in `freecad.rs`.
  - `cad::for_import(&config)` picks the tool for new imports. `cad::for_model(path, &config)` picks it by file extension for existing parts, so mixed projects work.
- **rust-edm renders the ISO PNG (user choice).** A new `render.rs` draws it with a software z-buffer from `threemf::load_3mf` into an `image::RgbImage`. The PNG is therefore made *after* the 3MF for FreeCAD, and as a fallback for SolidCraft.
- **The model file is found by name, not hard-coded.** `MODEL_FILES = ["model.sc", "model.FCStd"]` and `fn model_file(revision) -> Option<&RevisionFile>` replace the `model.sc` literals in `store_iteration`, `build.rs` and the GUI. The demo and external code stay `.sc`.
- **The STEP schema is read on display.** `stepfile::read_header(path)` reads only the header section, which is cheap. Nothing new is stored in `rev.toml`, so manually added STEP files are covered too.
- **The flatpak sandbox gets file access.** When a FreeCAD command starts with `flatpak run`, the backend inserts `--filesystem=<dir>` for the staging/output folder. This worked in the test for a folder under `/tmp`.

### Data Models / Contracts
```rust
// model.rs
#[derive(Default, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum CadToolKind { #[default] SolidCraft, FreeCad }
pub struct ProjectConfig { /* … */
    #[serde(default)] pub cad_tool: CadToolKind,
    #[serde(default, skip_serializing_if = "String::is_empty")] pub freecad_cli: String, // "" -> DEFAULT_FREECAD_CLI
    #[serde(default, skip_serializing_if = "String::is_empty")] pub freecad_app: String, // "" -> DEFAULT_FREECAD_APP
}
pub const MODEL_FILES: [&str; 2] = ["model.sc", "model.FCStd"];
impl Revision { pub fn model_file(&self) -> Option<&RevisionFile>; }
```
```rust
// core/cad.rs
pub trait CadTool {
    fn kind(&self) -> CadToolKind;
    fn model_name(&self) -> &'static str;                 // "model.sc" | "model.FCStd"
    fn supports_assemblies(&self) -> bool;                // FreeCad: false
    /// One body: STEP -> model, with number/revision/description metadata.
    fn import_body(&self, step: &Path, model: &Path, meta: &ModelMeta) -> Result<()>;
    /// SolidCraft only; FreeCad returns an "assemblies need SolidCraft" error.
    fn build_assembly(&self, children: &[AssemblyChild], model: &Path, meta: &ModelMeta) -> Result<()>;
    /// model.3mf + iso.png into `dir`; Ok(Some(warning)) on a soft failure (timeout).
    fn previews(&self, model: &Path, dir: &Path) -> Result<Option<String>>;
    fn open(&self, model: &Path) -> Result<()>;           // detached
}
pub fn for_import(config: &ProjectConfig) -> Box<dyn CadTool>;
pub fn for_model(model: &Path, config: &ProjectConfig) -> Result<Box<dyn CadTool>>;

// core/freecad.rs
pub const DEFAULT_FREECAD_CLI: &str = "flatpak run --command=FreeCADCmd org.freecad.FreeCAD";
pub const DEFAULT_FREECAD_APP: &str = "flatpak run org.freecad.FreeCAD";
// Python scripts written to the staging dir, run with the preview timeout:
//   import: Part.Shape().read(step); doc.addObject("Part::Feature"); label + metadata; saveAs(model)
//   3mf:    MeshPart.meshFromShape(Shape, LinearDeflection=0.05, AngularDeflection=0.3).write(3mf)

// core/render.rs
pub fn render_iso_png(mesh: &threemf::Mesh, out: &Path, size: u32) -> Result<()>;

// core/stepfile.rs
pub struct StepHeader { pub schema: String, pub protocol: Option<&'static str>, // "AP203" | "AP214" | "AP242"
    pub title: Option<&'static str>, pub originating_system: String, pub description: String }
pub fn read_header(path: &Path) -> Result<StepHeader>;
// CONFIG_CONTROL_DESIGN -> AP203, AUTOMOTIVE_DESIGN -> AP214, AP242_* -> AP242
```

### Proposed Changes
- **Build list (`app.rs`)**
  - Add the field `build_flat_list: bool` (default `true`).
  - `build_list()` gets the same List/Structure header as `part_list()`. Structure calls `part_tree(&self.build_rows)` and `tree_node(...)` with a `PartListView` over the Build rows.
  - A `PartListView::build` flag makes `part_row` hide Design-only markers (workspace, mfg, lock).
  - The click selects `build_selected` instead of `selected`.
- **STEP schema**
  - `stepfile::read_header` reads the file up to `ENDSEC;` of the header and maps the schema name to an AP.
  - The Files grids (Design `Tab::Files`, `build_details`) show a weak label after `.step`/`.stp` names, and `edm show` prints it.
- **Keep the STEP**: in `import_nodes`, the per-body `<stem>.step` from `write_part` is passed to `create_part` as `model.step`. The top-level item of a multi-node import also gets the original file under its own name.
- **Renderer (`render.rs`)**
  - Fixed isometric camera (azimuth 45°, elevation 35.26°), mesh fitted to 90 % of the image, and Lambert flat shading from one light plus ambient light.
  - A z-buffer triangle fill into `image::RgbImage`, saved as PNG.
  - `solidcraft::generate_previews` uses it when its PNG step fails but a 3MF exists.
- **CadTool refactor**
  - New `cad.rs`. `SolidCraft` implements the trait using `run_script`, `generate_previews` and `open_in_app`.
  - `step_import::import_nodes`, `build::regenerate_previews`/`replace_files`, the workspace preview/open calls, `edm preview` and the GUI "Open in …" go through `cad::for_model`/`for_import`.
  - `model.sc` literals become `Revision::model_file()`/`MODEL_FILES`. `store_iteration` accepts either model for `A.1`, and `build.rs` protects both.
- **FreeCAD backend (`freecad.rs`)**
  - It writes small Python scripts and runs the CLI command via `exec_arguments`, adding `--filesystem=` for flatpak, with the preview timeout and error output in the error context.
  - `previews`: run the 3MF script, then `render_iso_png`.
  - `open`: `spawn_detached(app model.FCStd)`.
  - In `import_nodes`, when `!tool.supports_assemblies()`, assembly nodes are skipped. Only leaf nodes are imported (one part per distinct body), and a warning is added to `ImportReport.warnings`.
- **Workspace (`workspace.rs`)**
  - Check-out copies the revision's model file as `<stem>.<ext>`.
  - Check-in recognises `<stem>.FCStd` as the part's model, skips `scfile` link parsing for it (empty BOM), and regenerates previews via the tool.
  - `create_assembly_file` and adding FreeCAD parts to SolidCraft assemblies are refused with "assemblies need SolidCraft".
- **Settings**
  - GUI Settings dialog: a "CAD tool" combo (SolidCraft/FreeCAD), plus FreeCAD CLI and FreeCAD app fields with the defaults as hints.
  - CLI: `edm settings --cad-tool --freecad-cli --freecad-app`.
  - `build::build_project` copies the three new fields.
  - The Design/Build ribbon labels read "Open in SolidCraft"/"Open in FreeCAD" according to the selected part's model.
- **Docs**: `VIBE.md` covers the CAD tool setting, FreeCAD limits, `model.step`, the STEP AP label, the renderer and the Build Structure view.

### File Structure
```
src/core/model.rs        (modified: CadToolKind, config fields, MODEL_FILES, Revision::model_file)
src/core/cad.rs          (new: CadTool trait, SolidCraft impl, for_import/for_model)
src/core/freecad.rs      (new: FreeCAD backend + Python scripts)
src/core/render.rs       (new: ISO PNG software renderer)
src/core/stepfile.rs     (modified: read_header / StepHeader)
src/core/step_import.rs  (modified: CadTool, model.step, leaf-only import for FreeCAD)
src/core/solidcraft.rs   (modified: PNG fallback via render.rs)
src/core/project.rs, build.rs, workspace.rs (modified: model_file instead of "model.sc")
src/core/mod.rs          (modified)
src/bin/edm.rs           (modified: settings flags, show prints STEP AP)
src/gui/app.rs           (modified: Build List/Structure, Settings, STEP label, Open in CAD)
VIBE.md                  (modified)
```
On-disk result of a FreeCAD import:
```
parts/TEL-0012/A.1/model.FCStd, model.3mf, iso.png, model.step, rev.toml
edm-project.toml: cad_tool = "freecad"
```

### Architecture Diagram
```mermaid
graph LR
  SI[step_import] --> SF[stepfile write_part + read_header]
  SI -->|for_import| CT[CadTool]
  WS[workspace + build.rs] -->|for_model| CT
  GUI[app.rs Open in CAD] -->|for_model| CT
  CT --> SC[SolidCraft solidcraft-cli]
  CT --> FC[FreeCAD FreeCADCmd]
  FC -->|3MF| R[render.rs iso.png]
  SC -.->|PNG fallback| R
```

### Risks
- **Wide `.sc` assumptions in `workspace.rs` (2.3k lines).** Mitigation: route only the model-name, preview and open paths through `CadTool`, keep `scfile` parsing for `.sc` only, and add tests for a FreeCAD check-out/check-in using a fake `FreeCADCmd` script.
- **FreeCAD STEP import of assemblies** loses positions and structure (by design). The dialog and report say so clearly.
- **Flatpak start-up time and sandbox.** The first run takes about 1–2 s. A missing `--filesystem` access would cause "file not found", so the backend always adds it for its folders and the error message shows the command.
- **Renderer quality** is simpler than SolidCraft's PNG (no edges or anti-aliasing). Mitigation: 2× supersampling, then downscaling with `image::imageops`.
- **Large meshes**: `load_3mf` already has a triangle limit, and rendering is O(triangles + pixels), well under a second for typical parts.
- **Mixed projects**: a SolidCraft assembly can't use FreeCAD parts. `add_to_assembly` refuses them early with a clear message.

# Testing

### Validation Approach
Unit tests with `tempfile::tempdir()`, the existing `sample_step` fixture and fake CLI scripts: the `FAKE_CLI` Python stand-in in `step_import.rs`, plus a new fake `FreeCADCmd` that writes placeholder `.FCStd` and a tiny valid 3MF. Then `cargo build` (no warnings) and `cargo test`. Finally, one real run with the installed FreeCAD flatpak on `rut.step` through `edm import` on a temporary project with `cad_tool = "freecad"`, plus starting the GUI on it.

### Key Scenarios
- Build Structure: a Build assembly with two children appears as a tree; List shows three rows. This is checked with a unit test of `part_tree` on Build rows.
- `read_header`: AP203 (`CONFIG_CONTROL_DESIGN`), AP214 (`AUTOMOTIVE_DESIGN`) and AP242 (`AP242_MANAGED_MODEL_BASED_3D_ENGINEERING_MIM_LF`) samples, plus the real `rut.step` giving AP242.
- SolidCraft import (fake CLI) now stores `model.step` for each part and the original file on the top-level item. The existing import tests still pass.
- `render_iso_png` on a cube mesh writes a 512×512 PNG with non-background pixels in the centre and background in the corners.
- SolidCraft PNG failure with a 3MF present: `iso.png` is rendered by rust-edm and a warning is returned.
- FreeCAD import (fake FreeCADCmd):
  - A single body gives `model.FCStd`, `model.3mf`, `iso.png` and `model.step`.
  - An assembly STEP gives only leaf parts plus a warning.
- `cad::for_model` picks SolidCraft for `.sc` and FreeCAD for `.FCStd`. The config round-trips `cad_tool = "freecad"`, and old configs default to SolidCraft.
- Workspace: checking out a FreeCAD part gives `<stem>.FCStd`. Checking in a changed file stores the next iteration with new previews.
- Real FreeCAD: `rut.step` imports in seconds, and the 3MF loads in the viewer.

### Edge Cases
- `store_iteration` accepts `model.FCStd` for `A.1` and still refuses a revision without any model.
- Build protects `model.FCStd`, but `model.step` can be removed.
- Adding a FreeCAD part to a SolidCraft assembly is refused with "assemblies need SolidCraft".
- A missing FreeCAD program gives a clear "not found; set the FreeCAD command in Settings" error.
- A FreeCAD timeout stops the process after `EDM_PREVIEW_TIMEOUT`.

# Delivery Steps

### Step 1: List / Structure view for the Build part list
The Build tab's left panel has the same List and Structure switch as Design, and Build assemblies show their children.
- Add `build_flat_list` to the app state.
- In `build_list()`, add the header toggle. Structure uses `part_tree(&self.build_rows)` and `tree_node`. Selection goes to `build_selected`.
- Add a `build` flag to `PartListView` so `part_row` hides Design-only markers.
- Test: `part_tree` over Build rows from a fake Build assembly.

### Step 2: Keep the original STEP and show its AP version
Imported parts carry `model.step`, and every STEP file in Files shows its AP203/AP214/AP242 label.
- `stepfile.rs`: `StepHeader` and `read_header` (schema → AP, originating system, description).
- `step_import.rs`:
  - Pass the per-body `write_part` output as `model.step` to `create_part`.
  - The top-level item of a multi-node import also stores the original file.
- GUI: Design and Build file grids show the STEP label. `edm show` prints it.
- Tests: header samples for the three APs and `rut.step`; the import stores `model.step`; existing import tests pass.

### Step 3: Rust ISO PNG renderer with SolidCraft fallback
rust-edm can render `iso.png` from any 3MF itself, and it fills in when SolidCraft's PNG step fails.
- New `src/core/render.rs`: `render_iso_png` (isometric camera, fit, z-buffer, flat shading, 2× supersampling).
- `solidcraft::generate_previews`: if the PNG step fails or times out and the 3MF exists, render it and return a warning.
- Tests: cube render pixels; fallback with a fake CLI whose PNG step fails.

### Step 4: CadTool abstraction with the SolidCraft implementation and CAD settings
All CAD calls go through a `CadTool` trait. SolidCraft behaves exactly as before, and the project has a CAD tool setting.
- `model.rs`: `CadToolKind`, `cad_tool`/`freecad_cli`/`freecad_app`, `MODEL_FILES` and `Revision::model_file()`.
- New `src/core/cad.rs`: the trait, the `SolidCraft` impl, and `for_import`/`for_model`.
- Route `step_import`, `build.rs` (previews, replace, protected names), the workspace preview/open paths, `edm preview` and the GUI "Open in …" through the trait. `store_iteration` accepts any model file.
- Settings: GUI combo and fields, `edm settings --cad-tool --freecad-cli --freecad-app`, and inheritance in `build_project`.
- Tests: config round-trip/default, `for_model` by extension, and all existing tests unchanged.

### Step 5: FreeCAD backend for importing, previewing and opening single bodies
With `cad_tool = freecad`, STEP import creates `model.FCStd`, `model.3mf`, `iso.png` and `model.step` parts that open in FreeCAD and work in workspace and Build.
- New `src/core/freecad.rs`:
  - Default commands.
  - Python import and 3MF scripts.
  - Flatpak `--filesystem` handling.
  - The preview timeout.
  - PNG via `render_iso_png`.
  - `open` via `spawn_detached`.
- `import_nodes`: leaf-only import with a warning when the tool has no assemblies. The GUI import dialog shows the FreeCAD note.
- Workspace:
  - Check-out and check-in handle `<stem>.FCStd` (no link parsing, previews made again).
  - Assembly creation and adding FreeCAD parts to an assembly are refused.
- Tests with a fake FreeCADCmd: single body, assembly → leaves + warning, check-out/in, missing program, timeout. Then a manual real-FreeCAD run on `rut.step`.
- Update `VIBE.md` (CAD tool, FreeCAD limits, `model.step` and AP label, renderer, Build Structure view).