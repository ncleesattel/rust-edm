//! A small reader for STEP (ISO 10303-21) files: enough to find the product structure of an
//! assembly (AP203/AP214/AP242 `NEXT_ASSEMBLY_USAGE_OCCURRENCE` with placements) and to write the
//! geometry of one part out as a STEP file of its own.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fmt::Write as _,
    fs,
    path::Path,
};

use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};

/// A parameter value of a STEP entity.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Ref(u64),
    /// A string as written in the file, with its `''` and `\X\` escapes still in place.
    Str(String),
    Num(f64),
    Enum(String),
    List(Vec<Value>),
    Typed(String, Vec<Value>),
    Unset,
    Derived,
}

impl Value {
    fn as_ref(&self) -> Option<u64> {
        match self {
            Value::Ref(id) => Some(*id),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<String> {
        match self {
            Value::Str(raw) => Some(decode_string(raw)),
            _ => None,
        }
    }

    fn as_numbers(&self) -> Option<Vec<f64>> {
        match self {
            Value::List(values) => values
                .iter()
                .map(|value| match value {
                    Value::Num(number) => Some(*number),
                    _ => None,
                })
                .collect(),
            _ => None,
        }
    }

    fn collect_refs(&self, refs: &mut Vec<u64>) {
        match self {
            Value::Ref(id) => refs.push(*id),
            Value::List(values) | Value::Typed(_, values) => {
                for value in values {
                    value.collect_refs(refs);
                }
            }
            _ => {}
        }
    }
}

/// One `#id=...;` instance. Complex instances `(A(..) B(..))` have one record per type.
#[derive(Debug, Clone)]
pub struct Entity {
    /// The text after `=`, without comments.
    pub text: String,
    pub records: Vec<(String, Vec<Value>)>,
    pub refs: Vec<u64>,
}

impl Entity {
    /// The type of a simple instance, or the first type of a complex one.
    pub fn kind(&self) -> &str {
        self.records.first().map_or("", |(name, _)| name.as_str())
    }

    fn is_simple(&self, kind: &str) -> bool {
        self.records.len() == 1 && self.records[0].0 == kind
    }

    fn record(&self, kind: &str) -> Option<&[Value]> {
        self.records
            .iter()
            .find(|(name, _)| name == kind)
            .map(|(_, values)| values.as_slice())
    }

    fn arg(&self, kind: &str, index: usize) -> Option<&Value> {
        self.record(kind)?.get(index)
    }
}

pub struct StepFile {
    /// Everything before the `DATA;` section, kept for the files written by [`StepFile::extract_part`].
    header: String,
    pub entities: BTreeMap<u64, Entity>,
    /// Shape representations linked without a transform (`SHAPE_REPRESENTATION_RELATIONSHIP`).
    shape_links: Vec<(u64, u64)>,
}

/// A rigid placement: a row-major 3×4 matrix (rotation and translation in mm).
pub type Matrix = [[f64; 4]; 3];

pub const IDENTITY: Matrix = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 0.0],
];

/// The product structure of a STEP file, with nodes ordered so that children come before the
/// assemblies that use them.
#[derive(Debug, Clone)]
pub struct StepStructure {
    pub nodes: Vec<StepNode>,
    /// Top-level nodes (products that no assembly uses).
    pub roots: Vec<usize>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct StepNode {
    pub name: String,
    pub description: String,
    /// The `PRODUCT_DEFINITION` whose geometry or structure this node takes.
    pub definition: u64,
    /// Every `PRODUCT_DEFINITION` merged into this node (identical copies), `definition` first.
    pub copies: Vec<u64>,
    pub children: Vec<StepChild>,
    /// The node stands for the solids an assembly has of its own, next to its components.
    pub own_bodies: bool,
    /// The node is this one solid of a multi-body product (`definition`), split off by
    /// [`StepFile::structure_with`]; it sits at the origin of that product.
    pub body: Option<u64>,
}

impl StepNode {
    pub fn is_assembly(&self) -> bool {
        !self.children.is_empty()
    }
}

#[derive(Debug, Clone)]
pub struct StepChild {
    pub node: usize,
    /// Where the child sits in the parent's coordinates.
    pub transform: Matrix,
}

impl StepStructure {
    /// Quantities of each child of `node`, in the order the children first appear.
    pub fn quantities(&self, node: usize) -> Vec<(usize, u32)> {
        let mut quantities: Vec<(usize, u32)> = Vec::new();
        for child in &self.nodes[node].children {
            match quantities.iter_mut().find(|(index, _)| *index == child.node) {
                Some((_, qty)) => *qty += 1,
                None => quantities.push((child.node, 1)),
            }
        }
        quantities
    }

    /// Only `root` and everything below it, e.g. to import one sub-assembly of a large file. The
    /// nodes keep their children-first order; `root` becomes the only top-level node (placed at
    /// the origin). Warnings are kept.
    pub fn subtree(&self, root: usize) -> Result<StepStructure> {
        ensure!(root < self.nodes.len(), "no product with index {root} in the STEP structure");
        let mut keep = BTreeSet::new();
        let mut stack = vec![root];
        while let Some(node) = stack.pop() {
            if keep.insert(node) {
                stack.extend(self.nodes[node].children.iter().map(|child| child.node));
            }
        }
        let new_index: BTreeMap<usize, usize> =
            keep.iter().enumerate().map(|(new, &old)| (old, new)).collect();
        let nodes = keep
            .iter()
            .map(|&old| {
                let mut node = self.nodes[old].clone();
                for child in &mut node.children {
                    child.node = new_index[&child.node];
                }
                node
            })
            .collect();
        Ok(StepStructure {
            nodes,
            roots: vec![new_index[&root]],
            warnings: self.warnings.clone(),
        })
    }

    /// The node index of the product called `name` (case-insensitive); assemblies are preferred
    /// over parts of the same name.
    pub fn find(&self, name: &str) -> Option<usize> {
        let matches = |node: &StepNode| node.name.eq_ignore_ascii_case(name.trim());
        self.nodes
            .iter()
            .position(|node| node.is_assembly() && matches(node))
            .or_else(|| self.nodes.iter().position(matches))
    }

    pub fn part_count(&self) -> usize {
        self.nodes.iter().filter(|node| !node.is_assembly()).count()
    }

    pub fn assembly_count(&self) -> usize {
        self.nodes.iter().filter(|node| node.is_assembly()).count()
    }

    /// The structure as indented lines, e.g. `  Wippe_Assy ×3`, for previews and reports.
    pub fn outline(&self) -> Vec<(usize, usize, u32)> {
        fn visit(
            structure: &StepStructure,
            node: usize,
            level: usize,
            qty: u32,
            lines: &mut Vec<(usize, usize, u32)>,
        ) {
            lines.push((level, node, qty));
            for (child, qty) in structure.quantities(node) {
                visit(structure, child, level + 1, qty, lines);
            }
        }
        let mut lines = Vec::new();
        for &root in &self.roots {
            visit(self, root, 0, 1, &mut lines);
        }
        lines
    }
}

impl StepFile {
    pub fn read(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let bytes = fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        // STEP files are 8-bit text; mapping bytes to chars one-to-one keeps them intact.
        let text: String = bytes.iter().map(|&byte| byte as char).collect();
        Self::parse(&text).with_context(|| format!("reading STEP file {}", path.display()))
    }

    pub fn parse(text: &str) -> Result<Self> {
        let statements = split_statements(text);
        let data_index = statements
            .iter()
            .position(|(_, statement)| statement.trim().eq_ignore_ascii_case("DATA"))
            .context("no DATA section: not a STEP file")?;
        ensure!(
            statements
                .first()
                .is_some_and(|(_, statement)| statement.trim().starts_with("ISO-10303-21")),
            "not a STEP file (ISO-10303-21 missing)"
        );
        let header = text[..statements[data_index].0].trim_end().to_owned() + "\n";
        let mut entities = BTreeMap::new();
        for (_, statement) in &statements[data_index + 1..] {
            let statement = statement.trim();
            if statement.eq_ignore_ascii_case("ENDSEC") {
                break;
            }
            let Some(rest) = statement.strip_prefix('#') else {
                continue;
            };
            let Some((id, body)) = rest.split_once('=') else {
                bail!("malformed entity: {}", truncate(statement));
            };
            let id: u64 = id
                .trim()
                .parse()
                .with_context(|| format!("bad entity id in {}", truncate(statement)))?;
            let body = body.trim().to_owned();
            let records = Parser::new(&body)
                .records()
                .with_context(|| format!("parsing #{id}"))?;
            let mut refs = Vec::new();
            for (_, values) in &records {
                for value in values {
                    value.collect_refs(&mut refs);
                }
            }
            entities.insert(
                id,
                Entity {
                    text: body,
                    records,
                    refs,
                },
            );
        }
        ensure!(!entities.is_empty(), "the STEP file has no entities");
        let mut shape_links = Vec::new();
        for entity in entities.values() {
            if entity.record("REPRESENTATION_RELATIONSHIP_WITH_TRANSFORMATION").is_some() {
                continue;
            }
            if entity.record("SHAPE_REPRESENTATION_RELATIONSHIP").is_none() {
                continue;
            }
            let values = entity
                .record("SHAPE_REPRESENTATION_RELATIONSHIP")
                .filter(|values| values.len() >= 4)
                .or_else(|| entity.record("REPRESENTATION_RELATIONSHIP"));
            let Some(values) = values else { continue };
            if let (Some(rep_1), Some(rep_2)) = (
                values.get(2).and_then(Value::as_ref),
                values.get(3).and_then(Value::as_ref),
            ) {
                shape_links.push((rep_1, rep_2));
            }
        }
        Ok(Self {
            header,
            entities,
            shape_links,
        })
    }

    fn entity(&self, id: u64) -> Option<&Entity> {
        self.entities.get(&id)
    }

    fn of_kind<'a>(&'a self, kind: &'a str) -> impl Iterator<Item = (u64, &'a Entity)> + 'a {
        self.entities
            .iter()
            .filter(move |(_, entity)| entity.records.iter().any(|(name, _)| name == kind))
            .map(|(id, entity)| (*id, entity))
    }

    /// Millimetres per length unit of the file (the first length unit declared).
    pub fn length_unit_mm(&self) -> f64 {
        for (_, entity) in self.of_kind("LENGTH_UNIT") {
            if let Some(values) = entity.record("SI_UNIT") {
                let prefix = match values.first() {
                    Some(Value::Enum(prefix)) => prefix.as_str(),
                    _ => "",
                };
                return match prefix {
                    "MILLI" => 1.0,
                    "CENTI" => 10.0,
                    "DECI" => 100.0,
                    "MICRO" => 0.001,
                    "KILO" => 1_000_000.0,
                    _ => 1000.0,
                };
            }
            if let Some(name) = entity
                .arg("CONVERSION_BASED_UNIT", 0)
                .and_then(Value::as_str)
            {
                return match name.to_ascii_uppercase().as_str() {
                    "INCH" => 25.4,
                    "FOOT" => 304.8,
                    _ => 1.0,
                };
            }
        }
        1.0
    }

    /// Reads the assembly structure. With `merge_identical`, products whose names only differ by
    /// a copy suffix (`_1`, ` (1)`, `(Spiegeln)`, ` v1`, see [`match_name`]) and that have the
    /// same solid geometry or the same components in the same places (as some CAD systems write
    /// each copy of a component) become one node.
    pub fn structure(&self, merge_identical: bool) -> Result<StepStructure> {
        self.structure_with(merge_identical, false)
    }

    /// [`StepFile::structure`]; with `split_bodies`, a product whose shape holds several solids
    /// (as Fusion writes a design with several bodies) becomes an assembly with one part per
    /// solid, named after the solid and placed at the origin.
    pub fn structure_with(&self, merge_identical: bool, split_bodies: bool) -> Result<StepStructure> {
        let mut warnings = Vec::new();
        let unit = self.length_unit_mm();
        // PRODUCT_DEFINITION → (PRODUCT id, PRODUCT name)
        let mut definitions: BTreeMap<u64, (String, String)> = BTreeMap::new();
        for (id, entity) in self.of_kind("PRODUCT_DEFINITION") {
            if !entity.is_simple("PRODUCT_DEFINITION") {
                continue;
            }
            let product = entity
                .arg("PRODUCT_DEFINITION", 2)
                .and_then(Value::as_ref)
                .and_then(|formation| self.entity(formation))
                .and_then(|formation| formation.records.first())
                .and_then(|(_, values)| values.get(2))
                .and_then(Value::as_ref)
                .and_then(|product| self.entity(product))
                .and_then(|product| product.record("PRODUCT"));
            let (product_id, product_name) = match product {
                Some(values) => (
                    values.first().and_then(Value::as_str).unwrap_or_default(),
                    values.get(1).and_then(Value::as_str).unwrap_or_default(),
                ),
                None => (
                    entity
                        .arg("PRODUCT_DEFINITION", 0)
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                    String::new(),
                ),
            };
            definitions.insert(id, (product_id, product_name));
        }
        ensure!(
            !definitions.is_empty(),
            "the STEP file has no products (PRODUCT_DEFINITION)"
        );
        // PRODUCT_DEFINITION_SHAPE → what it describes (a product definition or an occurrence)
        let mut shape_of: HashMap<u64, u64> = HashMap::new();
        for (id, entity) in self.of_kind("PRODUCT_DEFINITION_SHAPE") {
            if let Some(definition) = entity
                .arg("PRODUCT_DEFINITION_SHAPE", 2)
                .and_then(Value::as_ref)
            {
                shape_of.insert(id, definition);
            }
        }
        // product definition → shape representation
        let mut representation: HashMap<u64, u64> = HashMap::new();
        for (_, entity) in self.of_kind("SHAPE_DEFINITION_REPRESENTATION") {
            let shape = entity
                .arg("SHAPE_DEFINITION_REPRESENTATION", 0)
                .and_then(Value::as_ref);
            let used = entity
                .arg("SHAPE_DEFINITION_REPRESENTATION", 1)
                .and_then(Value::as_ref);
            if let (Some(shape), Some(used)) = (shape, used) {
                if let Some(definition) = shape_of.get(&shape) {
                    representation.entry(*definition).or_insert(used);
                }
            }
        }
        // occurrence → placement in its parent
        let mut placements: HashMap<u64, u64> = HashMap::new();
        for (_, entity) in self.of_kind("CONTEXT_DEPENDENT_SHAPE_REPRESENTATION") {
            let relation = entity
                .arg("CONTEXT_DEPENDENT_SHAPE_REPRESENTATION", 0)
                .and_then(Value::as_ref);
            let shape = entity
                .arg("CONTEXT_DEPENDENT_SHAPE_REPRESENTATION", 1)
                .and_then(Value::as_ref);
            if let (Some(relation), Some(shape)) = (relation, shape) {
                if let Some(occurrence) = shape_of.get(&shape) {
                    placements.insert(*occurrence, relation);
                }
            }
        }
        // parent definition → [(child definition, transform)]
        let mut children: BTreeMap<u64, Vec<(u64, Matrix)>> = BTreeMap::new();
        let mut used = BTreeSet::new();
        for (id, entity) in self.of_kind("NEXT_ASSEMBLY_USAGE_OCCURRENCE") {
            let relating = entity
                .arg("NEXT_ASSEMBLY_USAGE_OCCURRENCE", 3)
                .and_then(Value::as_ref);
            let related = entity
                .arg("NEXT_ASSEMBLY_USAGE_OCCURRENCE", 4)
                .and_then(Value::as_ref);
            let (Some(parent), Some(child)) = (relating, related) else {
                continue;
            };
            if !definitions.contains_key(&parent) || !definitions.contains_key(&child) {
                warnings.push(format!("occurrence #{id} links unknown products; skipped"));
                continue;
            }
            let transform = match placements.get(&id) {
                Some(relation) => {
                    match self.placement(*relation, representation.get(&child).copied(), unit) {
                        Ok(transform) => transform,
                        Err(error) => {
                            warnings.push(format!(
                                "placement of occurrence #{id}: {error:#}; placed at the origin"
                            ));
                            IDENTITY
                        }
                    }
                }
                None => {
                    warnings.push(format!(
                        "occurrence #{id} has no placement; placed at the origin"
                    ));
                    IDENTITY
                }
            };
            children.entry(parent).or_default().push((child, transform));
            used.insert(child);
        }
        let roots: Vec<u64> = definitions
            .keys()
            .copied()
            .filter(|id| !used.contains(id))
            .collect();
        ensure!(
            !roots.is_empty(),
            "the assembly structure has no top level (every product is used by another)"
        );

        let mut builder = Builder {
            file: self,
            definitions: &definitions,
            representation: &representation,
            children: &children,
            merge_identical,
            split_bodies,
            keys: HashMap::new(),
            node_of_key: HashMap::new(),
            nodes: Vec::new(),
            visiting: BTreeSet::new(),
            warnings,
        };
        let mut root_nodes = Vec::new();
        for root in roots {
            if let Some(node) = builder.build(root)? {
                if !root_nodes.contains(&node) {
                    root_nodes.push(node);
                }
            }
        }
        let Builder {
            nodes, warnings, ..
        } = builder;
        ensure!(!nodes.is_empty(), "the STEP file has no parts with solid geometry");
        Ok(StepStructure {
            nodes,
            roots: root_nodes,
            warnings,
        })
    }

    /// The transform of a `REPRESENTATION_RELATIONSHIP_WITH_TRANSFORMATION`, child to parent.
    fn placement(&self, relation: u64, child_representation: Option<u64>, unit: f64) -> Result<Matrix> {
        let relation = self.entity(relation).context("placement missing")?;
        let rep_1 = relation
            .arg("REPRESENTATION_RELATIONSHIP", 2)
            .and_then(Value::as_ref);
        let rep_2 = relation
            .arg("REPRESENTATION_RELATIONSHIP", 3)
            .and_then(Value::as_ref);
        let transformation = relation
            .arg("REPRESENTATION_RELATIONSHIP_WITH_TRANSFORMATION", 0)
            .and_then(Value::as_ref)
            .context("no transformation")?;
        let transformation = self
            .entity(transformation)
            .context("transformation missing")?;
        // rep_1 is normally the child's representation; some writers swap them.
        let reversed = child_representation.is_some() && child_representation == rep_2 && rep_1 != rep_2;
        let matrix = if let Some(values) = transformation.record("ITEM_DEFINED_TRANSFORMATION") {
            let item_1 = self.axis_placement(values.get(2).and_then(Value::as_ref), unit)?;
            let item_2 = self.axis_placement(values.get(3).and_then(Value::as_ref), unit)?;
            if reversed {
                multiply(&item_1, &invert(&item_2))
            } else {
                multiply(&item_2, &invert(&item_1))
            }
        } else if let Some(values) = transformation.record("CARTESIAN_TRANSFORMATION_OPERATOR_3D") {
            let direction = |index: usize| {
                values
                    .get(index)
                    .and_then(Value::as_ref)
                    .and_then(|id| self.direction(id))
            };
            let origin = values
                .get(3)
                .and_then(Value::as_ref)
                .and_then(|id| self.point(id))
                .unwrap_or([0.0; 3]);
            let z = direction(5).unwrap_or([0.0, 0.0, 1.0]);
            let x = direction(1).unwrap_or([1.0, 0.0, 0.0]);
            let matrix = frame(scale(origin, unit), z, x);
            if reversed { invert(&matrix) } else { matrix }
        } else {
            bail!("unsupported transformation {}", transformation.kind());
        };
        ensure!(
            determinant(&matrix) > 0.0,
            "mirrored placements are not supported"
        );
        Ok(matrix)
    }

    fn axis_placement(&self, id: Option<u64>, unit: f64) -> Result<Matrix> {
        let id = id.context("placement item missing")?;
        let entity = self.entity(id).context("placement item missing")?;
        let values = entity
            .record("AXIS2_PLACEMENT_3D")
            .with_context(|| format!("#{id} is {}, not AXIS2_PLACEMENT_3D", entity.kind()))?;
        let origin = values
            .get(1)
            .and_then(Value::as_ref)
            .and_then(|id| self.point(id))
            .unwrap_or([0.0; 3]);
        let z = values
            .get(2)
            .and_then(Value::as_ref)
            .and_then(|id| self.direction(id))
            .unwrap_or([0.0, 0.0, 1.0]);
        let x = values
            .get(3)
            .and_then(Value::as_ref)
            .and_then(|id| self.direction(id))
            .unwrap_or([1.0, 0.0, 0.0]);
        Ok(frame(scale(origin, unit), z, x))
    }

    fn point(&self, id: u64) -> Option<[f64; 3]> {
        let numbers = self.entity(id)?.arg("CARTESIAN_POINT", 1)?.as_numbers()?;
        Some([
            numbers.first().copied().unwrap_or(0.0),
            numbers.get(1).copied().unwrap_or(0.0),
            numbers.get(2).copied().unwrap_or(0.0),
        ])
    }

    fn direction(&self, id: u64) -> Option<[f64; 3]> {
        let numbers = self.entity(id)?.arg("DIRECTION", 1)?.as_numbers()?;
        Some([
            numbers.first().copied().unwrap_or(0.0),
            numbers.get(1).copied().unwrap_or(0.0),
            numbers.get(2).copied().unwrap_or(0.0),
        ])
    }

    /// The shape representation of a definition and those linked to it without a transform
    /// (e.g. its `ADVANCED_BREP_SHAPE_REPRESENTATION`).
    fn linked_representations(&self, representation: u64) -> Vec<u64> {
        let mut found = vec![representation];
        let mut index = 0;
        while index < found.len() {
            let current = found[index];
            for &(rep_1, rep_2) in &self.shape_links {
                for (from, to) in [(rep_1, rep_2), (rep_2, rep_1)] {
                    if from == current && !found.contains(&to) {
                        found.push(to);
                    }
                }
            }
            index += 1;
        }
        found
    }

    /// The solids (B-reps) a representation and those linked to it hold, in file order.
    pub fn solids(&self, representation: u64) -> Vec<u64> {
        let mut solids = Vec::new();
        for id in self.linked_representations(representation) {
            let Some(items) = self
                .entity(id)
                .and_then(|representation| representation.records.first())
                .and_then(|(_, values)| values.get(1))
            else {
                continue;
            };
            let mut refs = Vec::new();
            items.collect_refs(&mut refs);
            for item in refs {
                if self.entity(item).is_some_and(is_solid) && !solids.contains(&item) {
                    solids.push(item);
                }
            }
        }
        solids
    }

    /// The name a solid has in the file (e.g. Fusion's `Körper14`).
    fn solid_name(&self, solid: u64) -> String {
        self.entity(solid)
            .and_then(|entity| entity.records.first())
            .and_then(|(_, values)| values.first())
            .and_then(Value::as_str)
            .map(|name| name.split_whitespace().collect::<Vec<_>>().join(" "))
            .unwrap_or_default()
    }

    /// Whether a representation (with those linked to it) holds anything but placements.
    fn has_geometry(&self, representation: u64) -> bool {
        self.linked_representations(representation)
            .iter()
            .filter_map(|id| self.entity(*id))
            .any(|representation| {
                representation
                    .records
                    .first()
                    .and_then(|(_, values)| values.get(1))
                    .is_some_and(|items| {
                        let mut refs = Vec::new();
                        items.collect_refs(&mut refs);
                        refs.iter().filter_map(|id| self.entity(*id)).any(|item| {
                            !matches!(
                                item.kind(),
                                "AXIS2_PLACEMENT_3D" | "MAPPED_ITEM" | "CARTESIAN_POINT"
                            )
                        })
                    })
            })
    }

    /// A fingerprint of a part's solid geometry that ignores entity numbers, names and how the
    /// B-rep happens to be parameterised: how many entities of each type it has, plus every face
    /// surface and edge curve as a geometric object (a plane by its normal and distance, a
    /// cylinder by its axis line and radius, …). So a body written twice in a different order,
    /// or mirrored through one of its planes of symmetry (as Fusion writes the "(Spiegeln)"
    /// copy of a screw), matches the original, while a left and a right bracket do not.
    fn geometry_hash(&self, representation: u64) -> String {
        let angle = self.plane_angle_unit_rad();
        let mut seen = BTreeSet::new();
        let mut stack = self.linked_representations(representation);
        let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
        let mut shapes: Vec<String> = Vec::new();
        let mut edges: Vec<(u64, String)> = Vec::new();
        let mut seams = BTreeSet::new();
        let mut points: Vec<String> = Vec::new();
        while let Some(id) = stack.pop() {
            if !seen.insert(id) {
                continue;
            }
            let Some(entity) = self.entity(id) else {
                continue;
            };
            stack.extend(entity.refs.iter().copied());
            let kind: Vec<&str> = entity.records.iter().map(|(name, _)| name.as_str()).collect();
            *kinds.entry(kind.join("+")).or_default() += 1;
            let values = &entity.records[0].1;
            match entity.kind() {
                "ADVANCED_FACE" | "FACE_SURFACE" => {
                    if let Some(surface) = values.get(2).and_then(Value::as_ref) {
                        shapes.push(format!("face:{}", self.geometric_key(surface, angle)));
                    }
                }
                "EDGE_CURVE" => {
                    if let Some(curve) = values.get(3).and_then(Value::as_ref) {
                        if self.entity(curve).is_some_and(|curve| curve.kind() == "SEAM_CURVE") {
                            seams.insert(id);
                        }
                        edges.push((id, format!("edge:{}", self.geometric_key(curve, angle))));
                    }
                }
                "EDGE_LOOP" => {
                    // An edge used twice in one loop is the seam of a closed surface.
                    let mut used = BTreeSet::new();
                    let mut refs = Vec::new();
                    if let Some(list) = values.get(1) {
                        list.collect_refs(&mut refs);
                    }
                    for oriented in refs {
                        if let Some(edge) = self
                            .entity(oriented)
                            .and_then(|oriented| oriented.arg("ORIENTED_EDGE", 3))
                            .and_then(Value::as_ref)
                        {
                            if !used.insert(edge) {
                                seams.insert(edge);
                            }
                        }
                    }
                }
                _ => {}
            }
            if let Some(point) = self.point(id) {
                points.push(key3(point));
            }
        }
        // Seams lie wherever the CAD system started the closed surface (mirrored in a mirrored
        // copy), so they are no part of the shape.
        shapes.extend(
            edges
                .into_iter()
                .filter(|(edge, _)| !seams.contains(edge))
                .map(|(_, key)| key),
        );
        if shapes.is_empty() {
            // No faces or edges (e.g. a faceted solid): compare its points instead.
            shapes = points;
        }
        shapes.sort();
        let mut hasher = Sha256::new();
        for (kind, count) in &kinds {
            hasher.update(format!("{kind}={count};").as_bytes());
        }
        for shape in &shapes {
            hasher.update(shape.as_bytes());
            hasher.update(b";");
        }
        format!("{:x}", hasher.finalize())
    }

    /// Radians per unit of the file's plane angles (cone angles).
    fn plane_angle_unit_rad(&self) -> f64 {
        let degrees = self.entities.values().any(|entity| {
            entity.record("PLANE_ANGLE_UNIT").is_some()
                && entity.record("CONVERSION_BASED_UNIT").is_some_and(|values| {
                    values
                        .first()
                        .and_then(Value::as_str)
                        .is_some_and(|name| name.to_ascii_uppercase().starts_with("DEG"))
                })
        });
        if degrees { std::f64::consts::PI / 180.0 } else { 1.0 }
    }

    /// A surface or curve as a geometric object, independent of its parameterisation (where its
    /// placement's origin and reference direction lie, which way its axis points).
    fn geometric_key(&self, id: u64, angle_unit: f64) -> String {
        let Some(entity) = self.entity(id) else {
            return String::new();
        };
        let kind = entity.kind();
        let values = &entity.records[0].1;
        let number = |index: usize| match values.get(index) {
            Some(Value::Num(number)) => *number,
            _ => 0.0,
        };
        let placement = |index: usize| {
            self.axis_placement(values.get(index).and_then(Value::as_ref), 1.0)
                .ok()
                .map(|matrix| {
                    let column = |c: usize| [matrix[0][c], matrix[1][c], matrix[2][c]];
                    (column(3), column(2), column(0))
                })
        };
        let simple = entity.records.len() == 1;
        let key = match kind {
            "SURFACE_CURVE" | "SEAM_CURVE" if simple => {
                return values
                    .get(1)
                    .and_then(Value::as_ref)
                    .map(|curve| self.geometric_key(curve, angle_unit))
                    .unwrap_or_default();
            }
            "PLANE" if simple => placement(1).map(|(origin, z, _)| {
                let normal = unsigned(z);
                format!("plane {} {}", key3(normal), key1(dot(normal, origin)))
            }),
            "CYLINDRICAL_SURFACE" if simple => placement(1).map(|(origin, z, _)| {
                let axis = unsigned(z);
                format!("cylinder {} {} {}", key3(axis), key3(foot(origin, axis)), key1(number(2)))
            }),
            "CONICAL_SURFACE" if simple => placement(1).map(|(origin, z, _)| {
                let semi_angle = number(3) * angle_unit;
                let apex = if semi_angle.tan().abs() > 1e-12 {
                    let along = number(2) / semi_angle.tan();
                    [origin[0] - z[0] * along, origin[1] - z[1] * along, origin[2] - z[2] * along]
                } else {
                    foot(origin, unsigned(z))
                };
                format!("cone {} {} {}", key3(unsigned(z)), key3(apex), key1(semi_angle.abs()))
            }),
            "SPHERICAL_SURFACE" if simple => placement(1)
                .map(|(origin, _, _)| format!("sphere {} {}", key3(origin), key1(number(2)))),
            "TOROIDAL_SURFACE" if simple => placement(1).map(|(origin, z, _)| {
                format!(
                    "torus {} {} {} {}",
                    key3(origin),
                    key3(unsigned(z)),
                    key1(number(2)),
                    key1(number(3))
                )
            }),
            "CIRCLE" if simple => placement(1).map(|(origin, z, _)| {
                format!("circle {} {} {}", key3(origin), key3(unsigned(z)), key1(number(2)))
            }),
            "ELLIPSE" if simple => placement(1).map(|(origin, z, x)| {
                format!(
                    "ellipse {} {} {} {} {}",
                    key3(origin),
                    key3(unsigned(z)),
                    key3(unsigned(x)),
                    key1(number(2)),
                    key1(number(3))
                )
            }),
            "LINE" if simple => {
                let point = values.get(1).and_then(Value::as_ref).and_then(|id| self.point(id));
                let direction = values
                    .get(2)
                    .and_then(Value::as_ref)
                    .and_then(|vector| self.entity(vector))
                    .and_then(|vector| vector.arg("VECTOR", 1))
                    .and_then(Value::as_ref)
                    .and_then(|id| self.direction(id))
                    .and_then(normalize);
                point.zip(direction).map(|(point, direction)| {
                    let direction = unsigned(direction);
                    format!("line {} {}", key3(direction), key3(foot(point, direction)))
                })
            }
            _ => None,
        };
        key.unwrap_or_else(|| {
            // B-splines and anything else: its types and the set of points that define it.
            let mut points = Vec::new();
            let mut seen = BTreeSet::new();
            let mut stack = vec![id];
            while let Some(current) = stack.pop() {
                if !seen.insert(current) {
                    continue;
                }
                if let Some(point) = self.point(current) {
                    points.push(key3(point));
                } else if let Some(child) = self.entity(current) {
                    stack.extend(child.refs.iter().copied());
                }
            }
            points.sort();
            let kinds: Vec<&str> = entity.records.iter().map(|(name, _)| name.as_str()).collect();
            format!("{} {}", kinds.join("+"), points.join(" "))
        })
    }

    /// A complete STEP file with only the given product definition: its product, shape and
    /// solids, and the colours of those solids.
    pub fn extract_part(&self, definition: u64) -> Result<String> {
        self.extract(definition, None)
    }

    /// [`StepFile::extract_part`] with only the one solid `body` of the product: the other
    /// solids are left out of the representations that list them.
    pub fn extract_body(&self, definition: u64, body: u64) -> Result<String> {
        ensure!(
            self.entity(body).is_some_and(is_solid),
            "#{body} is not a solid"
        );
        self.extract(definition, Some(body))
    }

    fn extract(&self, definition: u64, body: Option<u64>) -> Result<String> {
        let excluded: BTreeSet<u64> = match body {
            Some(body) => self
                .entities
                .iter()
                .filter(|(id, entity)| **id != body && is_solid(entity))
                .map(|(id, _)| *id)
                .collect(),
            None => BTreeSet::new(),
        };
        ensure!(
            self.entity(definition)
                .is_some_and(|entity| entity.is_simple("PRODUCT_DEFINITION")),
            "#{definition} is not a product definition"
        );
        let mut users: HashMap<u64, Vec<u64>> = HashMap::new();
        for (id, entity) in &self.entities {
            if anchor_kind(entity).is_some() {
                for reference in &entity.refs {
                    users.entry(*reference).or_default().push(*id);
                }
            }
        }
        let mut included = BTreeSet::new();
        let mut stack = vec![definition];
        while let Some(id) = stack.pop() {
            if excluded.contains(&id) || !included.insert(id) {
                continue;
            }
            let Some(entity) = self.entity(id) else {
                continue;
            };
            stack.extend(
                entity
                    .refs
                    .iter()
                    .filter(|reference| !included.contains(*reference) && !excluded.contains(*reference)),
            );
            for user in users.get(&id).into_iter().flatten() {
                if included.contains(user) {
                    continue;
                }
                if let Some(user_entity) = self.entity(*user) {
                    if anchor_kind(user_entity).is_some_and(|anchor| anchor_applies(anchor, user_entity, id)) {
                        stack.push(*user);
                    }
                }
            }
        }
        // The presentation that lists the styled items, cut down to the included ones.
        let mut presentation = None;
        let styled: Vec<u64> = included
            .iter()
            .copied()
            .filter(|id| self.entity(*id).is_some_and(|entity| entity.is_simple("STYLED_ITEM")))
            .collect();
        if !styled.is_empty() {
            if let Some((id, entity)) = self
                .of_kind("MECHANICAL_DESIGN_GEOMETRIC_PRESENTATION_REPRESENTATION")
                .next()
            {
                if let Some(context) = entity
                    .arg("MECHANICAL_DESIGN_GEOMETRIC_PRESENTATION_REPRESENTATION", 2)
                    .and_then(Value::as_ref)
                {
                    let mut stack = vec![context];
                    while let Some(id) = stack.pop() {
                        if included.insert(id) {
                            if let Some(entity) = self.entity(id) {
                                stack.extend(entity.refs.iter().copied());
                            }
                        }
                    }
                    let items: Vec<String> = styled.iter().map(|id| format!("#{id}")).collect();
                    presentation = Some(format!(
                        "#{id}=MECHANICAL_DESIGN_GEOMETRIC_PRESENTATION_REPRESENTATION('',({}),#{context});",
                        items.join(",")
                    ));
                }
            }
        }
        let mut output = self.header.clone();
        output.push_str("DATA;\n");
        for id in &included {
            if let Some(entity) = self.entity(*id) {
                if entity.refs.iter().any(|reference| excluded.contains(reference)) {
                    let _ = writeln!(output, "#{id}={};", drop_refs(&entity.text, &excluded));
                } else {
                    let _ = writeln!(output, "#{id}={};", entity.text);
                }
            }
        }
        if let Some(presentation) = presentation {
            output.push_str(&presentation);
            output.push('\n');
        }
        output.push_str("ENDSEC;\nEND-ISO-10303-21;\n");
        Ok(output)
    }

    /// Writes [`StepFile::extract_part`] to a file, as 8-bit text like the original.
    pub fn write_part(&self, definition: u64, path: impl AsRef<Path>) -> Result<()> {
        write_latin1(&self.extract_part(definition)?, path.as_ref())
    }

    /// Writes the geometry of a node of [`StepFile::structure_with`]: its product, or its one
    /// solid when it was split off a multi-body product.
    pub fn write_node(&self, node: &StepNode, path: impl AsRef<Path>) -> Result<()> {
        let text = match node.body {
            Some(body) => self.extract_body(node.definition, body)?,
            None => self.extract_part(node.definition)?,
        };
        write_latin1(&text, path.as_ref())
    }
}

/// Writes STEP text as 8-bit text like the original.
fn write_latin1(text: &str, path: &Path) -> Result<()> {
    let bytes: Vec<u8> = text.chars().map(|character| character as u32 as u8).collect();
    fs::write(path, bytes).with_context(|| format!("writing {}", path.display()))
}

/// Solid representation items: one body each.
fn is_solid(entity: &Entity) -> bool {
    matches!(
        entity.kind(),
        "MANIFOLD_SOLID_BREP" | "BREP_WITH_VOIDS" | "FACETED_BREP"
    )
}

/// `text` without the references to `excluded` (and the comma that separated each), outside
/// of strings.
fn drop_refs(text: &str, excluded: &BTreeSet<u64>) -> String {
    let mut output = String::with_capacity(text.len());
    let mut characters = text.chars().peekable();
    let mut quoted = false;
    while let Some(character) = characters.next() {
        if character == '\'' {
            quoted = !quoted;
        }
        if quoted || character != '#' {
            output.push(character);
            continue;
        }
        let mut digits = String::new();
        while let Some(digit) = characters.peek().copied().filter(char::is_ascii_digit) {
            digits.push(digit);
            characters.next();
        }
        if !digits.parse().is_ok_and(|id: u64| excluded.contains(&id)) {
            output.push('#');
            output.push_str(&digits);
            continue;
        }
        while characters.peek().is_some_and(|c| c.is_whitespace()) {
            characters.next();
        }
        if characters.peek() == Some(&',') {
            characters.next();
        } else {
            let kept = output.trim_end().len();
            output.truncate(kept);
            if output.ends_with(',') {
                output.pop();
            }
        }
    }
    output
}

/// The schema a STEP file names in its header (`FILE_SCHEMA`), with the application protocol
/// it belongs to when known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepSchema {
    /// The schema name, e.g. `AUTOMOTIVE_DESIGN` (without an `{ 1 0 10303 … }` object id).
    pub schema: String,
    /// The application protocol, e.g. `AP214`; `None` for schemas not known here.
    pub protocol: Option<&'static str>,
}

impl StepSchema {
    /// The protocol for a schema name (case and an `{ 1 0 10303 … }` object id are ignored).
    pub fn from_name(schema: &str) -> Self {
        let schema = schema.trim().split(['{', ' ']).next().unwrap_or_default().trim();
        let name = schema.to_ascii_uppercase();
        let protocol = match name.as_str() {
            "CONFIG_CONTROL_DESIGN" => Some("AP203"),
            "CONFIG_CONTROL_3D_DESIGN" => Some("AP203e2"),
            "AUTOMOTIVE_DESIGN" | "AUTOMOTIVE_DESIGN_CC2" => Some("AP214"),
            "STRUCTURAL_ANALYSIS_DESIGN" => Some("AP209"),
            name if name.starts_with("AP203") => Some("AP203e2"),
            name if name.starts_with("AP209") => Some("AP209"),
            name if name.starts_with("AP214") => Some("AP214"),
            name if name.starts_with("AP242") => Some("AP242"),
            _ => None,
        };
        Self { schema: schema.to_owned(), protocol }
    }

    /// A short label for lists, e.g. `STEP AP214 (AUTOMOTIVE_DESIGN)`.
    pub fn label(&self) -> String {
        match self.protocol {
            Some(protocol) => format!("STEP {protocol} ({})", self.schema),
            None => format!("STEP ({})", self.schema),
        }
    }
}

/// Reads the `FILE_SCHEMA` from the header of a STEP file. `None` when the file can't be read
/// or has no such header (only the first 256 KiB are read).
pub fn step_schema(path: impl AsRef<Path>) -> Option<StepSchema> {
    use std::io::Read;
    let mut bytes = Vec::new();
    fs::File::open(path.as_ref()).ok()?.take(256 * 1024).read_to_end(&mut bytes).ok()?;
    let text: String = bytes.iter().map(|byte| *byte as char).collect();
    schema_from_header(&text)
}

fn schema_from_header(text: &str) -> Option<StepSchema> {
    let upper = text.to_ascii_uppercase();
    let header_end = upper.find("ENDSEC").unwrap_or(upper.len());
    let start = upper[..header_end].find("FILE_SCHEMA")?;
    let rest = &text[start..header_end];
    let open = rest.find('\'')?;
    let close = rest[open + 1..].find('\'')?;
    let schema = &rest[open + 1..open + 1 + close];
    (!schema.trim().is_empty()).then(|| StepSchema::from_name(schema))
}

/// Entities that are pulled into an extracted part because they refer to something in it.
fn anchor_kind(entity: &Entity) -> Option<&'static str> {
    if entity.records.len() != 1 {
        return None;
    }
    match entity.records[0].0.as_str() {
        "PRODUCT_DEFINITION_SHAPE" => Some("PRODUCT_DEFINITION_SHAPE"),
        "SHAPE_DEFINITION_REPRESENTATION" => Some("SHAPE_DEFINITION_REPRESENTATION"),
        "SHAPE_REPRESENTATION_RELATIONSHIP" => Some("SHAPE_REPRESENTATION_RELATIONSHIP"),
        "STYLED_ITEM" => Some("STYLED_ITEM"),
        "APPLICATION_PROTOCOL_DEFINITION" => Some("APPLICATION_PROTOCOL_DEFINITION"),
        _ => None,
    }
}

fn anchor_applies(anchor: &str, entity: &Entity, target: u64) -> bool {
    let arg = |index: usize| entity.records[0].1.get(index).and_then(Value::as_ref);
    match anchor {
        "PRODUCT_DEFINITION_SHAPE" | "STYLED_ITEM" => arg(2) == Some(target),
        "SHAPE_DEFINITION_REPRESENTATION" => arg(0) == Some(target),
        "SHAPE_REPRESENTATION_RELATIONSHIP" => arg(2) == Some(target) || arg(3) == Some(target),
        "APPLICATION_PROTOCOL_DEFINITION" => arg(3) == Some(target),
        _ => false,
    }
}

struct Builder<'a> {
    file: &'a StepFile,
    definitions: &'a BTreeMap<u64, (String, String)>,
    representation: &'a HashMap<u64, u64>,
    children: &'a BTreeMap<u64, Vec<(u64, Matrix)>>,
    merge_identical: bool,
    split_bodies: bool,
    /// definition → node (None when it has neither geometry nor components)
    keys: HashMap<u64, Option<usize>>,
    node_of_key: HashMap<String, usize>,
    nodes: Vec<StepNode>,
    visiting: BTreeSet<u64>,
    warnings: Vec<String>,
}

impl Builder<'_> {
    fn build(&mut self, definition: u64) -> Result<Option<usize>> {
        if let Some(node) = self.keys.get(&definition) {
            return Ok(*node);
        }
        ensure!(
            self.visiting.insert(definition),
            "the assembly structure contains itself (#{definition})"
        );
        let (product_id, product_name) = self.definitions[&definition].clone();
        let name = if product_id.trim().is_empty() {
            product_name.clone()
        } else {
            product_id.clone()
        };
        let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
        let product_name = product_name.split_whitespace().collect::<Vec<_>>().join(" ");
        let name = if name.is_empty() {
            format!("Product #{definition}")
        } else {
            name
        };
        let description = if product_name.trim() != name {
            product_name.trim().to_owned()
        } else {
            String::new()
        };
        let geometry = self
            .representation
            .get(&definition)
            .is_some_and(|representation| self.file.has_geometry(*representation));
        let mut children = Vec::new();
        for (child, transform) in self.children.get(&definition).cloned().unwrap_or_default() {
            if let Some(node) = self.build(child)? {
                children.push(StepChild { node, transform });
            }
        }
        let bodies = if geometry && self.split_bodies {
            self.body_children(definition, &name)
        } else {
            Vec::new()
        };
        if !bodies.is_empty() {
            // Each solid a part of its own, before the components (if it is an assembly too).
            children.splice(0..0, bodies);
        } else if !children.is_empty() && geometry {
            let bodies = self.add_node(
                format!("{name} bodies"),
                format!("Solids of {name} itself"),
                definition,
                format!("bodies:{}", self.leaf_key(definition, &name)),
                Vec::new(),
                true,
                None,
            );
            children.insert(
                0,
                StepChild {
                    node: bodies,
                    transform: IDENTITY,
                },
            );
        }
        let node = if !children.is_empty() {
            let mut signature: Vec<String> = children
                .iter()
                .map(|child| {
                    let mut text = format!("{}@", child.node);
                    for row in &child.transform {
                        for value in row {
                            let _ = write!(text, "{:.4},", round(*value));
                        }
                    }
                    text
                })
                .collect();
            signature.sort();
            let key = format!("asm:{}:{}", match_name(&name), signature.join("|"));
            Some(self.add_node(name, description, definition, key, children, false, None))
        } else if geometry {
            let key = self.leaf_key(definition, &name);
            Some(self.add_node(name, description, definition, key, Vec::new(), false, None))
        } else {
            self.warnings.push(format!(
                "{name} has no solid geometry and no components; left out"
            ));
            None
        };
        self.visiting.remove(&definition);
        self.keys.insert(definition, node);
        Ok(node)
    }

    /// One node per solid of a product with several solids; empty for a single solid.
    fn body_children(&mut self, definition: u64, name: &str) -> Vec<StepChild> {
        let Some(representation) = self.representation.get(&definition).copied() else {
            return Vec::new();
        };
        let solids = self.file.solids(representation);
        if solids.len() < 2 {
            return Vec::new();
        }
        // Copies of the product share the product's key, so their bodies merge too.
        let product_key = self.leaf_key(definition, name);
        let mut children = Vec::new();
        for (index, solid) in solids.into_iter().enumerate() {
            let body_name = match self.file.solid_name(solid) {
                body_name if body_name.is_empty() => format!("{name} body {}", index + 1),
                body_name => body_name,
            };
            let node = self.add_node(
                body_name,
                format!("Body of {name}"),
                definition,
                format!("body:{index}:{product_key}"),
                Vec::new(),
                false,
                Some(solid),
            );
            children.push(StepChild {
                node,
                transform: IDENTITY,
            });
        }
        children
    }

    fn leaf_key(&self, definition: u64, name: &str) -> String {
        let hash = self
            .representation
            .get(&definition)
            .map(|representation| self.file.geometry_hash(*representation))
            .unwrap_or_default();
        format!("part:{}:{hash}", match_name(name))
    }

    fn add_node(
        &mut self,
        name: String,
        description: String,
        definition: u64,
        key: String,
        children: Vec<StepChild>,
        own_bodies: bool,
        body: Option<u64>,
    ) -> usize {
        let key = if self.merge_identical {
            key
        } else {
            format!("{definition}:{own_bodies}:{body:?}")
        };
        if let Some(&node) = self.node_of_key.get(&key) {
            let existing = &mut self.nodes[node];
            if !existing.copies.contains(&definition) {
                existing.copies.push(definition);
            }
            if existing.name != name {
                // e.g. `M3 -5mm` for `M3 -5mm` and `M3 -5mm v1(Spiegeln)`
                let (old, new) = (base_name(&existing.name), base_name(&name));
                existing.name = if new.len() < old.len() { new } else { old }.to_owned();
            }
            return node;
        }
        self.nodes.push(StepNode {
            name,
            description,
            definition,
            copies: vec![definition],
            children,
            own_bodies,
            body,
        });
        let node = self.nodes.len() - 1;
        self.node_of_key.insert(key, node);
        node
    }
}

/// Markers Fusion and other CAD systems append to the name of a mirrored copy.
const MIRROR_MARKERS: &[&str] = &["spiegeln", "gespiegelt", "spiegelung", "mirror", "mirrored"];

/// `Wippe_Assy_2` → `Wippe_Assy`, `M3x5(Spiegeln) (1)` → `M3x5`: the suffixes CAD systems add to
/// copies and mirrored copies of a component.
pub fn base_name(name: &str) -> &str {
    let mut name = name.trim();
    loop {
        let before = name;
        if let Some((base, suffix)) = name.rsplit_once('_') {
            if !base.trim().is_empty() && !suffix.is_empty() && suffix.chars().all(|c| c.is_ascii_digit()) {
                name = base.trim_end();
            }
        }
        if let Some(open) = name.strip_suffix(')').and_then(|rest| rest.rfind('(')) {
            let inner = name[open + 1..name.len() - 1].trim();
            let base = name[..open].trim_end();
            let copy = !inner.is_empty() && inner.chars().all(|c| c.is_ascii_digit());
            if !base.is_empty() && (copy || MIRROR_MARKERS.contains(&inner.to_lowercase().as_str())) {
                name = base;
            }
        }
        if name == before {
            return name;
        }
    }
}

/// The name copies are matched by: [`base_name`] without the version Fusion adds to product
/// names (`M3 -5mm v1(Spiegeln)` → `M3 -5mm`, like the product `M3 -5mm`).
pub fn match_name(name: &str) -> &str {
    let name = base_name(name);
    if let Some((base, version)) = name.rsplit_once(' ') {
        let digits = version.strip_prefix('v').or_else(|| version.strip_prefix('V'));
        if !base.trim().is_empty() && digits.is_some_and(|d| !d.is_empty() && d.chars().all(|c| c.is_ascii_digit())) {
            return base_name(base);
        }
    }
    name
}

fn round(value: f64) -> f64 {
    let rounded = (value * 1e4).round() / 1e4;
    if rounded == 0.0 { 0.0 } else { rounded }
}

fn key1(value: f64) -> String {
    format!("{:.4}", round(value))
}

fn key3(point: [f64; 3]) -> String {
    format!("{},{},{}", key1(point[0]), key1(point[1]), key1(point[2]))
}

/// A unit direction with the sign that makes its first (non-zero) component positive: an axis
/// line without its orientation.
fn unsigned(direction: [f64; 3]) -> [f64; 3] {
    let direction = normalize(direction).unwrap_or(direction);
    let first = direction.iter().copied().find(|value| round(*value) != 0.0).unwrap_or(0.0);
    if first < 0.0 { scale(direction, -1.0) } else { direction }
}

/// The point of the line through `point` along the unit `direction` closest to the origin.
fn foot(point: [f64; 3], direction: [f64; 3]) -> [f64; 3] {
    let along = dot(point, direction);
    [
        point[0] - direction[0] * along,
        point[1] - direction[1] * along,
        point[2] - direction[2] * along,
    ]
}

fn scale(point: [f64; 3], factor: f64) -> [f64; 3] {
    [point[0] * factor, point[1] * factor, point[2] * factor]
}

fn normalize(vector: [f64; 3]) -> Option<[f64; 3]> {
    let length = (vector[0].powi(2) + vector[1].powi(2) + vector[2].powi(2)).sqrt();
    (length > 1e-12).then(|| [vector[0] / length, vector[1] / length, vector[2] / length])
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// The frame of an axis placement: origin, Z axis and (approximate) X axis.
fn frame(origin: [f64; 3], z: [f64; 3], x: [f64; 3]) -> Matrix {
    let z = normalize(z).unwrap_or([0.0, 0.0, 1.0]);
    let along = dot(x, z);
    let x = normalize([x[0] - along * z[0], x[1] - along * z[1], x[2] - along * z[2]])
        .unwrap_or_else(|| {
            let helper = if z[0].abs() < 0.9 { [1.0, 0.0, 0.0] } else { [0.0, 1.0, 0.0] };
            normalize(cross(cross(z, helper), z)).unwrap_or([1.0, 0.0, 0.0])
        });
    let y = cross(z, x);
    [
        [x[0], y[0], z[0], origin[0]],
        [x[1], y[1], z[1], origin[1]],
        [x[2], y[2], z[2], origin[2]],
    ]
}

pub fn multiply(a: &Matrix, b: &Matrix) -> Matrix {
    let mut result = [[0.0; 4]; 3];
    for row in 0..3 {
        for column in 0..4 {
            let mut value = if column == 3 { a[row][3] } else { 0.0 };
            for k in 0..3 {
                value += a[row][k] * b[k][column];
            }
            result[row][column] = value;
        }
    }
    result
}

/// The inverse of a rigid placement.
pub fn invert(matrix: &Matrix) -> Matrix {
    let mut result = [[0.0; 4]; 3];
    for row in 0..3 {
        for column in 0..3 {
            result[row][column] = matrix[column][row];
        }
    }
    for row in 0..3 {
        result[row][3] = -(0..3).map(|k| result[row][k] * matrix[k][3]).sum::<f64>();
    }
    result
}

fn determinant(matrix: &Matrix) -> f64 {
    let m = matrix;
    m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1]) - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
        + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
}

pub fn is_identity(matrix: &Matrix) -> bool {
    matrix
        .iter()
        .flatten()
        .zip(IDENTITY.iter().flatten())
        .all(|(a, b)| (a - b).abs() < 1e-9)
}

/// Decodes the escapes of a STEP string: `''`, `\\`, `\X\hh`, `\X2\hhhh…\X0\`, `\X4\…\X0\`, `\S\c`.
pub fn decode_string(raw: &str) -> String {
    let characters: Vec<char> = raw.chars().collect();
    let mut result = String::new();
    let mut index = 0;
    let hex = |text: &[char]| -> Option<u32> {
        u32::from_str_radix(&text.iter().collect::<String>(), 16).ok()
    };
    while index < characters.len() {
        let rest = &characters[index..];
        let starts = |prefix: &str| {
            let prefix: Vec<char> = prefix.chars().collect();
            rest.len() >= prefix.len()
                && rest[..prefix.len()]
                    .iter()
                    .zip(&prefix)
                    .all(|(a, b)| a.eq_ignore_ascii_case(b))
        };
        if starts("''") {
            result.push('\'');
            index += 2;
        } else if starts("\\\\") {
            result.push('\\');
            index += 2;
        } else if starts("\\X2\\") || starts("\\X4\\") {
            let width = if starts("\\X2\\") { 4 } else { 8 };
            index += 4;
            while index + width <= characters.len() && !characters[index..].starts_with(&['\\']) {
                if let Some(code) = hex(&characters[index..index + width]).and_then(char::from_u32) {
                    result.push(code);
                }
                index += width;
            }
            if characters[index.min(characters.len())..]
                .iter()
                .take(4)
                .collect::<String>()
                .eq_ignore_ascii_case("\\X0\\")
            {
                index += 4;
            }
        } else if starts("\\X\\") && rest.len() >= 5 {
            if let Some(code) = hex(&rest[3..5]).and_then(char::from_u32) {
                result.push(code);
            }
            index += 5;
        } else if starts("\\S\\") && rest.len() >= 4 {
            if let Some(code) = char::from_u32(rest[3] as u32 + 128) {
                result.push(code);
            }
            index += 4;
        } else if starts("\\P") && rest.len() >= 4 && rest[3] == '\\' {
            index += 4;
        } else {
            result.push(characters[index]);
            index += 1;
        }
    }
    result
}

/// Splits the file into statements at `;` outside strings and comments: (start offset, text).
fn split_statements(text: &str) -> Vec<(usize, String)> {
    let bytes = text.as_bytes();
    let mut statements = Vec::new();
    let mut current = String::new();
    let mut start = 0;
    let mut in_string = false;
    let mut index = 0;
    let mut started = false;
    while index < bytes.len() {
        let character = text[index..].chars().next().unwrap_or(' ');
        let width = character.len_utf8();
        if in_string {
            // Line breaks inside strings are not part of them (ISO 10303-21).
            if character != '\r' && character != '\n' {
                current.push(character);
            }
            if character == '\'' {
                in_string = false;
            }
        } else if character == '/' && bytes.get(index + 1) == Some(&b'*') {
            match text[index + 2..].find("*/") {
                Some(end) => index += end + 4,
                None => index = bytes.len(),
            }
            continue;
        } else if character == ';' {
            statements.push((start, std::mem::take(&mut current)));
            started = false;
        } else {
            if !started && !character.is_whitespace() {
                start = index;
                started = true;
            }
            if character == '\'' {
                in_string = true;
            }
            if character == '\r' || character == '\n' {
                current.push(' ');
            } else {
                current.push(character);
            }
        }
        index += width;
    }
    statements
}

fn truncate(text: &str) -> String {
    text.chars().take(80).collect()
}

struct Parser {
    characters: Vec<char>,
    position: usize,
}

impl Parser {
    fn new(text: &str) -> Self {
        Self {
            characters: text.chars().collect(),
            position: 0,
        }
    }

    fn peek(&mut self) -> Option<char> {
        while self.position < self.characters.len() && self.characters[self.position].is_whitespace() {
            self.position += 1;
        }
        self.characters.get(self.position).copied()
    }

    fn expect(&mut self, expected: char) -> Result<()> {
        match self.peek() {
            Some(character) if character == expected => {
                self.position += 1;
                Ok(())
            }
            other => bail!("expected '{expected}', found {other:?}"),
        }
    }

    fn records(&mut self) -> Result<Vec<(String, Vec<Value>)>> {
        let mut records = Vec::new();
        if self.peek() == Some('(') {
            self.position += 1;
            while self.peek().is_some_and(|character| character != ')') {
                let name = self.name()?;
                let values = self.arguments()?;
                records.push((name, values));
            }
            self.expect(')')?;
        } else {
            let name = self.name()?;
            let values = self.arguments()?;
            records.push((name, values));
        }
        Ok(records)
    }

    fn name(&mut self) -> Result<String> {
        self.peek();
        let start = self.position;
        while self.position < self.characters.len() {
            let character = self.characters[self.position];
            if character.is_ascii_alphanumeric() || character == '_' || character == '!' {
                self.position += 1;
            } else {
                break;
            }
        }
        ensure!(self.position > start, "expected a type name");
        Ok(self.characters[start..self.position]
            .iter()
            .collect::<String>()
            .to_ascii_uppercase())
    }

    fn arguments(&mut self) -> Result<Vec<Value>> {
        self.expect('(')?;
        let mut values = Vec::new();
        if self.peek() == Some(')') {
            self.position += 1;
            return Ok(values);
        }
        loop {
            values.push(self.value()?);
            match self.peek() {
                Some(',') => self.position += 1,
                Some(')') => {
                    self.position += 1;
                    return Ok(values);
                }
                other => bail!("expected ',' or ')', found {other:?}"),
            }
        }
    }

    fn value(&mut self) -> Result<Value> {
        let character = self.peek().context("unexpected end of entity")?;
        match character {
            '#' => {
                self.position += 1;
                let start = self.position;
                while self.position < self.characters.len() && self.characters[self.position].is_ascii_digit() {
                    self.position += 1;
                }
                let text: String = self.characters[start..self.position].iter().collect();
                Ok(Value::Ref(text.parse().context("bad reference")?))
            }
            '\'' => {
                self.position += 1;
                let mut raw = String::new();
                loop {
                    let character = *self
                        .characters
                        .get(self.position)
                        .context("unterminated string")?;
                    self.position += 1;
                    if character == '\'' {
                        if self.characters.get(self.position) == Some(&'\'') {
                            raw.push_str("''");
                            self.position += 1;
                            continue;
                        }
                        break;
                    }
                    raw.push(character);
                }
                Ok(Value::Str(raw))
            }
            '"' => {
                self.position += 1;
                let start = self.position;
                while self.position < self.characters.len() && self.characters[self.position] != '"' {
                    self.position += 1;
                }
                let raw = self.characters[start..self.position].iter().collect();
                self.position += 1;
                Ok(Value::Str(raw))
            }
            '.' => {
                self.position += 1;
                let start = self.position;
                while self.position < self.characters.len() && self.characters[self.position] != '.' {
                    self.position += 1;
                }
                let text = self.characters[start..self.position].iter().collect();
                self.position += 1;
                Ok(Value::Enum(text))
            }
            '$' => {
                self.position += 1;
                Ok(Value::Unset)
            }
            '*' => {
                self.position += 1;
                Ok(Value::Derived)
            }
            '(' => {
                let values = self.arguments()?;
                Ok(Value::List(values))
            }
            character if character.is_ascii_digit() || character == '-' || character == '+' => {
                let start = self.position;
                while self.position < self.characters.len() {
                    let character = self.characters[self.position];
                    if character.is_ascii_digit() || matches!(character, '.' | 'e' | 'E' | '+' | '-') {
                        self.position += 1;
                    } else {
                        break;
                    }
                }
                let text: String = self.characters[start..self.position].iter().collect();
                Ok(Value::Num(text.parse().with_context(|| format!("bad number {text}"))?))
            }
            character if character.is_ascii_alphabetic() || character == '!' => {
                let name = self.name()?;
                let values = self.arguments()?;
                Ok(Value::Typed(name, values))
            }
            other => bail!("unexpected '{other}'"),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A two-level assembly in the style of Autodesk's AP214 export: a top assembly with a
    /// sub-assembly used twice (written as two products `Sub` and `Sub_1`) and a plate; the
    /// sub-assembly holds a bolt.
    pub(crate) fn sample_step() -> String {
        let mut data = String::from(
            "#1=APPLICATION_CONTEXT('automotive design');\n\
             #2=APPLICATION_PROTOCOL_DEFINITION('international standard','automotive_design',2000,#1);\n\
             #3=PRODUCT_CONTEXT('part definition',#1,'mechanical');\n\
             #4=PRODUCT_DEFINITION_CONTEXT('part definition',#1,'design');\n\
             #5=( LENGTH_UNIT() NAMED_UNIT(*) SI_UNIT(.MILLI.,.METRE.) );\n\
             #6=( GEOMETRIC_REPRESENTATION_CONTEXT(3) GLOBAL_UNIT_ASSIGNED_CONTEXT((#5)) REPRESENTATION_CONTEXT('',''));\n\
             #7=CARTESIAN_POINT('',(0.,0.,0.));\n\
             #8=DIRECTION('',(0.,0.,1.));\n\
             #9=DIRECTION('',(1.,0.,0.));\n\
             #10=AXIS2_PLACEMENT_3D('',#7,#8,#9);\n",
        );
        // products: 100 top, 200 Sub, 300 Sub_1, 400 Bolt, 500 Plate
        for (id, name) in [(100, "Top"), (200, "Sub"), (300, "Sub_1"), (400, "Bolt"), (500, "H\\X\\FClse")] {
            let _ = write!(
                data,
                "#{}=PRODUCT('{name}','{name} v1',$,(#3));\n\
                 #{}=PRODUCT_DEFINITION_FORMATION('',$,#{});\n\
                 #{}=PRODUCT_DEFINITION('{name}','',#{},#4);\n\
                 #{}=PRODUCT_DEFINITION_SHAPE('',$,#{});\n\
                 #{}=SHAPE_REPRESENTATION('',(#10),#6);\n\
                 #{}=SHAPE_DEFINITION_REPRESENTATION(#{},#{});\n",
                id,
                id + 1,
                id,
                id + 2,
                id + 1,
                id + 3,
                id + 2,
                id + 4,
                id + 5,
                id + 3,
                id + 4,
            );
        }
        // solids for the bolt (404) and the plate (504)
        for (id, owner) in [(410, 404), (510, 504)] {
            let _ = write!(
                data,
                "#{}=CARTESIAN_POINT('',(1.,2.,3.));\n\
                 #{}=VERTEX_POINT('',#{});\n\
                 #{}=MANIFOLD_SOLID_BREP('Body',#{});\n\
                 #{}=ADVANCED_BREP_SHAPE_REPRESENTATION('',(#{},#10),#6);\n\
                 #{}=SHAPE_REPRESENTATION_RELATIONSHIP('','',#{owner},#{});\n\
                 #{}=STYLED_ITEM('',(),#{});\n",
                id,
                id + 1,
                id,
                id + 2,
                id + 1,
                id + 3,
                id + 2,
                id + 4,
                id + 3,
                id + 5,
                id + 2,
            );
        }
        // occurrences: (id, parent pd, child pd, child rep, parent rep, x offset in placement)
        let occurrences = [
            (600, 102, 202, 204, 104, 10.0),
            (610, 102, 302, 304, 104, 20.0),
            (620, 102, 502, 504, 104, 0.0),
            (630, 202, 402, 404, 204, 5.0),
            (640, 302, 402, 404, 304, 5.0),
        ];
        for (id, parent, child, child_rep, parent_rep, x) in occurrences {
            let _ = write!(
                data,
                "#{}=NEXT_ASSEMBLY_USAGE_OCCURRENCE('o{id}','o{id}','',#{parent},#{child},$);\n\
                 #{}=CARTESIAN_POINT('',({x},0.,0.));\n\
                 #{}=DIRECTION('',(0.,0.,1.));\n\
                 #{}=DIRECTION('',(0.,1.,0.));\n\
                 #{}=AXIS2_PLACEMENT_3D('',#{},#{},#{});\n\
                 #{}=ITEM_DEFINED_TRANSFORMATION($,$,#10,#{});\n\
                 #{}=( REPRESENTATION_RELATIONSHIP($,$,#{child_rep},#{parent_rep}) REPRESENTATION_RELATIONSHIP_WITH_TRANSFORMATION(#{}) SHAPE_REPRESENTATION_RELATIONSHIP() );\n\
                 #{}=PRODUCT_DEFINITION_SHAPE('',$,#{});\n\
                 #{}=CONTEXT_DEPENDENT_SHAPE_REPRESENTATION(#{},#{});\n",
                id,
                id + 1,
                id + 2,
                id + 3,
                id + 4,
                id + 1,
                id + 2,
                id + 3,
                id + 5,
                id + 4,
                id + 6,
                id + 5,
                id + 7,
                id,
                id + 8,
                id + 6,
                id + 7,
            );
        }
        let _ = write!(
            data,
            "#900=MECHANICAL_DESIGN_GEOMETRIC_PRESENTATION_REPRESENTATION('',(#415,#515),#6);\n"
        );
        format!(
            "ISO-10303-21;\nHEADER;\nFILE_DESCRIPTION((''),'2;1');\nFILE_NAME('t.step','',(''),(''),'','','');\n\
             FILE_SCHEMA(('AUTOMOTIVE_DESIGN'));\nENDSEC;\nDATA;\n{data}ENDSEC;\nEND-ISO-10303-21;\n"
        )
    }

    /// One product with two solids in one shape, as Fusion writes a multi-body design.
    fn multi_body_step() -> String {
        let data = "#1=APPLICATION_CONTEXT('automotive design');\n\
             #3=PRODUCT_CONTEXT('part definition',#1,'mechanical');\n\
             #4=PRODUCT_DEFINITION_CONTEXT('part definition',#1,'design');\n\
             #5=( LENGTH_UNIT() NAMED_UNIT(*) SI_UNIT(.MILLI.,.METRE.) );\n\
             #6=( GEOMETRIC_REPRESENTATION_CONTEXT(3) GLOBAL_UNIT_ASSIGNED_CONTEXT((#5)) REPRESENTATION_CONTEXT('',''));\n\
             #7=CARTESIAN_POINT('',(0.,0.,0.));\n\
             #8=DIRECTION('',(0.,0.,1.));\n\
             #9=DIRECTION('',(1.,0.,0.));\n\
             #10=AXIS2_PLACEMENT_3D('',#7,#8,#9);\n\
             #100=PRODUCT('Blendrohr','Blendrohr v18',$,(#3));\n\
             #101=PRODUCT_DEFINITION_FORMATION('',$,#100);\n\
             #102=PRODUCT_DEFINITION('design','',#101,#4);\n\
             #103=PRODUCT_DEFINITION_SHAPE('',$,#102);\n\
             #104=SHAPE_REPRESENTATION('',(#10),#6);\n\
             #105=SHAPE_DEFINITION_REPRESENTATION(#103,#104);\n\
             #110=CARTESIAN_POINT('',(1.,2.,3.));\n\
             #111=VERTEX_POINT('',#110);\n\
             #112=MANIFOLD_SOLID_BREP('K\\X\\F6rper14',#111);\n\
             #120=CARTESIAN_POINT('',(7.,8.,9.));\n\
             #121=VERTEX_POINT('',#120);\n\
             #122=MANIFOLD_SOLID_BREP('K\\X\\F6rper17',#121);\n\
             #130=ADVANCED_BREP_SHAPE_REPRESENTATION('',(#112,#122,#10),#6);\n\
             #131=SHAPE_REPRESENTATION_RELATIONSHIP('','',#104,#130);\n\
             #132=STYLED_ITEM('',(),#112);\n\
             #133=STYLED_ITEM('',(),#122);\n";
        format!(
            "ISO-10303-21;\nHEADER;\nFILE_DESCRIPTION((''),'2;1');\nFILE_NAME('b.step','',(''),(''),'','','');\n\
             FILE_SCHEMA(('AUTOMOTIVE_DESIGN'));\nENDSEC;\nDATA;\n{data}ENDSEC;\nEND-ISO-10303-21;\n"
        )
    }

    #[test]
    fn splits_a_multi_body_part_into_one_part_per_body() -> Result<()> {
        let file = StepFile::parse(&multi_body_step())?;
        let whole = file.structure(true)?;
        assert_eq!((whole.part_count(), whole.assembly_count()), (1, 0));
        let split = file.structure_with(true, true)?;
        assert_eq!((split.part_count(), split.assembly_count()), (2, 1));
        let root = &split.nodes[split.roots[0]];
        assert_eq!(root.name, "Blendrohr");
        let bodies: Vec<&StepNode> = root.children.iter().map(|child| &split.nodes[child.node]).collect();
        assert_eq!(
            bodies.iter().map(|node| node.name.as_str()).collect::<Vec<_>>(),
            ["Körper14", "Körper17"]
        );
        assert!(root.children.iter().all(|child| is_identity(&child.transform)));
        assert_eq!(bodies[0].body, Some(112));
        // Only that one solid (and its colour) is in the part's STEP file.
        let text = file.extract_body(bodies[0].definition, 112)?;
        assert!(text.contains("#112=") && text.contains("#132="), "{text}");
        assert!(!text.contains("#122=") && !text.contains("#133=") && !text.contains("#120="), "{text}");
        assert!(text.contains("#130=ADVANCED_BREP_SHAPE_REPRESENTATION('',(#112,#10),#6);"), "{text}");
        let part = StepFile::parse(&text)?.structure_with(true, true)?;
        assert_eq!((part.part_count(), part.assembly_count()), (1, 0));
        // A single solid is not split.
        let sample = StepFile::parse(&sample_step())?;
        assert_eq!(
            sample.structure_with(true, true)?.part_count(),
            sample.structure(true)?.part_count()
        );
        Ok(())
    }

    #[test]
    fn dropping_references_keeps_the_list_well_formed() {
        let excluded = BTreeSet::from([2, 3]);
        assert_eq!(drop_refs("X('',(#1,#2,#4),#6)", &excluded), "X('',(#1,#4),#6)");
        assert_eq!(drop_refs("X('#2',(#1, #3),#6)", &excluded), "X('#2',(#1),#6)");
        assert_eq!(drop_refs("X('',(#2,#3,#10),#6)", &excluded), "X('',(#10),#6)");
        assert_eq!(drop_refs("X('',(#22),#6)", &excluded), "X('',(#22),#6)");
    }

    #[test]
    fn decodes_step_strings() {
        assert_eq!(decode_string("H\\X\\FClse 10mm"), "Hülse 10mm");
        assert_eq!(decode_string("it''s"), "it's");
        assert_eq!(decode_string("\\X2\\00FC00DF\\X0\\x"), "üßx");
        assert_eq!(base_name("Wippe_Assy_2"), "Wippe_Assy");
        assert_eq!(base_name("M3_5mm"), "M3_5mm");
        assert_eq!(base_name("_1"), "_1");
    }

    #[test]
    fn reads_the_assembly_structure_and_merges_identical_copies() -> Result<()> {
        let file = StepFile::parse(&sample_step())?;
        assert_eq!(file.length_unit_mm(), 1.0);
        let structure = file.structure(true)?;
        assert!(structure.warnings.is_empty(), "{:?}", structure.warnings);
        let outline: Vec<String> = structure
            .outline()
            .iter()
            .map(|(level, node, qty)| format!("{}{} x{qty}", "  ".repeat(*level), structure.nodes[*node].name))
            .collect();
        assert_eq!(outline, ["Top x1", "  Sub x2", "    Bolt x1", "  Hülse x1"]);
        assert_eq!(structure.part_count(), 2);
        assert_eq!(structure.assembly_count(), 2);
        let sub = structure.nodes.iter().find(|node| node.name == "Sub").unwrap();
        assert_eq!(sub.copies, [202, 302]);
        // children come before their parents
        let top = structure.roots[0];
        assert_eq!(top, structure.nodes.len() - 1);
        // the placement turns X into Y and moves by 10 or 20 along X
        let top_node = &structure.nodes[top];
        let transform = top_node.children[0].transform;
        assert!((transform[0][3] - 10.0).abs() < 1e-9);
        assert!((transform[1][0] - 1.0).abs() < 1e-9 && transform[0][0].abs() < 1e-9);
        assert!((top_node.children[1].transform[0][3] - 20.0).abs() < 1e-9);

        let unmerged = file.structure(false)?;
        assert_eq!(unmerged.assembly_count(), 3);
        assert_eq!(unmerged.part_count(), 2);
        Ok(())
    }

    #[test]
    fn extracts_one_part_as_a_valid_step_file() -> Result<()> {
        let file = StepFile::parse(&sample_step())?;
        let part = file.extract_part(402)?;
        let extracted = StepFile::parse(&part)?;
        let structure = extracted.structure(true)?;
        assert_eq!(structure.nodes.len(), 1);
        assert_eq!(structure.nodes[0].name, "Bolt");
        assert!(extracted.entities.contains_key(&412), "solid included");
        assert!(extracted.entities.contains_key(&415), "its colour included");
        assert!(!extracted.entities.contains_key(&512), "other solids left out");
        assert!(!extracted.entities.contains_key(&100), "other products left out");
        assert!(!extracted.entities.contains_key(&630), "no occurrences");
        assert!(part.contains("#900=MECHANICAL_DESIGN_GEOMETRIC_PRESENTATION_REPRESENTATION('',(#415),#6);"));
        assert!(part.starts_with("ISO-10303-21;"));
        assert!(part.ends_with("END-ISO-10303-21;\n"));
        Ok(())
    }

    #[test]
    fn copy_and_mirror_suffixes_are_ignored_when_matching_names() {
        assert_eq!(base_name("M3x5(Spiegeln)"), "M3x5");
        assert_eq!(base_name("M3x5(Spiegeln) (1)"), "M3x5");
        assert_eq!(base_name("M3x5(Spiegeln)(Spiegeln)_2"), "M3x5");
        assert_eq!(base_name("Bracket (Mirror)"), "Bracket");
        assert_eq!(base_name("Hülse (6mm)"), "Hülse (6mm)");
        assert_eq!(base_name("(1)"), "(1)");
        assert_eq!(match_name("M3 -5mm v1(Spiegeln)"), "M3 -5mm");
        assert_eq!(match_name("M3 -5mm"), "M3 -5mm");
        assert_eq!(match_name("M4 Nut v3"), "M4 Nut");
        assert_eq!(match_name("v1"), "v1");
    }

    /// Products with a cylinder-and-plane solid each: `(name, mirrored parameterisation, plane y)`.
    fn solids_step(products: &[(&str, bool, f64)]) -> String {
        let mut data = String::from(
            "#1=APPLICATION_CONTEXT('automotive design');\n\
             #3=PRODUCT_CONTEXT('part definition',#1,'mechanical');\n\
             #4=PRODUCT_DEFINITION_CONTEXT('part definition',#1,'design');\n\
             #5=( LENGTH_UNIT() NAMED_UNIT(*) SI_UNIT(.MILLI.,.METRE.) );\n\
             #6=( GEOMETRIC_REPRESENTATION_CONTEXT(3) GLOBAL_UNIT_ASSIGNED_CONTEXT((#5)) REPRESENTATION_CONTEXT('',''));\n",
        );
        for (index, (name, mirrored, plane_y)) in products.iter().enumerate() {
            let p = 100 * (index as u64 + 1);
            let b = p + 10;
            let (axis, seam_y, sense) = if *mirrored { (-1.0, -0.5, ".F.") } else { (1.0, 0.5, ".T.") };
            let _ = write!(
                data,
                "#{p}=PRODUCT('{name}','{name}',$,(#3));\n\
                 #{}=PRODUCT_DEFINITION_FORMATION('',$,#{p});\n\
                 #{}=PRODUCT_DEFINITION('{name}','',#{},#4);\n\
                 #{}=PRODUCT_DEFINITION_SHAPE('',$,#{});\n\
                 #{}=SHAPE_DEFINITION_REPRESENTATION(#{},#{});\n",
                p + 1,
                p + 2,
                p + 1,
                p + 3,
                p + 2,
                p + 4,
                p + 3,
                b + 23,
            );
            let lines = [
                "CARTESIAN_POINT('',(0.,0.,0.))".to_owned(),
                format!("DIRECTION('',(0.,0.,{axis:?}))"),
                "DIRECTION('',(1.,0.,0.))".to_owned(),
                format!("AXIS2_PLACEMENT_3D('',#{},#{},#{})", b, b + 1, b + 2),
                format!("CYLINDRICAL_SURFACE('',#{},1.)", b + 3),
                format!("CARTESIAN_POINT('',(0.866025403784439,{seam_y:?},0.))"),
                "DIRECTION('',(0.,0.,1.))".to_owned(),
                format!("VECTOR('',#{},1.)", b + 6),
                format!("LINE('',#{},#{})", b + 5, b + 7),
                format!("VERTEX_POINT('',#{})", b + 5),
                format!("EDGE_CURVE('',#{},#{},#{},.T.)", b + 9, b + 9, b + 8),
                format!("ORIENTED_EDGE('',*,*,#{},.T.)", b + 10),
                format!("ORIENTED_EDGE('',*,*,#{},.F.)", b + 10),
                format!("EDGE_LOOP('',(#{},#{}))", b + 11, b + 12),
                format!("FACE_BOUND('',#{},.T.)", b + 13),
                format!("ADVANCED_FACE('',(#{}),#{},{sense})", b + 14, b + 4),
                format!("CARTESIAN_POINT('',(0.,{plane_y:?},0.))"),
                "DIRECTION('',(0.,1.,0.))".to_owned(),
                format!("AXIS2_PLACEMENT_3D('',#{},#{},#{})", b + 16, b + 17, b + 2),
                format!("PLANE('',#{})", b + 18),
                format!("ADVANCED_FACE('',(),#{},.F.)", b + 19),
                format!("CLOSED_SHELL('',(#{},#{}))", b + 15, b + 20),
                format!("MANIFOLD_SOLID_BREP('',#{})", b + 21),
                format!("ADVANCED_BREP_SHAPE_REPRESENTATION('',(#{}),#6)", b + 22),
            ];
            for (offset, line) in lines.iter().enumerate() {
                let _ = writeln!(data, "#{}={line};", b + offset as u64);
            }
        }
        format!(
            "ISO-10303-21;\nHEADER;\nFILE_DESCRIPTION((''),'2;1');\nFILE_NAME('t.step','',(''),(''),'','','');\n\
             FILE_SCHEMA(('AUTOMOTIVE_DESIGN'));\nENDSEC;\nDATA;\n{data}ENDSEC;\nEND-ISO-10303-21;\n"
        )
    }

    #[test]
    fn a_mirrored_copy_of_a_symmetric_body_is_the_same_part() -> Result<()> {
        // The pin is symmetric about y = 0, so its "(Spiegeln)" copy (written with the seam,
        // axis and face sense mirrored) is the same solid; the bracket's plane moves from y = 2
        // to y = -2, so its mirror image is a different part.
        let file = StepFile::parse(&solids_step(&[
            ("Pin", false, 0.0),
            ("Pin(Spiegeln)", true, 0.0),
            ("Bracket", false, 2.0),
            ("Bracket(Spiegeln)", true, -2.0),
        ]))?;
        let structure = file.structure(true)?;
        let parts: Vec<(&str, usize)> = structure
            .nodes
            .iter()
            .map(|node| (node.name.as_str(), node.copies.len()))
            .collect();
        assert_eq!(parts, [("Pin", 2), ("Bracket", 1), ("Bracket(Spiegeln)", 1)]);
        assert_eq!(file.structure(false)?.part_count(), 4);
        Ok(())
    }

    #[test]
    fn the_schema_in_the_header_names_the_application_protocol() -> Result<()> {
        let header = |schema: &str| {
            format!("ISO-10303-21;\nHEADER;\nFILE_DESCRIPTION((''),'2;1');\nFILE_SCHEMA(({schema}));\nENDSEC;\nDATA;\n#1=PRODUCT('FILE_SCHEMA','x',$,());\nENDSEC;\n")
        };
        let protocol = |schema: &str| schema_from_header(&header(schema)).and_then(|s| s.protocol);
        assert_eq!(protocol("'CONFIG_CONTROL_DESIGN'"), Some("AP203"));
        assert_eq!(protocol("'config_control_design'"), Some("AP203"));
        assert_eq!(protocol("'AUTOMOTIVE_DESIGN { 1 0 10303 214 3 1 1 }'"), Some("AP214"));
        let ap242 = schema_from_header(&header("'AP242_MANAGED_MODEL_BASED_3D_ENGINEERING_MIM_LF { 1 0 10303 442 1 1 4 }'"))
            .expect("schema");
        assert_eq!(ap242.protocol, Some("AP242"));
        assert_eq!(ap242.label(), "STEP AP242 (AP242_MANAGED_MODEL_BASED_3D_ENGINEERING_MIM_LF)");
        assert_eq!(protocol("'SOMETHING_ELSE'"), None);
        assert_eq!(schema_from_header(&header("'SOMETHING_ELSE'")).expect("schema").label(), "STEP (SOMETHING_ELSE)");
        assert_eq!(schema_from_header(&header("''")), None);
        assert_eq!(schema_from_header("ISO-10303-21;\nHEADER;\nENDSEC;\nDATA;\nFILE_SCHEMA(('X'));"), None);
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("t.step");
        fs::write(&path, sample_step())?;
        assert_eq!(step_schema(&path).and_then(|s| s.protocol), Some("AP214"));
        assert_eq!(step_schema(temp.path().join("missing.step")), None);
        Ok(())
    }

    #[test]
    fn rigid_transforms_invert_and_multiply() {
        let a = frame([1.0, 2.0, 3.0], [0.0, 0.0, 1.0], [0.0, 1.0, 0.0]);
        let product = multiply(&a, &invert(&a));
        assert!(is_identity(&product));
        assert!(determinant(&a) > 0.0);
    }
}
