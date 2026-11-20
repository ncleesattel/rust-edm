---
sessionId: session-261120-112124-ytus
---

# Requirements

### Overview & Goals
All four ideas (items 6, 6a, 6b, 6c and 8 in `ideas.txt`) are **feasible** within the current files-and-TOML design, with no database and no new heavy dependencies:

| Idea | Feasibility | Notes |
|---|---|---|
| 1 Manufacturing section | High | New per-part `mfg/` folder with its own revisions, files and order items |
| 1a PrusaSlicer round trip | High | Same pattern as the SolidCraft workspace: copy out, launch detached, hash-based check-in. PrusaSlicer has no API, so the user saves the 3MF/GCODE into the work folder |
| 1b Manufacturing release | High | Reuses `release_one` and the release-record writer; it requires a Released engineering revision |
| 1c Tools & rigs | Trivial | `category` tag on `Part` plus a list filter |
| 2 Files added after release | High | Separate `addenda/` folder, so signed release folders stay unchanged |

### Scope
**In scope**
- Manufacturing revisions per part, each pinned to one released Engineering revision.
- Manufacturing files: STL, GCODE/BGCODE, 3MF, STEP and any other file type.
- Order items: standard designation, supplier, order number, quantity, URL, note.
- Manufacturing release with a manifest, an optional GPG signature and a PDF form, plus verify.
- PrusaSlicer work folder: check out, open, check in.
- A `category` tag (e.g. `tool`, `rig`) with filtering.
- Engineering addenda: files added to a released revision, marked "added after release" with date, user and note.
- CLI commands, GUI tab and ribbon, and updates to `VIBE.md`.

**Out of scope**
- Multi-user roles or permissions. Engineering and Manufacturing are separated by workflow, not by access control.
- Supplier APIs (Reichelt, Febrotec): order numbers are stored as data only.
- Automatic slicing via the PrusaSlicer CLI.
- Manufacturing data for parts from another project.

### User Stories
- As a manufacturing engineer, I want to attach STL/GCODE/STEP files and supplier order numbers to a released part, so that it can be produced or bought.
- As a manufacturing engineer, I want to open the engineering 3MF in PrusaSlicer and store the edited 3MF and GCODE back, so that the print setup is versioned.
- As a manufacturing engineer, I want to release manufacturing data based on an engineering release, so that production uses a frozen, traceable set.
- As a user, I want to tag parts as tools or rigs, so that I can find them separately.
- As an engineer, I want to add a report to a released revision without revising it, and it must be visibly marked as added after release.

### Functional Requirements
- **Manufacturing revisions**
  - A Manufacturing revision can only be created from a **Released** Engineering revision.
  - Ids are `M1.1`, `M1.2`, … with iterations while InWork. Revising gives `M2.1`. Each revision records its `engineering` revision (e.g. `B.1`).
  - A new Manufacturing revision can be based on a newer Engineering release; files from the previous Manufacturing revision are copied over.
- **Manufacturing release**
  - Released only if its Engineering revision is still Released (not Obsolete).
  - Files become read-only and a `mfg-release-manifest.toml`, `.asc` signature and `mfg-release-form.pdf` are written.
  - For assemblies, children without released Manufacturing data are listed as a warning, but the release is not blocked.
- **PrusaSlicer work folder**
  - Check-out copies the latest Manufacturing 3MF, or else the Engineering `model.3mf`, into a work folder and launches PrusaSlicer. The path is configured, with `prusa-slicer` as the default.
  - Check-in stores new or changed `.3mf`/`.gcode`/`.bgcode`/`.stl` files as the next Manufacturing iteration. Unchanged files are skipped.
  - A Manufacturing lock prevents two check-outs at the same time.
- **Category**: free text with suggestions `tool` and `rig`. It is shown in the list, can be filtered, and can be set at creation or later.
- **Addenda**
  - Files can be added to Released or Obsolete Engineering revisions.
  - Each addendum stores name, SHA-256, time, user and note.
  - The Files tab shows them with an "added after release" marker.
  - `verify` reports addenda as information, not as release errors.
  - Addenda are also allowed on released Manufacturing revisions.

### Non-Functional Requirements
- Backward compatible: all new fields use `#[serde(default)]`, and old projects open unchanged.
- Existing signed release manifests and their `verify` results stay valid.

# Technical Design

### Current Implementation
- `src/core/model.rs`: `Part`, `Revision`, `RevisionFile`, `RevisionState`, `ProjectConfig`.
- `src/core/project.rs`:
  - Revisions live in `parts/<N>/<rev>/rev.toml`.
  - `add_files` refuses non-InWork revisions.
  - `release_tree` → `release_one` sets Released and makes the files and folder read-only (`set_writable`), then calls `release::write_release_record`.
  - `log_event` writes `history.toml`.
- `src/core/release.rs`: manifest + gpg + PDF (`pdf.rs`). `verify_release` flags any extra file in the folder.
- `src/core/solidcraft.rs`: `spawn_detached` launches the desktop app.
- `src/core/workspace.rs`: manifest + SHA-256 change detection + lock files. This is the model for the PrusaSlicer work folder.
- GUI (`src/gui/app.rs`, `ribbon.rs`): `Action` enum, ribbon tabs, detail tabs.
- CLI: `src/bin/edm.rs` with a clap `Command` enum.

### Key Decisions
- **Manufacturing revisions per part (user choice)** live in `parts/<N>/mfg/<id>/mfg.toml`. They stay separate from the immutable, signed Engineering folders but stay with the part (delete and deleted/ moves still work).
- **The PrusaSlicer flow uses a work folder (user choice)**, mirroring `workspace.rs`: a manifest, hashes and a lock (`parts/<N>/mfg-lock.toml`).
- **Tools and rigs are a `category` tag (user choice).** There is no new `PartKind`, so BOM and release logic do not change.
- **Addenda live in a sidecar folder** `parts/<N>/addenda/<rev>/` with `addenda.toml`. Released folders stay byte-identical, so manifests and signatures stay valid.
- **The Manufacturing release reuses the record code.** `release.rs` is generalised to take a directory, a file list and a title, rather than duplicating it.
- **Assembly Manufacturing release is non-blocking for children** (warning only), because bought parts may never need print files.

### Data Models / Contracts
```rust
// model.rs
pub struct ProjectConfig { /* … */ #[serde(default)] pub prusaslicer: String }
pub struct Part { /* … */ #[serde(default, skip_serializing_if="String::is_empty")] pub category: String }

pub struct MfgRevision {
    pub id: String,            // "M1.1"
    pub engineering: String,   // "B.1" (must be Released at creation/release)
    pub state: RevisionState,
    pub created: String,
    #[serde(default)] pub comment: String,
    #[serde(default)] pub files: Vec<RevisionFile>,
    #[serde(default)] pub order_items: Vec<OrderItem>,
}
pub struct OrderItem { pub supplier: String, pub order_number: String,
    #[serde(default)] pub standard: String, #[serde(default)] pub qty: u32,
    #[serde(default)] pub url: String, #[serde(default)] pub note: String }

pub struct Addendum { pub name: String, pub sha256: String, pub added: String,
    pub user: String, #[serde(default)] pub note: String }
```
```rust
// core/manufacturing.rs (impl on Project or free fns)
fn mfg_revisions(&self, n) -> Result<Vec<MfgRevision>>;
fn create_mfg(&self, n, engineering: &str, comment) -> Result<MfgRevision>; // M1.1 or next major
fn add_mfg_files(&self, n, sources: &[PathBuf]) -> Result<MfgRevision>;     // latest InWork
fn set_order_items(&self, n, items: Vec<OrderItem>) -> Result<MfgRevision>;
fn release_mfg(&self, n, id) -> Result<MfgReleaseOutcome>;                  // + warnings for children
fn revise_mfg(&self, n, engineering: Option<&str>, comment) -> Result<MfgRevision>;
// core/slicer.rs
fn mfg_checkout(project, n, work: &Path) -> Result<PathBuf>; // copies 3MF, writes .edm/mfg-workspace.toml, lock
fn open_in_prusaslicer(project, file: &Path) -> Result<()>;  // spawn_detached
fn mfg_checkin(project, work: &Path) -> Result<Vec<(String, MfgRevision)>>;
// core/addenda.rs
fn add_addenda(project, n, rev, sources, note) -> Result<Vec<Addendum>>;
fn addenda(project, n, rev) -> Result<Vec<Addendum>>;
```
New `HistoryAction` variants: `MfgCreated`, `MfgFilesAdded`, `MfgCheckedIn`, `MfgReleased`, `MfgRevised`, `AddendumAdded`.

### File Structure
```
src/core/model.rs          (modified: new fields + types)
src/core/history.rs        (modified: new actions)
src/core/project.rs        (modified: revisions() ignores mfg/ & addenda/, delete covers them, category setter)
src/core/release.rs        (modified: generic record writer, mfg verify, addenda info in VerifyReport)
src/core/manufacturing.rs  (new)
src/core/slicer.rs         (new: PrusaSlicer work folder)
src/core/addenda.rs        (new)
src/core/mod.rs            (modified: modules)
src/bin/edm.rs             (modified: mfg-*, addendum, category commands)
src/gui/app.rs, ribbon.rs  (modified: Manufacturing ribbon tab + detail tab, addenda marker, category filter)
assets/icons/*.svg         (new Tabler icons: manufacturing, slicer, addendum)
VIBE.md                    (modified)
```
On-disk layout:
```
parts/TEL-0001/
  A.1/ … (unchanged, signed)
  addenda/A.1/addenda.toml + test-report.pdf
  mfg/M1.1/mfg.toml + TEL-0001_print.3mf + TEL-0001.gcode
  mfg/M1.2/… (Released → mfg-release-manifest.toml(.asc), mfg-release-form.pdf)
  mfg-lock.toml
```

### Architecture Diagram
```mermaid
graph LR
  ER[Eng revision Released] -->|create_mfg| MR[mfg revision InWork]
  MR -->|mfg_checkout| WF[mfg work folder]
  WF -->|spawn| PS[PrusaSlicer]
  PS -->|save 3MF GCODE| WF
  WF -->|mfg_checkin| MR
  MR -->|release_mfg| REL[mfg Released + record]
  ER -->|add_addenda| AD[addenda folder]
  AD --> VR[verify info]
```

### Risks
- **`revisions()` scanning:** if it reads every subfolder of `parts/<N>/`, the new `mfg/` and `addenda/` folders would look like revisions. Fix: skip folders whose names are not revision ids, and add a test.
- **PrusaSlicer save location:** it may save GCODE elsewhere. The check-in reports a hint when no new GCODE is found, and the work folder path is shown and opened in the file manager.
- **PrusaSlicer binary name:** it differs by install (`prusa-slicer`, `PrusaSlicer`, flatpak `com.prusa3d.PrusaSlicer`). It is configurable in Settings, with detection like `solidcraft::detect`.
- **Engineering becomes Obsolete after a Manufacturing release:** the Manufacturing tab shows a warning and blocks new Manufacturing releases on it.

# Testing

### Validation Approach
Unit tests with `tempfile::tempdir()` and fake `.sc` zips, following the existing tests in `project.rs` and `release.rs`. PrusaSlicer is replaced by a fake program via `ProjectConfig::prusaslicer` / env, like `EDM_GPG`. Run `cargo build` and `cargo test`, and check the CLI by hand on a temp project.

### Key Scenarios
- Creating a Manufacturing revision on an InWork Engineering revision is refused; on a Released one it gives `M1.1` with `engineering = "A.1"`.
- Adding STL/STEP files and order items to `M1.1`, then releasing, makes the files read-only and writes a manifest that `verify` accepts.
- After a Manufacturing release, adding files gives an error; `revise_mfg` with a newer engineering `B.1` gives `M2.1` with the copied files.
- PrusaSlicer check-out copies `model.3mf` and creates the lock. Dropping a `.gcode` and editing the 3MF, then checking in, gives `M1.2` with both files. A second check-in with no changes stores nothing.
- An addendum on released `A.1` is stored in `addenda/A.1/`. `verify_release` stays OK and lists the addendum as info.
- Setting `category = "tool"` round-trips through TOML; `list --category tool` filters.

### Edge Cases
- Old projects without the new fields load fine.
- `revisions()` ignores the `mfg/` and `addenda/` folders.
- Deleting a part moves its Manufacturing and addenda data to `deleted/` as well.
- External parts: Manufacturing and addenda operations are refused (`ensure_own`).
- A Manufacturing release is refused when the Engineering revision is Obsolete.

# Delivery Steps

### ✓ Step 1: Engineering addenda for released revisions
Files can be added to a released revision without revising it, and they are visibly marked as added after release.
- Add `Addendum` to `model.rs` and `AddendumAdded` to `history.rs`.
- New `src/core/addenda.rs`: `add_addenda` and `addenda`, stored in `parts/<N>/addenda/<rev>/addenda.toml` with SHA-256, time, user and note.
- Make `Project::revisions()` skip non-revision folders (`mfg`, `addenda`); include them in delete.
- Extend `release::verify_release`/`VerifyReport` to list addenda as information.
- CLI: `edm addendum <project> <number> <rev> <files…> --note`; `show` lists addenda.
- GUI Files tab: an "Added after release" section with marker, date, user, note and an Open button; an Add addendum action for released revisions.
- Tests: store, verify still OK, revisions scan unaffected.

### ✓ Step 2: Category tag for tools and rigs
Parts can be tagged as `tool`, `rig`, etc. and filtered by tag.
- Add `Part::category` (serde default, skipped when empty).
- Add a `Project::set_category` setter; `create_part` accepts the category.
- CLI: `--category` on `new`, a `category <project> <number> <value>` command, and `list --category`.
- GUI: category field in the New part dialog and Info tab, a category column, and a filter combo above the part list.
- Tests: TOML round-trip and filter.

### ✓ Step 3: Manufacturing revisions core with files and order items
Each part can hold Manufacturing revisions pinned to a released Engineering revision.
- Add `MfgRevision` and `OrderItem` to `model.rs`, plus Manufacturing history actions.
- New `src/core/manufacturing.rs`:
  - `mfg_revisions`
  - `create_mfg` (requires Released engineering)
  - `add_mfg_files`
  - `set_order_items`
  - `revise_mfg` (next major, optional new engineering base, copies files)
- Storage in `parts/<N>/mfg/<id>/mfg.toml`, using `write_toml`/`hash_file`/`safe_name`; `ensure_own` for external parts.
- CLI: `mfg-new`, `mfg-add`, `mfg-order` (add/remove item), `mfg-revise`, `mfg-show`.
- Tests: creation rules, iterations, copied files, order items persisted.

### ✓ Step 4: Manufacturing release process and records
Manufacturing revisions can be released with a signed manifest and PDF form, and verified.
- `release_mfg`: requires an InWork revision, no Manufacturing lock, and a still-Released engineering revision; sets the files and folder read-only and logs `MfgReleased`.
- For assemblies, return warnings listing children without released Manufacturing data (non-blocking).
- Generalise `release.rs` so the manifest, gpg and PDF writer takes a directory, file list and title. Write `mfg-release-manifest.toml(.asc)` and `mfg-release-form.pdf` with order items and the engineering reference.
- Add `verify_mfg_release`.
- CLI: `mfg-release`, `mfg-verify`.
- Tests: release rules, read-only files, verify OK, tamper detected, existing engineering release tests still pass.

### ✓ Step 5: PrusaSlicer work folder round trip
Users can open the part's 3MF in PrusaSlicer from a work folder and check the edited 3MF/GCODE back in.
- Add `ProjectConfig::prusaslicer` with detection, like the `solidcraft_app` detection.
- New `src/core/slicer.rs`:
  - `mfg_checkout` copies the latest Manufacturing 3MF, or the Engineering `model.3mf`, as `<stem>_print.3mf`, writes `.edm/mfg-workspace.toml` with hashes and creates `mfg-lock.toml` (creating `M1.1` when no InWork revision exists).
  - `open_in_prusaslicer` uses `spawn_detached`.
  - `mfg_checkin` stores new or changed `.3mf/.gcode/.bgcode/.stl` files as the next iteration, releases the lock, and hints when no GCODE was found.
- CLI: `mfg-checkout <project> <number> <folder> [--open]`, `mfg-checkin <project> <folder>`.
- Tests with a fake slicer program: checkout, check-in of changes, no-op check-in, lock conflict.

### ✓ Step 6: GUI Manufacturing tab, ribbon and documentation
The GUI exposes all Manufacturing features, and `VIBE.md` describes them.
- New ribbon tab "Manufacturing" in `ribbon.rs`/`app.rs`:
  - New mfg revision
  - Add files
  - Order items
  - Open in PrusaSlicer
  - Check in
  - Release
  - Revise
  - Verify
  - Mfg release form
- New `Action` variants handled in `handle_action`, plus new Tabler icons in `assets/icons/`.
- New detail tab "Manufacturing": revisions with state and engineering base, files, an editable order item table, and warnings (engineering obsolete, children without Manufacturing release).
- PrusaSlicer path in the Settings dialog.
- Update `VIBE.md` (data model, disk layout, workflows, CLI table) and mark the items in `ideas.txt` as done.