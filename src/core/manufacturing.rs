//! Manufacturing & procurement data of a part, kept apart from engineering.
//!
//! Once engineering has released a revision, manufacturing can add what production needs: STL,
//! GCODE or 3MF files for printing, STEP files for CNC shops, and order items (standard parts
//! and supplier order numbers). They live in their own revisions beside the engineering ones:
//!
//! ```text
//! parts/TEL-0001/mfg/M1.1/mfg.toml + TEL-0001_print.3mf + TEL-0001.gcode
//! parts/TEL-0001/mfg/M2.1/…
//! parts/TEL-0001/mfg-lock.toml        (while a slicer work folder has it checked out)
//! ```
//!
//! Ids are `M<major>.<iteration>`: iterations while in work (`M1.1`, `M1.2`), a new major after
//! a release (`M2.1`). Every revision names the released engineering revision it is based on.
//! The signed engineering folders are never touched.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};

use super::history::HistoryAction;
use super::model::{MfgRevision, OrderItem, RevisionFile, RevisionState};
use super::project::{Project, now, read_toml, safe_name, set_writable, write_toml};

pub const MFG_DIR: &str = "mfg";
pub const MFG_FILE: &str = "mfg.toml";
pub const MFG_LOCK_FILE: &str = "mfg-lock.toml";
pub const MFG_MANIFEST_FILE: &str = "mfg-release-manifest.toml";
pub const MFG_SIGNATURE_FILE: &str = "mfg-release-manifest.toml.asc";
pub const MFG_FORM_FILE: &str = "mfg-release-form.pdf";

/// Names manufacturing files cannot have: the metadata and the release record.
const RESERVED: &[&str] = &[MFG_FILE, MFG_MANIFEST_FILE, MFG_SIGNATURE_FILE, MFG_FORM_FILE];

pub fn mfg_root(project: &Project, number: &str) -> PathBuf {
    project.part_dir(number).join(MFG_DIR)
}

pub fn mfg_revision_dir(project: &Project, number: &str, id: &str) -> PathBuf {
    mfg_root(project, number).join(id)
}

/// `M3.2` → `(3, 2)`.
pub fn parse_mfg_id(id: &str) -> Option<(u32, u32)> {
    let (major, iteration) = id.strip_prefix('M')?.split_once('.')?;
    Some((major.parse().ok()?, iteration.parse().ok()?))
}

/// The manufacturing revisions of a part, oldest first (empty when there are none).
pub fn mfg_revisions(project: &Project, number: &str) -> Result<Vec<MfgRevision>> {
    project.part(number)?;
    let root = mfg_root(project, number);
    let mut revisions = Vec::new();
    if !root.is_dir() {
        return Ok(revisions);
    }
    for entry in fs::read_dir(&root)? {
        let path = entry?.path().join(MFG_FILE);
        if path.is_file() {
            let revision: MfgRevision = read_toml(&path)?;
            if parse_mfg_id(&revision.id).is_some() {
                revisions.push(revision);
            }
        }
    }
    revisions.sort_by_key(|revision| parse_mfg_id(&revision.id));
    Ok(revisions)
}

pub fn mfg_revision(project: &Project, number: &str, id: &str) -> Result<MfgRevision> {
    ensure!(parse_mfg_id(id).is_some(), "invalid manufacturing revision id {id}");
    project.part(number)?;
    read_toml(&mfg_revision_dir(project, number, id).join(MFG_FILE))
        .with_context(|| format!("{number} has no manufacturing revision {id}"))
}

pub fn latest_mfg(project: &Project, number: &str) -> Result<Option<MfgRevision>> {
    Ok(mfg_revisions(project, number)?.pop())
}

/// The work folder that has the manufacturing data checked out (see `core::slicer`), if any.
pub fn mfg_lock_owner(project: &Project, number: &str) -> Option<PathBuf> {
    #[derive(serde::Deserialize)]
    struct Lock {
        workspace: String,
    }
    let path = project.part_dir(number).join(MFG_LOCK_FILE);
    read_toml::<Lock>(&path).ok().map(|lock| PathBuf::from(lock.workspace))
}

pub(crate) fn ensure_not_mfg_locked(project: &Project, number: &str) -> Result<()> {
    if let Some(folder) = mfg_lock_owner(project, number) {
        bail!(
            "the manufacturing data of {number} is checked out to {}; check it in first",
            folder.display()
        );
    }
    Ok(())
}

fn ensure_engineering_released(project: &Project, number: &str, engineering: &str) -> Result<()> {
    let revision = project.revision(number, engineering)?;
    ensure!(
        revision.state == RevisionState::Released,
        "{number} {engineering} is {:?}; manufacturing data can only be based on a released engineering revision",
        revision.state
    );
    Ok(())
}

/// The latest manufacturing revision, which must be in work.
fn latest_in_work(project: &Project, number: &str) -> Result<MfgRevision> {
    project.ensure_own(number)?;
    ensure_not_mfg_locked(project, number)?;
    let revision = latest_mfg(project, number)?.with_context(|| {
        format!("{number} has no manufacturing revision; create one from a released engineering revision first")
    })?;
    ensure!(
        revision.state == RevisionState::InWork,
        "{number} {} is released; revise the manufacturing data first",
        revision.id
    );
    Ok(revision)
}

fn write_revision(project: &Project, number: &str, revision: &MfgRevision) -> Result<()> {
    let directory = mfg_revision_dir(project, number, &revision.id);
    fs::create_dir_all(&directory)?;
    write_toml(&directory.join(MFG_FILE), revision)
}

fn checksums(revision: &MfgRevision) -> Vec<RevisionFile> {
    revision.files.clone()
}

/// Creates the first manufacturing revision `M1.1` based on a released engineering revision.
/// When the part already has manufacturing data, the next major revision is started instead
/// (as [`revise_mfg`] does), which needs the latest one to be released.
pub fn create_mfg(
    project: &Project,
    number: &str,
    engineering: &str,
    comment: &str,
) -> Result<MfgRevision> {
    project.ensure_not_build()?;
    project.ensure_own(number)?;
    ensure_not_mfg_locked(project, number)?;
    ensure_engineering_released(project, number, engineering)?;
    if latest_mfg(project, number)?.is_some() {
        return revise_mfg(project, number, Some(engineering), comment);
    }
    let revision = MfgRevision {
        id: "M1.1".to_owned(),
        engineering: engineering.to_owned(),
        state: RevisionState::InWork,
        created: now(),
        comment: if comment.trim().is_empty() {
            format!("Manufacturing data for {engineering}")
        } else {
            comment.trim().to_owned()
        },
        files: Vec::new(),
        order_items: Vec::new(),
    };
    write_revision(project, number, &revision)?;
    project.log_event(
        number,
        HistoryAction::MfgCreated,
        &revision.id,
        "",
        &format!("based on {engineering}: {}", revision.comment),
        &[],
    );
    Ok(revision)
}

/// Checks file names and copies `sources` into `directory` (writable), returning name → file.
fn copy_files(sources: &[PathBuf], directory: &Path) -> Result<Vec<RevisionFile>> {
    let mut names = BTreeMap::new();
    for source in sources {
        ensure!(source.is_file(), "source file does not exist: {}", source.display());
        let name = source
            .file_name()
            .and_then(|name| name.to_str())
            .context("source file name is not UTF-8")?;
        ensure!(
            safe_name(name) && !RESERVED.contains(&name),
            "invalid manufacturing file name: {name}"
        );
        ensure!(names.insert(name.to_owned(), source).is_none(), "{name} is given twice");
    }
    let mut files = Vec::new();
    for (name, source) in names {
        let target = directory.join(&name);
        if target.exists() {
            set_writable(&target, true)?;
        }
        fs::copy(source, &target).with_context(|| format!("copying {}", source.display()))?;
        set_writable(&target, true)?;
        files.push(RevisionFile {
            sha256: Project::hash_file(&target)?,
            name,
        });
    }
    Ok(files)
}

/// Adds (or replaces) files in the latest manufacturing revision, which must be in work.
pub fn add_mfg_files(project: &Project, number: &str, sources: &[PathBuf]) -> Result<MfgRevision> {
    ensure!(!sources.is_empty(), "no files to add");
    let mut revision = latest_in_work(project, number)?;
    let directory = mfg_revision_dir(project, number, &revision.id);
    let added = copy_files(sources, &directory)?;
    let names: Vec<String> = added.iter().map(|file| file.name.clone()).collect();
    for file in added {
        revision.files.retain(|existing| existing.name != file.name);
        revision.files.push(file);
    }
    revision.files.sort_by(|a, b| a.name.cmp(&b.name));
    write_revision(project, number, &revision)?;
    project.log_event(
        number,
        HistoryAction::MfgFilesAdded,
        &revision.id,
        "",
        &names.join(", "),
        &checksums(&revision),
    );
    Ok(revision)
}

/// Removes a file from the latest manufacturing revision, which must be in work.
pub fn remove_mfg_file(project: &Project, number: &str, name: &str) -> Result<MfgRevision> {
    let mut revision = latest_in_work(project, number)?;
    ensure!(
        revision.files.iter().any(|file| file.name == name),
        "{number} {} has no file {name}",
        revision.id
    );
    revision.files.retain(|file| file.name != name);
    let path = mfg_revision_dir(project, number, &revision.id).join(name);
    if path.exists() {
        fs::remove_file(path)?;
    }
    write_revision(project, number, &revision)?;
    project.log_event(
        number,
        HistoryAction::MfgFilesAdded,
        &revision.id,
        "",
        &format!("removed {name}"),
        &checksums(&revision),
    );
    Ok(revision)
}

/// Replaces the order items of the latest manufacturing revision, which must be in work.
pub fn set_order_items(project: &Project, number: &str, items: Vec<OrderItem>) -> Result<MfgRevision> {
    let mut revision = latest_in_work(project, number)?;
    for item in &items {
        ensure!(
            !item.supplier.trim().is_empty() || !item.standard.trim().is_empty(),
            "an order item needs a supplier or a standard designation"
        );
    }
    revision.order_items = items
        .into_iter()
        .map(|item| OrderItem {
            supplier: item.supplier.trim().to_owned(),
            order_number: item.order_number.trim().to_owned(),
            standard: item.standard.trim().to_owned(),
            qty: item.qty,
            url: item.url.trim().to_owned(),
            note: item.note.trim().to_owned(),
        })
        .collect();
    write_revision(project, number, &revision)?;
    project.log_event(
        number,
        HistoryAction::MfgOrderChanged,
        &revision.id,
        "",
        &format!("{} order item(s)", revision.order_items.len()),
        &[],
    );
    Ok(revision)
}

pub fn add_order_item(project: &Project, number: &str, item: OrderItem) -> Result<MfgRevision> {
    let mut items = latest_in_work(project, number)?.order_items;
    items.push(item);
    set_order_items(project, number, items)
}

/// Removes order item `index` (0-based) of the latest in-work manufacturing revision.
pub fn remove_order_item(project: &Project, number: &str, index: usize) -> Result<MfgRevision> {
    let mut items = latest_in_work(project, number)?.order_items;
    ensure!(index < items.len(), "there is no order item {}", index + 1);
    items.remove(index);
    set_order_items(project, number, items)
}

/// Starts the next major manufacturing revision (`M1.x` → `M2.1`) after a release, copying the
/// files and order items. `engineering` bases it on another (newer) released engineering
/// revision; by default it keeps the previous one, which must still be released.
pub fn revise_mfg(
    project: &Project,
    number: &str,
    engineering: Option<&str>,
    comment: &str,
) -> Result<MfgRevision> {
    project.ensure_not_build()?;
    project.ensure_own(number)?;
    ensure_not_mfg_locked(project, number)?;
    let previous = latest_mfg(project, number)?
        .with_context(|| format!("{number} has no manufacturing revision to revise"))?;
    ensure!(
        previous.state != RevisionState::InWork,
        "{number} {} is still in work; release it before revising",
        previous.id
    );
    let engineering = engineering.unwrap_or(&previous.engineering).to_owned();
    ensure_engineering_released(project, number, &engineering)?;
    let (major, _) = parse_mfg_id(&previous.id).context("invalid manufacturing revision id")?;
    let id = format!("M{}.1", major + 1);
    let directory = mfg_revision_dir(project, number, &id);
    fs::create_dir_all(&directory)?;
    let old_dir = mfg_revision_dir(project, number, &previous.id);
    for file in &previous.files {
        let target = directory.join(&file.name);
        fs::copy(old_dir.join(&file.name), &target)
            .with_context(|| format!("copying {} to {id}", file.name))?;
        set_writable(&target, true)?;
    }
    let revision = MfgRevision {
        id,
        engineering: engineering.clone(),
        state: RevisionState::InWork,
        created: now(),
        comment: if comment.trim().is_empty() {
            format!("Revised from {} (based on {engineering})", previous.id)
        } else {
            comment.trim().to_owned()
        },
        files: previous.files.clone(),
        order_items: previous.order_items.clone(),
    };
    write_revision(project, number, &revision)?;
    project.log_event(
        number,
        HistoryAction::MfgRevised,
        &revision.id,
        "",
        &format!("from {}, based on {engineering}: {}", previous.id, revision.comment),
        &checksums(&revision),
    );
    Ok(revision)
}

/// Stores the next iteration of the in-work manufacturing revision (`M1.1` → `M1.2`): the
/// previous files are copied, then `sources` (`(path, name)`) are added or replace them. Used by
/// the slicer check-in, which holds the manufacturing lock itself.
pub(crate) fn store_mfg_iteration(
    project: &Project,
    number: &str,
    sources: &[(PathBuf, String)],
    comment: &str,
) -> Result<MfgRevision> {
    project.ensure_own(number)?;
    let previous = latest_mfg(project, number)?
        .with_context(|| format!("{number} has no manufacturing revision"))?;
    ensure!(
        previous.state == RevisionState::InWork,
        "{number} {} is released; revise the manufacturing data first",
        previous.id
    );
    let (major, iteration) = parse_mfg_id(&previous.id).context("invalid manufacturing revision id")?;
    let id = format!("M{major}.{}", iteration + 1);
    let directory = mfg_revision_dir(project, number, &id);
    fs::create_dir_all(&directory)?;
    let old_dir = mfg_revision_dir(project, number, &previous.id);
    let mut files: BTreeMap<String, RevisionFile> = BTreeMap::new();
    for file in &previous.files {
        let target = directory.join(&file.name);
        fs::copy(old_dir.join(&file.name), &target)
            .with_context(|| format!("copying {} to {id}", file.name))?;
        set_writable(&target, true)?;
        files.insert(file.name.clone(), file.clone());
    }
    for (source, name) in sources {
        ensure!(
            safe_name(name) && !RESERVED.contains(&name.as_str()),
            "invalid manufacturing file name: {name}"
        );
        let target = directory.join(name);
        if target.exists() {
            set_writable(&target, true)?;
        }
        fs::copy(source, &target).with_context(|| format!("copying {}", source.display()))?;
        set_writable(&target, true)?;
        files.insert(
            name.clone(),
            RevisionFile {
                name: name.clone(),
                sha256: Project::hash_file(&target)?,
            },
        );
    }
    let revision = MfgRevision {
        id,
        engineering: previous.engineering.clone(),
        state: RevisionState::InWork,
        created: now(),
        comment: comment.to_owned(),
        files: files.into_values().collect(),
        order_items: previous.order_items.clone(),
    };
    write_revision(project, number, &revision)?;
    project.log_event(
        number,
        HistoryAction::MfgCheckedIn,
        &revision.id,
        "",
        comment,
        &checksums(&revision),
    );
    Ok(revision)
}

/// What [`release_mfg`] released, its record (or why it could not be written), and warnings
/// that did not block it.
#[derive(Clone, Debug)]
pub struct MfgReleaseOutcome {
    pub revision: MfgRevision,
    pub record: std::result::Result<super::release::ReleaseRecord, String>,
    /// E.g. parts of an assembly that have no released manufacturing data.
    pub warnings: Vec<String>,
}

/// Parts and sub-assemblies below the engineering revision (all levels) that have no released
/// manufacturing revision. Bought parts may never need one, so this only warns.
pub fn children_without_mfg_release(
    project: &Project,
    number: &str,
    engineering: &str,
) -> Result<Vec<String>> {
    let mut missing = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    let mut stack = vec![(number.to_owned(), engineering.to_owned())];
    while let Some((part, revision_id)) = stack.pop() {
        let revision = project.revision(&part, &revision_id)?;
        for (child, child_revision) in project.bom_revisions(&part, &revision)? {
            if !seen.insert(child.clone()) {
                continue;
            }
            let released = mfg_revisions(project, &child)
                .unwrap_or_default()
                .iter()
                .any(|item| item.state == RevisionState::Released);
            if !released {
                let name = project.part(&child).map(|part| part.name).unwrap_or_default();
                missing.push(format!("{child} {name}"));
            }
            stack.push((child, child_revision));
        }
    }
    missing.sort();
    Ok(missing)
}

/// Releases a manufacturing revision: it must be the in-work one, not checked out, and its
/// engineering revision must still be released. Its files and folder become read-only and the
/// release record (manifest, signature, PDF form) is written. A record that can't be written
/// doesn't undo the release.
pub fn release_mfg(project: &Project, number: &str, id: &str) -> Result<MfgReleaseOutcome> {
    project.ensure_own(number)?;
    ensure_not_mfg_locked(project, number)?;
    let mut revision = mfg_revision(project, number, id)?;
    ensure!(
        revision.state == RevisionState::InWork,
        "only an in-work manufacturing revision can be released"
    );
    let latest = latest_mfg(project, number)?.map(|latest| latest.id);
    ensure!(
        latest.as_deref() == Some(id),
        "{number} {id} is not the latest manufacturing revision"
    );
    ensure_engineering_released(project, number, &revision.engineering)?;
    let warnings = if project.part(number)?.kind == super::model::PartKind::Assembly {
        let missing = children_without_mfg_release(project, number, &revision.engineering)?;
        if missing.is_empty() {
            Vec::new()
        } else {
            vec![format!(
                "these parts have no released manufacturing data: {}",
                missing.join(", ")
            )]
        }
    } else {
        Vec::new()
    };
    revision.state = RevisionState::Released;
    write_revision(project, number, &revision)?;
    let directory = mfg_revision_dir(project, number, id);
    for file in &revision.files {
        set_writable(&directory.join(&file.name), false)?;
    }
    set_writable(&directory.join(MFG_FILE), false)?;
    set_writable(&directory, false)?;
    project.log_event(
        number,
        HistoryAction::MfgReleased,
        id,
        "",
        &format!("based on {}", revision.engineering),
        &revision.files,
    );
    let record = super::release::write_mfg_release_record(project, number, id)
        .map_err(|error| format!("{error:#}"));
    match &record {
        Err(error) => eprintln!("warning: could not write the manufacturing release form: {error}"),
        Ok(record) => {
            if let Some(warning) = record.warning() {
                eprintln!("warning: {warning}");
            }
        }
    }
    Ok(MfgReleaseOutcome {
        revision,
        record,
        warnings,
    })
}

/// Adds files to a released manufacturing revision without revising it, marked "added after
/// release" (stored in `parts/<number>/addenda/<id>/`, like engineering addenda).
pub fn add_mfg_addenda(
    project: &Project,
    number: &str,
    id: &str,
    sources: &[PathBuf],
    note: &str,
) -> Result<Vec<super::model::Addendum>> {
    project.ensure_own(number)?;
    let revision = mfg_revision(project, number, id)?;
    ensure!(
        revision.state != RevisionState::InWork,
        "{number} {id} is in work; add the files to the revision itself"
    );
    let directory = super::addenda::addenda_dir(project, number, id);
    let added = super::addenda::store_addenda(project, &directory, sources, note, &[super::addenda::ADDENDA_FILE])?;
    let files: Vec<RevisionFile> = added
        .iter()
        .map(|item| RevisionFile {
            name: item.name.clone(),
            sha256: item.sha256.clone(),
        })
        .collect();
    project.log_event(
        number,
        HistoryAction::AddendumAdded,
        id,
        "",
        &added.iter().map(|item| item.name.clone()).collect::<Vec<_>>().join(", "),
        &files,
    );
    Ok(added)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::core::model::{PartKind, ProjectConfig};

    /// A project with part TEL-0001 whose engineering A.1 is released.
    pub(crate) fn released_part(root: &Path) -> Result<(Project, String)> {
        let config = ProjectConfig {
            user: "Mfg Tester".to_owned(),
            ..ProjectConfig::default()
        };
        let project = Project::initialize(root.join("project"), config)?;
        let model = root.join("bracket.sc");
        fs::write(&model, b"model")?;
        let part = project.create_part("Bracket", PartKind::Part, "TEL-0001_bracket", "", &[model])?;
        project.release_tree(&part.number, "A.1", false)?;
        Ok((project, part.number))
    }

    #[test]
    fn manufacturing_revisions_need_a_released_engineering_revision() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let (project, number) = released_part(temp.path())?;
        project.revise(&number, "next")?;
        // B.1 is in work: no manufacturing data on it.
        let error = format!("{:#}", create_mfg(&project, &number, "B.1", "").unwrap_err());
        assert!(error.contains("released engineering revision"), "{error}");
        let first = create_mfg(&project, &number, "A.1", "")?;
        assert_eq!(first.id, "M1.1");
        assert_eq!(first.engineering, "A.1");
        assert_eq!(first.state, RevisionState::InWork);
        // The mfg folder is not an engineering revision.
        assert_eq!(project.revisions(&number)?.len(), 2);
        assert_eq!(mfg_revisions(&project, &number)?.len(), 1);
        assert!(mfg_revision_dir(&project, &number, "M1.1").join(MFG_FILE).is_file());
        Ok(())
    }

    #[test]
    fn files_order_items_iterations_and_revisions() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let (project, number) = released_part(temp.path())?;
        create_mfg(&project, &number, "A.1", "print setup")?;
        let stl = temp.path().join("bracket.stl");
        let step = temp.path().join("bracket.step");
        fs::write(&stl, b"solid bracket")?;
        fs::write(&step, b"ISO-10303-21;")?;
        let revision = add_mfg_files(&project, &number, &[stl.clone(), step])?;
        assert_eq!(revision.id, "M1.1");
        assert_eq!(
            revision.files.iter().map(|file| file.name.as_str()).collect::<Vec<_>>(),
            vec!["bracket.step", "bracket.stl"]
        );
        assert!(add_mfg_files(&project, &number, &[temp.path().join("missing.stl")]).is_err());
        let reserved = temp.path().join(MFG_FILE);
        fs::write(&reserved, b"x")?;
        assert!(add_mfg_files(&project, &number, &[reserved]).is_err());

        add_order_item(
            &project,
            &number,
            OrderItem {
                supplier: "Reichelt".to_owned(),
                order_number: "SKS M3X8-200".to_owned(),
                standard: "DIN 912 M3x8".to_owned(),
                qty: 4,
                ..OrderItem::default()
            },
        )?;
        add_order_item(
            &project,
            &number,
            OrderItem {
                supplier: "Febrotec".to_owned(),
                order_number: "0.0500.01".to_owned(),
                qty: 1,
                ..OrderItem::default()
            },
        )?;
        assert!(add_order_item(&project, &number, OrderItem::default()).is_err());
        let revision = remove_order_item(&project, &number, 1)?;
        assert_eq!(revision.order_items.len(), 1);
        // Persisted.
        let stored = mfg_revision(&project, &number, "M1.1")?;
        assert_eq!(stored.order_items[0].standard, "DIN 912 M3x8");
        assert_eq!(stored.order_items[0].qty, 4);

        // An iteration copies the files and replaces the changed one.
        let gcode = temp.path().join("bracket.gcode");
        fs::write(&gcode, b"G28")?;
        fs::write(&stl, b"solid bracket v2")?;
        let next = store_mfg_iteration(
            &project,
            &number,
            &[(gcode, "bracket.gcode".to_owned()), (stl, "bracket.stl".to_owned())],
            "sliced",
        )?;
        assert_eq!(next.id, "M1.2");
        assert_eq!(next.files.len(), 3);
        assert_eq!(next.order_items.len(), 1);
        assert_eq!(
            fs::read(mfg_revision_dir(&project, &number, "M1.2").join("bracket.stl"))?,
            b"solid bracket v2"
        );
        assert_eq!(
            fs::read(mfg_revision_dir(&project, &number, "M1.1").join("bracket.stl"))?,
            b"solid bracket"
        );

        // Revising needs a released manufacturing revision.
        assert!(revise_mfg(&project, &number, None, "").is_err());
        let mut latest = mfg_revision(&project, &number, "M1.2")?;
        latest.state = RevisionState::Released;
        write_revision(&project, &number, &latest)?;
        project.revise(&number, "B")?;
        assert!(revise_mfg(&project, &number, Some("B.1"), "").is_err());
        project.release_tree(&number, "B.1", false)?;
        let revised = revise_mfg(&project, &number, Some("B.1"), "")?;
        assert_eq!(revised.id, "M2.1");
        assert_eq!(revised.engineering, "B.1");
        assert_eq!(revised.files.len(), 3);
        assert!(mfg_revision_dir(&project, &number, "M2.1").join("bracket.gcode").is_file());
        assert_eq!(
            project.history(&number)?.last().unwrap().action,
            HistoryAction::MfgRevised
        );
        Ok(())
    }

    #[test]
    fn release_makes_files_read_only_writes_a_record_and_verifies() -> Result<()> {
        use crate::core::release::{SignatureCheck, verify_mfg_release};
        let temp = tempfile::tempdir()?;
        let (project, number) = released_part(temp.path())?;
        create_mfg(&project, &number, "A.1", "")?;
        let stl = temp.path().join("bracket.stl");
        fs::write(&stl, b"solid bracket")?;
        add_mfg_files(&project, &number, &[stl.clone()])?;
        add_order_item(
            &project,
            &number,
            OrderItem {
                supplier: "Reichelt".to_owned(),
                order_number: "SKS M3X8".to_owned(),
                standard: "DIN 912 M3x8".to_owned(),
                qty: 2,
                ..OrderItem::default()
            },
        )?;
        let outcome = release_mfg(&project, &number, "M1.1")?;
        assert!(outcome.warnings.is_empty());
        assert_eq!(outcome.revision.state, RevisionState::Released);
        let record = outcome.record.map_err(anyhow::Error::msg)?;
        let directory = mfg_revision_dir(&project, &number, "M1.1");
        assert!(fs::metadata(directory.join("bracket.stl"))?.permissions().readonly());
        assert!(fs::metadata(&directory)?.permissions().readonly());
        assert!(directory.join(MFG_FORM_FILE).is_file());
        assert!(fs::read(&record.form)?.starts_with(b"%PDF-1.4"));
        let manifest: crate::core::release::MfgReleaseManifest = read_toml(&record.manifest)?;
        assert_eq!(manifest.engineering, "A.1");
        assert!(!manifest.engineering_manifest_sha256.is_empty());
        assert_eq!(manifest.order_items.len(), 1);
        assert_eq!(manifest.released_by, "Mfg Tester");
        // Released: no more changes, no second release.
        assert!(add_mfg_files(&project, &number, &[stl.clone()]).is_err());
        assert!(release_mfg(&project, &number, "M1.1").is_err());

        let report = verify_mfg_release(&project, &number, "M1.1")?;
        assert!(report.ok(), "{:?}", report.problems);
        assert_eq!(report.signature, SignatureCheck::NotSigned);
        // The engineering release record is unchanged by all of this.
        let engineering = crate::core::release::verify_release(&project, &number, "A.1")?;
        assert!(engineering.ok(), "{:?}", engineering.problems);

        // A file added after the manufacturing release is information, not a problem.
        let report_file = temp.path().join("first-article.pdf");
        fs::write(&report_file, b"%PDF")?;
        add_mfg_addenda(&project, &number, "M1.1", &[report_file], "first article")?;
        let report = verify_mfg_release(&project, &number, "M1.1")?;
        assert!(report.ok(), "{:?}", report.problems);
        assert_eq!(report.info.len(), 1);

        // Tampering is found.
        let stored = directory.join("bracket.stl");
        set_writable(&stored, true)?;
        fs::write(&stored, b"tampered")?;
        let report = verify_mfg_release(&project, &number, "M1.1")?;
        assert!(!report.ok());
        assert!(report.problems[0].contains("bracket.stl has changed"));
        Ok(())
    }

    #[test]
    fn release_needs_a_still_released_engineering_revision() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let (project, number) = released_part(temp.path())?;
        create_mfg(&project, &number, "A.1", "")?;
        let set_state = |state: RevisionState| -> Result<()> {
            let directory = project.revision_dir(&number, "A.1");
            let mut engineering = project.revision(&number, "A.1")?;
            engineering.state = state;
            set_writable(&directory, true)?;
            set_writable(&directory.join("rev.toml"), true)?;
            write_toml(&directory.join("rev.toml"), &engineering)?;
            set_writable(&directory.join("rev.toml"), false)?;
            set_writable(&directory, false)
        };
        set_state(RevisionState::Obsolete)?;
        let error = format!("{:#}", release_mfg(&project, &number, "M1.1").unwrap_err());
        assert!(error.contains("Obsolete"), "{error}");
        // Locked manufacturing data cannot be released either.
        set_state(RevisionState::Released)?;
        fs::write(
            project.part_dir(&number).join(MFG_LOCK_FILE),
            "workspace = \"/tmp/work\"\ncreated = \"now\"\n",
        )?;
        let error = format!("{:#}", release_mfg(&project, &number, "M1.1").unwrap_err());
        assert!(error.contains("checked out"), "{error}");
        Ok(())
    }

    #[test]
    fn assembly_release_warns_about_parts_without_manufacturing_data() -> Result<()> {
        use std::io::Write;
        let temp = tempfile::tempdir()?;
        let (project, bolt) = released_part(temp.path())?;
        let document = serde_json::json!({
            "metadata": {},
            "links": { "l0": { "path": format!("../../{bolt}/A.1/model.sc"), "file_sha256": "" } },
            "occurrences": [{ "component": "l0" }],
            "features": [],
        });
        let mut buffer = std::io::Cursor::new(Vec::new());
        let mut zip = zip::ZipWriter::new(&mut buffer);
        zip.start_file("document.json", zip::write::SimpleFileOptions::default())?;
        zip.write_all(document.to_string().as_bytes())?;
        zip.finish()?;
        let file = temp.path().join("set.sc");
        fs::write(&file, buffer.into_inner())?;
        let set = project.create_part("Set", PartKind::Assembly, "TEL-0002_set", "", &[file])?;
        project.release_tree(&set.number, "A.1", false)?;
        create_mfg(&project, &set.number, "A.1", "")?;
        let outcome = release_mfg(&project, &set.number, "M1.1")?;
        assert_eq!(outcome.revision.state, RevisionState::Released);
        assert_eq!(outcome.warnings.len(), 1);
        assert!(outcome.warnings[0].contains(&bolt), "{:?}", outcome.warnings);
        Ok(())
    }

    #[test]
    fn external_parts_have_no_manufacturing_data_here() -> Result<()> {
        let temp = tempfile::tempdir()?;
        fs::create_dir_all(temp.path().join("a"))?;
        let (source, number) = released_part(&temp.path().join("a"))?;
        let here = Project::initialize(temp.path().join("here"), ProjectConfig::default())?;
        crate::core::external::import_from_project(&here, source.root(), &number, None)?;
        let error = format!("{:#}", create_mfg(&here, &number, "A.1", "").unwrap_err());
        assert!(error.contains("comes from project"), "{error}");
        Ok(())
    }
}
