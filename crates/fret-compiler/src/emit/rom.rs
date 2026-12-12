//! Structural templates and static styling records with exact expression references.
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use fret_syntax::{
    BuiltinDirective, SyntaxKind as K, SyntaxNode,
    ast::{self, AstNode, Expr as AstExpr},
};

use super::{
    pools::{PoolReference, PoolReferences},
    *,
};
use crate::typecheck::{
    Owner, ValueBinding,
    expr::{numeric, scalar, text},
    name,
    skin::SkinLut,
    structure::{mod_track_peak, motion_timing, motion_track_name},
    tokens::fold,
};

const NO_DAG: u32 = u32::MAX;

pub(super) fn node_sources(
    program: &LinkedProgram,
    checked: &Checked,
) -> Result<Vec<crate::NodeSource>, LoadError> {
    let mut sources = Vec::new();
    for (id, owner) in checked.owners.iter().enumerate().filter(|(_, owner)| {
        owner.kind == DagOwnerKind::AppComponent && owner.node.kind() == K::Component
    }) {
        let id = u16::try_from(id).map_err(|_| CAPACITY)?;
        let module = program.modules.get(owner.module).ok_or(INVALID)?;
        for (record, node) in tree_nodes(&owner.node).enumerate() {
            if matches!(node.kind(), K::Node | K::Component) {
                let range = node.range();
                sources.push(crate::NodeSource {
                    owner: id,
                    record: count(record)?,
                    path: module.path.clone(),
                    span: (range.start, range.end),
                });
            }
        }
    }
    Ok(sources)
}

pub(super) fn templates(
    checked: &Checked,
    types: &EncodedTypes,
    strings: &mut Strings,
    pool_refs: &PoolReferences,
) -> Result<Section, LoadError> {
    let mut bytes = Vec::new();
    let rom = Rom {
        checked,
        types,
        pool_refs,
    };
    let (owners, globals): (Vec<_>, Vec<_>) = checked
        .owners
        .iter()
        .enumerate()
        .filter(|(_, o)| o.kind == DagOwnerKind::AppComponent)
        .filter(|(id, owner)| owner.node.kind() == K::Component || has_owner_bindings(checked, *id))
        .partition(|(_, owner)| owner.node.kind() == K::Component);
    let owner_count = count(owners.len())?;
    for n in [
        owner_count,
        count(checked.structure.export_parts.len())?,
        count(checked.survivors.len())?,
        count(globals.len())?,
    ] {
        bytes.extend_from_slice(&n.to_le_bytes());
    }
    for (id, owner) in owners {
        rom.write_owner(&mut bytes, strings, id, owner)?;
    }
    for ((component, part), caps) in &checked.structure.export_parts {
        bytes.extend_from_slice(&blake3_64(component.as_bytes()).to_le_bytes());
        bytes.extend_from_slice(&blake3_64(part.as_bytes()).to_le_bytes());
        bytes.push(*caps);
        bytes.extend_from_slice(&[0; 7]);
    }
    for survivor in &checked.survivors {
        bytes.extend_from_slice(&survivor.stable_hash.to_le_bytes());
        bytes.extend_from_slice(&survivor.type_hash.to_le_bytes());
        bytes.extend_from_slice(&survivor.owner.to_le_bytes());
        bytes.extend_from_slice(&survivor.slot.to_le_bytes());
        bytes.extend_from_slice(&[0; 4]);
    }
    for (id, owner) in globals {
        rom.write_owner(&mut bytes, strings, id, owner)?;
    }
    Ok(Section {
        kind: SectionKind::TemplateRom,
        count: owner_count,
        bytes,
    })
}

pub(super) fn static_styles(
    program: &LinkedProgram,
    checked: &Checked,
    types: &EncodedTypes,
    strings: &mut Strings,
    role: BundleRole,
    admission: &mut StaticAdmissionSummary,
    pool_refs: &PoolReferences,
) -> Result<Section, LoadError> {
    let mut bytes = Vec::new();
    let rom = Rom {
        checked,
        types,
        pool_refs,
    };
    let owners: Vec<_> = checked
        .owners
        .iter()
        .enumerate()
        .filter(|(id, o)| {
            matches!(o.kind, DagOwnerKind::AppSkin | DagOwnerKind::ModSkin)
                && (matches!(o.node.kind(), K::Skin | K::Keyframes)
                    || has_owner_bindings(checked, *id))
        })
        .collect();
    let owner_count = count(owners.len())?;
    let tracks = checked
        .owners
        .iter()
        .enumerate()
        .filter(|(_, o)| o.kind != DagOwnerKind::ModOverride)
        .map(|(id, o)| {
            let owner = u16::try_from(id).map_err(|_| CAPACITY)?;
            let bindings = bound_values(checked, owner, &o.node);
            Ok((
                owner,
                motion(program, checked, o.module, &o.node, &bindings, role)?,
            ))
        })
        .collect::<Result<Vec<_>, LoadError>>()?;
    let track_count = tracks
        .iter()
        .try_fold(0usize, |n, (_, t)| n.checked_add(t.len()).ok_or(CAPACITY))?;
    let frames = keyframe_points(&owners, role)?;
    for value in [
        owner_count,
        count(track_count)?,
        count(frames.len())?,
        count(checked.skin_luts.len())?,
    ] {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    for (id, owner) in owners {
        rom.write_owner(&mut bytes, strings, id, owner)?;
    }
    for (id, tracks) in tracks {
        admission.concurrent_anim_tracks = admission
            .concurrent_anim_tracks
            .saturating_add(u16::try_from(tracks.len()).map_err(|_| CAPACITY)?);
        for track in tracks {
            write_track(&mut bytes, id, track);
        }
    }
    for frame in frames {
        bytes.extend_from_slice(&frame.owner.to_le_bytes());
        bytes.extend_from_slice(&u16::from(frame.emits).to_le_bytes());
        bytes.extend_from_slice(&frame.record.to_le_bytes());
        bytes.extend_from_slice(&frame.position.to_le_bytes());
    }
    for (&owner, lut) in &checked.skin_luts {
        let definition = checked.owners.get(usize::from(owner)).ok_or(INVALID)?;
        let id = checked
            .skin_ids
            .get(&(definition.module, definition.node.range().start))
            .ok_or(INVALID)?;
        write_skin_lut(&mut bytes, types, owner, *id, lut)?;
    }
    Ok(Section {
        kind: SectionKind::SkinAndKeyframe,
        count: owner_count,
        bytes,
    })
}

fn write_skin_lut(
    bytes: &mut Vec<u8>,
    types: &EncodedTypes,
    owner: u16,
    id: u32,
    lut: &SkinLut,
) -> Result<(), LoadError> {
    // The header is followed by 8-byte parameter records, variable-length guard rows,
    // and a dense u16 row-index table in variant-major order over the masked state bits.
    for field in [
        owner,
        lut.pseudo_mask,
        lut.variants,
        u16::try_from(lut.parameters.len()).map_err(|_| CAPACITY)?,
        u16::try_from(lut.rows.len()).map_err(|_| CAPACITY)?,
        u16::try_from(lut.entries.len()).map_err(|_| CAPACITY)?,
    ] {
        bytes.extend_from_slice(&field.to_le_bytes());
    }
    bytes.extend_from_slice(&id.to_le_bytes());
    for parameter in &lut.parameters {
        bytes.extend_from_slice(&parameter.slot.to_le_bytes());
        bytes.extend_from_slice(&types.id(parameter.ty).ok_or(INVALID)?.to_le_bytes());
        bytes.extend_from_slice(&parameter.cardinality().to_le_bytes());
        bytes.extend_from_slice(&[0; 2]);
    }
    for row in &lut.rows {
        bytes.extend_from_slice(&count(row.len())?.to_le_bytes());
        for guard in row {
            bytes.extend_from_slice(&guard.dag.to_le_bytes());
            bytes.extend_from_slice(&u32::from(guard.evaluate).to_le_bytes());
        }
    }
    for &entry in &lut.entries {
        bytes.extend_from_slice(&entry.to_le_bytes());
    }
    Ok(())
}

fn has_owner_bindings(checked: &Checked, owner: usize) -> bool {
    checked
        .bindings
        .iter()
        .any(|binding| usize::from(binding.owner) == owner)
}

struct KeyframePoint {
    owner: u16,
    record: u32,
    position: f32,
    emits: bool,
}

fn keyframe_points(
    owners: &[(usize, &Owner)],
    role: BundleRole,
) -> Result<Vec<KeyframePoint>, LoadError> {
    let mut points = Vec::new();
    for &(owner, item) in owners
        .iter()
        .filter(|(_, item)| item.node.kind() == K::Keyframes)
    {
        let owner = u16::try_from(owner).map_err(|_| CAPACITY)?;
        for (record, node) in tree_nodes(&item.node).enumerate() {
            let Some(frame) = ast::Frame::cast(node) else {
                continue;
            };
            let token = frame.position().ok_or(INVALID)?;
            let position = match token.text() {
                "from" => 0.0,
                "to" => 1.0,
                text => {
                    let (number, "%") = numeric(text).ok_or(INVALID)? else {
                        return Err(INVALID);
                    };
                    let number = number
                        .replace('_', "")
                        .parse::<f64>()
                        .map_err(|_| INVALID)?;
                    if !(0.0..=100.0).contains(&number) {
                        return Err(LoadError::ModPolicyOrBoundsViolation);
                    }
                    (number / 100.0) as f32
                }
            };
            let emits = frame.emissions().next().is_some();
            if emits && role == BundleRole::Mod {
                return Err(LoadError::ModPolicyOrBoundsViolation);
            }
            points.push(KeyframePoint {
                owner,
                record: count(record)?,
                position,
                emits,
            });
        }
    }
    points.sort_by(|a, b| {
        a.owner
            .cmp(&b.owner)
            .then_with(|| a.position.total_cmp(&b.position))
            .then(a.record.cmp(&b.record))
    });
    Ok(points)
}

pub(super) fn overrides(
    program: &LinkedProgram,
    checked: &Checked,
    types: &EncodedTypes,
    strings: &mut Strings,
    admission: &mut StaticAdmissionSummary,
    pool_refs: &PoolReferences,
) -> Result<Section, LoadError> {
    let mut bytes = Vec::new();
    let rom = Rom {
        checked,
        types,
        pool_refs,
    };
    let mut parts = checked.structure.overrides.iter().collect::<Vec<_>>();
    parts.sort_by(|a, b| (&a.component, &a.part).cmp(&(&b.component, &b.part)));
    let mut seen = std::collections::BTreeSet::new();
    let part_count = count(parts.len())?;
    bytes.extend_from_slice(&part_count.to_le_bytes());
    bytes.extend_from_slice(&[0; 12]);
    for part in parts {
        let component_hash = blake3_64(part.component.as_bytes());
        let part_hash = blake3_64(part.part.as_bytes());
        if !seen.insert((component_hash, part_hash)) {
            return Err(INVALID);
        }
        let (id, _) = checked
            .owners
            .iter()
            .enumerate()
            .find(|(_, o)| {
                let range = o.node.range();
                let part_range = part.body.range();
                o.kind == DagOwnerKind::ModOverride
                    && o.module == part.module
                    && range.start <= part_range.start
                    && part_range.end <= range.end
            })
            .ok_or(INVALID)?;
        let id = u16::try_from(id).map_err(|_| CAPACITY)?;
        let bindings = bound_values(checked, id, &part.body);
        let tracks = motion(
            program,
            checked,
            part.module,
            &part.body,
            &bindings,
            BundleRole::Mod,
        )?;
        let peak = mod_track_peak(program, part.module, &part.body);
        if peak > 4 {
            return Err(LoadError::ModPolicyOrBoundsViolation);
        }
        admission.concurrent_anim_tracks = admission
            .concurrent_anim_tracks
            .checked_add(u16::from(peak))
            .ok_or(CAPACITY)?;
        let buckets: Vec<_> = part
            .body
            .descendants()
            .filter_map(ast::WhenBlock::cast)
            .collect();
        bytes.extend_from_slice(&component_hash.to_le_bytes());
        bytes.extend_from_slice(&part_hash.to_le_bytes());
        bytes.extend_from_slice(&[part.caps, peak]);
        bytes.extend_from_slice(&id.to_le_bytes());
        bytes.extend_from_slice(&count(buckets.len())?.to_le_bytes());
        bytes.extend_from_slice(&count(bindings.len())?.to_le_bytes());
        bytes.extend_from_slice(&count(tracks.len())?.to_le_bytes());
        for bucket in buckets {
            let dag = binding_dag(&bindings, bucket.syntax(), "when");
            let predicate = dag_expr(checked, dag).ok_or(INVALID)?;
            let (required, forbidden) = pseudo_masks(predicate).unwrap_or((0, 0));
            bytes.extend_from_slice(&required.to_le_bytes());
            bytes.extend_from_slice(&forbidden.to_le_bytes());
            bytes.extend_from_slice(&dag.to_le_bytes());
        }
        for track in tracks {
            write_track(&mut bytes, id, track);
        }
        Tree::new(checked, types, id, &part.body, &bindings)?
            .write(&mut bytes, strings, &part.body)?;
        rom.write_bindings(&mut bytes, strings, &bindings)?;
    }
    Ok(Section {
        kind: SectionKind::ModOverrides,
        count: part_count,
        bytes,
    })
}

pub(super) const TRACK_LEN: usize = 52;
pub(super) const TREE_RECORD_LEN: usize = 20;
pub(super) const BINDING_LEN: usize = 20;

fn pseudo_masks(expr: &dag::Expr) -> Option<(u16, u16)> {
    use dag::ExprKind::*;
    match &expr.kind {
        Load {
            opcode: OP_LOAD_PSEUDO_STATE,
            a,
            ..
        } => Some((*a, 0)),
        Branch { condition, yes, no } if scalar(no) == Some(0) => {
            let (a, b) = pseudo_masks(condition)?;
            let (c, d) = pseudo_masks(yes)?;
            Some((a | c, b | d))
        }
        Unary {
            opcode: OP_PURE_ARITH,
            mode: dag::ARITH_NOT,
            value,
        } => {
            let Load {
                opcode: OP_LOAD_PSEUDO_STATE,
                a,
                ..
            } = value.kind
            else {
                return None;
            };
            Some((0, a))
        }
        _ => None,
    }
}

fn bound_values<'a>(
    checked: &'a Checked,
    owner: u16,
    root: &SyntaxNode,
) -> Vec<&'a crate::typecheck::ValueBinding> {
    let range = root.range();
    checked
        .bindings
        .iter()
        .filter(|b| b.owner == owner && b.span >= range.start && b.span <= range.end)
        .collect()
}

struct Rom<'a> {
    checked: &'a Checked,
    types: &'a EncodedTypes,
    pool_refs: &'a PoolReferences,
}

impl Rom<'_> {
    fn write_owner(
        &self,
        bytes: &mut Vec<u8>,
        strings: &mut Strings,
        id: usize,
        owner: &Owner,
    ) -> Result<(), LoadError> {
        let id = u16::try_from(id).map_err(|_| CAPACITY)?;
        let bindings = bound_values(self.checked, id, &owner.node);
        bytes.extend_from_slice(&id.to_le_bytes());
        bytes.extend_from_slice(&[owner.kind as u8, 0]);
        bytes.extend_from_slice(&strings.id(&owner.name)?.to_le_bytes());
        bytes.extend_from_slice(&count(bindings.len())?.to_le_bytes());
        Tree::new(self.checked, self.types, id, &owner.node, &bindings)?.write(
            bytes,
            strings,
            &owner.node,
        )?;
        self.write_bindings(bytes, strings, &bindings)
    }

    fn write_bindings(
        &self,
        bytes: &mut Vec<u8>,
        strings: &mut Strings,
        bindings: &[&ValueBinding],
    ) -> Result<(), LoadError> {
        for binding in bindings {
            let expr = dag_expr(self.checked, binding.dag).ok_or(INVALID)?;
            let ty = self.types.id(expr.ty).ok_or(INVALID)?;
            let (pool, handle) = match self.pool_refs.get(&binding.dag).copied() {
                None => (0, 0),
                Some(PoolReference::SizingClamp(id)) => (1, id),
                Some(PoolReference::Calc(id)) => (2, id),
                Some(PoolReference::Ink(id)) => (3, id),
                Some(PoolReference::BackgroundImage(id)) => (4, id),
                Some(PoolReference::TextMetrics(id)) => (5, id),
            };
            bytes.extend_from_slice(&strings.id(&binding.name)?.to_le_bytes());
            bytes.extend_from_slice(&binding.dag.to_le_bytes());
            bytes.extend_from_slice(&binding.slot.unwrap_or(u16::MAX).to_le_bytes());
            bytes.extend_from_slice(&ty.to_le_bytes());
            bytes.extend_from_slice(&[self.types.taint(ty).ok_or(INVALID)?, pool, 0, 0]);
            bytes.extend_from_slice(&handle.to_le_bytes());
        }
        Ok(())
    }
}

fn is_rom_node(node: &SyntaxNode) -> bool {
    ast::Expr::cast(node.clone()).is_none()
        && !matches!(
            node.kind(),
            K::Name
                | K::SurfaceKey
                | K::TypeExpr
                | K::PackageVisibility
                | K::DeclSuffix
                | K::DeprecatedField
        )
}

fn tree_nodes(root: &SyntaxNode) -> impl Iterator<Item = SyntaxNode> {
    let mut pending = vec![root.clone()];
    std::iter::from_fn(move || {
        while let Some(node) = pending.pop() {
            if is_rom_node(&node) {
                let children: Vec<_> = node.children().collect();
                pending.extend(children.into_iter().rev());
                return Some(node);
            }
        }
        None
    })
}

const NO_RECORD: u32 = u32::MAX;
type NodeSite = (u32, u32, u16);

fn node_site(node: &SyntaxNode) -> NodeSite {
    let range = node.range();
    (range.start, range.end, node.kind() as u16)
}

struct Tree<'a> {
    checked: &'a Checked,
    types: &'a EncodedTypes,
    owner: u16,
    bindings: &'a [&'a ValueBinding],
    bindings_by_span: BTreeMap<u32, Vec<u32>>,
    records: BTreeMap<NodeSite, u32>,
}

impl<'a> Tree<'a> {
    fn new(
        checked: &'a Checked,
        types: &'a EncodedTypes,
        owner: u16,
        root: &SyntaxNode,
        bindings: &'a [&'a ValueBinding],
    ) -> Result<Self, LoadError> {
        let mut bindings_by_span = BTreeMap::<u32, Vec<u32>>::new();
        for (index, binding) in bindings.iter().enumerate() {
            bindings_by_span
                .entry(binding.span)
                .or_default()
                .push(count(index)?);
        }
        let records = tree_nodes(root)
            .enumerate()
            .map(|(index, node)| Ok((node_site(&node), count(index)?)))
            .collect::<Result<_, LoadError>>()?;
        Ok(Self {
            checked,
            types,
            owner,
            bindings,
            bindings_by_span,
            records,
        })
    }

    fn record(&self, node: &SyntaxNode) -> u32 {
        self.records
            .get(&node_site(node))
            .copied()
            .unwrap_or(NO_RECORD)
    }

    fn write(
        &self,
        bytes: &mut Vec<u8>,
        strings: &mut Strings,
        root: &SyntaxNode,
    ) -> Result<(), LoadError> {
        bytes.extend_from_slice(&count(self.records.len())?.to_le_bytes());
        self.write_node(bytes, strings, root)?;
        Ok(())
    }

    fn write_node(
        &self,
        bytes: &mut Vec<u8>,
        strings: &mut Strings,
        node: &SyntaxNode,
    ) -> Result<u32, LoadError> {
        if !is_rom_node(node) {
            return Ok(0);
        }
        let site = (self.owner, node.range().start);
        let symbol = match node.kind() {
            K::EmitOp => self.checked.emit_targets.get(&site).cloned(),
            K::BindField => self
                .checked
                .event_bindings
                .get(&site)
                .and_then(|binding| binding.native_name.clone()),
            _ => None,
        }
        .or_else(|| node_symbol(node));
        let handle = ast::child::<ast::Ref>(node).and_then(|r| r.name());
        let refs = self
            .bindings_by_span
            .get(&node.range().start)
            .map_or(&[][..], Vec::as_slice);
        let mut payload = Vec::new();
        let flags = self.node_payload(node, strings, &mut payload)?;

        // Preorder record: kind, binding count, subtree record count, name and handle
        // string IDs, flags, payload word count, local binding indices, then payload.
        bytes.extend_from_slice(&(node.kind() as u16).to_le_bytes());
        bytes.extend_from_slice(
            &u16::try_from(refs.len())
                .map_err(|_| CAPACITY)?
                .to_le_bytes(),
        );
        let subtree = bytes.len();
        bytes.extend_from_slice(&[0; 4]);
        bytes.extend_from_slice(
            &symbol
                .map_or(Ok(u32::MAX), |s| strings.id(&s))?
                .to_le_bytes(),
        );
        bytes.extend_from_slice(
            &handle
                .map_or(Ok(u32::MAX), |t| strings.id(t.text()))?
                .to_le_bytes(),
        );
        bytes.extend_from_slice(&flags.to_le_bytes());
        bytes.extend_from_slice(
            &u16::try_from(payload.len())
                .map_err(|_| CAPACITY)?
                .to_le_bytes(),
        );
        for &word in refs.iter().chain(&payload) {
            bytes.extend_from_slice(&word.to_le_bytes());
        }
        let size = node.children().try_fold(1u32, |size, child| {
            size.checked_add(self.write_node(bytes, strings, &child)?)
                .ok_or(CAPACITY)
        })?;
        let end = subtree.checked_add(4).ok_or(CAPACITY)?;
        bytes
            .get_mut(subtree..end)
            .ok_or(INVALID)?
            .copy_from_slice(&size.to_le_bytes());
        Ok(size)
    }

    fn dag(&self, node: &SyntaxNode, name: &str) -> u32 {
        self.bindings_by_span
            .get(&node.range().start)
            .into_iter()
            .flatten()
            .filter_map(|&id| self.bindings.get(id as usize))
            .find(|binding| binding.name == name)
            .map_or(NO_DAG, |binding| binding.dag)
    }

    fn child_record(&self, node: &SyntaxNode, kinds: &[K]) -> u32 {
        node.children()
            .find(|child| kinds.contains(&child.kind()))
            .map_or(NO_RECORD, |child| self.record(&child))
    }

    fn node_payload(
        &self,
        node: &SyntaxNode,
        strings: &mut Strings,
        payload: &mut Vec<u32>,
    ) -> Result<u16, LoadError> {
        let flags = match node.kind() {
            K::Component => {
                let owner = self
                    .checked
                    .owners
                    .get(usize::from(self.owner))
                    .ok_or(INVALID)?;
                for name in &owner.entry_names {
                    payload.push(strings.id(name)?);
                }
                0
            }
            K::IfNode | K::IfHandler => {
                let cond = ast::child::<ast::IfCond>(node).ok_or(INVALID)?;
                payload.extend([
                    self.dag(cond.syntax(), "if"),
                    self.child_record(node, &[K::Body, K::Handler]),
                    self.child_record(node, &[K::ElseNode, K::ElseHandler]),
                ]);
                u16::from(cond.let_condition().is_some())
            }
            K::MatchNode | K::MatchHandler => {
                let kinds = [K::NodeArm, K::HandlerArm];
                let count_arms = node
                    .children()
                    .filter(|child| kinds.contains(&child.kind()))
                    .count();
                payload.extend([
                    self.dag(node, "match"),
                    self.child_record(node, &kinds),
                    count(count_arms)?,
                ]);
                0
            }
            K::NodeArm | K::HandlerArm => {
                payload.extend([
                    self.dag(node, "arm"),
                    self.child_record(node, &[K::Body, K::Handler]),
                ]);
                0
            }
            K::ForNode => {
                let source = ast::child::<ast::ForSource>(node).ok_or(INVALID)?;
                let mut identity = Blake3Hasher::new();
                hash_syntax(source.syntax(), &mut identity);
                let identity = identity.finalize();
                let &[item, index] = self
                    .checked
                    .loop_slots
                    .get(&(self.owner, node.range().start))
                    .ok_or(INVALID)?;
                payload.extend([
                    self.dag(source.syntax(), "for"),
                    self.dag(source.syntax(), "key"),
                    self.child_record(node, &[K::Body]),
                    item.map_or(NO_RECORD, u32::from),
                    index.map_or(NO_RECORD, u32::from),
                    u32::from_le_bytes(identity[..4].try_into().map_err(|_| INVALID)?),
                    u32::from_le_bytes(identity[4..8].try_into().map_err(|_| INVALID)?),
                ]);
                u16::from(source.virtualization().is_some())
            }
            K::WhenBlock => {
                payload.push(self.dag(node, "when"));
                0
            }
            K::FillSlot => {
                let relay = ast::FillSlot::cast(node.clone())
                    .is_some_and(|fill| fill.arguments().any(|arg| arg.is_relay()));
                u16::from(relay)
            }
            K::FillArg => {
                if let Some(&(field, slot)) = self
                    .checked
                    .fill_arguments
                    .get(&(self.owner, node.range().start))
                {
                    payload.extend([u32::from(field), u32::from(slot)]);
                }
                0
            }
            K::BindField => {
                if let Some(binding) = self
                    .checked
                    .event_bindings
                    .get(&(self.owner, node.range().start))
                {
                    payload.extend([u32::from(binding.field), u32::from(binding.slot)]);
                }
                0
            }
            K::Event => {
                let fields = self
                    .checked
                    .event_signatures
                    .get(&(self.owner, node.range().start))
                    .ok_or(INVALID)?;
                for (name, ty) in fields {
                    payload.push(
                        name.as_deref()
                            .map_or(Ok(NO_RECORD), |name| strings.id(name))?,
                    );
                    payload.push(u32::from(self.types.id(*ty).ok_or(INVALID)?));
                }
                0
            }
            K::SetOp => {
                let target = ast::SetOp::cast(node.clone())
                    .and_then(|set| set.target())
                    .ok_or(INVALID)?;
                payload.extend([self.dag(node, "set"), self.dag(target.syntax(), "place")]);
                0
            }
            K::EmitOp => {
                let emit = ast::EmitOp::cast(node.clone()).ok_or(INVALID)?;
                if let Some(target) = emit.channel_target() {
                    payload.push(self.dag(node, "write_intent"));
                    payload.extend(
                        target
                            .places()
                            .map(|place| self.dag(place.syntax(), "place")),
                    );
                    1
                } else {
                    for argument in emit.arguments() {
                        let span = argument.syntax().range().start;
                        let binding = self
                            .bindings_by_span
                            .get(&span)
                            .and_then(|refs| refs.first())
                            .and_then(|&id| self.bindings.get(id as usize))
                            .ok_or(INVALID)?;
                        payload.extend([
                            binding.dag,
                            u32::from(binding.slot.ok_or(INVALID)?),
                            argument.key().map_or(Ok(NO_RECORD), |key| {
                                strings.id(key.identifier().ok_or(INVALID)?.text())
                            })?,
                        ]);
                    }
                    u16::from(
                        self.checked
                            .named_emits
                            .contains(&(self.owner, node.range().start)),
                    ) << 1
                }
            }
            K::SkinSpread => {
                let key = (self.owner, node.range().start);
                payload.push(*self.checked.skin_spreads.get(&key).ok_or(INVALID)?);
                0
            }
            K::Choreo => {
                payload.push(self.dag(node, "choreography"));
                let condition = ast::Choreo::cast(node.clone())
                    .and_then(|choreo| choreo.condition())
                    .ok_or(INVALID)?;
                let mut hash = Blake3Hasher::new();
                hash_syntax(condition.syntax(), &mut hash);
                let digest = hash.finalize();
                for bytes in digest.as_chunks::<4>().0.iter().take(2) {
                    payload.push(u32::from_le_bytes(*bytes));
                }
                0
            }
            K::EdgeStates => {
                if let Some(states) = self
                    .checked
                    .choreography_states
                    .get(&(self.owner, node.range().start))
                {
                    payload.extend(states);
                    0
                } else {
                    1
                }
            }
            K::Handoff => {
                let value = ast::Handoff::cast(node.clone())
                    .and_then(|h| h.value())
                    .ok_or(INVALID)?;
                match value.member().ok_or(INVALID)?.text() {
                    "immediate" => 0,
                    "wait_exit" => 1,
                    "overlap" => {
                        payload.push(self.dag(node, "overlap"));
                        2
                    }
                    _ => return Err(INVALID),
                }
            }
            K::MotionCue => {
                let cue = ast::MotionCue::cast(node.clone()).ok_or(INVALID)?;
                let mut args = cue.arguments();
                let asset = args
                    .next()
                    .filter(|arg| arg.key().is_none())
                    .ok_or(INVALID)?;
                let asset = self.dag(asset.syntax(), "cue");
                if dag_expr(self.checked, asset).is_none_or(|value| value.ty != TY_ASSET_CUE_ID) {
                    return Err(INVALID);
                }
                let mut haptic = NO_DAG;
                let mut param = NO_DAG;
                for arg in args {
                    let name = arg.key().and_then(|key| key.identifier()).ok_or(INVALID)?;
                    let dag = self.dag(arg.syntax(), "cue");
                    let ty = dag_expr(self.checked, dag).ok_or(INVALID)?.ty;
                    let slot = match (name.text(), ty) {
                        ("haptic", TY_U64_ID) => &mut haptic,
                        ("param", TY_NUMBER_ID | TY_INT_ID) => &mut param,
                        _ => return Err(INVALID),
                    };
                    if std::mem::replace(slot, dag) != NO_DAG {
                        return Err(INVALID);
                    }
                }
                // Optional fields use the same absent-DAG sentinel as the offset.
                payload.extend([asset, self.dag(node, "delay"), haptic, param]);
                0
            }
            K::Property
                if self
                    .checked
                    .owners
                    .get(usize::from(self.owner))
                    .is_some_and(|owner| {
                        matches!(
                            owner.kind,
                            DagOwnerKind::ModOverride | DagOwnerKind::ModSkin
                        )
                    })
                    && node_symbol(node).as_deref() == Some("box_shadow") =>
            {
                if let Some(expr) = dag_expr(self.checked, self.dag(node, "box_shadow"))
                    && let dag::ExprKind::Composite { slots } = &expr.kind
                    && let Some((field, _)) = self.checked.types.field(expr.ty, "blur")
                    && slots.iter().any(|(slot, _)| *slot == field)
                {
                    // Nominal types in 0x04 carry slot types, so name the
                    // shadow's blur slot in its property record.
                    payload.push(u32::from(field));
                }
                0
            }
            K::Node => {
                let flags =
                    self.render_payload(&ast::Node::cast(node.clone()).ok_or(INVALID)?, payload);
                if let Some(ports) = self
                    .checked
                    .output_reads
                    .get(&(self.owner, node.range().start))
                {
                    for (name, port) in ports {
                        payload.extend([
                            strings.id(name)?,
                            u32::from(port.slot),
                            u32::from(self.types.id(port.ty).ok_or(INVALID)?),
                        ]);
                    }
                }
                flags
            }
            K::Param => {
                if let Some(&slot) = self
                    .checked
                    .component_parameters
                    .get(&(self.owner, node.range().start))
                {
                    payload.push(u32::from(slot));
                }
                ast::Param::cast(node.clone()).map_or(0, param_flags)
            }
            K::State => {
                let ty = self
                    .checked
                    .state_types
                    .get(&(self.owner, node.range().start));
                if let Some(&ty) = ty {
                    payload.push(u32::from(self.types.id(ty).ok_or(INVALID)?));
                }
                0
            }
            K::Binding => ast::Binding::cast(node.clone())
                .map_or(0, |binding| binding_flags(binding.mode(), binding.policy())),
            K::Provide | K::Consume => {
                let &(context, slot) = self
                    .checked
                    .context_records
                    .get(&(self.owner, node.range().start))
                    .ok_or(INVALID)?;
                payload.push(u32::from(context));
                payload.extend(slot.map(u32::from));
                if let Some(provide) = ast::Provide::cast(node.clone()) {
                    binding_flags(provide.binding_mode(), None)
                } else {
                    u16::from(
                        ast::Consume::cast(node.clone()).is_some_and(|consume| consume.is_inout()),
                    )
                }
            }
            K::PartSpec => {
                let part = ast::PartSpec::cast(node.clone()).ok_or(INVALID)?;
                if let Some(inner) = part.inner_part().and_then(|part| part.identifier()) {
                    payload.push(strings.id(inner.text())?);
                }
                u16::from(part.is_exported())
            }
            K::ExportPart => {
                let part = ast::ExportPart::cast(node.clone()).ok_or(INVALID)?;
                let inner = part
                    .inner_part()
                    .and_then(|part| part.identifier())
                    .ok_or(INVALID)?;
                payload.push(strings.id(inner.text())?);
                1
            }
            _ => 0,
        };
        Ok(flags)
    }

    fn render_payload(&self, node: &ast::Node, payload: &mut Vec<u32>) -> u16 {
        let Some(symbol) = node.name().map(|name_node| name(&name_node)) else {
            return 0;
        };
        // The lock takes precedence over authored overflow and text measurement.
        // It is also carried by the root of a Secret-accepting controller wrap.
        let mut flags = if self
            .checked
            .secret_hosts
            .contains(&(self.owner, node.syntax().range().start))
        {
            RENDER_LOCKED_SECRET_TEXT
        } else {
            0
        };
        if let Some(&callee) = self
            .checked
            .component_calls
            .get(&(self.owner, node.syntax().range().start))
        {
            payload.push(u32::from(callee));
            return flags | RENDER_COMPONENT;
        }

        let mut values = BTreeMap::new();
        if let Some(args) = node.actuals() {
            for argument in args.arguments() {
                let label = argument.key().and_then(|key| key.identifier());
                let label = label.as_ref().map_or(symbol.as_str(), |token| token.text());
                values.insert(label.to_owned(), self.dag(argument.syntax(), label));
            }
        }
        for property in node
            .items()
            .filter_map(|item| ast::Property::cast(item.syntax().clone()))
        {
            if let Some(key) = property.key().and_then(|key| key.identifier()) {
                values.insert(
                    key.text().to_owned(),
                    self.dag(property.syntax(), key.text()),
                );
            }
        }
        let get = |name: &str| values.get(name).copied().unwrap_or(NO_DAG);
        let bits = |name: &str| dag_expr(self.checked, get(name)).and_then(scalar);
        let variant = |property, name: &str| bits(property) == Some(blake3_64(name.as_bytes()));
        if variant("overflow", "clip") || variant("overflow_x", "clip") {
            flags |= RENDER_CLIP_X;
        }
        if variant("overflow", "clip") || variant("overflow_y", "clip") {
            flags |= RENDER_CLIP_Y;
        }
        if variant("sampling", "nearest") {
            flags |= RENDER_NEAREST;
        }
        if variant("direction", "rtl") {
            flags |= RENDER_RTL;
        }
        if variant("hit", "none") {
            flags |= RENDER_NO_HIT;
        }
        if variant("a11y", "decorative") {
            flags |= RENDER_DECORATIVE;
        }
        if variant("display", "contents") {
            flags |= RENDER_CONTENTS;
        }
        if variant("display", "none") || bits("visible") == Some(0) {
            flags |= RENDER_HIDDEN;
        }

        if matches!(symbol.as_str(), "text" | "rich_text") {
            let content = [symbol.as_str(), "text", "value", "content"]
                .into_iter()
                .map(get)
                .find(|&dag| dag != NO_DAG)
                .unwrap_or(NO_DAG);
            flags |= RENDER_TEXT;
            if bits("truncate") == Some(1) {
                flags |= RENDER_TRUNCATE;
            }
            let max_lines = bits("max_lines")
                .and_then(|bits| u16::try_from(bits).ok())
                .unwrap_or(0);
            // TextLeafPayload uses the record flags and these leaf-only words.
            payload.extend([
                content,
                get("truncate"),
                get("max_lines"),
                get("text_outline"),
                get("text_shadow"),
                u32::from(max_lines),
            ]);
        }
        flags
    }
}

fn hash_syntax(node: &SyntaxNode, hash: &mut Blake3Hasher) {
    for child in node.children_with_tokens() {
        match child {
            fret_syntax::SyntaxElement::Node(node) => hash_syntax(&node, hash),
            fret_syntax::SyntaxElement::Token(token) if !token.kind().is_trivia() => {
                hash.update(&(token.kind() as u16).to_le_bytes());
                hash.update(&(token.text().len() as u32).to_le_bytes());
                hash.update(token.text().as_bytes());
            }
            _ => (),
        }
    }
}

const RENDER_COMPONENT: u16 = 1 << 0;
const RENDER_TEXT: u16 = 1 << 1;
const RENDER_SECRET: u16 = 1 << 2;
const RENDER_CLIP_X: u16 = 1 << 3;
const RENDER_CLIP_Y: u16 = 1 << 4;
const RENDER_TRUNCATE: u16 = 1 << 5;
const RENDER_NEAREST: u16 = 1 << 6;
const RENDER_RTL: u16 = 1 << 7;
const RENDER_NO_HIT: u16 = 1 << 8;
const RENDER_DECORATIVE: u16 = 1 << 9;
const RENDER_CONTENTS: u16 = 1 << 10;
const RENDER_HIDDEN: u16 = 1 << 11;
// Fixed text measurement and zero scrollable overflow, including empty text.
const RENDER_CONSTANT_GEOMETRY: u16 = 1 << 12;
// Both baselines come only from the primary font's static metrics.
const RENDER_STATIC_BASELINE: u16 = 1 << 13;
const RENDER_LOCKED_SECRET_TEXT: u16 = RENDER_SECRET
    | RENDER_CLIP_X
    | RENDER_CLIP_Y
    | RENDER_CONSTANT_GEOMETRY
    | RENDER_STATIC_BASELINE;

fn param_flags(param: ast::Param) -> u16 {
    let mode = match param.mode() {
        ast::ParamMode::Input => 0,
        ast::ParamMode::Inout => 1,
        ast::ParamMode::RequiredInout => 2,
        ast::ParamMode::RootProps => 3,
    };
    mode | (u16::from(param.default_value().is_some()) << 2)
}

fn binding_flags(mode: Option<ast::BindingMode>, policy: Option<ast::Policy>) -> u16 {
    let mode = match mode {
        None => 0,
        Some(ast::BindingMode::Read) => 1,
        Some(ast::BindingMode::Write) => 2,
        Some(ast::BindingMode::Forward) => 3,
    };
    let policy = policy.map_or(0, |policy| {
        policy
            .choices()
            .filter_map(|choice| choice.identifier())
            .fold(0, |mask, token| {
                mask | match token.text() {
                    "change" => 1,
                    "blur" => 2,
                    "enter" => 4,
                    _ => 0,
                }
            })
    });
    mode | (policy << 2)
}

fn node_symbol(node: &SyntaxNode) -> Option<String> {
    if node.kind() == K::SkinSpread {
        return None;
    }
    if let Some(on) = ast::On::cast(node.clone()) {
        return on.event()?.identifier().map(|name| name.text().to_owned());
    }
    if let Some(arg) = ast::SlotHeadArg::cast(node.clone())
        && let Some(part) = arg.part().and_then(|key| key.identifier())
    {
        return Some(part.text().to_owned());
    }
    ast::child::<ast::Name>(node)
        .map(|value| name(&value))
        .or_else(|| {
            ast::child::<ast::SurfaceKey>(node)
                .and_then(|key| key.identifier())
                .map(|token| token.text().to_owned())
        })
        .or_else(|| {
            ast::PlaceField::cast(node.clone())
                .and_then(|field| field.member())
                .map(|token| token.text().to_owned())
        })
        .or_else(|| {
            ast::EdgeState::cast(node.clone())
                .and_then(|state| state.value_token())
                .map(|token| token.text().to_owned())
        })
        .or_else(|| {
            ast::LocalBind::cast(node.clone())
                .and_then(|binder| binder.identifier())
                .map(|token| token.text().to_owned())
        })
}

const MOTION_EXIT: u16 = 1 << 0;
const MOTION_INFINITE: u16 = 1 << 1;
const MOTION_KEEP: u16 = 1 << 2;
const MOTION_ENTER: u16 = 1 << 3;
const MOTION_TRANSITION: u16 = 1 << 8;
const MOTION_CHOREOGRAPHY: u16 = 1 << 9;

struct Track {
    duration: f32,
    delay: f32,
    iterations: f32,
    flags: u16,
    key: u64,
    frames: u16,
    record: u32,
    duration_dag: u32,
    delay_dag: u32,
    iterations_dag: u32,
    curve_dag: u32,
    restart_dag: u32,
}

impl Default for Track {
    fn default() -> Self {
        Self {
            duration: 0.0,
            delay: 0.0,
            iterations: 1.0,
            flags: 0,
            key: 0,
            frames: u16::MAX,
            record: u32::MAX,
            duration_dag: NO_DAG,
            delay_dag: NO_DAG,
            iterations_dag: NO_DAG,
            curve_dag: NO_DAG,
            restart_dag: NO_DAG,
        }
    }
}

fn motion(
    program: &LinkedProgram,
    checked: &Checked,
    module: usize,
    node: &SyntaxNode,
    bindings: &[&ValueBinding],
    role: BundleRole,
) -> Result<Vec<Track>, LoadError> {
    let mut out = Vec::new();
    for (record, child) in tree_nodes(node).enumerate() {
        let mut track = Track {
            record: count(record)?,
            ..Track::default()
        };
        let mut flags = MotionFlags::default();
        if let Some(directive) = ast::DirectiveAttachment::cast(child.clone()) {
            let (key, transition) = match directive.builtin() {
                Some(BuiltinDirective::Animation) => ("animation", false),
                Some(BuiltinDirective::Transition) => ("transition", true),
                _ => continue,
            };
            if transition {
                track.flags |= MOTION_TRANSITION;
            }
            if let Some(timing) = motion_timing(program, module, &directive) {
                track.duration = timing.duration_ms;
                track.delay = timing.delay_ms;
                track.iterations = timing.iterations;
            } else if role == BundleRole::Mod {
                return Err(LoadError::ModPolicyOrBoundsViolation);
            }
            if let Some(name) = motion_track_name(program, module, &directive) {
                track.key = blake3_64(name.as_bytes());
            }
            if let Some(payload) = directive.payload() {
                for (field, k, value) in payload
                    .arguments()
                    .filter_map(|a| Some((a.clone(), a.key()?, a.value()?)))
                {
                    let k = k.identifier().ok_or(INVALID)?;
                    let reference =
                        binding_dag(bindings, field.syntax(), &format!("@{key}:{}", k.text()));
                    match k.text() {
                        "frames" => {
                            let AstExpr::Name(frame) = ungroup(value) else {
                                return Err(INVALID);
                            };
                            track.frames = frame_owner(
                                program,
                                checked,
                                module,
                                &frame.name().ok_or(INVALID)?,
                            )?;
                        }
                        "track" if track.key == 0 => {
                            let resolved = dag_expr(checked, reference)
                                .and_then(text)
                                .filter(|name| !name.is_empty())
                                .ok_or(INVALID)?;
                            track.key = blake3_64(resolved.as_bytes());
                        }
                        field => {
                            motion_field(&mut track, &mut flags, field, &value, reference, checked)
                        }
                    }
                }
            }
        } else if let Some(t) = ast::Track::cast(child) {
            track.flags |= MOTION_CHOREOGRAPHY;
            if let Some(frames) = t.frames() {
                track.frames = frame_owner(program, checked, module, &frames)?;
                let frame = checked
                    .owners
                    .get(usize::from(track.frames))
                    .ok_or(INVALID)?;
                track.key = blake3_64(frame.name.as_bytes());
            } else if let Some(property) = t.property().and_then(|key| key.identifier()) {
                track.flags |= MOTION_TRANSITION;
                track.key = blake3_64(format!(".{}", property.text()).as_bytes());
            }
            for field in t.fields() {
                if let (Some(k), Some(value)) = (field.key(), field.value()) {
                    let dag = binding_dag(bindings, field.syntax(), k.text());
                    motion_field(&mut track, &mut flags, k.text(), &value, dag, checked);
                }
            }
            if let Some(offset) = t.offset()
                && let Some(value) = offset.value()
            {
                let dag = binding_dag(bindings, offset.syntax(), "delay");
                motion_field(&mut track, &mut flags, "delay", &value, dag, checked);
            }
        } else {
            continue;
        }
        track.flags |= flags.bits();
        if role == BundleRole::Mod {
            verify_mod_motion_timing(
                track.duration,
                track.delay,
                track.iterations,
                track.flags & MOTION_EXIT != 0,
                track.flags & MOTION_INFINITE != 0,
                track.flags & MOTION_KEEP != 0,
            )?;
        }
        out.push(track);
    }
    Ok(out)
}

fn frame_owner(
    program: &LinkedProgram,
    checked: &Checked,
    module: usize,
    frames: &ast::Name,
) -> Result<u16, LoadError> {
    let symbol = program
        .resolve(module, &name(frames))
        .filter(|s| s.node.kind() == K::Keyframes)
        .ok_or(INVALID)?;
    let index = checked
        .owners
        .iter()
        .position(|owner| {
            owner.module == symbol.module && owner.node.range() == symbol.node.range()
        })
        .ok_or(INVALID)?;
    u16::try_from(index).map_err(|_| CAPACITY)
}

#[derive(Default)]
struct MotionFlags {
    phase: u16,
    fill: Option<u16>,
    direction: u16,
    infinite: bool,
    keep: bool,
}

impl MotionFlags {
    fn bits(&self) -> u16 {
        let fill = self.fill.unwrap_or(match self.phase {
            MOTION_ENTER => 2,
            MOTION_EXIT => 1,
            _ => 0,
        });
        self.phase
            | (fill << 4)
            | (self.direction << 6)
            | (u16::from(self.infinite) * MOTION_INFINITE)
            | (u16::from(self.keep) * MOTION_KEEP)
    }
}

fn ungroup(mut value: AstExpr) -> AstExpr {
    while let AstExpr::Group(group) = &value {
        let Some(inner) = group.expression() else {
            break;
        };
        value = inner;
    }
    value
}

fn binding_dag(bindings: &[&ValueBinding], node: &SyntaxNode, name: &str) -> u32 {
    bindings
        .iter()
        .find(|b| b.span == node.range().start && b.name == name)
        .map_or(NO_DAG, |b| b.dag)
}

fn dag_expr(checked: &Checked, reference: u32) -> Option<&dag::Expr> {
    checked
        .dags
        .get(usize::try_from(reference).ok()?)
        .map(|dag| &dag.root)
}

fn constant_number(checked: &Checked, reference: u32, duration: bool) -> Option<f32> {
    let folded = fold(dag_expr(checked, reference)?.clone());
    let bits = scalar(&folded)?;
    let value = match folded.ty {
        TY_DURATION_ID if duration => f64::from_bits(bits),
        TY_INT_ID if !duration || bits == 0 => bits as i64 as f64,
        TY_NUMBER_ID | TY_RATIO_ID if !duration => f64::from_bits(bits),
        _ => return None,
    } as f32;
    value.is_finite().then_some(value)
}

fn literal_duration(value: &AstExpr) -> Option<f32> {
    let AstExpr::Literal(lit) = ungroup(value.clone()) else {
        return None;
    };
    let token = lit.value()?;
    let (number, unit) = numeric(token.text())?;
    let value = number.replace('_', "").parse::<f32>().ok()?;
    match unit {
        "s" => Some(value * 1000.0),
        "ms" => Some(value),
        _ => None,
    }
}

fn motion_field(
    track: &mut Track,
    flags: &mut MotionFlags,
    name: &str,
    value: &AstExpr,
    dag: u32,
    checked: &Checked,
) {
    let member = match ungroup(value.clone()) {
        AstExpr::DotEnum(value) => value.member(),
        _ => None,
    };
    let member = member.as_ref().map(|t| t.text());
    match name {
        "duration" => {
            track.duration_dag = dag;
            if let Some(n) = constant_number(checked, dag, true).or_else(|| literal_duration(value))
            {
                track.duration = n;
            }
        }
        "delay" => {
            track.delay_dag = dag;
            if let Some(n) = constant_number(checked, dag, true).or_else(|| literal_duration(value))
            {
                track.delay = n;
            }
        }
        "iterations" => {
            track.iterations_dag = dag;
            flags.infinite = member == Some("infinite");
            if let Some(n) = constant_number(checked, dag, false) {
                track.iterations = n;
            }
        }
        "phase" => {
            flags.phase = match member {
                Some("enter") => MOTION_ENTER,
                Some("exit") => MOTION_EXIT,
                _ => 0,
            }
        }
        "fill" => {
            flags.fill = Some(match member {
                Some("forwards") => 1,
                Some("backwards") => 2,
                Some("both") => 3,
                _ => 0,
            })
        }
        "direction" => {
            flags.direction = match member {
                Some("reverse") => 1,
                Some("alternate") => 2,
                Some("alternate_reverse") => 3,
                _ => 0,
            }
        }
        "reduced_motion" => flags.keep = member == Some("keep"),
        "curve" => track.curve_dag = dag,
        "restart" => track.restart_dag = dag,
        _ => {}
    }
}

fn write_track(bytes: &mut Vec<u8>, owner: u16, track: Track) {
    bytes.extend_from_slice(&track.duration.to_le_bytes());
    bytes.extend_from_slice(&track.delay.to_le_bytes());
    bytes.extend_from_slice(&track.iterations.to_le_bytes());
    bytes.extend_from_slice(&track.flags.to_le_bytes());
    bytes.extend_from_slice(&owner.to_le_bytes());
    bytes.extend_from_slice(&track.key.to_le_bytes());
    bytes.extend_from_slice(&track.frames.to_le_bytes());
    bytes.extend_from_slice(&[0; 2]);
    for field in [
        track.record,
        track.duration_dag,
        track.delay_dag,
        track.iterations_dag,
        track.curve_dag,
        track.restart_dag,
    ] {
        bytes.extend_from_slice(&field.to_le_bytes());
    }
}
