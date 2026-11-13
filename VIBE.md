# VIBE.md — rust-edm Design Document for AI Agents

This document explains the complete design of `rust-edm`, a file-based Engineering Data Management (EDM) tool for SolidCraft CAD files. It is written so that any AI agent (this one or another) can pick up the project and continue development without re-deriving the architecture.

---

## 1. What It Is

A single-user desktop application that manages SolidCraft `.sc` CAD files in a folder-based project (no database). It provides:

- **Revision control**: Parts have revisions (`A.1`, `A.2`, … `B.1`, …) with lifecycle states (InWork → Released → Obsolete). Released revisions are immutable (read-only files).
- **Workspaces**: A flat folder where SolidCraft opens assemblies. Check-out copies files from the project; check-in detects changes by SHA-256 hash and stores them as new revisions.
- **Parts lists (BOM)**: Read automatically from assembly `.sc` files by counting component occurrences.
- **Automatic previews**: `solidcraft-cli` generates `model.3mf` and `iso.png` when a part is created or checked in.
- **GUI**: egui/eframe desktop app with ribbon toolbar, part tree, detail tabs, PNG preview, and interactive 3D viewer.
- **CLI**: `edm` command-line tool for scripting and testing.

**Key design decision**: The project is **files and folders only** — no SQLite, no cloud. All metadata is stored as TOML files alongside the CAD files. The project folder could be backed up with plain `rsync` or `git`.

---

## 2. Project Structure (Rust Code)

```
Cargo.toml                          # Single package, lib + 2 bins
src/lib.rs                          # `pub mod core;`
src/main.rs                         # Entry point: runs the egui GUI
src/bin/edm.rs                      # CLI binary (clap)

src/core/mod.rs                     # Re-exports model types and Project
src/core/model.rs                   # Data types (serde): ProjectConfig, Part, Revision, etc.
src/core/project.rs                 # Project struct: create, open, parts, revisions, locks, delete
src/core/workspace.rs               # Workspace: checkout, checkin, new_assembly, delete, baselines, status
src/core/scfile.rs                  # Read/write SolidCraft .sc files (zip with document.json)
src/core/solidcraft.rs              # Call solidcraft-cli, detect SolidCraft desktop app, open files
src/core/threemf.rs                 # Parse 3MF files (zip with XML) into Mesh (vertices + triangles)
src/core/demo.rs                    # Create telescope demo parts via solidcraft-cli scripts

src/gui/mod.rs                      # Re-exports app, ribbon, viewer
src/gui/app.rs                      # Main GUI: EdmApp (eframe::App), ribbon, part list, detail tabs, dialogs
src/gui/viewer.rs                   # 3D viewer: CPU-projected shaded mesh from 3MF
src/gui/ribbon.rs                   # Icon enum, large/small ribbon buttons, groups

assets/icons/*.svg                  # 25 Tabler Icons (MIT), recoloured, built into binary
```

**Dependencies** (from `Cargo.toml`):
- `eframe` 0.31 (glow backend, X11) — GUI framework
- `egui_extras` 0.31 (svg feature) — SVG icon rendering
- `serde` + `toml` + `serde_json` — serialization
- `zip` + `quick-xml` — read .sc and .3mf archives
- `sha2` — file hashing for change detection
- `chrono` — timestamps
- `clap` — CLI argument parsing
- `rfd` — file/folder dialogs
- `image` — PNG/JPEG loading for previews
- `anyhow` — error handling
- `tempfile` — temporary directories (tests + demo)

---

## 3. Data Model (`src/core/model.rs`)

All types are `serde`-serializable and stored as TOML.

| Type | Purpose |
|---|---|
| `ProjectConfig` | Project name, part-number prefix (e.g. "TEL"), digit count (e.g. 4), `solidcraft_cli` path, `solidcraft_app` path |
| `Part` | `number` (e.g. "TEL-0001"), `name`, `kind` (Part/Assembly), `file_stem` (e.g. "TEL-0001_tube"), `description` |
| `PartKind` | `Part` or `Assembly` |
| `Revision` | `id` (e.g. "A.1"), `state` (InWork/Released/Obsolete), `created` (RFC3339), `comment`, `files` (list of RevisionFile), `bom` (list of BomEntry) |
| `RevisionFile` | `name` (file name in revision folder), `sha256` (hex hash) |
| `BomEntry` | `number` (child part number), `qty` (u32) |
| `RevisionState` | `InWork`, `Released`, `Obsolete` |
| `Baseline` | `name`, `created`, `parts` (list of BaselinePart) |
| `BaselinePart` | `number`, `revision` |

---

## 4. File Layout on Disk

```
<project>/
  edm-project.toml                  # ProjectConfig (also accepts legacy edm-vault.toml)
  parts/
    TEL-0001/
      part.toml                     # Part metadata
      lock.toml                     # WorkspaceLock (present when checked out)
      A.1/
        rev.toml                    # Revision metadata
        model.sc                    # SolidCraft CAD model (required)
        model.3mf                   # Generated 3MF preview
        iso.png                     # Generated ISO snapshot
        drawing.pdf                 # Optional drawing
        report.pdf                  # Optional report
      A.2/
        ...
      B.1/
        ...
    TEL-1000/
      part.toml                     # Assembly
      A.1/
        rev.toml
        model.sc                    # Assembly with links to parts
        model.3mf
        iso.png
  baselines/
    telescope-v1.toml               # Baseline: freezes part → revision mapping
  deleted/
    TEL-0004_20261109-213000/       # Deleted parts are moved here, not destroyed
      part.toml
      A.1/
        ...

<workspace>/                        # Created by check-out
  .edm/
    workspace.toml                  # WorkspaceManifest: project path, configuration, entries
  TEL-0001_tube.sc                  # Flat file name for SolidCraft
  TEL-0001_tube_drawing.pdf
  TEL-0002_primary_mirror.sc
  TEL-1000_telescope_assembly.sc
  TEL-1000_telescope_assembly_model.3mf   # Generated preview (workspace copy)
  TEL-1000_telescope_assembly_iso.png
```

**Key rules**:
- The `.sc` file in a revision is always named `model.sc`. In the workspace it uses the `file_stem` (e.g. `TEL-0001_tube.sc`).
- Non-CAD files (drawings, reports) keep their original name in the revision folder. In the workspace they are prefixed with the file stem (e.g. `TEL-0001_tube_drawing.pdf`).
- `lock.toml` records the canonical path of the workspace that has the part checked out. Single-user: one lock per part.
- Released revisions have their files set to read-only on disk.
- Deleted parts are moved to `deleted/`, not destroyed. Their part number is never reused.

---

## 5. Core Workflows

### 5.1 Create a Part

1. `Project::create_part(name, kind, file_stem, description, sources)`
2. Assigns the next part number (`TEL-0001`, `TEL-0002`, …). Deleted numbers are never reused.
3. Creates `parts/<number>/part.toml`.
4. Creates `parts/<number>/A.1/` with copied source files. The `.sc` file is renamed to `model.sc`.
5. Reads the BOM from the `.sc` file (if assembly) using `PartResolver`.
6. Generates previews (`model.3mf`, `iso.png`) via `solidcraft-cli`. On failure, warns but continues.
7. Writes `rev.toml` with SHA-256 hashes of all files.

### 5.2 Revision Lifecycle

- **A.1** is always `InWork`.
- **Release**: `Project::release(number, revision_id)` — sets state to `Released`, makes files read-only.
- **Revise**: `Project::revise(number, comment)` — only on Released/Obsolete. Creates the next major revision (`B.1`, `C.1`, …). Copies all files from the previous revision. Refused if the current InWork revision isn't released first.
- **Check-in on InWork**: Creates the next iteration (`A.2`, `A.3`, …). Copies unchanged files from the previous iteration, then overwrites changed ones.

### 5.3 Check-out

`workspace::checkout(project, number, workspace, configuration)`

1. Opens or creates the workspace manifest (`.edm/workspace.toml`).
2. Recursively copies the part and all its children (from the BOM) into the workspace.
3. Each file gets a flat name: `<file_stem>.sc` for models, `<file_stem>_<original_name>` for others.
4. Rewrites links in `.sc` files to point to flat workspace names.
5. Creates `lock.toml` for each part.
6. Configuration determines which revision: `"latest"` (latest non-Obsolete), `"released"` (latest Released), or `"baseline:<name>"`.

### 5.4 Check-in

`workspace::checkin(project, workspace)`

1. **Register new files**: Untracked `.sc` files in the workspace become new parts (or assemblies if they link to other files). They are renamed to `<number>_<name>.sc` and links to them are updated.
2. **Add linked parts**: If a workspace model links to a project part not in the workspace, it's added.
3. **Order**: Parts are checked in before the assemblies that use them (topological sort).
4. For each entry:
   - Compare SHA-256 of workspace files with manifest. If unchanged, skip and unlock.
   - Generate previews in the workspace (so assembly links resolve).
   - Rewrite links in the stored copy to point to revision folders in the project.
   - Call `Project::checkin_files()` to store the new revision.
   - Update the manifest with the new revision ID and file hashes.
   - Unlock the part.
5. Returns list of new revisions. Empty list means nothing changed.

### 5.5 New Assembly

`workspace::new_assembly(project, name, description, components, workspace)`

1. Adds each component part to the workspace (without locking).
2. Creates an assembly `.sc` file via `solidcraft-cli` with one instance per quantity, all at the origin.
3. Registers the assembly as a new part with kind `Assembly`.
4. Stores it as revision A.1 with links pointing to the project's revision folders.
5. Checks out the assembly into the workspace.
6. Returns the part and its workspace file path.

### 5.6 Delete

`workspace::delete_part(project, number, workspace, discard_changes)`

1. Checks blockers: used by any assembly revision? Listed in any baseline?
2. If the part is in a workspace, removes it from there first (requires `--discard` if there are uncommitted changes).
3. Moves the part folder to `deleted/<number>_<timestamp>/`.
4. The number is never reused.

### 5.7 Remove from Workspace

`workspace::remove_from_workspace(project, number, workspace, discard_changes)`

1. Refused if another part in the same workspace links to it.
2. Refused if there are uncommitted changes (unless `discard_changes`).
3. Deletes the part's files from the workspace, removes its manifest entry, and releases its lock.

### 5.8 Open in SolidCraft

- If checked out: opens the workspace copy.
- If not checked out: offers **Check out & open** or **Open read-only**.
- Read-only: copies the part tree to `~/.cache/rust-edm/views/<slug>-<number>-<timestamp>/` with all files read-only and no manifest. Cannot be checked in.
- Drawings and reports: `xdg-open`.

---

## 6. SolidCraft Integration (`src/core/scfile.rs`, `src/core/solidcraft.rs`)

### 6.1 Reading `.sc` Files

A `.sc` file is a ZIP archive containing `document.json`:
```json
{
  "metadata": { "part_number": "TEL-1000", "revision": "A.1", "description": "..." },
  "links": {
    "1": { "path": "../../TEL-0001/A.1/model.sc", "file_sha256": "..." }
  },
  "occurrences": [
    { "component": "1" },
    { "component": "1" }
  ],
  "features": [ { "type": "import", "file": "..." } ]
}
```

- `PartResolver` maps link paths to part numbers by:
  1. Revision folder pattern: `<number>/<revision>/model.sc`
  2. File name: registered via `add_file()` (workspace names and file stems)
  3. Path component: any folder or file name that matches a known part number
  4. Fallback: guess from file name pattern `PREFIX-DIGITS` (only if that number exists)

- BOM is derived from `occurrences` (counting how many times each component appears). If no occurrences, falls back to `features` of type `import`.

### 6.2 Rewriting Links

`rewrite_part_links(path, parts, targets)` — opens the `.sc` ZIP, rewrites `document.json` links whose path resolves to a part in `targets`, and writes back. Used when:
- Checking out: links point to flat workspace names.
- Checking in: links in the stored copy point to revision folders.
- Registering new files: links to renamed files are updated.

### 6.3 `solidcraft-cli` Commands

- `solidcraft-cli run --in <model.sc> --out <model.3mf>` — export 3MF
- `solidcraft-cli snapshot --in <model.sc> --out <iso.png> --view iso` — ISO snapshot
- `solidcraft-cli run <script.json> --save <output.sc>` — run a JSON script to create geometry

If `solidcraft-cli` is missing or fails, previews are skipped with a warning. The CLI path is configured in `edm-project.toml` (`solidcraft_cli` field).

### 6.4 SolidCraft Desktop App

- Detected from `io.tangencylabs.solidcraft.desktop` in XDG data directories.
- The `Exec=` line is parsed, dropping `%F`/`%U` field codes.
- Saved as `solidcraft_app` in `edm-project.toml`. If empty, re-detected each time.
- Launched with `spawn_detached()` — doesn't block the GUI.

---

## 7. 3MF Viewer (`src/core/threemf.rs`, `src/gui/viewer.rs`)

### 7.1 Loading

`threemf::load_3mf(path, triangle_limit)` — opens the ZIP, finds the `.model` file, parses XML with `quick-xml`, extracts vertices and triangles. Triangle indices are offset across multiple `<mesh>` elements. Respects `triangle_limit` (120,000 in the GUI).

### 7.2 Rendering

CPU-projected, shaded triangles drawn with egui's painter:
1. Rotate vertices around Y axis (user-controlled angle) and fixed X angle (isometric tilt).
2. Compute bounding box, scale to fit the view rectangle.
3. Sort triangles by average Z (depth).
4. For each triangle, compute face normal, dot with light direction, shade a steel-blue color.
5. Draw with `painter.add(egui::Shape::convex_polygon(...))`.

**Caching**: The mesh is cached in `egui::Context::data` by file path and modification time. Reloads only when the file changes.

**Known limitation**: No GPU acceleration. Works for models up to ~120k triangles. No assembly-level positioning — only single-part 3MF.

---

## 8. GUI Architecture (`src/gui/app.rs`)

### 8.1 Structure

`EdmApp` implements `eframe::App`. Layout:
- **Top**: Ribbon toolbar (tabs: Project, Part, Workspace, View)
- **Left**: Part list (tree or flat list)
- **Right**: Detail tabs (Info, Files, History, BOM, Viewer)

### 8.2 Ribbon

Four tabs, each with labelled groups of large icon buttons:
- **Project**: New, Open, Refresh, Save baseline
- **Part**: New part, New assembly, Add files, Revise, Release, Delete
- **Workspace**: Check out, Add to workspace, Check in, Remove from workspace, Status, Open folder
- **View**: ISO image, Interactive 3D, Reset view, Export BOM (CSV)

Buttons are enabled/disabled based on context (`Enabled` struct). Configuration selector (Latest, Latest released, Baseline) is on the Workspace tab.

### 8.3 Part List

Two views, toggled by **List** / **Structure** buttons:
- **List**: All parts sorted by number.
- **Structure**: Product tree from the BOM of each assembly's latest revision. Assemblies before parts. Quantities shown for ×2 and above. Parts used by multiple assemblies appear under each. Cycles are detected and stopped.

Each row has an icon (part/assembly), number, name, revision, quantity, and lock indicator. Right-click menu provides all actions. Double-click opens in SolidCraft.

### 8.4 Detail Tabs

- **Info**: Part number, name, kind, description, revision, state, comment, created date.
- **Files**: List of files in the latest revision with SHA-256 hashes. Open button for drawings/reports.
- **History**: All revisions with state, comment, files, and BOM.
- **BOM**: Indented multi-level parts list (`bom_lines()` in `app.rs`): sub-assemblies are expanded recursively from the latest revision of each assembly, with level, quantity in the parent and total quantity. Cycles are listed but not expanded; unknown numbers are shown as "(not in project)". **Export CSV…** (also on the View ribbon) writes `bom_csv()`: `Level,Structure,Number,Name,Type,Revision,State,Qty,Total qty`, top assembly at level 0, `Structure` indented with `..` per level.
- **Viewer**: Either ISO PNG preview or interactive 3D viewer (3MF).

### 8.5 Dialogs

- **New project**: Name, location, folder name (suggested), prefix, digits, SolidCraft CLI path.
- **New part**: Name, kind, file stem, description, file picker for `.sc` and optional files.
- **New assembly**: Checkboxes for each part with quantity input.
- **Delete/Remove confirmation**: Shows what will happen, warns about released revisions, explains blockers, has a discard-changes checkbox.
- **Status**: Lists modified and new files in the workspace.
- **Baseline**: Name input, saves current workspace revisions.

### 8.6 State Persistence

Last opened workspace per project is saved in `~/.config/rust-edm/workspaces.toml`. The GUI can be launched with `EDM_PROJECT=<path>` to open a project at start.

---

## 9. CLI (`src/bin/edm.rs`)

All commands take the project path as the first argument (except `status` which takes the workspace).

| Command | Purpose |
|---|---|
| `init <project> --name --prefix --digits --solidcraft` | Create a new project |
| `new <project> <name> --kind --stem --description --files` | Create a new part/assembly |
| `add <project> <number> <files...>` | Add files to the latest InWork revision |
| `revise <project> <number> --comment` | Start a new major revision |
| `release <project> <number> <revision>` | Release a revision |
| `list <project>` | List all parts |
| `show <project> <number>` | Show part details, revisions, BOM |
| `checkout <project> <number> <workspace> --config` | Check out a part tree |
| `add-to-workspace <project> <number> <workspace>` | Add to workspace without locking |
| `remove-from-workspace <project> <number> <workspace> --discard` | Remove from workspace |
| `delete <project> <number> --workspace --discard` | Delete a part |
| `new-assembly <project> <name> <workspace> --part N:qty` | Create assembly from parts |
| `open <project> <number> --config --print` | Open in SolidCraft |
| `checkin <project> <workspace>` | Check in all changes |
| `status <workspace>` | Show file states |
| `baseline <project> <name> <workspace>` | Save baseline |
| `preview <project> <number> --revision` | Regenerate previews |
| `demo <project>` | Create telescope demo |

---

## 10. Coding Conventions

- **Error handling**: `anyhow::Result` throughout. Use `ensure!()` for validation, `.context()` for adding context.
- **File I/O**: `project::write_toml()` / `read_toml()` for TOML. Never write directly.
- **Hashing**: `Project::hash_file()` for SHA-256. Used for change detection and link integrity.
- **Path safety**: `safe_name()` rejects empty, `.`, `..`, and paths containing `/` or `\`.
- **Timestamps**: RFC3339 with second precision via `chrono::Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)`.
- **Revision ordering**: Sort by `(major_letter, iteration_number)`. `A.1` < `A.2` < `B.1`.
- **Part numbering**: `next_part_number()` finds the max number among existing and deleted parts, then increments. Deleted numbers are never reused.
- **Tests**: Use `tempfile::tempdir()` for isolated test projects. Fake `.sc` files are created as ZIP archives with `document.json`.
- **GUI**: No state in widgets — all state in `EdmApp`. Actions are collected as `Vec<Action>` and processed after UI passes.
- **Icons**: Tabler Icons (MIT), stored as SVG in `assets/icons/`, embedded with `egui::include_image!()`. Add new icons by placing the SVG and adding a variant to the `Icon` enum in `ribbon.rs`.

---

## 11. Known Limitations and Future Work

- **3D viewer**: CPU-only, no GPU. No assembly-level positioning — only single-part 3MF. Triangle cap at 120,000.
- **Read-only views**: Cached in `~/.cache/rust-edm/views/` and never cleaned up automatically.
- **Structure view**: Follows the latest revision of each assembly, not the configuration (released/baseline) selected on the Workspace tab.
- **Multi-user**: Not supported. Single lock file per part.
- **Standard parts**: No separate library for bolts, nuts, etc. They are versioned like any other part.
- **Git integration**: Optional and not implemented. The project folder could be a git repo with git-lfs, but the tool doesn't manage it.
- **Delete from assembly**: To remove a part from an assembly, delete it inside the assembly in SolidCraft and check in. The part itself cannot be deleted from the project while any assembly revision lists it.
- **SolidCraft version**: The `.sc` format is inferred from the user's installed version (v0.29–v0.40). If SolidCraft changes its format, `scfile.rs` may need updates.

---

## 12. How to Run

```bash
# Build
cargo build

# Run GUI
cargo run

# Run CLI
cargo run --bin edm -- init /path/to/project --name "My Project" --prefix TEL --digits 4

# Run tests
cargo test

# Run demo (requires solidcraft-cli)
cargo run --bin edm -- demo /path/to/project
```

---

## 13. Adding Features — Quick Reference

### Add a new ribbon button
1. Add the SVG icon to `assets/icons/`.
2. Add a variant to the `Icon` enum in `src/gui/ribbon.rs` and its `source()` match arm.
3. Add an `Action` variant in `src/gui/app.rs`.
4. Add the button call in the appropriate ribbon group.
5. Handle the action in `EdmApp::handle_action()`.

### Add a new CLI command
1. Add a variant to the `Command` enum in `src/bin/edm.rs`.
2. Add a match arm in `run()`.

### Add a new data field
1. Add the field to the appropriate type in `src/core/model.rs`.
2. Add `#[serde(default)]` if it may be absent in older files.
3. Update any code that creates or reads that type.
