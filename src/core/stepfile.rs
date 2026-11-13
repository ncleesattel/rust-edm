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

    /// Reads the assembly structure. With `merge_identical`, products that only differ by a
    /// `_1`, `_2` suffix and have the same geometry or the same components in the same places
    /// (as some CAD systems write each copy of a component) become one node.
    pub fn structure(&self, merge_identical: bool) -> Result<StepStructure> {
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

    /// A fingerprint of a part's geometry that ignores entity numbers and names.
    fn geometry_hash(&self, representation: u64) -> String {
        let starts = self.linked_representations(representation);
        let mut order: Vec<u64> = Vec::new();
        let mut numbers: HashMap<u64, usize> = HashMap::new();
        let mut stack: Vec<u64> = starts.into_iter().rev().collect();
        while let Some(id) = stack.pop() {
            if numbers.contains_key(&id) {
                continue;
            }
            numbers.insert(id, order.len());
            order.push(id);
            if let Some(entity) = self.entity(id) {
                for reference in entity.refs.iter().rev() {
                    if !numbers.contains_key(reference) {
                        stack.push(*reference);
                    }
                }
            }
        }
        let mut hasher = Sha256::new();
        for id in &order {
            if let Some(entity) = self.entity(*id) {
                let canonical = rewrite_text(&entity.text, |reference| {
                    numbers.get(&reference).map(|number| *number as u64)
                }, true);
                hasher.update(canonical.as_bytes());
                hasher.update(b";");
            }
        }
        format!("{:x}", hasher.finalize())
    }

    /// A complete STEP file with only the given product definition: its product, shape and
    /// solids, and the colours of those solids.
    pub fn extract_part(&self, definition: u64) -> Result<String> {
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
            if !included.insert(id) {
                continue;
            }
            let Some(entity) = self.entity(id) else {
                continue;
            };
            stack.extend(entity.refs.iter().filter(|reference| !included.contains(*reference)));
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
                let _ = writeln!(output, "#{id}={};", entity.text);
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
        let text = self.extract_part(definition)?;
        let bytes: Vec<u8> = text.chars().map(|character| character as u32 as u8).collect();
        fs::write(path.as_ref(), bytes)
            .with_context(|| format!("writing {}", path.as_ref().display()))
    }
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
        if !children.is_empty() && geometry {
            let bodies = self.add_node(
                format!("{name} bodies"),
                format!("Solids of {name} itself"),
                definition,
                format!("bodies:{}", self.leaf_key(definition, &name)),
                Vec::new(),
                true,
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
            let key = format!("asm:{}:{}", base_name(&name), signature.join("|"));
            Some(self.add_node(name, description, definition, key, children, false))
        } else if geometry {
            let key = self.leaf_key(definition, &name);
            Some(self.add_node(name, description, definition, key, Vec::new(), false))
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

    fn leaf_key(&self, definition: u64, name: &str) -> String {
        let hash = self
            .representation
            .get(&definition)
            .map(|representation| self.file.geometry_hash(*representation))
            .unwrap_or_default();
        format!("part:{}:{hash}", base_name(name))
    }

    fn add_node(
        &mut self,
        name: String,
        description: String,
        definition: u64,
        key: String,
        children: Vec<StepChild>,
        own_bodies: bool,
    ) -> usize {
        let key = if self.merge_identical {
            key
        } else {
            format!("{definition}:{own_bodies}")
        };
        if let Some(&node) = self.node_of_key.get(&key) {
            let existing = &mut self.nodes[node];
            if !existing.copies.contains(&definition) {
                existing.copies.push(definition);
            }
            if existing.name != name {
                existing.name = base_name(&existing.name).to_owned();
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
        });
        let node = self.nodes.len() - 1;
        self.node_of_key.insert(key, node);
        node
    }
}

/// `Wippe_Assy_2` → `Wippe_Assy`: the suffix CAD systems add to copies of a component.
pub fn base_name(name: &str) -> &str {
    let name = name.trim();
    if let Some((base, suffix)) = name.rsplit_once('_') {
        if !base.is_empty() && !suffix.is_empty() && suffix.chars().all(|c| c.is_ascii_digit()) {
            return base;
        }
    }
    name
}

fn round(value: f64) -> f64 {
    let rounded = (value * 1e4).round() / 1e4;
    if rounded == 0.0 { 0.0 } else { rounded }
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

/// Replaces `#n` references outside strings; with `blank_strings`, strings become `''`.
fn rewrite_text(text: &str, mut map: impl FnMut(u64) -> Option<u64>, blank_strings: bool) -> String {
    let characters: Vec<char> = text.chars().collect();
    let mut result = String::with_capacity(text.len());
    let mut index = 0;
    while index < characters.len() {
        let character = characters[index];
        if character == '\'' {
            let mut end = index + 1;
            while end < characters.len() {
                if characters[end] == '\'' {
                    if characters.get(end + 1) == Some(&'\'') {
                        end += 2;
                        continue;
                    }
                    break;
                }
                end += 1;
            }
            if blank_strings {
                result.push_str("''");
            } else {
                result.extend(&characters[index..=end.min(characters.len() - 1)]);
            }
            index = end + 1;
        } else if character == '#' {
            let mut end = index + 1;
            while end < characters.len() && characters[end].is_ascii_digit() {
                end += 1;
            }
            let number: Option<u64> = characters[index + 1..end].iter().collect::<String>().parse().ok();
            match number.and_then(&mut map) {
                Some(new) => {
                    let _ = write!(result, "#{new}");
                }
                None => result.extend(&characters[index..end]),
            }
            index = end;
        } else if !character.is_whitespace() {
            result.push(character);
            index += 1;
        } else {
            index += 1;
        }
    }
    result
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
    fn rigid_transforms_invert_and_multiply() {
        let a = frame([1.0, 2.0, 3.0], [0.0, 0.0, 1.0], [0.0, 1.0, 0.0]);
        let product = multiply(&a, &invert(&a));
        assert!(is_identity(&product));
        assert!(determinant(&a) > 0.0);
    }
}
