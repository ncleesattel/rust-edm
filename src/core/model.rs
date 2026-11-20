use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProjectConfig {
    pub name: String,
    pub number_prefix: String,
    pub number_digits: usize,
    #[serde(default = "default_solidcraft_cli")]
    pub solidcraft_cli: String,
    #[serde(default)]
    pub solidcraft_app: String,
    /// Name recorded in the history log and on release forms; the login name when empty.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub user: String,
    /// GPG key (fingerprint or id) that signs release manifests; unsigned when empty.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub gpg_key: String,
    /// PrusaSlicer command line for the manufacturing work folder; found automatically when empty.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub prusaslicer: String,
}

impl Default for ProjectConfig {
    fn default() -> Self {
        Self {
            name: "EDM Project".to_owned(),
            number_prefix: "TEL".to_owned(),
            number_digits: 4,
            solidcraft_cli: "solidcraft-cli".to_owned(),
            solidcraft_app: String::new(),
            user: String::new(),
            gpg_key: String::new(),
            prusaslicer: String::new(),
        }
    }
}

fn default_solidcraft_cli() -> String {
    "solidcraft-cli".to_owned()
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PartKind {
    Part,
    Assembly,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Part {
    pub number: String,
    pub name: String,
    pub kind: PartKind,
    pub file_stem: String,
    #[serde(default)]
    pub description: String,
    /// Free tag to group parts, e.g. `tool` or `rig` for manufacturing aids; empty for none.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub category: String,
    /// Set for a part copied from another project (see `core::external`): that project owns it
    /// and its release states; this project only holds copies of its released revisions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<PartOrigin>,
}

/// Categories offered in the GUI and CLI help; any other text works as well.
pub const SUGGESTED_CATEGORIES: &[&str] = &["tool", "rig"];

impl Part {
    pub fn is_external(&self) -> bool {
        self.origin.is_some()
    }

    /// Whether the part has `category` (case-insensitive; an empty filter matches every part).
    pub fn has_category(&self, category: &str) -> bool {
        let category = category.trim();
        category.is_empty() || self.category.eq_ignore_ascii_case(category)
    }
}

/// Where an external part comes from, and which of its releases this project uses.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PartOrigin {
    /// The source project's folder (canonical path).
    pub project: String,
    pub project_name: String,
    /// The revision in use here, e.g. `B.1`; it is what "latest" means for this part.
    pub revision: String,
    /// When the part was first copied (RFC 3339).
    #[serde(default)]
    pub imported: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "PascalCase")]
pub enum RevisionState {
    InWork,
    Released,
    Obsolete,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RevisionFile {
    pub name: String,
    pub sha256: String,
}

/// A file added to a released (or obsolete) revision afterwards, without revising it. Stored
/// beside the revision in `parts/<number>/addenda/<revision>/`, so the signed release folder
/// stays unchanged (see `core::addenda`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Addendum {
    pub name: String,
    pub sha256: String,
    /// When it was added (RFC 3339).
    pub added: String,
    pub user: String,
    #[serde(default)]
    pub note: String,
}

/// A manufacturing revision (`M1.1`, `M1.2`, `M2.1`, …) of a part: the files and order data
/// production needs (STL/GCODE/3MF for printing, STEP for CNC shops, standard parts to buy),
/// based on one released engineering revision. Stored in `parts/<number>/mfg/<id>/mfg.toml`
/// (see `core::manufacturing`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct MfgRevision {
    pub id: String,
    /// The engineering revision it is based on, e.g. `B.1`; released when it was created.
    pub engineering: String,
    pub state: RevisionState,
    pub created: String,
    #[serde(default)]
    pub comment: String,
    #[serde(default)]
    pub files: Vec<RevisionFile>,
    #[serde(default, rename = "order_item")]
    pub order_items: Vec<OrderItem>,
}

/// Something to order for a part: a standard part or a whole part from a supplier
/// (e.g. `DIN 912 M3x8` at Reichelt, order number `SKS M3X8-200`).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct OrderItem {
    pub supplier: String,
    pub order_number: String,
    /// Standard designation, e.g. `DIN 912 M3x8` or `ISO 4762`.
    #[serde(default)]
    pub standard: String,
    #[serde(default)]
    pub qty: u32,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub note: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct BomEntry {
    pub number: String,
    pub qty: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Revision {
    pub id: String,
    pub state: RevisionState,
    pub created: String,
    #[serde(default)]
    pub comment: String,
    #[serde(default)]
    pub files: Vec<RevisionFile>,
    #[serde(default)]
    pub bom: Vec<BomEntry>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Baseline {
    pub name: String,
    pub created: String,
    pub parts: Vec<BaselinePart>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct BaselinePart {
    pub number: String,
    pub revision: String,
}
