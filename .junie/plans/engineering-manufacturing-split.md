---
sessionId: session-261120-112124-ytus
---

# Requirements

### Overview & Goals
All four requests can be done with no new crates. Two are small GUI or data changes. The other two change how revisions and workspaces behave, and each has an obstacle that is handled below.

| Request | Size | Obstacle |
|---|---|---|
| Open folder button for project documents | Small | none |
| "Source" document folder for original `.3fz`/`.step` files | Small | none; the existing replace history keeps older source files too |
| Delete subassemblies before the first release | Medium | Baselines freeze revisions, and existing projects already have A.1/A.2 folders that block deleting |
| Wipe workspace before check-out, clean up after check-in | Medium | SolidCraft may still have the files open; untracked `.sc` files would otherwise be registered as new parts |

### Scope
**In scope**
- An **Open folder** button in the Project documents panel, both per category and per file.
- A new document category **Source** in `docs/source/`.
- Before a part's first release, check-in **overwrites** the latest in-work revision (A.1 stays A.1). After the first release, iterations work as today (B.1, B.2, …) (user choice).
- Replaced pre-release iterations in existing projects no longer block deleting a part.
- A **Wipe workspace** ribbon button that lists changes and asks before discarding them (user choice).
- Every successful check-in **always** empties the workspace of the checked-in parts (user choice).
- CLI equivalents and a `VIBE.md` update.

**Out of scope**
- Moving or deleting old A.2/A.3 folders automatically in existing projects; they stay on disk as history.
- Changing release, revise, Manufacturing or Build behaviour.

### User Stories
- As a user, I want to open a document's folder, so that I can handle files that have no linked app.
- As an engineer, I want to keep the original `.3fz`/`.step` sources, so that I can import them again once the import filters improve.
- As an engineer, I want to delete a subassembly that I removed from an unreleased assembly, so that drafts don't leave dead parts behind.
- As a user, I want to wipe the workspace before checking out, so that old files don't get mixed up with the new parts.
- As a user, I want the workspace to be empty after check-in, so that it can't hold outdated copies.

### Functional Requirements
- **Open folder (documents)**
  - Each category header in the Project documents panel has an **Open folder** button, which creates `docs/<category>/` if it is missing.
  - Each document row has an **Open folder** button next to **Open**.
  - CLI: `edm doc path <project> <category> [name]` prints the folder.
- **Source category**
  - `DocCategory::Source`, folder `docs/source/`, title "Source", shown as the fourth entry in the Project panel.
  - Add, replace (older copy kept in `.replaced/`), delete and log work as for the other categories.
  - STEP files show their AP label (reusing `step_schema`). Any file type is accepted, e.g. `.3fz`, `.step`, `.stp`, `.f3d`.
- **Overwrite before the first release**
  - A part is **pre-release** when none of its revisions is Released or Obsolete.
  - Check-in, the automatic parent update (`update_parents`) and roll back of a pre-release part rewrite its latest in-work revision in place, with the same id. Files that are no longer part of it are removed.
  - The history log keeps a `CheckedIn`/`Updated` event that says "overwrote A.1".
  - After the first release, revise gives B.1, and check-ins give B.2, B.3 as today.
  - **Baseline guard:** if a saved baseline names the latest in-work revision, it is not overwritten. The next iteration is made as today, with a note in the check-in report.
- **Deleting after removal**
  - `where_used` ignores replaced in-work iterations of pre-release assemblies, i.e. older ones such as A.1 when A.2 exists. Your current assembly with A.1 and A.2 therefore no longer blocks deleting the subassembly.
  - Rolling back to such an iteration is refused when it uses a part that has been deleted.
- **Clean-up after check-in (always)**
  - After a fully successful check-in, every checked-in or unchanged project part is unlocked. Its tracked workspace files and the generated `<stem>_model.3mf`/`<stem>_iso.png` are deleted, and its entry is removed from `.edm/workspace.toml`. The manifest and its configuration stay.
  - If the check-in fails, nothing is cleaned up.
  - Files that rust-edm doesn't track and that check-in didn't register are left in place and listed in the report.
- **Wipe workspace**
  - A **Wipe workspace** button on the Design ribbon's Workspace group, next to Check out, and `edm wipe-workspace <project> <folder> [--yes]`.
  - It first shows a preview listing changed tracked files, new `.sc` files and other untracked files. After you confirm, it deletes them and all tracked files, unlocks the workspace's parts and empties the manifest entries.
  - It refuses folders that are not rust-edm workspaces of this project, and never deletes `.edm/` or anything outside the folder (no following symlinks).

### Non-Functional Requirements
- Backward compatible: no new stored fields. Existing A.2/A.3 folders stay valid and readable.
- Released revisions, manifests and `verify` are unaffected.
- Overwriting is safe if it fails part-way: files are written to a staging folder (`A.1.new`) first and then swapped in.

# Technical Design

### Current Implementation
- **Documents**: `src/core/docs.rs` has `documents`, `add_documents`, `replace_document`, `delete_document`, `category_dir` and `events`. Categories come from `DocCategory` in `model.rs`, with `ALL`, `folder()`, `title()` and `FromStr`. The GUI's Project panel in `app.rs` loops over `DocCategory::ALL` and has an Open button per row. The workspace already has an "Open folder" action that can be reused.
- **Iterations** (`src/core/project.rs`):
  - `store_iteration` always creates `<major>.<n+1>` and copies the files over. It is used by `checkin_files` and `update_parents`.
  - `roll_back`/`roll_back_target` give the next iteration while in work.
  - `add_files` already changes the latest in-work revision in place.
- **Delete blocking**: `delete_blockers` → `where_used` scans **every** revision folder of every other part, including replaced A.1 folders. `baselines_using` adds baseline blockers.
- **Workspace** (`src/core/workspace.rs`):
  - `.edm/workspace.toml` (`WorkspaceManifest` → `WorkspaceEntry{number, revision, files[sha256]}`).
  - `checkin_report` runs `register_new_models`, which turns untracked `.sc` files into new parts, then stores the changed entries. It calls `lock_workspace` and leaves every entry and its files in the folder, which is why parts pile up.
  - `remove_from_workspace` already deletes one entry's files and unlocks it.

### Key Decisions
- **Overwrite in place before the first release (user choice).** `store_iteration` and `roll_back_target` check `Project::is_pre_release(number)`. If it is true, they write into a staging folder `<id>.new`, swap it with `<id>` (old folder renamed to `<id>.old`, then removed) and keep the id. Assembly links (`../../TEL-0001/A.1/model.sc`) therefore stay valid, and parents need no relinking. `update_parents` still runs so that the parents' previews and copied bodies are refreshed (in place as well while they are pre-release).
- **Baselines win over overwriting.** If `baselines_using` names `<number> <latest id>`, the next iteration is created as before. Baselines must stay frozen.
- **Old iterations don't block deletes.** `where_used` skips revisions of pre-release parts that are not their latest. This fixes existing projects without touching their folders. `roll_back` refuses a source revision whose BOM names a part that no longer exists.
- **Clean-up reuses the remove logic.** A new private `drop_entries(project, workspace, &mut manifest, numbers, discard)` is taken out of `remove_from_workspace`. Check-in calls it for every entry after success. Wipe calls it with `discard = true` and also deletes untracked files.
- **Wipe has two phases.** `wipe_preview` only lists what would be deleted; `wipe_workspace` deletes. The GUI shows the preview in a confirmation dialog, and the CLI needs `--yes`.
- **Source is just another category.** Only the enum, `ALL`, `folder`, `title` and parsing change; storage and logging are already generic.

### Data Models / Contracts
```rust
// model.rs
pub enum DocCategory { Specification, TechnicalDocuments, AnalysisReports, Source }
// ALL has 4 entries; folder "source", title "Source", parse also "src"/"sources"

// project.rs
pub fn is_pre_release(&self, number: &str) -> Result<bool>; // no Released/Obsolete revision
/// The id the next stored state gets and whether it overwrites the latest revision.
fn next_store_target(&self, number: &str) -> Result<(String, bool /*overwrite*/)>;
fn swap_revision_dir(&self, number: &str, id: &str, staged: &Path) -> Result<()>; // <id>.new -> <id>

// workspace.rs
pub struct CheckinReport { pub revisions, pub parents,
    pub cleaned: Vec<String>,          // numbers removed from the workspace
    pub left_over: Vec<PathBuf>,       // untracked files that stayed
    pub notes: Vec<String> }           // e.g. "TEL-0003 A.1 is in baseline X; stored A.2"
pub struct WipePreview { pub changed: Vec<PathBuf>, pub untracked: Vec<PathBuf>,
    pub tracked: usize, pub parts: Vec<String> }
pub fn wipe_preview(project: &Project, workspace: &Path) -> Result<WipePreview>;
pub fn wipe_workspace(project: &Project, workspace: &Path) -> Result<WipePreview>; // what was deleted
fn drop_entries(project: &Project, workspace: &Path, manifest: &mut WorkspaceManifest,
    numbers: &[String], discard: bool) -> Result<()>;
```

### Proposed Changes
- **Documents (`model.rs`, `docs.rs`, `app.rs`, `edm.rs`)**
  - Add `Source` to `DocCategory`, together with its folder, title and parse names.
  - In the Project panel, add an Open folder icon button in each category header and in each row. It creates `category_dir` if needed and then uses the existing open-folder action.
  - Add `edm doc path`.
- **Revisions (`project.rs`)**
  - `is_pre_release` and `next_store_target`: overwrite when the part is pre-release, its latest revision is InWork, it isn't locked by another workspace, and no baseline names that revision.
  - `store_iteration` stages its files in `<id>.new` and calls `swap_revision_dir`. The `created` timestamp is kept and the comment is updated.
  - `roll_back_target`/`roll_back` follow the same target. `roll_back` checks that every BOM child still exists.
  - `where_used` skips non-latest revisions of pre-release users.
  - `update_parents` needs no change in its logic, because it calls `store_iteration`.
- **Workspace (`workspace.rs`)**
  - Move the file and lock removal out of `remove_from_workspace` into `drop_entries`.
  - At the end of `checkin_report`, after every entry has been stored or skipped as unchanged, call `drop_entries(all project entries, discard = false)`. Also delete the generated `<stem>_model.3mf` and `<stem>_iso.png`, and fill `cleaned`/`left_over`/`notes`.
  - Entries for parts from other projects are dropped as well, since they are unchanged (check-in already refuses changed ones).
  - `wipe_preview`/`wipe_workspace` walk the workspace folder without following symlinks and skip `.edm/`.
- **GUI (`app.rs`)**
  - A Wipe workspace button in the Design → Workspace group (new Tabler icon `assets/icons/wipe.svg`, "eraser"), with a confirmation dialog that lists the preview.
  - The check-in result message lists the cleaned parts and the notes.
- **CLI (`edm.rs`)**: `wipe-workspace <project> <folder> [--yes]` prints the preview without `--yes`. `checkin` prints `cleaned`, `left_over` and `notes`.
- **Docs**: `VIBE.md` covers the revision rule, clean-up, wipe, the Source category and Open folder.

### File Structure
```
src/core/model.rs      (modified: DocCategory::Source)
src/core/docs.rs       (modified: tests for Source)
src/core/project.rs    (modified: pre-release overwrite, where_used, roll_back guard)
src/core/workspace.rs  (modified: drop_entries, check-in clean-up, wipe)
src/bin/edm.rs         (modified: doc path, wipe-workspace, check-in report)
src/gui/app.rs         (modified: Open folder buttons, Wipe button + dialog)
assets/icons/wipe.svg  (new)
VIBE.md                (modified)
```

### Architecture Diagram
```mermaid
graph LR
  CI[checkin_report] --> SI[store_iteration]
  SI -->|pre-release| OW[overwrite A.1 in place]
  SI -->|released or baseline| NI[next iteration]
  CI --> DE[drop_entries]
  WP[wipe_workspace] --> DE
  DE --> UL[unlock + delete files]
  DEL[delete_part] --> WU[where_used skips old pre-release]
```

### Risks
- **History before release is lost** (accepted by your choice). The history log still records every check-in with its file hashes, but the old files are gone. Use a baseline if you want to freeze a pre-release state.
- **Existing tests expect A.2 after a check-in** (e.g. `checkin_registers_new_workspace_files_as_parts_and_assemblies`, `update_parents` tests). They are updated so that A.2 is only expected after a baseline or release.
- **SolidCraft still open on workspace files** after clean-up or wipe could save them back as untracked files. The dialogs and CLI say "close SolidCraft first", and leftovers are listed in the next preview.
- **Wipe deleting the wrong folder.** It only runs on a folder with this project's `.edm/workspace.toml` and never leaves it.
- **Overwrite failing part-way.** Staging plus rename keeps either the old or the new folder complete, and a stale `<id>.new`/`<id>.old` is removed on the next store. `revisions()` already ignores folders without a valid `rev.toml` id, which is checked by a test.
- **Parents of an overwritten child** link to the same folder, but their copied bodies are stale. `update_parents` refreshes them, and they are overwritten too while pre-release.

# Testing

### Validation Approach
Unit tests with `tempfile::tempdir()` and the existing fake SolidCraft helpers in `workspace.rs`/`project.rs` tests. Then `cargo build` with no warnings and `cargo test`, updating the tests that expect A.2. Finally, a CLI run on a temporary project: check out, check in, the folder is empty, delete a removed subassembly, and wipe with and without `--yes`.

### Key Scenarios
- `Source` parses from `source`/`Source`/`src`; adding and replacing a `.3fz` in `docs/source/` works and is logged.
- A pre-release part checked in twice stays `A.1` with the new hash; removed files are gone; history has two events.
- Release A.1, revise to B.1, check in: `B.2` is created as today.
- A baseline that contains A.1, then a check-in: `A.2` is created, with a note in the report.
- An assembly A.1 with child X: the child is removed in the workspace and checked in. The assembly stays A.1 without X, and `delete_part(X)` succeeds.
- Legacy layout: an assembly with A.1 (uses X) and A.2 (doesn't). `delete_part(X)` succeeds, and a later roll back to A.1 is refused because X was deleted.
- After check-in, the workspace has no tracked files or `_model.3mf`/`_iso.png`, the locks are gone, and the manifest has no entries. Untracked `notes.txt` stays and is listed.
- Wipe preview lists a changed `.sc` and an untracked `.sc`; wipe deletes them and unlocks the parts.

### Edge Cases
- A failed check-in (e.g. a missing tracked file) leaves the workspace and locks unchanged.
- Wipe refuses a folder without a manifest or one from another project, and doesn't follow a symlink that points outside.
- A stale `A.1.new` folder doesn't appear as a revision and is cleaned up by the next store.
- `update_parents` on a pre-release parent overwrites it; on a released parent it makes the next iteration as before.
- Released revisions and `verify` are unchanged (the existing release tests pass).

# Delivery Steps

### ✓ Step 1: Source document category and Open folder buttons
The Project panel has a fourth category "Source", and every category and document has an Open folder button.
- `model.rs`: add `DocCategory::Source` (folder `source`, title "Source", parse aliases) and extend `ALL`.
- `app.rs`: add an Open folder button in each category header and each document row; the category folder is created on demand.
- `edm.rs`: add `doc path <project> <category> [name]`.
- Tests: extend the `docs.rs` tests for Source parsing and add/replace.

### ✓ Step 2: Overwrite revisions in place until the first release
Before a part's first release, check-in, parent update and roll back keep its in-work id (A.1). Baselines still force a new iteration.
- `project.rs`:
  - Add `is_pre_release`, `next_store_target` and `swap_revision_dir` (staged `<id>.new`, stale folder clean-up).
  - `store_iteration` and `roll_back`/`roll_back_target` use the target.
  - Notes for a baseline-forced iteration are returned to `CheckinReport.notes`.
- Update the existing tests that expect A.2. New tests: overwrite, after release (B.2), baseline guard, update of parents.

### ✓ Step 3: Let removed subassemblies be deleted
A subassembly that is no longer used by the latest pre-release revision of its assembly can be deleted, including in existing projects with A.1/A.2.
- `where_used`: skip non-latest revisions of pre-release parts.
- `roll_back`: refuse a source revision whose BOM names a part that is missing.
- Tests: the new flow and the legacy A.1/A.2 layout, plus the roll back refusal.

### ✓ Step 4: Clean up the workspace after every successful check-in
After check-in, the checked-in parts are unlocked and their files and manifest entries are gone. Untracked leftovers are reported.
- `workspace.rs`:
  - Take `drop_entries` out of `remove_from_workspace`.
  - Call it at the end of `checkin_report`, deleting the tracked files and generated previews.
  - Extend `CheckinReport` with `cleaned`, `left_over` and `notes`.
- `edm.rs` and `app.rs`: show the cleaned parts, leftovers and notes after check-in.
- Tests: an empty workspace after check-in, a failed check-in leaving everything unchanged, update of the existing check-in tests.

### ✓ Step 5: Wipe workspace button and command
The Design ribbon has a Wipe workspace button that previews and, after confirmation, empties the workspace.
- `workspace.rs`: `WipePreview`, `wipe_preview` and `wipe_workspace` (with project/manifest checks, no symlink following, `.edm/` kept).
- `app.rs`: a ribbon button in the Workspace group (new `assets/icons/wipe.svg`), a confirmation dialog listing changed and untracked files, and a hint to close SolidCraft first.
- `edm.rs`: `wipe-workspace <project> <folder> [--yes]`.
- Update `VIBE.md` (revision rule, clean-up, wipe, Source, Open folder).
- Tests: preview content, wipe result, refusals.