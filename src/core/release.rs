//! Release records: when a revision is released, its folder gets
//!
//! - `release-manifest.toml`: every revision of the released tree (the revision itself and all
//!   parts and sub-assemblies below it, at the revisions it links to) with file checksums,
//!   child revisions and who released them when;
//! - `release-manifest.toml.asc`: a detached, ASCII-armoured GPG signature of the manifest, when
//!   the project has a `gpg_key` (otherwise the release is simply unsigned);
//! - `release-form.pdf`: the human-readable form (structure, revision history, history log,
//!   checksums, ISO picture, signature status).
//!
//! [`verify_release`] checks the project files against the manifest and the signature. Anyone
//! can also check the signature with `gpg --verify release-manifest.toml.asc release-manifest.toml`.

use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use super::history::{HistoryAction, HistoryEvent, local_time};
use super::manufacturing as mfg;
use super::model::{MfgRevision, OrderItem, PartKind, RevisionFile, RevisionState};
use super::pdf::{Font, PAGE_HEIGHT, PAGE_WIDTH, PdfDocument, fit_text, wrap_text};
use super::project::{Project, set_writable};

pub const FORM_FILE: &str = "release-form.pdf";
pub const MANIFEST_FILE: &str = "release-manifest.toml";
pub const SIGNATURE_FILE: &str = "release-manifest.toml.asc";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReleaseManifest {
    pub format: u32,
    pub project: String,
    pub number: String,
    pub name: String,
    pub revision: String,
    pub released_by: String,
    pub released_at: String,
    /// The key the manifest is signed with; empty when unsigned.
    #[serde(default)]
    pub signing_key: String,
    #[serde(default, rename = "item")]
    pub items: Vec<ManifestItem>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ManifestItem {
    pub number: String,
    pub name: String,
    pub kind: PartKind,
    pub revision: String,
    pub state: RevisionState,
    pub created: String,
    #[serde(default)]
    pub released_by: String,
    #[serde(default)]
    pub released_at: String,
    #[serde(default, rename = "file")]
    pub files: Vec<RevisionFile>,
    #[serde(default, rename = "child")]
    pub children: Vec<ManifestChild>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ManifestChild {
    pub number: String,
    pub revision: String,
    pub qty: u32,
}

/// What signing the manifest gave.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Signing {
    /// No `gpg_key` is set for the project.
    Unsigned,
    /// Signed; the fingerprint gpg reported (or the configured key if it reported none).
    Signed { fingerprint: String, signer: String },
    /// A key is set, but signing failed; the release stays valid but unsigned.
    Failed(String),
}

impl Signing {
    pub fn describe(&self) -> String {
        match self {
            Self::Unsigned => "Not signed (no GPG key set for the project)".to_owned(),
            Self::Signed { fingerprint, signer } if signer.is_empty() => {
                format!("Signed with GPG key {fingerprint}")
            }
            Self::Signed { fingerprint, signer } => {
                format!("Signed by {signer}, GPG key {fingerprint}")
            }
            Self::Failed(error) => format!("Not signed: signing failed ({error})"),
        }
    }
}

/// The files written for a release.
#[derive(Clone, Debug)]
pub struct ReleaseRecord {
    pub form: PathBuf,
    pub manifest: PathBuf,
    pub signing: Signing,
}

impl ReleaseRecord {
    /// A problem worth showing to the user (signing failed).
    pub fn warning(&self) -> Option<String> {
        match &self.signing {
            Signing::Failed(error) => Some(format!("the release manifest was not signed: {error}")),
            _ => None,
        }
    }
}

/// One row of the indented structure on the form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StructureRow {
    pub level: usize,
    pub number: String,
    pub name: String,
    pub revision: String,
    pub state: RevisionState,
    pub qty: u32,
}

/// The manifest of the tree below `number`/`revision_id` (not yet signed) and its indented
/// structure, top first.
pub fn build_manifest(
    project: &Project,
    number: &str,
    revision_id: &str,
) -> Result<(ReleaseManifest, Vec<StructureRow>)> {
    let mut items = Vec::new();
    let mut rows = Vec::new();
    let mut seen = BTreeSet::new();
    let mut path = Vec::new();
    collect(
        project,
        number,
        revision_id,
        0,
        1,
        &mut path,
        &mut seen,
        &mut items,
        &mut rows,
    )?;
    let top = items.first().context("empty release tree")?.clone();
    let manifest = ReleaseManifest {
        format: 1,
        project: project.config.name.clone(),
        number: number.to_owned(),
        name: top.name.clone(),
        revision: revision_id.to_owned(),
        released_by: if top.released_by.is_empty() {
            project.user()
        } else {
            top.released_by.clone()
        },
        released_at: if top.released_at.is_empty() {
            chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
        } else {
            top.released_at.clone()
        },
        signing_key: String::new(),
        items,
    };
    Ok((manifest, rows))
}

#[allow(clippy::too_many_arguments)]
fn collect(
    project: &Project,
    number: &str,
    revision_id: &str,
    level: usize,
    qty: u32,
    path: &mut Vec<String>,
    seen: &mut BTreeSet<(String, String)>,
    items: &mut Vec<ManifestItem>,
    rows: &mut Vec<StructureRow>,
) -> Result<()> {
    let part = project.part(number)?;
    let revision = project.revision(number, revision_id)?;
    rows.push(StructureRow {
        level,
        number: number.to_owned(),
        name: part.name.clone(),
        revision: revision.id.clone(),
        state: revision.state.clone(),
        qty,
    });
    let bom = project.effective_bom(number, &revision)?;
    let linked = project.bom_revisions(number, &revision)?;
    let children: Vec<ManifestChild> = bom
        .iter()
        .zip(&linked)
        .map(|(entry, (child, child_rev))| ManifestChild {
            number: child.clone(),
            revision: child_rev.clone(),
            qty: entry.qty,
        })
        .collect();
    if seen.insert((number.to_owned(), revision.id.clone())) {
        let released = project
            .history(number)
            .unwrap_or_default()
            .into_iter()
            .rev()
            .find(|event| event.action == HistoryAction::Released && event.revision == revision.id);
        items.push(ManifestItem {
            number: number.to_owned(),
            name: part.name,
            kind: part.kind,
            revision: revision.id.clone(),
            state: revision.state.clone(),
            created: revision.created.clone(),
            released_by: released.as_ref().map(|event| event.user.clone()).unwrap_or_default(),
            released_at: released.map(|event| event.time).unwrap_or_default(),
            files: revision.files.clone(),
            children: children.clone(),
        });
    }
    path.push(number.to_owned());
    for child in &children {
        // Assemblies that (wrongly) contain themselves must not recurse forever.
        if path.contains(&child.number) {
            continue;
        }
        collect(
            project,
            &child.number,
            &child.revision,
            level + 1,
            child.qty,
            path,
            seen,
            items,
            rows,
        )?;
    }
    path.pop();
    Ok(())
}

/// Writes the manifest, its signature (when the project has a `gpg_key`) and the PDF form into
/// the folder of a released revision. Existing release files are replaced. The folder and the
/// files are read-only again afterwards.
pub fn write_release_record(
    project: &Project,
    number: &str,
    revision_id: &str,
) -> Result<ReleaseRecord> {
    let revision = project.revision(number, revision_id)?;
    ensure!(
        revision.state == RevisionState::Released,
        "{number} {revision_id} is not released"
    );
    let directory = project.revision_dir(number, revision_id);
    set_writable(&directory, true)?;
    let result = write_record_files(project, number, revision_id, &directory);
    for name in [FORM_FILE, MANIFEST_FILE, SIGNATURE_FILE] {
        let path = directory.join(name);
        if path.is_file() {
            let _ = set_writable(&path, false);
        }
    }
    set_writable(&directory, false)?;
    result
}

fn write_record_files(
    project: &Project,
    number: &str,
    revision_id: &str,
    directory: &Path,
) -> Result<ReleaseRecord> {
    let (mut manifest, rows) = build_manifest(project, number, revision_id)?;
    let key = project.config.gpg_key.trim().to_owned();
    manifest.signing_key = key.clone();
    let manifest_path = directory.join(MANIFEST_FILE);
    let signature_path = directory.join(SIGNATURE_FILE);
    let form_path = directory.join(FORM_FILE);
    for path in [&manifest_path, &signature_path, &form_path] {
        if path.exists() {
            set_writable(path, true)?;
            fs::remove_file(path)?;
        }
    }
    fs::write(&manifest_path, manifest_text(&manifest)?)
        .with_context(|| format!("writing {}", manifest_path.display()))?;
    let signing = sign_manifest(&key, &manifest_path, &signature_path);
    let manifest_sha256 = Project::hash_file(&manifest_path)?;
    let bytes = render_form(project, &manifest, &rows, &signing, &manifest_sha256)?;
    fs::write(&form_path, bytes).with_context(|| format!("writing {}", form_path.display()))?;
    Ok(ReleaseRecord {
        form: form_path,
        manifest: manifest_path,
        signing,
    })
}

fn manifest_text(manifest: &ReleaseManifest) -> Result<String> {
    Ok(format!(
        "# Release manifest written by rust-edm. Check the signature with\n#   gpg --verify {SIGNATURE_FILE} {MANIFEST_FILE}\n\n{}",
        toml::to_string_pretty(manifest)?
    ))
}

/// Signs a written manifest with `key` (unsigned when it is empty) and checks the signature.
fn sign_manifest(key: &str, manifest_path: &Path, signature_path: &Path) -> Signing {
    if key.is_empty() {
        return Signing::Unsigned;
    }
    match sign(key, manifest_path, signature_path) {
        Ok(()) => match check_signature(manifest_path, signature_path) {
            SignatureCheck::Good {
                fingerprint,
                signer,
            } => Signing::Signed {
                fingerprint,
                signer,
            },
            SignatureCheck::Bad(error) => Signing::Failed(error),
            SignatureCheck::NotSigned => Signing::Failed("no signature was written".to_owned()),
        },
        Err(error) => {
            let _ = fs::remove_file(signature_path);
            Signing::Failed(format!("{error:#}"))
        }
    }
}

fn gpg_program() -> String {
    std::env::var("EDM_GPG")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "gpg".to_owned())
}

/// Signs `manifest` with `key`. gpg asks for the passphrase through its usual pinentry dialog.
fn sign(key: &str, manifest: &Path, signature: &Path) -> Result<()> {
    let output = Command::new(gpg_program())
        .args(["--yes", "--armor", "--detach-sign", "--local-user", key, "--output"])
        .arg(signature)
        .arg(manifest)
        .stdin(Stdio::null())
        .output()
        .context("running gpg (is it installed?)")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let message = stderr
            .lines()
            .filter(|line| !line.trim().is_empty())
            .last()
            .unwrap_or("gpg failed")
            .trim()
            .to_owned();
        bail!("{message}");
    }
    ensure!(signature.is_file(), "gpg wrote no signature");
    Ok(())
}

/// The result of checking a manifest signature.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SignatureCheck {
    NotSigned,
    Good { fingerprint: String, signer: String },
    Bad(String),
}

/// Checks `signature` against `manifest` with gpg's machine-readable status output.
pub fn check_signature(manifest: &Path, signature: &Path) -> SignatureCheck {
    if !signature.is_file() {
        return SignatureCheck::NotSigned;
    }
    let output = match Command::new(gpg_program())
        .args(["--status-fd", "1", "--verify"])
        .arg(signature)
        .arg(manifest)
        .stdin(Stdio::null())
        .output()
    {
        Ok(output) => output,
        Err(error) => return SignatureCheck::Bad(format!("could not run gpg: {error}")),
    };
    let status = String::from_utf8_lossy(&output.stdout);
    let mut good = false;
    let mut fingerprint = String::new();
    let mut signer = String::new();
    let mut problem = None;
    for line in status.lines() {
        let Some(rest) = line.strip_prefix("[GNUPG:] ") else {
            continue;
        };
        let mut fields = rest.splitn(3, ' ');
        let keyword = fields.next().unwrap_or_default();
        let first = fields.next().unwrap_or_default();
        let rest = fields.next().unwrap_or_default();
        match keyword {
            "GOODSIG" => {
                good = true;
                signer = rest.to_owned();
            }
            "VALIDSIG" => fingerprint = first.to_owned(),
            "BADSIG" => problem = Some("the signature does not match the manifest".to_owned()),
            "EXPSIG" | "EXPKEYSIG" => problem = Some("the signing key or signature has expired".to_owned()),
            "REVKEYSIG" => problem = Some("the signing key was revoked".to_owned()),
            "NO_PUBKEY" => problem = Some(format!("the public key {first} is not in your keyring")),
            "ERRSIG" if problem.is_none() => problem = Some("gpg could not check the signature".to_owned()),
            _ => {}
        }
    }
    match problem {
        Some(problem) => SignatureCheck::Bad(problem),
        None if good && output.status.success() => SignatureCheck::Good {
            fingerprint,
            signer,
        },
        None => SignatureCheck::Bad("gpg did not report a good signature".to_owned()),
    }
}

/// The secret keys gpg can sign with, as `(fingerprint, user id)`.
pub fn secret_keys() -> Result<Vec<(String, String)>> {
    let output = Command::new(gpg_program())
        .args(["--list-secret-keys", "--with-colons"])
        .stdin(Stdio::null())
        .output()
        .context("running gpg (is it installed?)")?;
    let text = String::from_utf8_lossy(&output.stdout);
    let mut keys: Vec<(String, String)> = Vec::new();
    let mut expect_primary_fpr = false;
    for line in text.lines() {
        let fields: Vec<&str> = line.split(':').collect();
        match fields.first().copied() {
            Some("sec") => expect_primary_fpr = true,
            Some("ssb") => expect_primary_fpr = false,
            Some("fpr") if expect_primary_fpr => {
                keys.push((fields.get(9).unwrap_or(&"").to_string(), String::new()));
                expect_primary_fpr = false;
            }
            Some("uid") => {
                if let Some(last) = keys.last_mut() {
                    if last.1.is_empty() {
                        last.1 = fields.get(9).unwrap_or(&"").to_string();
                    }
                }
            }
            _ => {}
        }
    }
    Ok(keys)
}

/// The outcome of [`verify_release`].
#[derive(Clone, Debug)]
pub struct VerifyReport {
    pub number: String,
    pub revision: String,
    pub items: usize,
    pub files: usize,
    pub problems: Vec<String>,
    /// Not problems: files added after the release (see [`super::addenda`]).
    pub info: Vec<String>,
    pub signature: SignatureCheck,
}

impl VerifyReport {
    pub fn ok(&self) -> bool {
        self.problems.is_empty() && !matches!(self.signature, SignatureCheck::Bad(_))
    }

    pub fn summary(&self) -> String {
        let files = if self.problems.is_empty() {
            format!(
                "{} files of {} revisions match the release manifest",
                self.files, self.items
            )
        } else {
            format!("{} problem(s) found", self.problems.len())
        };
        let signature = match &self.signature {
            SignatureCheck::NotSigned => "not signed".to_owned(),
            SignatureCheck::Good {
                fingerprint,
                signer,
            } => format!("good signature by {signer} ({fingerprint})"),
            SignatureCheck::Bad(problem) => format!("BAD signature: {problem}"),
        };
        let addenda = if self.info.is_empty() {
            String::new()
        } else {
            format!("; {} file(s) added after release", self.info.len())
        };
        format!(
            "{} {}: {files}; {signature}{addenda}",
            self.number, self.revision
        )
    }
}

/// Checks a released revision against its release manifest: every revision of the tree must
/// still be released, and every file must exist with the checksum the manifest lists (no files
/// added or missing). Then checks the GPG signature, if there is one.
pub fn verify_release(project: &Project, number: &str, revision_id: &str) -> Result<VerifyReport> {
    let directory = project.revision_dir(number, revision_id);
    let manifest_path = directory.join(MANIFEST_FILE);
    ensure!(
        manifest_path.is_file(),
        "{number} {revision_id} has no release manifest; it was released before release forms existed or is not released (create one with Release form)"
    );
    let manifest: ReleaseManifest = super::project::read_toml(&manifest_path)?;
    let mut problems = Vec::new();
    if manifest.number != number || manifest.revision != revision_id {
        problems.push(format!(
            "the manifest is for {} {}, not {number} {revision_id}",
            manifest.number, manifest.revision
        ));
    }
    let mut files = 0;
    let mut info = Vec::new();
    for item in &manifest.items {
        info.extend(super::addenda::addenda_info(project, &item.number, &item.revision));
        let revision = match project.revision(&item.number, &item.revision) {
            Ok(revision) => revision,
            Err(_) => {
                problems.push(format!("{} {} is missing from the project", item.number, item.revision));
                continue;
            }
        };
        if revision.state != RevisionState::Released {
            problems.push(format!(
                "{} {} is {:?}, not Released",
                item.number, item.revision, revision.state
            ));
        }
        let item_dir = project.revision_dir(&item.number, &item.revision);
        for file in &item.files {
            files += 1;
            let path = item_dir.join(&file.name);
            match Project::hash_file(&path) {
                Ok(hash) if hash == file.sha256 => {}
                Ok(_) => problems.push(format!(
                    "{} {}: {} has changed (checksum differs)",
                    item.number, item.revision, file.name
                )),
                Err(_) => problems.push(format!(
                    "{} {}: {} is missing",
                    item.number, item.revision, file.name
                )),
            }
        }
        for file in &revision.files {
            if !item.files.iter().any(|listed| listed.name == file.name) {
                problems.push(format!(
                    "{} {}: {} is not in the release manifest",
                    item.number, item.revision, file.name
                ));
            }
        }
    }
    Ok(VerifyReport {
        number: number.to_owned(),
        revision: revision_id.to_owned(),
        items: manifest.items.len(),
        files,
        problems,
        info,
        signature: check_signature(&manifest_path, &directory.join(SIGNATURE_FILE)),
    })
}

// ---------------------------------------------------------------------------------------------
// PDF form

const MARGIN: f32 = 45.0;
const TOP: f32 = PAGE_HEIGHT - 45.0;
const BOTTOM: f32 = 55.0;
const CONTENT_WIDTH: f32 = PAGE_WIDTH - 2.0 * MARGIN;
const ACCENT: [f32; 3] = [0.78, 0.89, 0.80];
const HEADER_FILL: [f32; 3] = [0.88, 0.92, 0.89];
/// Manufacturing forms get an amber title bar, so they are not mixed up with engineering ones.
const MFG_ACCENT: [f32; 3] = [1.0, 0.88, 0.65];

struct Layout {
    document: PdfDocument,
    y: f32,
}

struct Column {
    title: &'static str,
    width: f32,
    font: Font,
}

fn column(title: &'static str, width: f32, font: Font) -> Column {
    Column { title, width, font }
}

impl Layout {
    fn new() -> Self {
        let mut document = PdfDocument::new();
        document.add_page();
        Self { document, y: TOP }
    }

    fn new_page(&mut self) {
        self.document.add_page();
        self.y = TOP;
    }

    fn ensure(&mut self, height: f32) {
        if self.y - height < BOTTOM {
            self.new_page();
        }
    }

    fn heading(&mut self, text: &str, size: f32) {
        self.ensure(size + 40.0);
        self.y -= size + 6.0;
        self.document.text(MARGIN, self.y, size, Font::Bold, text);
        self.y -= 4.0;
        self.document
            .line(MARGIN, self.y, MARGIN + CONTENT_WIDTH, self.y, 0.6, 0.55);
        self.y -= 4.0;
    }

    fn subheading(&mut self, text: &str) {
        self.ensure(30.0);
        self.y -= 13.0;
        self.document.text(MARGIN, self.y, 9.5, Font::Bold, text);
        self.y -= 3.0;
    }

    fn paragraph(&mut self, text: &str, size: f32, font: Font) {
        for line in wrap_text(text, CONTENT_WIDTH, size, font) {
            self.ensure(size + 3.0);
            self.y -= size + 3.0;
            self.document.text(MARGIN, self.y, size, font, &line);
        }
    }

    fn table(&mut self, columns: &[Column], rows: &[Vec<String>], size: f32) {
        let height = size + 5.0;
        let header = |layout: &mut Layout| {
            layout.y -= height;
            layout.document.fill_rect(
                MARGIN,
                layout.y - 1.5,
                columns.iter().map(|column| column.width).sum(),
                height,
                HEADER_FILL,
            );
            let mut x = MARGIN + 2.0;
            for column in columns {
                layout
                    .document
                    .text(x, layout.y + 2.0, size, Font::Bold, column.title);
                x += column.width;
            }
        };
        self.ensure(2.0 * height + 4.0);
        header(self);
        if rows.is_empty() {
            self.y -= height;
            self.document
                .text(MARGIN + 2.0, self.y + 2.0, size, Font::Regular, "(none)");
        }
        for row in rows {
            if self.y - height < BOTTOM {
                self.new_page();
                header(self);
            }
            self.y -= height;
            let mut x = MARGIN + 2.0;
            for (column, cell) in columns.iter().zip(row) {
                let text = fit_text(cell, column.width - 4.0, size, column.font);
                self.document.text(x, self.y + 2.0, size, column.font, &text);
                x += column.width;
            }
            self.document.line(
                MARGIN,
                self.y - 1.5,
                MARGIN + columns.iter().map(|column| column.width).sum::<f32>(),
                self.y - 1.5,
                0.2,
                0.85,
            );
        }
        self.y -= 4.0;
    }
}

fn state_label(state: &RevisionState) -> &'static str {
    match state {
        RevisionState::InWork => "In work",
        RevisionState::Released => "Released",
        RevisionState::Obsolete => "Obsolete",
    }
}

fn kind_label(kind: &PartKind) -> &'static str {
    match kind {
        PartKind::Part => "Part",
        PartKind::Assembly => "Assembly",
    }
}

fn short_hash(hash: &str) -> &str {
    &hash[..hash.len().min(12)]
}

fn event_details(event: &HistoryEvent) -> String {
    let mut details = Vec::new();
    if !event.comment.is_empty() {
        details.push(event.comment.clone());
    }
    if !event.workspace.is_empty() {
        details.push(format!("workspace {}", event.workspace));
    }
    if !event.files.is_empty() && event.action != HistoryAction::Released {
        details.push(
            event
                .files
                .iter()
                .map(|file| format!("{} {}", file.name, short_hash(&file.sha256)))
                .collect::<Vec<_>>()
                .join(", "),
        );
    }
    details.join("; ")
}

/// Draws the ISO preview of the top revision into a box at the top right of the first page.
fn draw_preview(layout: &mut Layout, path: &Path, x: f32, top: f32, size: f32) {
    let Ok(image) = image::open(path) else {
        return;
    };
    let image = image.thumbnail(600, 600).to_rgba8();
    let (width, height) = image.dimensions();
    if width == 0 || height == 0 {
        return;
    }
    let scale = (size / width as f32).min(size / height as f32);
    let (w, h) = (width as f32 * scale, height as f32 * scale);
    let handle = layout.document.add_image(width, height, image.as_raw());
    layout.document.image(
        handle,
        x + (size - w) / 2.0,
        top - size + (size - h) / 2.0,
        w,
        h,
    );
}

/// Lays out the release form.
pub fn render_form(
    project: &Project,
    manifest: &ReleaseManifest,
    rows: &[StructureRow],
    signing: &Signing,
    manifest_sha256: &str,
) -> Result<Vec<u8>> {
    let mut layout = Layout::new();
    let top = manifest.items.first().context("empty release manifest")?;

    // Title bar.
    layout
        .document
        .fill_rect(MARGIN, TOP - 30.0, CONTENT_WIDTH, 30.0, ACCENT);
    layout
        .document
        .text(MARGIN + 10.0, TOP - 21.0, 17.0, Font::Bold, "Release form");
    let project_label = fit_text(&manifest.project, 250.0, 10.0, Font::Regular);
    let width = super::pdf::text_width(&project_label, 10.0, Font::Regular);
    layout.document.text(
        MARGIN + CONTENT_WIDTH - 10.0 - width,
        TOP - 19.0,
        10.0,
        Font::Regular,
        &project_label,
    );
    layout.y = TOP - 42.0;

    // Summary with the picture beside it.
    let picture_size = 165.0;
    let picture_x = MARGIN + CONTENT_WIDTH - picture_size;
    let summary_top = layout.y;
    draw_preview(
        &mut layout,
        &project
            .revision_dir(&manifest.number, &manifest.revision)
            .join("iso.png"),
        picture_x,
        summary_top,
        picture_size,
    );
    let released_items = manifest
        .items
        .iter()
        .filter(|item| item.state == RevisionState::Released)
        .count();
    let fields: Vec<(&str, String)> = vec![
        ("Part number", manifest.number.clone()),
        ("Name", manifest.name.clone()),
        ("Type", kind_label(&top.kind).to_owned()),
        ("Revision", manifest.revision.clone()),
        ("State", state_label(&top.state).to_owned()),
        ("Created", local_time(&top.created)),
        ("Released by", manifest.released_by.clone()),
        ("Released at", local_time(&manifest.released_at)),
        ("Project", manifest.project.clone()),
        (
            "Released tree",
            format!(
                "{} revisions ({} released)",
                manifest.items.len(),
                released_items
            ),
        ),
    ];
    let label_width = 80.0;
    let value_width = picture_x - MARGIN - label_width - 10.0;
    for (label, value) in &fields {
        layout.y -= 14.0;
        layout
            .document
            .text(MARGIN, layout.y, 9.0, Font::Bold, label);
        let value = fit_text(value, value_width, 9.5, Font::Regular);
        layout
            .document
            .text(MARGIN + label_width, layout.y, 9.5, Font::Regular, &value);
    }
    layout.y = layout.y.min(summary_top - picture_size) - 6.0;
    draw_signature_box(&mut layout, signing, MANIFEST_FILE, manifest_sha256);

    // Structure.
    layout.heading("Released structure", 12.0);
    let structure: Vec<Vec<String>> = rows
        .iter()
        .map(|row| {
            vec![
                row.level.to_string(),
                row.number.clone(),
                format!("{}{}", "    ".repeat(row.level), row.name),
                row.revision.clone(),
                state_label(&row.state).to_owned(),
                row.qty.to_string(),
            ]
        })
        .collect();
    layout.table(
        &[
            column("Level", 35.0, Font::Regular),
            column("Number", 85.0, Font::Regular),
            column("Name", 240.0, Font::Regular),
            column("Rev", 45.0, Font::Regular),
            column("State", 60.0, Font::Regular),
            column("Qty", 40.0, Font::Regular),
        ],
        &structure,
        8.5,
    );

    // One section per revision of the tree.
    for item in &manifest.items {
        layout.heading(
            &format!("{} {} – {}", item.number, item.name, item.revision),
            11.0,
        );
        let released = if item.released_at.is_empty() {
            String::new()
        } else {
            format!(
                ", released by {} at {}",
                item.released_by,
                local_time(&item.released_at)
            )
        };
        layout.paragraph(
            &format!(
                "{} · {} · created {}{released}",
                kind_label(&item.kind),
                state_label(&item.state),
                local_time(&item.created)
            ),
            8.5,
            Font::Regular,
        );

        let revisions: Vec<_> = {
            let all = project.revisions(&item.number).unwrap_or_default();
            let end = all
                .iter()
                .position(|revision| revision.id == item.revision)
                .map_or(all.len(), |index| index + 1);
            all.into_iter().take(end).collect()
        };
        let included: BTreeSet<String> =
            revisions.iter().map(|revision| revision.id.clone()).collect();
        layout.subheading("Revision history");
        let revision_rows: Vec<Vec<String>> = revisions
            .iter()
            .map(|revision| {
                vec![
                    revision.id.clone(),
                    state_label(&revision.state).to_owned(),
                    local_time(&revision.created),
                    revision.comment.clone(),
                ]
            })
            .collect();
        layout.table(
            &[
                column("Rev", 45.0, Font::Regular),
                column("State", 60.0, Font::Regular),
                column("Created", 85.0, Font::Regular),
                column("Comment", 315.0, Font::Regular),
            ],
            &revision_rows,
            8.0,
        );

        layout.subheading("History log");
        let events: Vec<Vec<String>> = project
            .history(&item.number)
            .unwrap_or_default()
            .iter()
            .filter(|event| event.revision.is_empty() || included.contains(&event.revision))
            .map(|event| {
                vec![
                    local_time(&event.time),
                    event.user.clone(),
                    event.action.label().to_owned(),
                    event.revision.clone(),
                    event_details(event),
                ]
            })
            .collect();
        layout.table(
            &[
                column("Time", 80.0, Font::Regular),
                column("User", 70.0, Font::Regular),
                column("Action", 70.0, Font::Regular),
                column("Rev", 35.0, Font::Regular),
                column("Details", 250.0, Font::Regular),
            ],
            &events,
            7.5,
        );

        layout.subheading("Files (SHA-256)");
        let files: Vec<Vec<String>> = item
            .files
            .iter()
            .map(|file| vec![file.name.clone(), file.sha256.clone()])
            .collect();
        layout.table(
            &[
                column("File", 160.0, Font::Regular),
                column("SHA-256", 345.0, Font::Mono),
            ],
            &files,
            7.5,
        );

        if !item.children.is_empty() {
            layout.subheading("Uses");
            let children: Vec<Vec<String>> = item
                .children
                .iter()
                .map(|child| {
                    let name = project
                        .part(&child.number)
                        .map(|part| part.name)
                        .unwrap_or_default();
                    vec![
                        child.number.clone(),
                        name,
                        child.revision.clone(),
                        child.qty.to_string(),
                    ]
                })
                .collect();
            layout.table(
                &[
                    column("Number", 90.0, Font::Regular),
                    column("Name", 270.0, Font::Regular),
                    column("Rev", 60.0, Font::Regular),
                    column("Qty", 40.0, Font::Regular),
                ],
                &children,
                8.0,
            );
        }
    }

    // How to check it.
    layout.heading("Verification", 12.0);
    layout.paragraph(
        &format!(
            "The release manifest {MANIFEST_FILE} in the folder of {} {} lists every file of the released tree with its SHA-256 checksum. Use Verify in the EDM tool (or edm verify) to compare the project files with it.",
            manifest.number, manifest.revision
        ),
        8.5,
        Font::Regular,
    );
    match signing {
        Signing::Signed { .. } => layout.paragraph(
            &format!(
                "The manifest is signed. Anyone can check the signature with: gpg --verify {SIGNATURE_FILE} {MANIFEST_FILE}"
            ),
            8.5,
            Font::Regular,
        ),
        _ => layout.paragraph(
            "The manifest is not signed. Set a GPG key in the project settings to sign future releases.",
            8.5,
            Font::Regular,
        ),
    }

    draw_footers(
        &mut layout,
        &format!(
            "Release form {} {} · {}",
            manifest.number, manifest.revision, manifest.project
        ),
    );
    layout.document.to_bytes()
}

/// Footers on every page, now that the page count is known.
fn draw_footers(layout: &mut Layout, title: &str) {
    let pages = layout.document.page_count();
    let generated = chrono::Local::now().format("%Y-%m-%d %H:%M").to_string();
    for page in 0..pages {
        let left = format!("{title} · generated {generated}");
        layout.document.text_on(
            page,
            MARGIN,
            30.0,
            7.0,
            Font::Regular,
            &fit_text(&left, CONTENT_WIDTH - 70.0, 7.0, Font::Regular),
        );
        let right = format!("Page {} of {pages}", page + 1);
        let width = super::pdf::text_width(&right, 7.0, Font::Regular);
        layout.document.text_on(
            page,
            MARGIN + CONTENT_WIDTH - width,
            30.0,
            7.0,
            Font::Regular,
            &right,
        );
    }
}

/// The signature status box with the manifest checksum.
fn draw_signature_box(layout: &mut Layout, signing: &Signing, manifest_name: &str, manifest_sha256: &str) {
    let signature_lines = wrap_text(
        &format!("Signature: {}", signing.describe()),
        CONTENT_WIDTH - 12.0,
        9.0,
        Font::Bold,
    );
    let box_height = 14.0 * signature_lines.len() as f32 + 16.0;
    let fill = match signing {
        Signing::Signed { .. } => [0.85, 0.94, 0.86],
        Signing::Unsigned => [0.93, 0.93, 0.93],
        Signing::Failed(_) => [0.98, 0.88, 0.85],
    };
    layout.ensure(box_height + 4.0);
    layout
        .document
        .fill_rect(MARGIN, layout.y - box_height, CONTENT_WIDTH, box_height, fill);
    for line in &signature_lines {
        layout.y -= 14.0;
        layout
            .document
            .text(MARGIN + 6.0, layout.y, 9.0, Font::Bold, line);
    }
    layout.y -= 12.0;
    layout.document.text(
        MARGIN + 6.0,
        layout.y,
        7.0,
        Font::Mono,
        &format!("{manifest_name} SHA-256 {manifest_sha256}"),
    );
    layout.y -= 8.0;
}

// ---------------------------------------------------------------------------------------------
// Manufacturing releases (see `core::manufacturing`)

/// The record of a manufacturing release: what production uses, and which engineering release
/// it is based on.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct MfgReleaseManifest {
    pub format: u32,
    pub project: String,
    pub number: String,
    pub name: String,
    /// The manufacturing revision, e.g. `M1.2`.
    pub revision: String,
    /// The engineering revision it is based on, e.g. `B.1`.
    pub engineering: String,
    /// SHA-256 of the engineering release manifest when it has one (ties both records together).
    #[serde(default)]
    pub engineering_manifest_sha256: String,
    pub released_by: String,
    pub released_at: String,
    #[serde(default)]
    pub signing_key: String,
    #[serde(default, rename = "file")]
    pub files: Vec<RevisionFile>,
    #[serde(default, rename = "order_item")]
    pub order_items: Vec<OrderItem>,
}

/// Writes `mfg-release-manifest.toml`, its signature (when the project has a `gpg_key`) and
/// `mfg-release-form.pdf` into the folder of a released manufacturing revision. Existing
/// record files are replaced; the folder and the files are read-only afterwards.
pub fn write_mfg_release_record(project: &Project, number: &str, id: &str) -> Result<ReleaseRecord> {
    let revision = mfg::mfg_revision(project, number, id)?;
    ensure!(
        revision.state != RevisionState::InWork,
        "{number} {id} is not released"
    );
    let directory = mfg::mfg_revision_dir(project, number, id);
    set_writable(&directory, true)?;
    let result = write_mfg_record_files(project, number, &revision, &directory);
    for name in [mfg::MFG_FORM_FILE, mfg::MFG_MANIFEST_FILE, mfg::MFG_SIGNATURE_FILE] {
        let path = directory.join(name);
        if path.is_file() {
            let _ = set_writable(&path, false);
        }
    }
    set_writable(&directory, false)?;
    result
}

fn write_mfg_record_files(
    project: &Project,
    number: &str,
    revision: &MfgRevision,
    directory: &Path,
) -> Result<ReleaseRecord> {
    let part = project.part(number)?;
    let released = project
        .history(number)
        .unwrap_or_default()
        .into_iter()
        .rev()
        .find(|event| event.action == HistoryAction::MfgReleased && event.revision == revision.id);
    let engineering_manifest = project
        .revision_dir(number, &revision.engineering)
        .join(MANIFEST_FILE);
    let key = project.config.gpg_key.trim().to_owned();
    let manifest = MfgReleaseManifest {
        format: 1,
        project: project.config.name.clone(),
        number: number.to_owned(),
        name: part.name.clone(),
        revision: revision.id.clone(),
        engineering: revision.engineering.clone(),
        engineering_manifest_sha256: Project::hash_file(&engineering_manifest).unwrap_or_default(),
        released_by: released.as_ref().map_or_else(|| project.user(), |event| event.user.clone()),
        released_at: released.map_or_else(
            || chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            |event| event.time,
        ),
        signing_key: key.clone(),
        files: revision.files.clone(),
        order_items: revision.order_items.clone(),
    };
    let manifest_path = directory.join(mfg::MFG_MANIFEST_FILE);
    let signature_path = directory.join(mfg::MFG_SIGNATURE_FILE);
    let form_path = directory.join(mfg::MFG_FORM_FILE);
    for path in [&manifest_path, &signature_path, &form_path] {
        if path.exists() {
            set_writable(path, true)?;
            fs::remove_file(path)?;
        }
    }
    let text = format!(
        "# Manufacturing release manifest written by rust-edm. Check the signature with\n#   gpg --verify {} {}\n\n{}",
        mfg::MFG_SIGNATURE_FILE,
        mfg::MFG_MANIFEST_FILE,
        toml::to_string_pretty(&manifest)?
    );
    fs::write(&manifest_path, text).with_context(|| format!("writing {}", manifest_path.display()))?;
    let signing = sign_manifest(&key, &manifest_path, &signature_path);
    let manifest_sha256 = Project::hash_file(&manifest_path)?;
    let bytes = render_mfg_form(project, &part.kind, &part.category, &manifest, &signing, &manifest_sha256)?;
    fs::write(&form_path, bytes).with_context(|| format!("writing {}", form_path.display()))?;
    Ok(ReleaseRecord {
        form: form_path,
        manifest: manifest_path,
        signing,
    })
}

/// Lays out the manufacturing release form.
fn render_mfg_form(
    project: &Project,
    kind: &PartKind,
    category: &str,
    manifest: &MfgReleaseManifest,
    signing: &Signing,
    manifest_sha256: &str,
) -> Result<Vec<u8>> {
    let mut layout = Layout::new();
    layout
        .document
        .fill_rect(MARGIN, TOP - 30.0, CONTENT_WIDTH, 30.0, MFG_ACCENT);
    layout.document.text(
        MARGIN + 10.0,
        TOP - 21.0,
        17.0,
        Font::Bold,
        "Manufacturing release form",
    );
    let project_label = fit_text(&manifest.project, 200.0, 10.0, Font::Regular);
    let width = super::pdf::text_width(&project_label, 10.0, Font::Regular);
    layout.document.text(
        MARGIN + CONTENT_WIDTH - 10.0 - width,
        TOP - 19.0,
        10.0,
        Font::Regular,
        &project_label,
    );
    layout.y = TOP - 42.0;

    let picture_size = 150.0;
    let picture_x = MARGIN + CONTENT_WIDTH - picture_size;
    let summary_top = layout.y;
    draw_preview(
        &mut layout,
        &project
            .revision_dir(&manifest.number, &manifest.engineering)
            .join("iso.png"),
        picture_x,
        summary_top,
        picture_size,
    );
    let engineering_state = project
        .revision(&manifest.number, &manifest.engineering)
        .map(|revision| state_label(&revision.state).to_owned())
        .unwrap_or_else(|_| "missing".to_owned());
    let mut fields: Vec<(&str, String)> = vec![
        ("Part number", manifest.number.clone()),
        ("Name", manifest.name.clone()),
        ("Type", kind_label(kind).to_owned()),
    ];
    if !category.is_empty() {
        fields.push(("Category", category.to_owned()));
    }
    fields.extend([
        ("Mfg revision", manifest.revision.clone()),
        (
            "Based on",
            format!("engineering {} ({engineering_state})", manifest.engineering),
        ),
        (
            "Eng. manifest",
            if manifest.engineering_manifest_sha256.is_empty() {
                "none".to_owned()
            } else {
                short_hash(&manifest.engineering_manifest_sha256).to_owned()
            },
        ),
        ("Released by", manifest.released_by.clone()),
        ("Released at", local_time(&manifest.released_at)),
        ("Project", manifest.project.clone()),
    ]);
    let label_width = 85.0;
    let value_width = picture_x - MARGIN - label_width - 10.0;
    for (label, value) in &fields {
        layout.y -= 14.0;
        layout.document.text(MARGIN, layout.y, 9.0, Font::Bold, label);
        let value = fit_text(value, value_width, 9.5, Font::Regular);
        layout
            .document
            .text(MARGIN + label_width, layout.y, 9.5, Font::Regular, &value);
    }
    layout.y = layout.y.min(summary_top - picture_size) - 6.0;
    draw_signature_box(&mut layout, signing, mfg::MFG_MANIFEST_FILE, manifest_sha256);

    layout.heading("Manufacturing files (SHA-256)", 12.0);
    let files: Vec<Vec<String>> = manifest
        .files
        .iter()
        .map(|file| vec![file.name.clone(), file.sha256.clone()])
        .collect();
    layout.table(
        &[
            column("File", 160.0, Font::Regular),
            column("SHA-256", 345.0, Font::Mono),
        ],
        &files,
        7.5,
    );

    layout.heading("Order items", 12.0);
    let items: Vec<Vec<String>> = manifest
        .order_items
        .iter()
        .map(|item| {
            vec![
                item.qty.to_string(),
                item.standard.clone(),
                item.supplier.clone(),
                item.order_number.clone(),
                if item.note.is_empty() { item.url.clone() } else { item.note.clone() },
            ]
        })
        .collect();
    layout.table(
        &[
            column("Qty", 30.0, Font::Regular),
            column("Standard", 120.0, Font::Regular),
            column("Supplier", 90.0, Font::Regular),
            column("Order number", 110.0, Font::Regular),
            column("Note / URL", 155.0, Font::Regular),
        ],
        &items,
        8.0,
    );

    layout.heading("Manufacturing revisions", 12.0);
    let revisions: Vec<Vec<String>> = mfg::mfg_revisions(project, &manifest.number)
        .unwrap_or_default()
        .into_iter()
        .take_while(|revision| {
            mfg::parse_mfg_id(&revision.id) <= mfg::parse_mfg_id(&manifest.revision)
        })
        .map(|revision| {
            vec![
                revision.id,
                state_label(&revision.state).to_owned(),
                revision.engineering,
                local_time(&revision.created),
                revision.comment,
            ]
        })
        .collect();
    layout.table(
        &[
            column("Rev", 40.0, Font::Regular),
            column("State", 55.0, Font::Regular),
            column("Eng.", 35.0, Font::Regular),
            column("Created", 85.0, Font::Regular),
            column("Comment", 290.0, Font::Regular),
        ],
        &revisions,
        8.0,
    );

    layout.heading("History log", 12.0);
    let events: Vec<Vec<String>> = project
        .history(&manifest.number)
        .unwrap_or_default()
        .iter()
        .filter(|event| {
            mfg::parse_mfg_id(&event.revision).is_some_and(|id| Some(id) <= mfg::parse_mfg_id(&manifest.revision))
        })
        .map(|event| {
            vec![
                local_time(&event.time),
                event.user.clone(),
                event.action.label().to_owned(),
                event.revision.clone(),
                event_details(event),
            ]
        })
        .collect();
    layout.table(
        &[
            column("Time", 80.0, Font::Regular),
            column("User", 70.0, Font::Regular),
            column("Action", 75.0, Font::Regular),
            column("Rev", 35.0, Font::Regular),
            column("Details", 245.0, Font::Regular),
        ],
        &events,
        7.5,
    );

    layout.heading("Verification", 12.0);
    layout.paragraph(
        &format!(
            "The manifest {} in the manufacturing folder of {} {} lists every file with its SHA-256 checksum and the order items. It is based on the engineering release {} (its own release record lies in that revision folder). Use Verify in the EDM tool (or edm mfg-verify) to compare the files with it.",
            mfg::MFG_MANIFEST_FILE,
            manifest.number,
            manifest.revision,
            manifest.engineering
        ),
        8.5,
        Font::Regular,
    );
    draw_footers(
        &mut layout,
        &format!(
            "Manufacturing release form {} {} · {}",
            manifest.number, manifest.revision, manifest.project
        ),
    );
    layout.document.to_bytes()
}

/// Checks a released manufacturing revision against its manifest: every listed file must exist
/// unchanged, no file may be added, and the engineering revision it is based on is reported
/// when it is no longer released. Then checks the signature.
pub fn verify_mfg_release(project: &Project, number: &str, id: &str) -> Result<VerifyReport> {
    let directory = mfg::mfg_revision_dir(project, number, id);
    let manifest_path = directory.join(mfg::MFG_MANIFEST_FILE);
    ensure!(
        manifest_path.is_file(),
        "{number} {id} has no manufacturing release manifest; it is not released"
    );
    let manifest: MfgReleaseManifest = super::project::read_toml(&manifest_path)?;
    let revision = mfg::mfg_revision(project, number, id)?;
    let mut problems = Vec::new();
    let mut info = Vec::new();
    if manifest.number != number || manifest.revision != id {
        problems.push(format!(
            "the manifest is for {} {}, not {number} {id}",
            manifest.number, manifest.revision
        ));
    }
    if revision.state == RevisionState::InWork {
        problems.push(format!("{number} {id} is in work, not released"));
    }
    for file in &manifest.files {
        match Project::hash_file(directory.join(&file.name)) {
            Ok(hash) if hash == file.sha256 => {}
            Ok(_) => problems.push(format!("{number} {id}: {} has changed (checksum differs)", file.name)),
            Err(_) => problems.push(format!("{number} {id}: {} is missing", file.name)),
        }
    }
    for file in &revision.files {
        if !manifest.files.iter().any(|listed| listed.name == file.name) {
            problems.push(format!("{number} {id}: {} is not in the release manifest", file.name));
        }
    }
    if revision.order_items != manifest.order_items {
        problems.push(format!("{number} {id}: the order items differ from the release manifest"));
    }
    match project.revision(number, &manifest.engineering) {
        Ok(engineering) if engineering.state == RevisionState::Released => {}
        Ok(engineering) => info.push(format!(
            "warning: the engineering revision {} it is based on is {}",
            manifest.engineering,
            state_label(&engineering.state)
        )),
        Err(_) => problems.push(format!(
            "the engineering revision {} it is based on is missing",
            manifest.engineering
        )),
    }
    info.extend(super::addenda::addenda_info(project, number, id));
    Ok(VerifyReport {
        number: number.to_owned(),
        revision: id.to_owned(),
        items: 1,
        files: manifest.files.len(),
        problems,
        info,
        signature: check_signature(&manifest_path, &directory.join(mfg::MFG_SIGNATURE_FILE)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::model::ProjectConfig;

    fn sc_with_links(links: &[&str]) -> Vec<u8> {
        use std::io::Write;
        let links: serde_json::Map<String, serde_json::Value> = links
            .iter()
            .enumerate()
            .map(|(index, path)| {
                (
                    format!("link{index}"),
                    serde_json::json!({ "path": path, "file_sha256": "" }),
                )
            })
            .collect();
        let occurrences: Vec<serde_json::Value> = (0..links.len())
            .map(|index| serde_json::json!({ "component": format!("link{index}") }))
            .collect();
        let document = serde_json::json!({
            "metadata": {},
            "links": links,
            "occurrences": occurrences,
            "features": [],
        });
        let mut buffer = std::io::Cursor::new(Vec::new());
        let mut zip = zip::ZipWriter::new(&mut buffer);
        zip.start_file("document.json", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(document.to_string().as_bytes()).unwrap();
        zip.finish().unwrap();
        buffer.into_inner()
    }

    #[test]
    fn release_writes_manifest_and_form_for_the_whole_tree_and_verifies() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let config = ProjectConfig {
            user: "Norm Tester".to_owned(),
            ..ProjectConfig::default()
        };
        let project = Project::initialize(temp.path().join("project"), config)?;
        let bolt_file = temp.path().join("bolt.sc");
        fs::write(&bolt_file, sc_with_links(&[]))?;
        let bolt = project.create_part("Bolt", PartKind::Part, "TEL-0001_bolt", "", &[bolt_file])?;
        let nut_file = temp.path().join("nut.sc");
        fs::write(&nut_file, sc_with_links(&[]))?;
        let nut = project.create_part("Mutter Ü", PartKind::Part, "TEL-0002_nut", "", &[nut_file])?;
        let assembly_file = temp.path().join("set.sc");
        fs::write(
            &assembly_file,
            sc_with_links(&[
                "../../TEL-0001/A.1/model.sc",
                "../../TEL-0001/A.1/model.sc",
                "../../TEL-0002/A.1/model.sc",
            ]),
        )?;
        let assembly = project.create_part(
            "Bolt set",
            PartKind::Assembly,
            "TEL-0003_bolt_set",
            "",
            &[assembly_file],
        )?;

        let outcome = project.release_tree(&assembly.number, "A.1", true)?;
        assert_eq!(outcome.released.len(), 3);
        let record = outcome.record.map_err(anyhow::Error::msg)?;
        assert_eq!(record.signing, Signing::Unsigned);
        let directory = project.revision_dir(&assembly.number, "A.1");
        assert!(directory.join(FORM_FILE).is_file());
        assert!(!directory.join(SIGNATURE_FILE).exists());
        assert!(fs::metadata(&directory)?.permissions().readonly());
        assert!(fs::metadata(directory.join(FORM_FILE))?.permissions().readonly());
        // Only the top of the tree gets a form.
        assert!(!project.revision_dir(&bolt.number, "A.1").join(FORM_FILE).exists());

        let manifest: ReleaseManifest = crate::core::project::read_toml(&record.manifest)?;
        assert_eq!(manifest.released_by, "Norm Tester");
        assert_eq!(manifest.items.len(), 3);
        assert_eq!(manifest.items[0].number, assembly.number);
        assert_eq!(
            manifest.items[0].children,
            vec![
                ManifestChild {
                    number: bolt.number.clone(),
                    revision: "A.1".to_owned(),
                    qty: 2
                },
                ManifestChild {
                    number: nut.number.clone(),
                    revision: "A.1".to_owned(),
                    qty: 1
                },
            ]
        );
        assert!(manifest.items.iter().all(|item| item.released_by == "Norm Tester"));
        let pdf = fs::read(&record.form)?;
        let text = String::from_utf8_lossy(&pdf);
        assert!(pdf.starts_with(b"%PDF-1.4"));
        assert!(text.contains("Release form"));
        assert!(text.contains("Mutter \\334"));
        assert!(text.contains(&manifest.items[1].files[0].sha256));

        // The history log has the creation and the release of every part.
        let history = project.history(&bolt.number)?;
        assert_eq!(history[0].action, HistoryAction::Created);
        assert_eq!(history.last().unwrap().action, HistoryAction::Released);
        assert_eq!(history.last().unwrap().user, "Norm Tester");

        let report = verify_release(&project, &assembly.number, "A.1")?;
        assert!(report.ok(), "{:?}", report.problems);
        assert_eq!(report.items, 3);
        assert_eq!(report.signature, SignatureCheck::NotSigned);

        // A file changed behind the tool's back is found.
        let model = project.revision_dir(&nut.number, "A.1").join("model.sc");
        set_writable(&model, true)?;
        fs::write(&model, b"tampered")?;
        let report = verify_release(&project, &assembly.number, "A.1")?;
        assert!(!report.ok());
        assert!(report.problems[0].contains("model.sc has changed"));
        assert!(verify_release(&project, &bolt.number, "A.1").is_err());
        Ok(())
    }

    #[test]
    fn a_failing_signer_still_releases_with_an_unsigned_form() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let config = ProjectConfig {
            gpg_key: "0000000000000000000000000000000000000000".to_owned(),
            ..ProjectConfig::default()
        };
        let project = Project::initialize(temp.path().join("project"), config)?;
        let file = temp.path().join("bolt.sc");
        fs::write(&file, sc_with_links(&[]))?;
        let bolt = project.create_part("Bolt", PartKind::Part, "TEL-0001_bolt", "", &[file])?;
        // No secret key has this fingerprint, so gpg (installed or not) cannot sign.
        let outcome = project.release_tree(&bolt.number, "A.1", false)?;
        assert_eq!(project.revision(&bolt.number, "A.1")?.state, RevisionState::Released);
        let record = outcome.record.map_err(anyhow::Error::msg)?;
        assert!(matches!(record.signing, Signing::Failed(_)), "{:?}", record.signing);
        assert!(record.warning().is_some());
        assert!(record.form.is_file());
        assert!(!project.revision_dir(&bolt.number, "A.1").join(SIGNATURE_FILE).exists());
        Ok(())
    }
}
