//! Project-level documents: specifications, technical documents and analysis reports that belong
//! to the project rather than to one part.
//!
//! They are plain files in `docs/<category>/` without revisions or release. Each category has a
//! `docs.toml` listing the documents (SHA-256, time, user, note) and a log of every action.
//! Replacing a document keeps the older file in `docs/<category>/.replaced/`; deleting one moves
//! it (with its older versions) to `deleted/docs/<category>/<name>_<time>/`.

use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use super::model::{DocCategory, ProjectDocument, ReplacedDocument};
use super::project::{Project, now, read_toml, safe_name, write_toml};

pub const DOCS_DIR: &str = "docs";
pub const DOCS_FILE: &str = "docs.toml";
pub const REPLACED_DIR: &str = ".replaced";

/// One line of the log in `docs.toml`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct DocEvent {
    pub time: String,
    pub user: String,
    /// `added`, `replaced` or `deleted`.
    pub action: String,
    pub name: String,
    #[serde(default)]
    pub sha256: String,
    #[serde(default)]
    pub note: String,
}

#[derive(Default, Serialize, Deserialize)]
struct DocsFile {
    #[serde(default, rename = "document")]
    documents: Vec<ProjectDocument>,
    #[serde(default, rename = "event")]
    events: Vec<DocEvent>,
}

/// The folder of one category (it may not exist yet).
pub fn category_dir(project: &Project, category: DocCategory) -> PathBuf {
    project.root().join(DOCS_DIR).join(category.folder())
}

pub fn document_path(project: &Project, category: DocCategory, name: &str) -> PathBuf {
    category_dir(project, category).join(name)
}

fn read_list(project: &Project, category: DocCategory) -> Result<DocsFile> {
    let path = category_dir(project, category).join(DOCS_FILE);
    if path.is_file() {
        read_toml(&path)
    } else {
        Ok(DocsFile::default())
    }
}

fn write_list(project: &Project, category: DocCategory, list: &DocsFile) -> Result<()> {
    let directory = category_dir(project, category);
    fs::create_dir_all(&directory)?;
    write_toml(&directory.join(DOCS_FILE), list)
}

fn check_document_name(name: &str) -> Result<()> {
    ensure!(
        safe_name(name) && !name.starts_with('.') && name != DOCS_FILE,
        "invalid document name: {name}"
    );
    Ok(())
}

fn source_name(source: &Path) -> Result<String> {
    ensure!(source.is_file(), "source file does not exist: {}", source.display());
    let name = source
        .file_name()
        .and_then(|name| name.to_str())
        .context("source file name is not UTF-8")?
        .to_owned();
    check_document_name(&name)?;
    Ok(name)
}

/// The documents of a category, sorted by name. Files someone copied into the folder by hand
/// are listed too, with an empty user and the note "added outside rust-edm".
pub fn documents(project: &Project, category: DocCategory) -> Result<Vec<ProjectDocument>> {
    let mut documents = read_list(project, category)?.documents;
    let directory = category_dir(project, category);
    if directory.is_dir() {
        for entry in fs::read_dir(&directory)? {
            let entry = entry?;
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if !entry.file_type()?.is_file()
                || check_document_name(&name).is_err()
                || documents.iter().any(|document| document.name == name)
            {
                continue;
            }
            documents.push(ProjectDocument {
                sha256: Project::hash_file(entry.path()).unwrap_or_default(),
                name,
                added: String::new(),
                user: String::new(),
                note: "added outside rust-edm".to_owned(),
                replaced: Vec::new(),
            });
        }
    }
    documents.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    Ok(documents)
}

/// Copies `sources` into the category. A name that is there already is refused: replace that
/// document instead.
pub fn add_documents(
    project: &Project,
    category: DocCategory,
    sources: &[PathBuf],
    note: &str,
) -> Result<Vec<ProjectDocument>> {
    ensure!(!sources.is_empty(), "no files to add");
    let mut list = read_list(project, category)?;
    let directory = category_dir(project, category);
    let mut names = Vec::new();
    for source in sources {
        let name = source_name(source)?;
        ensure!(
            !names.contains(&name)
                && !list.documents.iter().any(|document| document.name == name)
                && !directory.join(&name).exists(),
            "{name} is already in {}; replace it instead",
            category.title()
        );
        names.push(name);
    }
    fs::create_dir_all(&directory)?;
    let (user, time, note) = (project.user(), now(), note.trim().to_owned());
    let mut added = Vec::new();
    for (source, name) in sources.iter().zip(names) {
        let target = directory.join(&name);
        fs::copy(source, &target).with_context(|| format!("copying {}", source.display()))?;
        let document = ProjectDocument {
            sha256: Project::hash_file(&target)?,
            name,
            added: time.clone(),
            user: user.clone(),
            note: note.clone(),
            replaced: Vec::new(),
        };
        list.events.push(DocEvent {
            time: time.clone(),
            user: user.clone(),
            action: "added".to_owned(),
            name: document.name.clone(),
            sha256: document.sha256.clone(),
            note: note.clone(),
        });
        list.documents.push(document.clone());
        added.push(document);
    }
    write_list(project, category, &list)?;
    Ok(added)
}

/// A free file name in `directory`: `<stem>_<stamp>.<ext>`, with a counter when needed.
fn stamped_name(directory: &Path, name: &str) -> String {
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let path = Path::new(name);
    let stem = path.file_stem().and_then(|stem| stem.to_str()).unwrap_or(name);
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| format!(".{extension}"))
        .unwrap_or_default();
    let mut candidate = format!("{stem}_{stamp}{extension}");
    let mut counter = 1;
    while directory.join(&candidate).exists() {
        counter += 1;
        candidate = format!("{stem}_{stamp}-{counter}{extension}");
    }
    candidate
}

/// Replaces document `name` with `source` (any file name; the document keeps its name). The
/// older file is kept in `.replaced/` and listed in the document's `replaced`.
pub fn replace_document(
    project: &Project,
    category: DocCategory,
    name: &str,
    source: &Path,
    note: &str,
) -> Result<ProjectDocument> {
    check_document_name(name)?;
    ensure!(source.is_file(), "source file does not exist: {}", source.display());
    let directory = category_dir(project, category);
    let current = directory.join(name);
    ensure!(current.is_file(), "{name} is not in {}", category.title());
    ensure!(
        source.canonicalize()? != current.canonicalize()?,
        "choose the new file, not the document itself"
    );
    let mut list = read_list(project, category)?;
    if !list.documents.iter().any(|document| document.name == name) {
        // A file copied in by hand: record it before replacing it.
        list.documents.push(ProjectDocument {
            name: name.to_owned(),
            sha256: Project::hash_file(&current)?,
            added: String::new(),
            user: String::new(),
            note: "added outside rust-edm".to_owned(),
            replaced: Vec::new(),
        });
    }
    let (user, time, note) = (project.user(), now(), note.trim().to_owned());
    let replaced_dir = directory.join(REPLACED_DIR);
    fs::create_dir_all(&replaced_dir)?;
    let stored_as = stamped_name(&replaced_dir, name);
    let old_sha256 = Project::hash_file(&current)?;
    fs::rename(&current, replaced_dir.join(&stored_as))
        .with_context(|| format!("keeping the old {name}"))?;
    if let Err(error) = fs::copy(source, &current) {
        let _ = fs::rename(replaced_dir.join(&stored_as), &current);
        return Err(error).with_context(|| format!("copying {}", source.display()));
    }
    let sha256 = Project::hash_file(&current)?;
    let document = list
        .documents
        .iter_mut()
        .find(|document| document.name == name)
        .expect("recorded above");
    document.replaced.push(ReplacedDocument {
        stored_as,
        sha256: old_sha256,
        replaced: time.clone(),
        user: user.clone(),
    });
    document.sha256 = sha256.clone();
    document.added = time.clone();
    document.user = user.clone();
    document.note = note.clone();
    let document = document.clone();
    list.events.push(DocEvent {
        time,
        user,
        action: "replaced".to_owned(),
        name: name.to_owned(),
        sha256,
        note,
    });
    write_list(project, category, &list)?;
    Ok(document)
}

/// Moves document `name` and its older versions to `deleted/docs/<category>/<name>_<time>/`,
/// with a `document.toml` describing it. Returns that folder.
pub fn delete_document(project: &Project, category: DocCategory, name: &str) -> Result<PathBuf> {
    check_document_name(name)?;
    let directory = category_dir(project, category);
    let current = directory.join(name);
    ensure!(current.is_file(), "{name} is not in {}", category.title());
    let mut list = read_list(project, category)?;
    let document = list.documents.iter().position(|document| document.name == name).map(|index| list.documents.remove(index));
    let deleted_dir = project.root().join("deleted").join(DOCS_DIR).join(category.folder());
    fs::create_dir_all(&deleted_dir)?;
    let target = deleted_dir.join(stamped_name(&deleted_dir, name).replace('.', "_"));
    fs::create_dir_all(&target)?;
    fs::rename(&current, target.join(name)).with_context(|| format!("moving {name} to {}", target.display()))?;
    if let Some(document) = &document {
        for old in &document.replaced {
            let path = directory.join(REPLACED_DIR).join(&old.stored_as);
            if path.is_file() {
                fs::create_dir_all(target.join(REPLACED_DIR))?;
                fs::rename(&path, target.join(REPLACED_DIR).join(&old.stored_as))?;
            }
        }
        write_toml(&target.join("document.toml"), document)?;
    }
    list.events.push(DocEvent {
        time: now(),
        user: project.user(),
        action: "deleted".to_owned(),
        name: name.to_owned(),
        sha256: document.map(|document| document.sha256).unwrap_or_default(),
        note: String::new(),
    });
    write_list(project, category, &list)?;
    Ok(target)
}

/// The action log of a category, oldest first.
pub fn events(project: &Project, category: DocCategory) -> Result<Vec<DocEvent>> {
    Ok(read_list(project, category)?.events)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::model::ProjectConfig;

    #[test]
    fn documents_are_added_replaced_and_deleted_with_a_log() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let config = ProjectConfig {
            user: "Norm Tester".to_owned(),
            ..ProjectConfig::default()
        };
        let project = Project::initialize(temp.path().join("project"), config)?;
        assert!(documents(&project, DocCategory::Specification)?.is_empty());
        let spec = temp.path().join("spec.pdf");
        fs::write(&spec, b"%PDF spec 1")?;

        let added = add_documents(&project, DocCategory::Specification, &[spec.clone()], "Customer spec")?;
        assert_eq!(added.len(), 1);
        assert_eq!(added[0].user, "Norm Tester");
        assert_eq!(added[0].sha256, Project::hash_file(&spec)?);
        let list = project.root().join("docs/specification/docs.toml");
        assert!(list.is_file());
        assert!(fs::read_to_string(&list)?.contains("Customer spec"));
        assert_eq!(documents(&project, DocCategory::Specification)?, added);
        // Other categories stay empty; the same name again is refused.
        assert!(documents(&project, DocCategory::AnalysisReports)?.is_empty());
        let error = format!("{:#}", add_documents(&project, DocCategory::Specification, &[spec.clone()], "").unwrap_err());
        assert!(error.contains("replace it instead"), "{error}");

        // Replacing keeps the old file.
        let newer = temp.path().join("spec-v2.pdf");
        fs::write(&newer, b"%PDF spec 2")?;
        let replaced = replace_document(&project, DocCategory::Specification, "spec.pdf", &newer, "Rev 2")?;
        assert_eq!(replaced.name, "spec.pdf");
        assert_eq!(replaced.note, "Rev 2");
        assert_eq!(replaced.replaced.len(), 1);
        assert_eq!(fs::read(document_path(&project, DocCategory::Specification, "spec.pdf"))?, b"%PDF spec 2");
        let old = category_dir(&project, DocCategory::Specification).join(REPLACED_DIR).join(&replaced.replaced[0].stored_as);
        assert_eq!(fs::read(&old)?, b"%PDF spec 1");
        assert!(replaced.replaced[0].stored_as.starts_with("spec_") && replaced.replaced[0].stored_as.ends_with(".pdf"));

        // A file copied in by hand is listed.
        fs::write(category_dir(&project, DocCategory::Specification).join("notes.txt"), b"x")?;
        let listed = documents(&project, DocCategory::Specification)?;
        assert_eq!(listed.iter().map(|d| d.name.as_str()).collect::<Vec<_>>(), vec!["notes.txt", "spec.pdf"]);

        // Deleting moves it (and its older version) to deleted/docs/.
        let target = delete_document(&project, DocCategory::Specification, "spec.pdf")?;
        assert!(target.starts_with(project.root().join("deleted/docs/specification")));
        assert_eq!(fs::read(target.join("spec.pdf"))?, b"%PDF spec 2");
        assert!(target.join(REPLACED_DIR).join(&replaced.replaced[0].stored_as).is_file());
        assert!(target.join("document.toml").is_file());
        assert!(!old.exists());
        assert_eq!(documents(&project, DocCategory::Specification)?.len(), 1);
        let actions: Vec<String> = events(&project, DocCategory::Specification)?.into_iter().map(|e| e.action).collect();
        assert_eq!(actions, vec!["added", "replaced", "deleted"]);
        // The name is free again, and a deleted document folder does not count as a part.
        add_documents(&project, DocCategory::Specification, &[spec], "")?;
        assert!(project.list_parts()?.is_empty());
        assert!(delete_document(&project, DocCategory::Specification, "missing.pdf").is_err());
        assert!(delete_document(&project, DocCategory::Specification, "../edm-project.toml").is_err());
        Ok(())
    }

    #[test]
    fn categories_parse_from_folder_names_and_titles() {
        for category in DocCategory::ALL {
            assert_eq!(category.folder().parse::<DocCategory>(), Ok(category));
            assert_eq!(category.title().parse::<DocCategory>(), Ok(category));
        }
        assert_eq!("spec".parse::<DocCategory>(), Ok(DocCategory::Specification));
        assert_eq!("src".parse::<DocCategory>(), Ok(DocCategory::Source));
        assert_eq!("Source".parse::<DocCategory>(), Ok(DocCategory::Source));
        assert!("drawings".parse::<DocCategory>().is_err());
    }

    #[test]
    fn source_files_are_kept_and_replaced() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let project = Project::initialize(temp.path().join("project"), ProjectConfig::default())?;
        let source = temp.path().join("housing.3fz");
        fs::write(&source, b"3fz v1")?;
        add_documents(&project, DocCategory::Source, &[source.clone()], "Original from Fusion")?;
        assert!(project.root().join("docs/source/housing.3fz").is_file());
        fs::write(&source, b"3fz v2")?;
        let replaced = replace_document(&project, DocCategory::Source, "housing.3fz", &source, "")?;
        assert_eq!(replaced.replaced.len(), 1);
        assert_eq!(fs::read(document_path(&project, DocCategory::Source, "housing.3fz"))?, b"3fz v2");
        let actions: Vec<String> = events(&project, DocCategory::Source)?.into_iter().map(|e| e.action).collect();
        assert_eq!(actions, vec!["added", "replaced"]);
        Ok(())
    }
}
