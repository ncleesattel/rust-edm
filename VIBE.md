# VIBE.md — rust-edm Design Document for AI Agents

This document explains the complete design of `rust-edm`, a file-based Engineering Data Management (EDM) tool for SolidCraft CAD files. It is written so that any AI agent (this one or another) can pick up the project and continue development without re-deriving the architecture.

---

## 1. What It Is

A single-user desktop application that manages SolidCraft `.sc` CAD files in a folder-based project (no database). It provides:

- **Revision control**: Parts have revisions (`A.1`, `A.2`, … `B.1`, …) with lifecycle states (InWork → Released → Obsolete). Released revisions are immutable (read-only files). Before a part's first release its in-work revision is overwritten in place (it stays `A.1`); iterations start after the first release.
- **Workspaces**: A flat folder where SolidCraft opens assemblies. Check-out copies files from the project; check-in detects changes by SHA-256 hash, stores them and then empties the workspace. **Wipe workspace** empties it without storing.
- **Parts lists (BOM)**: Read automatically from assembly `.sc` files by counting component occurrences.
- **Automatic previews**: `solidcraft-cli` generates `model.3mf` and `iso.png` when a part is created or checked in.
- **GUI**: egui/eframe desktop app with ribbon toolbar, part tree, detail tabs, PNG preview, and interactive 3D viewer.
- **CLI**: `edm` command-line tool for scripting and testing.

**Key design decision**: The project is **files and folders only** — no SQLite, no cloud. All metadata is stored as TOML files alongside the CAD files. The project folder could be backed up with plain `rsync` or `git`.

---

## 2. Project Structure (Rust Code)

```
Cargo.toml                          # Workspace root: package rust-edm (lib + bin rust-edm, autobins = false)
src/lib.rs                          # `pub mod cli; pub mod core;`
src/main.rs                         # Entry point: runs the egui GUI, or the CLI when argv[1] is `edm` or the
                                    # program/AppImage was started as `edm` (argv[0] / ARGV0); in an AppImage
                                    # it first changes back to $OWD
src/cli.rs                          # The edm CLI (clap): `cli::main()`, `cli::run_with_args(args)`
edm-cli/                            # Workspace member: bin `edm` that only calls `rust_edm::cli::main()`.
                                    # Separate so that `cargo appimage` builds one AppImage (rust-edm)

src/core/mod.rs                     # Re-exports model types and Project
src/core/model.rs                   # Data types (serde): ProjectConfig, Part, Revision, etc.
src/core/project.rs                 # Project struct: create, open, parts, revisions, locks, delete
src/core/workspace.rs               # Workspace: checkout, checkin, new_assembly, delete, baselines, status
src/core/scfile.rs                  # Read/write SolidCraft .sc files (zip with document.json)
src/core/solidcraft.rs              # Call solidcraft-cli, detect SolidCraft desktop app, open files
src/core/threemf.rs                 # Parse 3MF files (zip with XML) into Mesh (vertices + triangles)
src/core/stepfile.rs                # Minimal STEP (ISO 10303-21) reader: product tree, placements, per-part extraction
src/core/step_import.rs             # Import a STEP assembly (or one sub-assembly of it) into the project via solidcraft-cli
src/core/external.rs                # Parts from other projects: copy released trees, switch releases, sync states, where-used, known projects
src/core/addenda.rs                 # Files added after a release (sidecar parts/<N>/addenda/<rev>/), verify info
src/core/manufacturing.rs           # Manufacturing revisions (M1.1 …) with files and order items, release, mfg addenda
src/core/slicer.rs                  # PrusaSlicer work folder: check out 3MF, open, check in 3MF/GCODE/STL
src/core/docs.rs                    # Project documents (docs/<category>/ + docs.toml): add, replace (.replaced/), delete
src/core/build.rs                   # Build area: nested no-release project in build/, replace/remove files, move_to_build
src/core/demo.rs                    # Create telescope demo parts via solidcraft-cli scripts

src/gui/mod.rs                      # Re-exports app, ribbon, viewer
src/gui/app.rs                      # Main GUI: EdmApp (eframe::App), ribbon, part list, detail tabs, dialogs
src/gui/viewer.rs                   # 3D viewer: CPU z-buffer renderer of 3MF meshes into a texture
src/gui/ribbon.rs                   # Icon enum, large/small ribbon buttons, groups

assets/icons/*.svg                  # Tabler Icons (MIT), recoloured, built into binary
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
| `ProjectConfig` | Project name, part-number prefix (e.g. "TEL"), digit count (e.g. 4), `solidcraft_cli` path, `solidcraft_app` path, `user`, `gpg_key`, `prusaslicer` (command line; `flatpak run com.prusa3d.PrusaSlicer` when empty), `freecad_cli` (FreeCADCmd command line; `flatpak run --command=FreeCADCmd org.freecad.FreeCAD` when empty), `freecad_fallback` (default true; only written when false), `import_jobs` (parallel STEP import jobs; 0 = automatic, only written when set), `build` (true only in a Build area; omitted when false) |
| `Part` | `number` (e.g. "TEL-0001"), `name`, `kind` (Part/Assembly), `file_stem` (e.g. "TEL-0001_tube"), `description`, `category` (old free tag, e.g. `tool`, `rig`; still read, no longer shown in the GUI; omitted when empty), `origin` (only for parts from another project) |
| `PartOrigin` | `project` (canonical source folder), `project_name`, `revision` (the release in use here), `imported` |
| `PartKind` | `Part` or `Assembly` |
| `Revision` | `id` (e.g. "A.1"), `state` (InWork/Released/Obsolete), `created` (RFC3339), `comment`, `files` (list of RevisionFile), `bom` (list of BomEntry) |
| `RevisionFile` | `name` (file name in revision folder), `sha256` (hex hash) |
| `BomEntry` | `number` (child part number), `qty` (u32) |
| `Addendum` | `name`, `sha256`, `added` (RFC3339), `user`, `note` — a file added after the release |
| `MfgRevision` | `id` (`M1.1`, `M1.2`, `M2.1`), `engineering` (the released engineering revision, e.g. `B.1`), `state`, `created`, `comment`, `files`, `order_items` |
| `OrderItem` | `supplier`, `order_number`, `standard` (e.g. `DIN 912 M3x8`), `qty`, `url`, `note` |
| `DocCategory` | `Specification`, `TechnicalDocuments`, `AnalysisReports`, `Source` (folders `specification`, `technical-documents`, `analysis-reports`, `source`; parses folder name, title or `spec`/`tech`/`analysis`/`src`) |
| `ProjectDocument` | `name`, `sha256`, `added`, `user`, `note`, `replaced` (list of `ReplacedDocument`: `stored_as`, `sha256`, `replaced`, `user`) |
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
      addenda/
        A.1/addenda.toml            # Files added after the release of A.1 (+ the files)
        M1.2/addenda.toml           # ... or of a manufacturing revision
      mfg/
        M1.1/mfg.toml               # Manufacturing revision (+ STL, GCODE, 3MF, STEP files)
        M1.2/                       # Released: + mfg-release-manifest.toml(.asc), mfg-release-form.pdf
      mfg-lock.toml                 # Manufacturing data checked out to a PrusaSlicer work folder
    TEL-1000/
      part.toml                     # Assembly
      A.1/
        rev.toml
        model.sc                    # Assembly with links to parts
        model.3mf
        iso.png
  baselines/
    telescope-v1.toml               # Baseline: freezes part → revision mapping
  docs/                             # Project documents (Project tab), no revisions or release
    specification/
      docs.toml                     # [[document]] name, sha256, added, user, note, replaced; [[event]] log
      customer-spec.pdf
      .replaced/customer-spec_20261121-101500.pdf   # Older version kept on replace
    technical-documents/…
    analysis-reports/…
  build/                            # Build area (Build tab): a nested project, created on first use
    edm-project.toml                # name "<name> Build", same prefix, build = true
    parts/TEL-B0001/A.1/            # Fixtures, plates, holding devices; one in-work revision, edited in place
    deleted/…                       # Deleted Build items
  deleted/
    TEL-0004_20261109-213000/       # Deleted parts are moved here, not destroyed
      part.toml
      A.1/
        ...
    docs/specification/customer-spec_20261121-110000_pdf/   # A deleted document (+ .replaced/, document.toml)

<workspace>/                        # Created by check-out
  .edm/
    workspace.toml                  # WorkspaceManifest: project path, configuration, entries
  TEL-0001_tube.sc                  # Flat file name for SolidCraft
  TEL-0001_tube_drawing.pdf
  TEL-0002_primary_mirror.sc
  TEL-1000_telescope_assembly.sc
  TEL-1000_telescope_assembly_model.3mf   # Generated preview (workspace copy)
  TEL-1000_telescope_assembly_iso.png

<mfg work folder>/                  # PrusaSlicer round trip (GUI: ~/.cache/rust-edm/mfg/<project>-<number>)
  .edm/mfg-workspace.toml           # MfgWorkspace: project, number, revision, model, file hashes
  TEL-0001_tube_print.3mf
  TEL-0001_tube.gcode
```

**Key rules**:
- The `.sc` file in a revision is always named `model.sc`. In the workspace it uses the `file_stem` (e.g. `TEL-0001_tube.sc`).
- Non-CAD files (drawings, reports) keep their original name in the revision folder. In the workspace they are prefixed with the file stem (e.g. `TEL-0001_tube_drawing.pdf`).
- `lock.toml` records the canonical path of the workspace that has the part checked out. Single-user: one lock per part.
- Released revisions have their files set to read-only on disk.
- Deleted parts are moved to `deleted/`, not destroyed. Their part number is never reused. The `mfg/` and `addenda/` folders move with them; delete is refused while `mfg-lock.toml` exists.
- `Project::revisions()` only reads subfolders with a `rev.toml`, so `mfg/` and `addenda/` are never taken for revisions.
- `Project::list_parts()` only reads `parts/`, so `build/` and `docs/` never show up as parts; `deleted_numbers()` only counts `deleted/*/part.toml`, so `deleted/docs/` is ignored.

---

## 5. Core Workflows

### 5.1 Create a Part

1. `Project::create_part(name, kind, file_stem, description, sources)`
2. Assigns the next part number (`TEL-0001`, `TEL-0002`, …). Deleted numbers are never reused.
3. Creates `parts/<number>/part.toml`.
4. Creates `parts/<number>/A.1/` with copied source files. The `.sc` file is renamed to `model.sc`.
5. Reads the BOM from the `.sc` file (if assembly) using `PartResolver`.
6. Generates previews (`iso.png` first, then `model.3mf`) via `solidcraft-cli`. On failure, warns but continues. Each preview call is stopped after 120 s (`EDM_PREVIEW_TIMEOUT` seconds overrides it), because SolidCraft's mesh export can hang on some imported bodies (e.g. a STEP part with many B-spline faces); then only `iso.png` is kept and there is no `model.3mf`. **FreeCAD fallback** (`core/freecad.rs`, `ProjectConfig::freecad_fallback`, on by default): when SolidCraft's 3MF export fails or times out and the `.sc` is one imported STEP body (exactly one non-suppressed feature, of type `import`, with a `step_blob`), `freecad::mesh_imported_model` copies that blob to a temp folder and runs `FreeCADCmd` headless on a small Python script (`Part.Shape().read` → `MeshPart.meshFromShape(LinearDeflection=0.05, AngularDeflection=0.3)` → `.write(3mf)`), with the same timeout; a `flatpak run` command gets `--filesystem=<temp folder>`. Modelled or edited parts and assemblies are not meshed by FreeCAD (warning only). FreeCAD's 3MF names `<metadata name="Application">FreeCAD</metadata>`; `freecad::made_by_freecad` reads it, and the Design/Build Files tabs (`file_remark`, cached per SHA-256) and `edm show` mark such a `model.3mf` "made with FreeCAD". This applies to every preview path (`generate_previews(config, …)`: import, create, workspace check-in, Build Regenerate previews, `edm preview`). Tested on `rut.step`: SolidCraft stopped after 20 s, FreeCAD made the 3MF in a few seconds.
6a. **Assembly 3MF from part meshes** (`core/assembly_mesh.rs`, no setting): FreeCAD can't mesh an assembly, so when SolidCraft's 3MF export of an assembly `.sc` (one with linked occurrences) fails or times out, `assembly_mesh::join_part_meshes` writes `model.3mf` from the parts' meshes. Each occurrence's link is looked up next to the assembly (`model.3mf`, `<stem>_model.3mf`, `<stem>.3mf`) or, via the project's `PartResolver`, in the part's latest revision; sub-assemblies without a mesh are joined recursively (depth ≤ 16). Placement = occurrence transform (4×4 rows, row-vector like 3MF) composed with its parents, plus plain-translation `move` features that move all bodies of a linked design. Each distinct part mesh is one 3MF object placed once per occurrence. Left-out parts, the assembly's own bodies and unsupported moves (rotations, moving only some bodies) are named in the warning; with nothing to place there is no `model.3mf`. The 3MF names `rust-edm` as `Application`; `assembly_mesh::assembled_from_parts` makes the Files tabs and `edm show` mark it "assembled from part meshes". The part meshes are used as stored: a stale part `model.3mf` gives stale geometry.
6b. **Bodies dropped from the mesh**: SolidCraft's `run --out model.3mf` can succeed while leaving a body out (stderr `<file>: warning: <body>: skipped: meshing failed (…)`). `run_command_within` returns stderr, and `previews_within` treats any `skipped:` line as a failed 3MF export, so the FreeCAD fallback (single body) or the assembly fallback (6a) runs and the warning names the body.
7. Writes `rev.toml` with SHA-256 hashes of all files.

### 5.2 Revision Lifecycle

- **A.1** is always `InWork`.
- **Release**: `Project::release(number, revision_id)` — sets state to `Released`, makes files read-only. **Refused for an assembly while any revision below it (any depth) is not released.** `Project::unreleased_children` lists those (children first); `Project::release_with_children` releases them all and then the assembly, and releases nothing if any is checked out or obsolete. The child revision used is the exact folder the stored assembly links to (`../../TEL-0001/A.1/model.sc`, via `Project::bom_revisions`), falling back to the latest revision. The GUI Release button opens a confirmation window listing the unreleased children; CLI: `release … --with-children`.
- **Revise**: `Project::revise(number, comment)` — only on Released/Obsolete. Creates the next major revision (`B.1`, `C.1`, …). Copies all files from the previous revision. Refused if the current InWork revision isn't released first.
- **Check-in on InWork**: `Project::next_store_target(number)` decides where it goes (`StoreTarget { id, overwrite, previous, baselines }`):
  - **Pre-release** (`Project::is_pre_release`: no revision is Released or Obsolete): the latest in-work revision is **overwritten in place** with the same id (`A.1` stays `A.1`). The files are staged in `<id>.new` (previous files + changed ones), then `swap_revision_dir` renames `<id>` to `<id>.old`, `<id>.new` to `<id>` and removes `<id>.old`, so one complete state exists at any time. `revisions()` ignores `*.new`/`*.old` folders, and stale ones are removed by the next store. `created` is kept, the comment and history say "(overwrote A.1)". Assembly links (`../../TEL-0001/A.1/model.sc`) stay valid. History before the first release is only in `history.toml` (with file hashes); the old files are gone.
  - **Baseline guard**: if a saved baseline names that exact revision (`baselines_naming(number, Some(id))`), the next iteration is created instead and `CheckinReport::notes` says "TEL-0001 A.1 is in baseline X, so it was kept and A.2 was stored".
  - **After the first release**: the next iteration (`B.1` → `B.2`), copying unchanged files from the previous iteration, then overwriting changed ones.
  - `update_parents` uses the same rule for pre-release parents. Because an overwritten child keeps its id, a parent also counts as out of date when its link's `file_sha256` (`ScDocument::link_hashes`) differs from the child's model hash; this is only checked for own, pre-release children.
- **Parent assemblies follow (`Project::update_parents`)**: after a revise (`revise_with_parents`, used by GUI and CLI) or a workspace check-in (`checkin_report`), every assembly whose *latest* revision links to an older revision of a changed part gets a new revision, bottom-up to the top assembly: a Released assembly is revised (`A.1` → `B.1`), an InWork one gets its next iteration. The new `model.sc` links are rewritten to `../../<child>/<latest rev>/model.sc` (exact numbers kept), BOM/hashes/previews are regenerated, comment `Updated to TEL-0006 B.1, …`. Released revisions are never touched, so "Latest released" keeps the old consistent tree. Checked-out assemblies are skipped and reported as `ParentUpdate::problem` (their own check-in updates them). Running it again is a no-op.
- **Assemblies carry copies of their parts' bodies.** Rewriting a link path alone is not enough: SolidCraft (and `solidcraft-cli run --out x.3mf` / `snapshot`) shows the bodies stored inside the assembly `.sc`. So before previews are made, `Project::reload_linked_parts` runs `solidcraft::update_links` (`component.update_links`, saved next to the model so relative links resolve, then renamed over it). It runs in `update_parents` on the new revision folder and in check-in on the workspace model. Failures only warn (reported in `ParentUpdate::problem`); the model then keeps its old bodies. Because `update_parents` goes children-first, a sub-assembly's refreshed `.sc` is what its parent reloads.
- **Repair**: `Project::refresh_assemblies(numbers)` / `edm refresh <project> [numbers…]` / GUI Design tab **Update parts** reload and re-preview the latest *in-work* revision of the given assemblies and their sub-assemblies (released ones are never touched). Use it on revisions created before this rule existed.

- **Roll back** (`Project::roll_back`, `roll_back_target`, `roll_back_with_parents`): copies the files and parts list of an older revision (e.g. `C.1`) into a new *InWork* revision. After a Released/Obsolete latest revision it is the next letter (`E` -> `F.1`); while the latest is InWork it is its next iteration (`E.2` -> `E.3`). Before the first release it overwrites the latest in-work revision instead (same staging and baseline rule as a check-in; comment "Rolled back to A.1 (overwrote A.2)"). Refused while the part is locked, when the source is already the latest, or when the source's parts list names a part that was deleted (`deleted_numbers`). `rev.comment` = "Rolled back to C.1: ...", history action `RolledBack`. Assemblies above follow via `update_parents`, as after a revise. GUI: Design tab **Roll back** (also right-click menu and a **Roll back…** button per older revision in the History tab) opens `RollBackDialog`, which can release the new revision right away (`release_tree(.., true)`). CLI: `edm roll-back <project> <number> <revision> [--comment] [--release]`.

### 5.3 Check-out

- **Stale workspace entries**: a workspace (remembered per project path by the GUI) can outlive the project it was made for, or hold an older revision than the project's latest. `checkout_part` re-copies an *untouched* entry when its revision no longer exists, or (when locking) when the configuration selects another revision. Edited entries are kept. At check-in, `adopt_missing_revisions` points entries whose revision is missing at the part's latest revision (with a warning), so the edits become its next iteration instead of failing on `<rev>/rev.toml`.

`workspace::checkout(project, number, workspace, configuration)`

1. Opens or creates the workspace manifest (`.edm/workspace.toml`).
2. Recursively copies the part and all its children (from the BOM) into the workspace.
3. Each file gets a flat name: `<file_stem>.sc` for models, `<file_stem>_<original_name>` for others.
4. Rewrites links in `.sc` files to point to flat workspace names.
5. Creates `lock.toml` for each part.
6. Configuration determines which revision: `"latest"` (latest non-Obsolete), `"released"` (latest Released), `"baseline:<name>"`, or `"release:<top number>:<revision>"`.
   - **Release configurations** (`workspace.rs`: `release_configurations`, `release_tree_revisions`, `select_revision`): every Released revision of a top-level assembly (an assembly no other part's *latest* revision uses) is a configuration, e.g. `release:TEL-0008:A.1`, labelled "TEL-0008 Telescope - Release A". The revision may also be just the letter (`release:TEL-0008:A` = newest released iteration of A). The tree is derived on the fly by following the exact revision folders each released assembly links to (`bom_revisions`), so old release structures stay available without extra files. Parts outside that tree have no revision in it (greyed out / hidden in the Structure view). Results are cached in a process-wide map because released revisions are immutable.
   - GUI: the configuration combo (`configuration_combo` in `app.rs`) sits on the Project tab and above the parts panel; it lists Latest, Latest released, the releases, then baselines. CLI: `edm releases <project>` lists them.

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
5. `update_parents` for the stored parts.
6. **Clean-up (always, after a fully successful check-in)**: `drop_entries` (shared with `remove_from_workspace`) deletes every entry's tracked files and the generated `<stem>_model.3mf`/`<stem>_iso.png` (plain file names only, symlinks are not followed), removes the entries from `.edm/workspace.toml` and clears locks held by this workspace. The manifest file and its configuration stay. A failed check-in returns early and cleans nothing. `CheckinReport` has `revisions`, `parents`, `notes` (baseline-forced iterations), `cleaned` (numbers) and `left_over` (untracked files that stayed, from `workspace_files`, which skips `.edm/`). `checkin()` returns the revisions; an empty list means nothing changed (the workspace is emptied anyway). Check out again to keep working; save baselines from a checked-out workspace.

### 5.4a Wipe Workspace

`workspace::wipe_preview(project, workspace)` / `wipe_workspace(project, workspace)` (GUI Design → Workspace **Wipe workspace**, before Check out; CLI `wipe-workspace <project> <folder> [--yes]`):

1. Refused unless the folder has `.edm/workspace.toml` of this project.
2. `WipePreview { changed, untracked, tracked, parts }`: tracked files with changes never checked in, untracked files (new `.sc` models included, recursive, `.edm/` skipped, symlinks listed as files), the number of tracked files and the parts.
3. `wipe_workspace` runs `drop_entries` for every entry (unlocks them), deletes the untracked files (a symlink is removed, its target untouched), then removes sub-folders that became empty. `.edm/` stays. Returns what was deleted.
4. GUI: a confirmation window lists the changed and untracked files (`.sc` marked as SolidCraft models) and says to close SolidCraft first; an empty workspace just gives a message. CLI without `--yes` only prints the list.

### 5.5 New Assembly

`workspace::new_assembly(project, name, description, components, workspace)`

1. Adds each component part to the workspace (without locking).
2. Creates an assembly `.sc` file via `solidcraft-cli` with one instance per quantity, all at the origin.
3. Registers the assembly as a new part with kind `Assembly`.
4. Stores it as revision A.1 with links pointing to the project's revision folders.
5. Checks out the assembly into the workspace.
6. Returns the part and its workspace file path.

### 5.5a Import STEP Assembly (`step_import.rs`, `stepfile.rs`)

1. `StepFile::read` parses the whole file (bytes mapped 1:1 to chars, comments stripped, line breaks inside strings dropped). `structure(merge)` builds `StepStructure`: nodes ordered children-first, from `PRODUCT_DEFINITION` + `NEXT_ASSEMBLY_USAGE_OCCURRENCE`; placements from `CONTEXT_DEPENDENT_SHAPE_REPRESENTATION` → `ITEM_DEFINED_TRANSFORMATION` (child→parent = A(item2)·A(item1)⁻¹, swapped if rep_2 is the child's rep), scaled to mm. Names: PRODUCT id, decoded (`\X\FC` → ü).
2. Merging (default on): leaf key = `match_name` + `geometry_hash`; assembly key = `match_name` + sorted (child node, rounded transform). Needed because Fusion writes each copy of a component as its own product (`Wippe_Assy`, `Wippe_Assy_1`, `M3 -5mm v1(Spiegeln)`, `… (1)`, …).
   - `base_name` strips copy suffixes repeatedly: `_<digits>`, `(<digits>)` and mirror markers `(Spiegeln)`/`(Gespiegelt)`/`(Spiegelung)`/`(Mirror)`/`(Mirrored)`; `match_name` also drops a trailing ` v<digits>` (Fusion's version in product names). A merged node shows the shorter `base_name`.
   - `geometry_hash` is parameterisation-independent: entity type counts + every face surface and (non-seam) edge curve as a geometric object (`geometric_key`: plane = unsigned normal + distance, cylinder = axis line + radius, cone = apex + axis + angle, sphere, torus, circle, ellipse, line = unsigned direction + foot point; B-splines/others = types + sorted control points). Seam edges (`SEAM_CURVE`, or an edge used twice in one `EDGE_LOOP`) are left out: their position is arbitrary. So Fusion's "(Spiegeln)" copy of a symmetric screw (B-rep mirrored through a plane containing its axis: same solid, different points/orientations) matches the original, while a mirrored asymmetric part (left/right bracket) doesn't. Faceted solids without faces/edges fall back to their point set.
3. Products with no geometry and no children are skipped (warning); an assembly with solids of its own gets an extra child part `<name> bodies`. Mirrored placements are refused (warning, placed at origin).
3a. **Multi-body split** (`ImportOptions::split_bodies`, default on; GUI checkbox "Split multi-body parts into separate parts", CLI `--no-split` turns it off): Fusion writes a design with several bodies as *one* product whose shape lists several `MANIFOLD_SOLID_BREP`s (e.g. `examples/Blendrohr.step`, `RC10_ Secondary.step`, `Basisplatte_Fuellung.step`). `StepFile::structure_with(merge, true)` turns such a product into an assembly with one part node per solid (`StepNode::body = Some(solid)`), named after the solid (`Körper14`, `Vane1`), placed at identity. `write_node` → `extract_body` writes that part's `model.step` with only its solid: the other solids are excluded from the closure and their references are cut out of the representation item lists (`drop_refs`), so their styled items are left out too. Identical bodies are not merged (each body is its own part).
4. Import (in a temp folder, flat names `<number>_<slug>.sc`): each leaf → `extract_part` (forward closure from its PD plus back-anchors PDS/SDR/SRR/STYLED_ITEM/APD and a cut-down MDGPR) → `<stem>/model.step` → `file.insert_step` script → `.sc` → `create_part(model.sc + model.step)`. The extracted STEP keeps the original header, so every imported part (not assemblies) also stores its own STEP geometry as `model.step` (`STEP_MODEL`). Each assembly → `component.insert_design` per occurrence (`reuse:true` after the first) + `occurrence.move {occurrence:"<stem>:<k>", to_matrix(row-major 3x4), move_grounded:true}` → `create_part(Assembly)` → links rewritten to `../../<child>/A.1/model.sc`.
4a. **Parallel import** (`import_nodes` / `make_node`): the numbers are reserved up front in node order (`Project::next_part_numbers(count)`), so numbering is the same as one-by-one. Phase 1 makes everything slow in the temp folder with a pool of `import_jobs(config)` worker threads (`std::thread::scope`, shared queue, mpsc events): `EDM_IMPORT_JOBS`, else `ProjectConfig::import_jobs`, else CPU cores capped at `MAX_AUTO_JOBS` (6); `1` = one after another. Level 0 (all parts) runs first, then each assembly level once its components exist. A job writes `<stem>.sc` (STEP body import, or assembly of the staging `<child>.sc` files) and its previews `<stem>_model.3mf` / `<stem>_iso.png` via `generate_previews_to` (incl. FreeCAD / part-mesh fallbacks; the assembly mesh fallback finds the part meshes next to the linked staging files). Preview problems go into `ImportReport::warnings` (printed by the CLI). Phase 2 stores the nodes in order on one thread with `Project::create_part_with_previews` (copies the ready previews, no second preview run), then rewrites assembly links. Progress is `(parts done, count, names running now)`; the GUI shows "N of M done; now: …". Tested on `RC10_ Secondary.step` (10 bodies, 16 cores): 6.6 s with 6 jobs vs 20 s with 1, same files.
5. If a job fails, waiting jobs are not started, running ones finish (their SolidCraft/FreeCAD runs keep their own time limits), and nothing is stored in the project (no numbers used up). If storing fails, the parts already created are deleted again (moved to `deleted/`). GUI runs it on a thread (`StepImportDialog`, mpsc progress messages); Settings has "STEP import jobs".
5a. **STEP schema**: `stepfile::step_schema(path)` reads `FILE_SCHEMA` from the header (first 256 KiB) into `StepSchema { schema, protocol }`: `CONFIG_CONTROL_DESIGN` → AP203, `CONFIG_CONTROL_3D_DESIGN`/`AP203…` → AP203e2, `AUTOMOTIVE_DESIGN` → AP214, `AP242…` → AP242, `STRUCTURAL_ANALYSIS_DESIGN`/`AP209…` → AP209 (the `{ 1 0 10303 … }` object id is dropped). The Files tabs (Design and Build) show "STEP AP214" next to every `.step`/`.stp` file (full schema on hover, cached per SHA-256); `edm show` prints it per revision.
6. Verified on `examples/Spiegelhalter_Spiegel_Assy.step` (Fusion AP214): all 167 bodies at the same bounding boxes as SolidCraft's own import of the whole file, ~2.5 min. Since mirrored copies merge: 18 parts + 6 assemblies (was 21 + 9); the five DIN 912 M3x5 screws (`M3 -5mm`, `… v1(Spiegeln)`, `…_1`, `… (1)`, `…(Spiegeln)(Spiegeln)`) are one part in one `M3 -5mm` wrapper (×4 in Wippe_Assy, ×54 in Spiegelplatte_Assy).
7. **Sub-assembly only**: `ImportOptions::root` (node index of `structure(merge)`) → `StepStructure::subtree(root)` keeps that node and everything below it (children-first order kept, root becomes the only top, placed at the origin). `StepStructure::find(name)` (case-insensitive, assemblies first) maps names to nodes; the GUI dialog re-finds the chosen node by name when the merge switch changes the indices. GUI: click an assembly row in the Import STEP window (others fade); CLI: `import-step … --subassembly <name>`. `Wippe_Assy` of the example: 6 parts + 2 assemblies in ~24 s (same 16 body bounding boxes as before the mirror merge).

### 5.5b Parts and Assemblies from Other Projects (`external.rs`)

- **Model**: the released tree of a part of project P is *copied* into this project under the same numbers and folders (`parts/MIR-0030/B.1/…`, files and folders read-only, source `history.toml` copied once). `part.toml` gets `[origin] project, project_name, revision, imported`. No links into P are needed afterwards (projects stay self-contained; copied assembly links `../../MIR-0005/B.1/model.sc` resolve inside this project).
- **Pinned release**: `Project::latest_revision` returns `origin.revision` for external parts, and `select_revision` returns it for `latest` *and* `released`. So tree, BOM, check-out, viewer and `update_parents` all use the chosen release without special cases. Release configurations (`release:`) still follow the exact linked revisions, so old releases of this project keep the old external release.
- **Owned elsewhere**: `Project::ensure_own` refuses add files, store iteration (check-in / parent updates), revise, roll back, release and refresh for external parts; `lock_workspace` is a no-op for them; `update_parents` skips external parents with a problem. Workspace copies are made read-only (`protect_external_entries`), refreshed to the pinned release on check-out *and* add-to-workspace, and `checkin_report` refuses edited external entries before storing anything (skips unchanged ones). Released external revisions count as released for releasing an assembly here.
- **`import_from_project(project, source, number, revision)`** (GUI "Use from project", CLI `use-from`): checks the whole tree first (number used by an own part → refused; part from a different source → refused; file stem clash → refused), then copies missing revision folders and pins every tree part. **`use_release(project, number, rev)`** (GUI "Switch release", CLI `use-release`) does the same from `origin.project` and then `update_parents` on the re-pinned parts, so assemblies here get new revisions (released → next letter, in work → next iteration) linking to and reloading the chosen release. History actions `Imported`, `ReleaseSelected`, `StateSynced`.
- **Release state follows the source**: `sync_states` rewrites the state of copied revisions that changed in P (e.g. Obsolete), run by the GUI on project open, Refresh and "Sync states" (CLI `sync`); `newer_releases` reports newer releases in P. `available_releases` lists P's released/obsolete revisions (or the local copies when P can't be opened).
- **Where used** (`where_used_report`, GUI tab "Where used", CLI `where-used`): all levels up in this project (via `Project::where_used`, revisions grouped, `latest` = the latest revision still uses it), then for each other project (`known_projects()` + the part's home) that holds the original or a copy from the same home: a copy line (level 0) and its users below. `known_projects` = `$XDG_CONFIG_HOME/rust-edm/projects.toml`, filled by `remember_project` when the GUI opens a project and by `use-from`.
- Numbers keep their source prefix (`MIR-…` in a `TEL` project); `next_part_number` only counts the own prefix. Two projects with the same prefix work as long as numbers don't clash (refused at import).
- Verified with real SolidCraft: Optics demo telescope OPT-0008 released A and B; Observatory OBS-0001 = OPT-0008 + 2× bolt; switching to B made OBS-0001 B.1 (16 bodies exported), `release:OBS-0001:A` still lists OPT A.1, fresh check-out + check-in was clean.

### 5.6 Delete

`workspace::delete_part(project, number, workspace, discard_changes)`

1. Checks blockers: used by any assembly revision? Listed in any baseline? `Project::where_used` ignores replaced in-work iterations of pre-release assemblies (only their latest revision counts, e.g. `A.2` but not `A.1` in projects made before the overwrite rule), so a subassembly removed before the first release can be deleted. After a release every revision counts again.
2. If the part is in a workspace, removes it from there first (requires `--discard` if there are uncommitted changes).
3. Moves the part folder to `deleted/<number>_<timestamp>/`.
4. The number is never reused.

**Delete with contents** (`workspace::delete_tree`, `Project::delete_tree` for Build items without workspaces; GUI checkbox "Also delete the parts and sub-assemblies it contains" in the Delete confirmation of assemblies, Design and Build; CLI `delete --with-contents`, `build delete --with-contents`):
1. `Project::delete_tree_plan(number)` needs the assembly itself to be deletable, then collects every part below it from the latest revisions (all levels).
2. A contained part is **kept** when a baseline names it or anything outside the deleted set uses it (`where_used`, so the pre-release rule above applies). Keeping a part can keep the parts below it, unless only deleted parts use them. Kept parts are listed with the reason in the confirmation and the result.
3. The plan's order is the assembly first, then every part after all deleted assemblies that use it. Each part goes through the normal delete (workspace copies removed, to `deleted/`). Manufacturing locks are checked for all parts first; if a later delete still fails, the error names the parts already deleted (they can be restored from `deleted/`).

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

### 5.9 History Log, Release Forms, Signing (`history.rs`, `release.rs`, `pdf.rs`)

- **History log**: `parts/<number>/history.toml` (`[[event]]` with time, user, action, revision, workspace, comment, file checksums). Written by `Project::log_event` (never fails the action) from `create_part`, `add_files`, `store_iteration` (check-in / created from workspace), `revise`, `update_parents` (action `updated`), `release_one`, `lock_workspace` (checked out) and `unlock_workspace` (lock released). User = `ProjectConfig::user`, else `$USER`. Parts from older versions simply have no log.
- **Release record**: every release goes through `Project::release_tree(number, rev, with_children)` (`release`/`release_with_children` are wrappers). After releasing, `release::write_release_record` writes into the *requested* revision's folder only (one record per released tree):
  - `release-manifest.toml`: every revision of the tree (via `bom_revisions`, de-duplicated) with files+SHA-256, children with revisions/qty, released by/at (from the history log);
  - `release-manifest.toml.asc`: `gpg --armor --detach-sign --local-user <gpg_key>` when `ProjectConfig::gpg_key` is set (passphrase via gpg's pinentry; `EDM_GPG` overrides the program). Signing failure is a warning: the release stands, the form says "Not signed: signing failed";
  - `release-form.pdf`: own minimal PDF writer (`pdf.rs`: Helvetica/Courier, WinAnsi so umlauts work, flate-compressed RGBA images, no extra crates). Header + ISO picture, signature box with the manifest SHA-256, indented structure, then per revision: revision history, history log, files, "Uses".
  - The revision folder is made writable only while writing and read-only afterwards. A record failure never undoes a release (`ReleaseOutcome::record` is `Err(String)`).
- **Verify**: `release::verify_release` compares every listed file against the manifest, reports extra/missing files and non-released revisions, and checks the signature with `gpg --status-fd 1 --verify` (GOODSIG/VALIDSIG/BADSIG/NO_PUBKEY…).
- GUI: Project tab → Settings (user, GPG key picked from `gpg --list-secret-keys`, SolidCraft and PrusaSlicer commands); View tab → Release form (opens, creates it for revisions released before this feature) and Verify; History tab shows the log. CLI: `settings`, `gpg-keys`, `history`, `release-form`, `verify` (exit 2 on problems), `create --user --gpg-key`.

### 5.10 Files Added After a Release (`addenda.rs`)

- Released (or obsolete) revisions stay byte-identical; new reports etc. go to `parts/<N>/addenda/<rev>/` with `addenda.toml` (`[[addendum]]` name, sha256, added, user, note). Files are read-only; a name can't be added twice. In-work revisions and external parts are refused. History action `AddendumAdded`.
- `verify_release` (and `verify_mfg_release`) list them in `VerifyReport::info` (with CHANGED/MISSING when the checksum differs), never in `problems`, so signed manifests stay valid.
- GUI: Design tab **Add after release** (and **Add…** in the Files tab) opens `AddendumDialog` (files + note); the Files tab has an "Added after release" section with an orange ADDED AFTER RELEASE marker, date, user, note and Open. CLI: `addendum`, `show` lists them (`+ name added after release by …`).

### 5.11 Category Tag (old tools/rigs tag) and Move to Build

`Part::category` is a free tag (`SUGGESTED_CATEGORIES` = tool, rig), kept for compatibility: `part.toml` files with `category = "tool"` still load, and the CLI still has `new --category`, `category` and `list --category` (case-insensitive, `Part::has_category`) to find old tags. The GUI no longer shows or edits it; tools and rigs now belong in the Build area (5.14).

**Move to Build** (`build::move_to_build(project, number)`, GUI Design → Edit **Move to Build** with a confirmation window naming the old tag, CLI `move-to-build`): copies the latest revision's files (without `model.3mf`/`iso.png`, which are made again), name, kind and description (+ "(moved from TEL-0007 B.1)") into a new Build item, then `delete_part` (to `deleted/`, recoverable with its history). If the delete fails the new item is deleted again. `build::move_blockers` refuses parts from another project, checked-out parts (workspace or PrusaSlicer folder), parts with released manufacturing data, assemblies that use project parts, and everything `delete_blockers` reports (used by an assembly, in a baseline).

### 5.12 Manufacturing & Procurement (`manufacturing.rs`, `release.rs`, `slicer.rs`)

- **Separate from engineering by workflow** (no roles): manufacturing revisions live in `parts/<N>/mfg/<id>/mfg.toml`, never inside signed engineering folders. External parts are refused (`ensure_own`).
- **Ids** `M<major>.<iteration>`: `create_mfg(n, eng, comment)` needs a *Released* engineering revision and gives `M1.1` (or the next major when data exists). `add_mfg_files` / `remove_mfg_file` / `set_order_items` (`add_order_item`, `remove_order_item`) change the latest *in-work* revision in place. `revise_mfg(n, Some("B.1"), …)` after a manufacturing release gives `M2.1`, copying files and order items, optionally on a newer engineering release. `store_mfg_iteration` (slicer check-in) gives `M1.2`. All refuse while `mfg-lock.toml` exists.
- **Release** `release_mfg(n, id)`: latest, in work, not locked, engineering still Released (an Obsolete one blocks). Files, `mfg.toml` and folder become read-only; `MfgReleased` is logged; then `release::write_mfg_release_record` writes `mfg-release-manifest.toml` (`MfgReleaseManifest`: files, order items, engineering revision and the SHA-256 of its `release-manifest.toml`), the `.asc` signature (same `sign_manifest`/gpg code as engineering) and `mfg-release-form.pdf` (amber title bar, ISO picture of the engineering revision, files, order items, mfg revisions, mfg history). Assemblies return `MfgReleaseOutcome::warnings` for parts below (`children_without_mfg_release`) that have no released manufacturing data — non-blocking, bought parts may need none. `verify_mfg_release` checks files, order items, extra files, signature; an engineering revision that is no longer released is an info warning. `add_mfg_addenda` for files after a manufacturing release.
- **PrusaSlicer** (no API): `slicer::mfg_checkout(n, folder)` takes the in-work revision (starting `M1.1` on the latest engineering release, or revising after a release), copies its files, plus the engineering `model.3mf` as `<stem>_print.3mf` when it has no 3MF, writes `.edm/mfg-workspace.toml` with hashes and `parts/<N>/mfg-lock.toml`. A non-empty folder or a SolidCraft workspace is refused; the same folder again just returns its 3MF. `open_in_prusaslicer` starts the PrusaSlicer command (next point) detached with the 3MF. `mfg_checkin(folder)` stores new or changed `.3mf/.gcode/.bgcode/.stl` files as the next iteration, skips unchanged ones (no change → nothing stored), hints when no G-code is in the folder, and releases the lock. If the data changed meanwhile it asks to check out again.
- **PrusaSlicer command**: `slicer::resolve_prusaslicer(configured)` returns the configured command, else `DEFAULT_PRUSASLICER` = `flatpak run com.prusa3d.PrusaSlicer`; the file is added at the end. `open_in_prusaslicer` checks that the program (`flatpak`, or the configured path) exists and otherwise says "… not found; set the PrusaSlicer command in Settings". `detect_prusaslicer` (desktop entry incl. flatpak, or `prusa-slicer`/`PrusaSlicer` on `PATH`) only fills the Settings field via **Use found**.
- GUI: ribbon tab **Make** (New mfg revision, Add files, Order items | Open in PrusaSlicer, Check in, Work folder | Release, Revise, Verify, Mfg release form, Add after release). The manufacturing data is shown in the lower part of the **Files** detail tab (below a draggable separator; `manufacturing_tab()`): revision combo with state and engineering base, warnings for an obsolete engineering base and for assembly parts without manufacturing release, files with Open/Remove and **Open folder** (e.g. to upload a `.bgcode`), addenda, an editable order item table saved with **Save order items**. Parts with manufacturing data show a small factory icon in the list. Settings has the PrusaSlicer command (hint: the flatpak default).

### 5.13 Project Documents (`docs.rs`)

- Specification, Technical Documents, Analysis Reports and Source (`DocCategory`) are plain files in `docs/<category>/`, at project level, without revisions or release. **Source** (`docs/source/`) keeps the original CAD files (`.3fz`, `.step`, `.f3d`, …) for a later re-import when the import filters improve; replacing keeps the older copy in `.replaced/`, as in the other categories.
- `add_documents(project, category, files, note)` copies files in and refuses names that are there already. `replace_document(…, name, file, note)` moves the old file to `.replaced/<stem>_<time>.<ext>`, copies the new one under the document's name and records it in `replaced`. `delete_document` moves the file, its older versions and a `document.toml` to `deleted/docs/<category>/<name>_<time>/`. `documents()` also lists files copied in by hand (note "added outside rust-edm", empty user).
- Every action is appended to the `[[event]]` log in `docs.toml` (time, user, action added/replaced/deleted, name, sha256, note); `events()` reads it.
- GUI: on the **Project** ribbon tab the left panel lists the four categories (with counts) instead of the parts, and the centre lists the documents of the chosen one (name, date, user, note, Open, an Open folder icon, Replace…, Delete; double-click opens). The category header has **Add…** and **Open folder** (creates `docs/<category>/` when missing), for files without an app linked to their type. Ribbon group **Documents**: Add (files whose name exists are offered as replacements in `DocumentDialog`), Replace, Delete (confirmation), Open folder. CLI: `doc list|add|replace|delete|path` (`doc path <project> <category> [name]` prints the folder).

### 5.14 Build Area (`build.rs`)

- Special parts and assemblies needed for building (drilling fixtures, protective plates, holding devices) live in `build/`, a nested `Project` with `ProjectConfig::build = true`, created by `build::build_project(project)` on first use (`has_build`, `existing_build` never create it). Its name is `<name> Build`; it keeps the parent's prefix and `Project::number_head()` makes its numbers `TEL-B0001`. The tool settings (`solidcraft_cli`, `solidcraft_app`, `prusaslicer`, `freecad_cli`, `freecad_fallback`, `import_jobs`, `user`, `gpg_key`) are taken from the parent each time it is opened, not stored.
- **No release process**: `Project::ensure_not_build()` ("Build items have no release process") guards `check_releasable` (all release paths), `revise`, `roll_back`, `create_mfg`, `revise_mfg` and workspace check-out/add-to-workspace (`bring_into_workspace`).
- Everything else is the normal project code: `create_part`, `import_step(&build, …)` (same dialog and options), previews, viewer, `delete_part` (to `build/deleted/`, numbers not reused).
- Items keep their single in-work revision and are changed in place: `replace_files` (= `add_files`: same name overwrites, a `.sc` replaces `model.sc` and makes new previews), `remove_file` (not the model or previews), `regenerate_previews` (also re-hashes every file, e.g. after the model was saved in SolidCraft), `item_dir`.
- GUI: ribbon tab **Build** (Create: New part, Import STEP | Edit: Add / replace files, Delete | Open: Open in SolidCraft (opens `model.sc` in place), Regenerate previews, Open folder). The left panel lists the Build items as **Structure** (assemblies with their parts, from each item's parts list, `part_tree`) or **List** (number order), like Design (`EdmApp::build_flat_list`; `PartListView::build` gives the rows a Build right-click menu: Open in SolidCraft, Add or replace files, Regenerate previews, Open folder, Delete; double-click opens in SolidCraft). The centre has Info, Files (Open, Remove per file, Add / replace files, Open folder) and Viewer. The View tab works on the item shown (`EdmApp::area` remembers the last tab before View). CLI: `build list|new|import|add|remove|delete|previews`.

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

- BOM is derived from `occurrences` (counting how many times each component appears). If no occurrences, falls back to `features` of type `import`, but only those importing another `.sc` design: a part made by the STEP importer has an `import` feature for its own geometry (`MIR-0005_wippe_haut.step`) that must not count as a component.
- A design is never a component of itself: `read_sc_with` drops the document's own `part_number`, and `Project::revision()/revisions()` (`read_revision`) drop the part's own number from the stored `rev.toml` BOM, which repairs lists saved by older versions (they showed every imported part nested under itself in the tree and BOM).

### 6.2 Rewriting Links

`rewrite_part_links(path, parts, targets)` — opens the `.sc` ZIP, rewrites `document.json` links whose path resolves to a part in `targets`, and writes back. Used when:
- Checking out: links point to flat workspace names.
- Checking in: links in the stored copy point to revision folders.
- Registering new files: links to renamed files are updated.

Links already equal to the target are left alone, and the file is only rewritten if something changed. `serde_json` has the `float_roundtrip` feature on: without it, re-serialising `document.json` changed the last digit of placement matrices, so every rewrite changed the file hash and clean check-ins created new revisions.

Check-out relinks new entries children-first (`checkin_order`), so a sub-assembly used in several places has its final hash before the parents record it.

### 6.3 `solidcraft-cli` Commands

- `solidcraft-cli run --in <model.sc> --out <model.3mf>` — export 3MF
- `solidcraft-cli snapshot --in <model.sc> --out <iso.png> --view iso` — ISO snapshot
- Both preview calls go through `solidcraft::run`, which kills them after the preview timeout (see 5.1 step 6); scripts (`run_script`, imports, assembly builds) have no limit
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

`render_image()` is a small CPU rasterizer with a depth buffer that returns an `egui::ColorImage`, shown as one texture:
1. Orthographic view: azimuth around the model's Z axis (drag x), elevation/tilt (drag y, clamped ±89°), zoom (scroll). Double-click or the ribbon's Reset view restores `DEFAULT_ANGLE/TILT/ZOOM`.
2. Scale from the bounding sphere (not the projected box), so the size stays steady while rotating.
3. Each triangle is filled per pixel with barycentric depth; flat two-sided shading (`face_light`, `shade_colour`).
4. Post-pass: dark outline where a pixel borders background or a clearly nearer surface.

**Do not** go back to `egui::Shape::convex_polygon` per triangle: egui's tessellator computes feathering/stroke miters as `normal / length_sq`, which explodes on thin sliver triangles (screw threads, small holes) and drew long spikes across the view. Painter's-algorithm sorting also let hidden faces show through.

**Caching**: The mesh is cached in `egui::Context::data` by file path and modification time. The rendered texture is cached by (file, view angles, zoom, pixel size) and only re-rendered when one changes; while dragging it renders at half resolution.

**Loading** (`core/threemf.rs`): every object is read and placed via the 3MF `<build>` items and `<component>` transforms (SolidCraft writes all bodies of an assembly as separate objects already in place). There is **no real triangle cap** (only a 50M safety limit): an earlier 120k cap silently dropped every body after the limit, so parts were missing in big assemblies. The XML is streamed from the zip, and the file is loaded on a background thread; the view shows "Loading 3D model…" meanwhile.

**Speed**: rows are rasterized in parallel bands (one thread per core). While dragging or zooming, at most `DRAG_TRIANGLES` (400k) are drawn (every n-th triangle) at half resolution; the full model is drawn when the interaction stops. Dependencies are built with `opt-level = 2` in the dev profile (`Cargo.toml`). Measured in a debug build on the mirror assembly (3.4M triangles, 237 MB XML): about 4 s load and 1.5 s per full frame.

**Known limitation**: No GPU acceleration; the full-quality frame is rendered on the UI thread.

---

## 8. GUI Architecture (`src/gui/app.rs`)

### 8.1 Structure

`EdmApp` implements `eframe::App`. Layout:
- **Top**: Ribbon toolbar (tabs: Project, Design, Make, Build, View)
- **Left**: depends on the tab (`EdmApp::shown_area`): document categories (Project), part list as tree or flat list (Design, Make), Build items (Build); View keeps the panels of the tab before it
- **Right**: documents of the chosen category (Project); detail tabs Info, Files (engineering files on top, manufacturing below), History, BOM, Where used, Viewer (Design, Make); Info, Files, Viewer of the Build item (Build)

### 8.2 Ribbon

Five tabs (`RibbonTab`), each with labelled groups of large icon buttons, following the flow project -> design -> make -> build:
- **Project**: New, Open, Refresh | Documents (Add, Replace, Delete, Open folder; see 5.13) | Workspace (Set workspace, Configuration, Open folder, Status) | Save baseline | Settings, and the current workspace
- **Design** (engineering): New part, New assembly, Import STEP | Add files, Add after release, Revise, Roll back, Release, Update parts, Move to Build | Workspace (Wipe workspace, Check out, Check in, Add to workspace, Remove from workspace; here because parts are only listed on Design/Make) | Other projects (Use from project, Switch release, Sync states) | Delete | Open in SolidCraft
- **Make** (manufacturing & procuring): New mfg revision, Add files, Order items, Open in PrusaSlicer, Check in, Work folder, Release, Revise, Verify, Mfg release form, Add after release (see 5.12)
- **Build** (building aids, no release): New part, Import STEP | Add / replace files, Delete | Open in SolidCraft, Regenerate previews, Open folder (see 5.14)
- **View**: ISO image, Interactive 3D, Reset view (on the Design/Make part or the Build item shown), Export BOM (CSV), Release form, Verify

Buttons are enabled/disabled based on context (`Enabled` struct). Configuration selector (Latest, Latest released, Baseline) is on the Project tab.

**Settings dialog** (`SettingsDialog`): your name, GPG key, SolidCraft app command (Choose…, **Use found** takes the desktop entry's `Exec`; empty = detect at each start, so a new SolidCraft version is picked up), SolidCraft CLI, PrusaSlicer command (empty = `flatpak run com.prusa3d.PrusaSlicer`; Choose…, **Use found** takes the detected desktop entry or PATH program).

### 8.3 Part List

Two views, toggled by **List** / **Structure** buttons:
- **List**: All parts sorted by number.
- **Structure**: Product tree from the BOM of each assembly's revision in the **configuration chosen on the Project tab** (`PartRow::shown`, via `workspace::select_revision`; `PartRow::latest` is still used for Revise/Release). Changing the configuration reloads the rows (`shown_configuration`). Parts without a revision in the configuration are greyed with "—". Parts before sub-assemblies at every level (`structure_order`), each group by number. Quantities shown for ×2 and above. Parts used by multiple assemblies appear under each. Cycles are detected and stopped.

Each row has an icon (part/assembly), number, name, revision, quantity, a green check (`Icon::Released`, `assets/icons/released.svg`) when the shown revision is Released, lock indicator, and a blue external-link icon (`Icon::ExternalProject`) for parts from another project. Right-click menu provides all actions. Double-click opens in SolidCraft.

### 8.4 Detail Tabs

- All tabs (Info, Files, History, BOM, Viewer PNG/3MF) show the configuration's revision; Info also names the latest revision when it differs.
- **Info**: Part number, name, kind, description, revision, state, comment, created date.
- **Files**: top: the files of the shown revision with SHA-256 hashes (Open for drawings/reports, Open in SolidCraft for the model) and the files added after release; below a draggable separator (`TopBottomPanel::bottom("files-manufacturing")` inside the tab): the manufacturing data (5.12). Order items and the mfg check-in switch to this tab.
- **History**: All revisions with state, comment, files, and BOM.
- **BOM**: Indented multi-level parts list (`bom_lines()` in `app.rs`): sub-assemblies are expanded recursively from each assembly's revision in the chosen configuration, with level, quantity in the parent and total quantity. Cycles are listed but not expanded; unknown numbers are shown as "(not in project)". **Export CSV…** (also on the View ribbon) writes `bom_csv()`: `Level,Structure,Number,Name,Type,Revision,State,Qty,Total qty`, top assembly at level 0, `Structure` indented with `..` per level.
- **Where used**: `where_used_report` across this and the known projects, indented by level, faded when only older revisions use it; cached in `EdmApp::where_used` until the next reload. Info shows "From project" / "Release in use" for external parts.
- **Viewer**: Either ISO PNG preview or interactive 3D viewer (3MF).

### 8.5 Dialogs

- **New project**: Name, location, folder name (suggested), prefix, digits, SolidCraft CLI path.
- **New part**: Name, kind, file stem, description, file picker for `.sc` and optional files. From the Build tab it creates a Build item (`new_part_build`; the stem is made from number and name when empty).
- **Import STEP**: `StepImportDialog::build` imports into the Build area instead (numbers `TEL-B…`).
- **Move to Build**, **Delete Build item**, **Add/Replace document**, **Delete document**: confirmations with the blockers or what happens.
- **New assembly**: Checkboxes for each part with quantity input.
- **Release**: when the assembly has unreleased children, lists them (blocked ones in red) and offers "Release all".
- **Delete/Remove confirmation**: Shows what will happen, warns about released revisions, explains blockers, has a discard-changes checkbox. For assemblies, an "Also delete the parts and sub-assemblies it contains" checkbox lists the parts deleted and kept (see 5.6). The Build delete confirmation has the same checkbox.
- **Status**: Lists modified and new files in the workspace.
- **Baseline**: Name input, saves current workspace revisions.

### 8.6 State Persistence

Last opened workspace per project is saved in `~/.config/rust-edm/workspaces.toml`. The GUI can be launched with `EDM_PROJECT=<path>` to open a project at start.

---

## 9. CLI (`src/cli.rs`)

All commands take the project path as the first argument (except `status` which takes the workspace).

| Command | Purpose |
|---|---|
| `init <project> --name --prefix --digits --solidcraft` | Create a new project |
| `settings <project> [--name --user --gpg-key --prusaslicer --solidcraft-app --solidcraft-cli --freecad-cli --freecad-fallback true\|false --import-jobs N]` | Show or change project settings (empty value clears; empty app = detect; empty PrusaSlicer/FreeCAD = flatpak default) |
| `new <project> <name> --kind --stem --description [--category] --files` | Create a new part/assembly (`--category` only for old-style tags) |
| `add <project> <number> <files...>` | Add files to the latest InWork revision |
| `revise <project> <number> --comment` | Start a new major revision; assemblies above get new revisions too |
| `roll-back <project> <number> <revision> [--comment] [--release]` | Copy an older revision into a new one (e.g. C.1 -> F.1); assemblies above follow |
| `release <project> <number> <revision> [--with-children]` | Release a revision; assemblies need released children, or `--with-children` releases the whole tree |
| `list <project> [--config latest/released/baseline:<name>/release:<number>:<rev>] [--category tool]` | List all parts with the configuration's revision (and category) |
| `releases <project>` | List the releases of top-level assemblies usable as `release:` configurations |
| `show <project> <number>` | Show part details, category, revisions, BOM, files added after release |
| `category <project> <number> [value]` | Set the old category tag (e.g. tool, rig); empty clears it |
| `move-to-build <project> <number>` | Move a part into the Build area (new `TEL-B…` item, part moved to `deleted/`) |
| `doc list\|add\|replace\|delete\|path <project> <category> … [--note]` | Project documents: `add <files…>`, `replace <name> <file>`, `delete <name>`, `path [name]` (prints the folder); category `specification`, `technical-documents`, `analysis-reports`, `source` (or `spec`, `tech`, `analysis`, `src`) |
| `build list <project>` / `build new <project> <name> <files…> [--kind --description]` | Build items (the area is created with the first item) |
| `build import <project> <file.step> [--no-merge] [--no-split] [--subassembly <name>]` | STEP import into the Build area |
| `build add <project> <number> <files…>` / `build remove <project> <number> <file>` | Add or replace files of a Build item / remove one |
| `build delete <project> <number> [--with-contents]` / `build previews <project> <number>` | Delete a Build item (to `build/deleted/`; with its contained items) / make its previews again |
| `addendum <project> <number> <revision> <files…> [--note]` | Add files to a released revision, marked "added after release" |
| `mfg-new <project> <number> <engineering rev> [--comment]` | Start manufacturing data (M1.1) on a released engineering revision |
| `mfg-add <project> <number> <files…>` / `mfg-remove <project> <number> <file>` | Files of the in-work manufacturing revision |
| `mfg-order <project> <number> --supplier --order-number [--standard --qty --url --note] [--remove N]` | Add (or remove) an order item |
| `mfg-revise <project> <number> [--engineering B.1] [--comment]` | Next manufacturing revision (M2.1) after a manufacturing release |
| `mfg-show <project> <number>` | Manufacturing revisions, files, order items |
| `mfg-release <project> <number> [revision]` | Release manufacturing data (manifest, signature, PDF form; warnings for assembly parts) |
| `mfg-verify <project> <number> <revision>` / `mfg-release-form …` / `mfg-addendum …` | Verify, rewrite the record, add files after a manufacturing release |
| `mfg-checkout <project> <number> <folder> [--open]` | PrusaSlicer work folder: copy the 3MF out, lock, optionally start PrusaSlicer |
| `mfg-checkin <project> <folder>` | Store new/changed 3MF/GCODE/BGCODE/STL as the next manufacturing iteration |
| `checkout <project> <number> <workspace> --config` | Check out a part tree |
| `add-to-workspace <project> <number> <workspace>` | Add to workspace without locking |
| `remove-from-workspace <project> <number> <workspace> --discard` | Remove from workspace |
| `delete <project> <number> --workspace --discard [--with-contents]` | Delete a part; `--with-contents` also deletes the parts an assembly contains (parts used elsewhere or in a baseline stay) |
| `new-assembly <project> <name> <workspace> --part N:qty` | Create assembly from parts |
| `import-step <project> <file.step> [--no-merge] [--no-split] [--dry-run] [--subassembly <name>]` | Import a STEP assembly, or only one sub-assembly of it (structure printed first); multi-body parts become a sub-assembly with one part per body unless `--no-split` |
| `use-from <project> <source project> <number> [--revision B]` | Copy a released tree of another project in and use it |
| `use-release <project> <number> <revision>` | Use another release of an external part; assemblies follow |
| `external-releases <project> <number>` | Releases of an external part, which one is in use |
| `sync <project>` | Release states of external parts follow their projects; lists newer releases |
| `where-used <project> <number> [--also <project>…]` | Where-used at all levels, across known projects |
| `open <project> <number> --config --print` | Open in SolidCraft |
| `checkin <project> <workspace>` | Check in all changes, then empty the workspace (prints removed parts, untracked leftovers and notes) |
| `wipe-workspace <project> <workspace> [--yes]` | List what would be deleted; with `--yes` empty the workspace (changes not checked in are lost) |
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

- **3D viewer**: CPU-only, no GPU. Multi-million-triangle assemblies take about 1.5 s per full-quality frame in a debug build (a release build is much faster); the thinned preview keeps dragging usable.
- **Read-only views**: Cached in `~/.cache/rust-edm/views/` and never cleaned up automatically.
- **Parent updates**: start from the *latest* revision of each assembly; a part used only by an older assembly revision triggers nothing. A checked-out assembly is skipped.
- **Multi-user**: Not supported. Single lock file per part. Engineering and manufacturing are separated by workflow only, not by permissions.
- **Manufacturing**: order numbers are data only (no supplier APIs); no automatic slicing via the PrusaSlicer CLI; one PrusaSlicer work folder per part at a time; parts from other projects have no manufacturing data here.
- **Build area**: no versions, no manufacturing data, not usable in Design BOMs, baselines or release configurations; models are edited in place (use Regenerate previews after saving in SolidCraft). Move to Build refuses assemblies that use project parts.
- **Project documents**: no versions or release; only the replaced copies in `.replaced/` and the log in `docs.toml`.
- **External parts**: one release in use per part per project (two assemblies here can't use different releases of the same external part). Only released revisions can be used; changing them means changing the source project and switching release.
- **Standard parts**: No separate library for bolts, nuts, etc. They are versioned like any other part.
- **Git integration**: Optional and not implemented. The project folder could be a git repo with git-lfs, but the tool doesn't manage it.
- **Delete from assembly**: To remove a part from an assembly, delete it inside the assembly in SolidCraft and check in. The part itself cannot be deleted from the project while any assembly revision lists it.
- **STEP import**: Only NAUO/CDSR assemblies (AP203/214/242 style); `MAPPED_ITEM`-only assemblies and mirrored placements are not handled. Each part is re-imported by SolidCraft, which may leave faces out (the example's M4 nut becomes an open body). Imported parts get one `.sc` with the STEP blob inside plus the extracted original geometry as `model.step` (parts imported before this have none).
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

# The GUI binary runs the CLI too (used by the AppImage)
cargo run --bin rust-edm -- edm list /path/to/project

# One AppImage with GUI + CLI (needs cargo-appimage and appimagetool)
cargo appimage                      # target/appimage/rust-edm.AppImage; `rust-edm.AppImage edm …` or a link named edm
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
1. Add a variant to the `Command` enum in `src/cli.rs`.
2. Add a match arm in `run()`.

### Add a new data field
1. Add the field to the appropriate type in `src/core/model.rs`.
2. Add `#[serde(default)]` if it may be absent in older files.
3. Update any code that creates or reads that type.
