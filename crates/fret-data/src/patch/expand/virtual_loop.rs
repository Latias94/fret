use super::*;
use fret_core::{ClipPath, layout::Length};

use crate::patch::virtual_adapter::{
    ViewportOwner, ViewportTier, VirtualAdapterError, VirtualAdapterSnapshot, VirtualCell,
    VirtualFieldSource, VirtualItemKey, VirtualRegion, VirtualRow, VirtualWindowItem, WindowBudget,
    geometry::CellPlacement,
};
use crate::schema::{AdapterDescriptor, AdapterTopology};
use crate::{
    UiValue::{I64, Object, Str, U64},
    blueprint::Parsed,
    value::replace_row_field,
};

impl Expansion<'_> {
    pub(super) fn virtual_viewport(
        &mut self,
        scope: &Scope<'_>,
        node: &Node,
    ) -> Checked<Option<ViewportOwner>> {
        let program = self.program;
        let Some((descriptor, budget)) = program.virtual_sites.viewports.get(&node.span) else {
            return Ok(None);
        };
        let tier = self.virtual_source(scope, node)?;
        let (tier, snapshot) = if let Some(tier) = tier {
            (tier, None)
        } else {
            let snapshot = adapter_snapshot(self.virtual_adapters, descriptor, node.span)?;
            let count = if let Some(window) = snapshot.as_window() {
                let admitted = window
                    .admit(*budget)
                    .map_err(|error| invalid(node.span, error.to_string()))?;
                admitted.rows.len() * admitted.columns.as_ref().map_or(1, Vec::len)
            } else {
                legacy_window(snapshot, *budget, node.span)?.len()
            };
            program.check_limit(SandboxLimit::ForItems, count, node.span)?;
            (
                ViewportTier::Adapter(snapshot.generation()),
                Some(snapshot.clone()),
            )
        };
        Ok(Some(ViewportOwner {
            tier,
            adapter: descriptor.id.as_str().into(),
            snapshot,
        }))
    }

    // `None` means the provider owns the viewport for this candidate.
    fn virtual_source(&mut self, scope: &Scope<'_>, node: &Node) -> Checked<Option<ViewportTier>> {
        let tier = if let Some(crate::schema::VirtualSourcePolicy::SlotThenRows { slot, rows }) =
            self.program
                .custom_tag(&node.tag)
                .map(|tag| tag.virtual_source_policy)
        {
            if scope.project_slot(slot).is_some() {
                Some(ViewportTier::Slot)
            } else if let Some((Local::Expr(rows), "")) = scope.lookup(rows) {
                self.watched.extend(rows.dependencies());
                match self.evaluate(rows, node.span)? {
                    Null => None,
                    List(_) => Some(ViewportTier::Rows),
                    _ => {
                        return Err(invalid(
                            node.span,
                            "virtual source rows must be a list or null",
                        )
                        .into());
                    }
                }
            } else {
                None
            }
        } else {
            None
        };
        if tier.is_some() {
            return Ok(tier);
        }
        let enabled = node
            .prop("@virtual-when")
            .map(|guard| self.condition(scope, guard))
            .transpose()?
            .unwrap_or(true);
        Ok((!enabled).then_some(ViewportTier::Authored))
    }

    pub(super) fn virtual_rows(
        &mut self,
        scope: &Scope<'_>,
        node: &Node,
        out: &mut Vec<Desired>,
        depth: usize,
    ) -> Checked<()> {
        let program = self.program;
        let plan = program
            .virtual_sites
            .loops
            .get(&node.span)
            .ok_or_else(|| invalid(node.span, "missing compiled virtual loop"))?;
        if let Some(viewport) = plan.viewport
            && std::iter::successors(Some(scope), |scope| scope.outer)
                .filter_map(|scope| scope.virtual_viewport_site)
                .find(|(span, _)| *span == viewport)
                .is_some_and(|(_, active)| !active)
        {
            return Ok(());
        }
        let snapshot = adapter_snapshot(self.virtual_adapters, &plan.adapter, node.span)?;
        let mut expansion = VirtualExpansion {
            node,
            scope,
            item: node
                .text("item")
                .ok_or_else(|| invalid(node.span, "missing virtual row name"))?,
            index: loop_index(node),
            plan,
            generation: snapshot.generation(),
            loop_site: format_smolstr!(
                "@virtual:{:?}:{:?}:{:?}:{:?}",
                scope.instance,
                scope.rows,
                scope.group,
                program.sites.as_ref().and_then(|sites| sites.key(node)),
            ),
            ordinal: 0,
        };
        let mut render =
            |index, key, value: &UiValue, fields: &[VirtualFieldSource], region, placement| {
                expansion.expand_row(
                    self,
                    out,
                    depth,
                    VirtualOccupant {
                        index,
                        key,
                        value,
                        fields,
                        region,
                        placement,
                        windowed: snapshot.as_window().is_some(),
                    },
                )
            };
        if let Some(window) = snapshot.as_window() {
            let admitted = window
                .admit(plan.budget)
                .map_err(|error| invalid(node.span, error.to_string()))?;
            let geometry = window
                .grid_placement(&admitted, plan.budget)
                .map_err(|error| invalid(node.span, error.to_string()))?;
            node.span.ensure(
                geometry.is_none() || plan.direct_viewport_child,
                "positioned virtual grid requires a loop directly inside its viewport",
            )?;
            let payload = |row, col| {
                window
                    .item(row, col)
                    .ok_or_else(|| invalid(node.span, VirtualAdapterError::MissingItem.to_string()))
            };
            for (row_slot, (row, row_key)) in admitted.rows.into_iter().enumerate() {
                if let Some(columns) = &admitted.columns {
                    for (col_slot, &(column, ref col_key)) in columns.iter().enumerate() {
                        let VirtualWindowItem { value, fields, .. } = payload(row, Some(column))?;
                        let region = VirtualRegion::for_axes(
                            row < plan.budget.frozen_rows,
                            column < plan.budget.frozen_columns,
                        );
                        let cell = VirtualCell {
                            row_key: row_key.clone(),
                            col_key: col_key.clone(),
                            row_index: row as i64,
                            col_index: column as i64,
                            region,
                            value: value.clone(),
                        };
                        let key = VirtualItemKey::Cell {
                            row: row_key.clone(),
                            column: col_key.clone(),
                        };
                        let value = cell_value(cell);
                        let placement = geometry.as_ref().map(|grid| grid.cell(row_slot, col_slot));
                        render(row, key, &value, fields, Some(region), placement)?;
                    }
                } else {
                    let VirtualWindowItem { value, fields, .. } = payload(row, None)?;
                    render(row, VirtualItemKey::Row(row_key), value, fields, None, None)?;
                }
            }
            window
                .check_revision()
                .map_err(|error| invalid(node.span, error.to_string()))?;
        } else {
            for index in legacy_window(snapshot, plan.budget, node.span)? {
                let key = snapshot
                    .key_at(index)
                    .ok_or_else(|| invalid(node.span, "missing virtual row key"))?;
                let row = snapshot
                    .row_at(index)
                    .ok_or_else(|| invalid(node.span, "missing virtual row snapshot"))?;
                render(
                    index,
                    VirtualItemKey::Row(key.clone()),
                    row,
                    &[],
                    None,
                    None,
                )?;
            }
        }
        Ok(())
    }
}

fn adapter_snapshot<'a>(
    adapters: Option<&'a crate::patch::virtual_adapter::VirtualAdapters>,
    descriptor: &AdapterDescriptor,
    span: Span,
) -> Parsed<&'a VirtualAdapterSnapshot> {
    adapters
        .and_then(|adapters| adapters.get(&descriptor.id))
        .ok_or_else(|| invalid(span, format!("missing virtual adapter `{}`", descriptor.id)))
}

fn legacy_window(
    snapshot: &VirtualAdapterSnapshot,
    budget: WindowBudget,
    span: Span,
) -> Parsed<std::ops::Range<usize>> {
    if budget.columns.is_some() {
        return Err(invalid(span, VirtualAdapterError::Dimensions.to_string()));
    }
    snapshot.window(budget.rows, budget.overscan, span)
}

fn cell_value(cell: VirtualCell<UiValue>) -> UiValue {
    fn value(key: ValueKey) -> UiValue {
        match key {
            ValueKey::I64(value) => I64(value),
            ValueKey::U64(value) => U64(value),
            ValueKey::Str(value) => Str(value),
            _ => Null,
        }
    }
    Object(Arc::new(
        [
            ("row_key".into(), value(cell.row_key)),
            ("col_key".into(), value(cell.col_key)),
            ("row_index".into(), I64(cell.row_index)),
            ("col_index".into(), I64(cell.col_index)),
            ("region".into(), cell.region.name().into()),
            ("value".into(), cell.value),
        ]
        .into(),
    ))
}

struct VirtualOccupant<'a> {
    index: usize,
    key: VirtualItemKey,
    value: &'a UiValue,
    fields: &'a [VirtualFieldSource],
    region: Option<VirtualRegion>,
    placement: Option<CellPlacement>,
    windowed: bool,
}

struct VirtualExpansion<'a> {
    node: &'a Node,
    scope: &'a Scope<'a>,
    item: &'a str,
    index: Option<&'a str>,
    plan: &'a crate::patch::virtual_adapter::VirtualLoop,
    generation: u64,
    loop_site: SmolStr,
    ordinal: usize,
}

impl VirtualExpansion<'_> {
    fn expand_row(
        &mut self,
        expansion: &mut Expansion<'_>,
        out: &mut Vec<Desired>,
        depth: usize,
        occupant: VirtualOccupant<'_>,
    ) -> Checked<()> {
        let VirtualOccupant {
            index,
            key,
            value,
            fields,
            region,
            placement,
            windowed,
        } = occupant;
        let span = self.node.span;
        expansion.visit(span)?;
        let (row_key, column_key) = match &key {
            VirtualItemKey::Row(key) => (key, None),
            VirtualItemKey::Cell { row, column } => (row, Some(column)),
        };
        let mut chain = self.scope.rows.clone();
        if self.scope.instance.is_some() {
            chain.push(ValueKey::U64(self.generation));
        }
        for key in std::iter::once(row_key).chain(column_key) {
            if let ValueKey::Str(text) = key {
                expansion
                    .program
                    .check_limit(SandboxLimit::StringBytes, text.len(), span)?;
            }
            if self.scope.instance.is_some() {
                chain.push(key.clone());
            }
        }
        let payload = if region.is_some() {
            row_field(value, "value")
                .ok_or_else(|| invalid(span, "missing virtual cell payload"))?
        } else {
            value
        };
        let mut paths = SmallVec::<[_; 4]>::new();
        let mut current = std::borrow::Cow::Borrowed(value);
        for field in fields {
            span.ensure(
                self.plan
                    .adapter
                    .writable_fields
                    .contains(field.field.as_str())
                    && row_field(payload, &field.field).is_some(),
                "virtual write source is not a verified writable adapter field",
            )?;
            let latest = field.value(expansion.store).ok_or_else(|| {
                invalid(span, "virtual write source is unavailable in this store")
            })?;
            expansion.check_write(field.target.base, span)?;
            expansion.watched.insert(field.target.base);
            let field_name = if region.is_some() {
                format_smolstr!("value.{}", field.field)
            } else {
                field.field.clone()
            };
            span.ensure(
                replace_row_field(current.to_mut(), &field_name, latest),
                "virtual write source does not match the adapter payload fields",
            )?;
            paths.push((
                format_smolstr!("{}.{field_name}", self.item),
                Expr::from_path_access(field.target),
            ));
        }
        let current_payload = if region.is_some() {
            row_field(&current, "value")
                .ok_or_else(|| invalid(span, "missing virtual cell payload"))?
        } else {
            &current
        };
        let ty = expansion
            .program
            .type_tables
            .get(span)
            .ok_or_else(|| invalid(span, "missing linked virtual adapter payload type"))?;
        span.ensure(
            ty.accepts(payload) && (fields.is_empty() || ty.accepts(current_payload)),
            "virtual item does not match its declared adapter type",
        )?;
        let ordinal = i64::try_from(self.ordinal)
            .map_err(|_| invalid(span, "virtual presentation index exceeds Int"))?;
        self.ordinal += 1;
        let mut locals: SmallVec<[_; 4]> = paths
            .iter()
            .map(|(name, expr)| (name.as_str(), expr.clone()))
            .collect();
        locals.extend(
            self.index
                .map(|binder| (binder, Expr::literal(I64(ordinal)))),
        );
        let adapter = SmolStr::new(&self.plan.adapter.id);
        let mut child = Scope {
            locals: &locals,
            rows: chain,
            row_key: region.is_none().then_some(row_key),
            row: Some(RowScope {
                item: self.item,
                source: None,
                field: "",
                key: row_key,
                value: &current,
                index,
            }),
            link_scope: expansion.new_link_scope(),
            theme_links: None,
            ..self.scope.child(format_smolstr!(
                "{}/{adapter:?}/{}/{key:?}",
                self.loop_site,
                self.generation
            ))
        };
        child.inherit_root_properties(self.scope);
        child.theme = expansion.theme_scope(&child, Some(self.node), &self.node.children)?;
        let start = out.len();
        expansion.expand(&child, &self.node.children, out, depth)?;
        let rows = &mut out[start..];
        fn count(nodes: &[Desired]) -> usize {
            nodes.iter().map(|node| 1 + count(&node.children)).sum()
        }
        let count = count(rows);
        let fixed = self.plan.adapter.topology == AdapterTopology::Fixed;
        span.ensure(
            count <= self.plan.topology_limit && (!fixed || count == self.plan.topology_limit),
            "virtual row exceeds its admitted topology",
        )?;
        if let Some(placement) = placement {
            span.ensure(rows.len() <= 1, "positioned virtual cell requires one root")?;
            if let Some(row) = rows.first_mut() {
                place_cell(row, placement)?;
            }
        }
        for (root, row) in rows.iter_mut().enumerate() {
            row.virtual_row = Some(Box::new(VirtualRow {
                loop_site: self.loop_site.clone(),
                adapter: adapter.clone(),
                generation: self.generation,
                key: key.clone(),
                root,
                fixed,
                reusable: fixed || windowed,
                region,
                fields: fields.into(),
            }));
        }
        Ok(())
    }
}

fn place_cell(row: &mut Desired, placement: CellPlacement) -> Parsed<()> {
    let span = row.node.span;
    let rect = placement.rect;
    let px = |value| UiValue::Length(Length::Px(value));
    let mut props = |name: &str, value| {
        row.node
            .props
            .push(Property(name.into(), PropertyValue::Literal(value), None));
    };
    props("position", "absolute".into());
    props("margin", px(0.0));
    props("inset", UiValue::Length(Length::Auto));
    props("inset-left", px(rect.x));
    props("inset-top", px(rect.y));
    for (names, extent) in [
        (["width", "min-width", "max-width"], rect.width),
        (["height", "min-height", "max-height"], rect.height),
    ] {
        for name in names {
            props(name, px(extent));
        }
    }
    if let Some(clip) = placement.clip {
        let [left, top, right, bottom] =
            [clip.x, clip.y, clip.x + clip.width, clip.y + clip.height];
        let path = format!(
            "polygon({left}px {top}px, {right}px {top}px, {right}px {bottom}px, {left}px {bottom}px)"
        );
        span.ensure(
            ClipPath::parse(&path).is_some(),
            "invalid virtual cell clip geometry",
        )?;
        props("clip-path", path.into());
    } else {
        props("display", "none".into());
    }
    Ok(())
}
