use super::*;
use crate::patch::virtual_adapter::{ViewportOwner, ViewportTier, VirtualRow};
use crate::schema::AdapterTopology;

impl Expansion<'_> {
    pub(super) fn virtual_viewport(
        &mut self,
        scope: &Scope<'_>,
        node: &Node,
    ) -> Checked<Option<ViewportOwner>> {
        let program = self.program;
        let Some(descriptor) = program.virtual_sites.viewports.get(&node.span) else {
            return Ok(None);
        };
        let authored = if node.tag.rsplit("::").next() == Some("data_table") {
            if scope.project_slot("row", false).is_some() {
                Some(ViewportTier::Slot)
            } else if let Some((Local::Expr(rows), "")) = scope.lookup("rows") {
                self.watched.extend(rows.dependencies());
                match self.evaluate(rows, node.span)? {
                    Null => None,
                    List(_) => Some(ViewportTier::Rows),
                    _ => {
                        return Err(
                            invalid(node.span, "data table rows must be a list or null").into()
                        );
                    }
                }
            } else {
                None
            }
        } else {
            None
        };
        let (tier, snapshot) = if let Some(tier) = authored {
            (tier, None)
        } else if node
            .prop("@virtual-when")
            .map(|guard| self.condition(scope, guard))
            .transpose()?
            .unwrap_or(true)
        {
            node.span.ensure(
                descriptor.dimensions == 1,
                "two-dimensional virtual adapter snapshots are not supported",
            )?;
            let snapshot = self
                .virtual_adapters
                .and_then(|adapters| adapters.get(&descriptor.id))
                .ok_or_else(|| {
                    invalid(
                        node.span,
                        format!("missing virtual adapter `{}`", descriptor.id),
                    )
                })?;
            let window = snapshot.window(descriptor.capacity as usize, 0, node.span)?;
            self.program
                .check_limit(SandboxLimit::ForItems, window.len(), node.span)?;
            (
                ViewportTier::Adapter(snapshot.generation()),
                Some(snapshot.clone()),
            )
        } else {
            (ViewportTier::Authored, None)
        };
        Ok(Some(ViewportOwner {
            tier,
            adapter: descriptor.id.as_str().into(),
            snapshot,
        }))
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
        node.span.ensure(
            plan.adapter.dimensions == 1,
            "two-dimensional virtual adapter snapshots are not supported",
        )?;
        let item = node
            .text("item")
            .ok_or_else(|| invalid(node.span, "missing virtual row name"))?;
        let snapshot = self
            .virtual_adapters
            .and_then(|adapters| adapters.get(&plan.adapter.id))
            .ok_or_else(|| {
                invalid(
                    node.span,
                    format!("missing virtual adapter `{}`", plan.adapter.id),
                )
            })?;
        let window = snapshot.window(plan.capacity, plan.overscan, node.span)?;
        let adapter = SmolStr::new(&plan.adapter.id);
        let fixed = plan.adapter.topology == AdapterTopology::Fixed;
        let site = program.sites.as_ref().and_then(|sites| sites.key(node));
        let loop_site = format_smolstr!(
            "@virtual:{:?}:{:?}:{:?}:{site:?}",
            scope.instance,
            scope.rows,
            scope.group,
        );
        let native = program.source.native;
        for (window_index, index) in window.enumerate() {
            self.visit(node.span)?;
            let key = snapshot
                .key_at(index)
                .ok_or_else(|| invalid(node.span, "missing virtual row key"))?;
            let row = snapshot
                .row_at(index)
                .ok_or_else(|| invalid(node.span, "missing virtual row snapshot"))?;
            if let ValueKey::Str(text) = key {
                self.program
                    .check_limit(SandboxLimit::StringBytes, text.len(), node.span)?;
            }
            let mut chain = scope.rows.clone();
            if scope.instance.is_some() {
                chain.push(ValueKey::U64(snapshot.generation()));
                chain.push(key.clone());
            }
            let locals = loop_index(native, node).map(|binder| {
                let value = if native { window_index } else { index };
                (binder, Expr::literal(UiValue::I64(value as i64)))
            });
            let mut child = Scope {
                locals: locals.as_slice(),
                rows: chain,
                row_key: Some(key),
                row: Some(RowScope {
                    item,
                    source: None,
                    field: "",
                    key,
                    value: row,
                    index,
                }),
                link_scope: self.new_link_scope(),
                theme_links: None,
                ..scope.child(format_smolstr!(
                    "{loop_site}/{adapter:?}/{}/{key:?}",
                    snapshot.generation()
                ))
            };
            child.inherit_root_properties(scope);
            child.theme = self.theme_scope(&child, Some(node), &node.children)?;
            let start = out.len();
            self.expand(&child, &node.children, out, depth)?;
            let rows = &mut out[start..];
            fn count(nodes: &[Desired]) -> usize {
                nodes.iter().map(|node| 1 + count(&node.children)).sum()
            }
            let count = count(rows);
            node.span.ensure(
                count <= plan.topology_limit && (!fixed || count == plan.topology_limit),
                "virtual row exceeds its admitted topology",
            )?;
            for (root, row) in rows.iter_mut().enumerate() {
                row.virtual_row = Some(Box::new(VirtualRow {
                    loop_site: loop_site.clone(),
                    adapter: adapter.clone(),
                    generation: snapshot.generation(),
                    key: key.clone(),
                    root,
                    fixed,
                }));
            }
        }
        Ok(())
    }
}
