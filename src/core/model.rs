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
    /// Set for a part copied from another project (see `core::external`): that project owns it
    /// and its release states; this project only holds copies of its released revisions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<PartOrigin>,
}

impl Part {
    pub fn is_external(&self) -> bool {
        self.origin.is_some()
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
