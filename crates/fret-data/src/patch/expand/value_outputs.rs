use super::*;
use crate::schema::{OutputDescriptor, OutputOwner, OutputUse, OutputVisibility, TagDescriptor};

pub(in crate::patch) fn descriptor(spec: CustomTagSpec) -> TagDescriptor {
    spec.authoring_descriptor()
        .unwrap_or_else(|| spec.descriptor("fret", 1, spec.tag))
}

fn value_outputs(
    outputs: impl IntoIterator<Item = OutputDescriptor>,
) -> impl Iterator<Item = OutputDescriptor> {
    outputs.into_iter().filter(|output| {
        output.usage == OutputUse::Value && output.visibility == OutputVisibility::Public
    })
}

pub(super) fn authored_value<'a>(
    properties: impl Iterator<Item = &'a Property>,
    key: &str,
    default: Option<&str>,
) -> Option<Expr> {
    let mut fallback = None;
    for Property(name, value, _) in properties {
        if name == key {
            return Some(handler_value(value));
        }
        if fallback.is_none() && Some(name.as_str()) == default {
            fallback = Some(handler_value(value));
        }
    }
    fallback
}

impl Expansion<'_> {
    pub(super) fn block_output_path(
        &mut self,
        scope: &Scope<'_>,
        node: &Node,
        name: SmolStr,
        conditional: bool,
        paths: &mut Vec<(SmolStr, PathId)>,
    ) -> Checked<()> {
        let site = self
            .program
            .sites
            .as_ref()
            .and_then(|sites| sites.key(node));
        let key = format_smolstr!("{site:?}:{:?}:{name}", scope.rows);
        let path = self.scoped_local(
            scope.instance.expect("native output scope"),
            "out",
            &key,
            node.span,
        )?;
        if matches!(scope.lookup(&name), Some((Local::Expr(Expr::Direct(inherited)), "")) if *inherited == path)
        {
            return Ok(());
        }
        if conditional {
            self.queue_scoped_computed(path, Expr::literal(Null), node.span)?;
        }
        paths.push((name, path));
        Ok(())
    }

    pub(super) fn native_output_paths(
        &mut self,
        scope: &Scope<'_>,
        node: &Node,
        handle: &str,
        conditional: bool,
        paths: &mut Vec<(SmolStr, PathId)>,
    ) -> Checked<()> {
        let Some(tag) = self.program.custom_tag(&node.tag) else {
            return Ok(());
        };
        for output in value_outputs(descriptor(tag).outputs) {
            if !conditional || output.kind.ends_with('?') {
                let name = format_smolstr!("&{handle}.{}", output.key);
                self.block_output_path(scope, node, name, conditional, paths)?;
            }
        }
        Ok(())
    }

    pub(super) fn native_outputs(
        &self,
        scope: &Scope<'_>,
        node: &Node,
        spec: TagSpec,
    ) -> Vec<(PathId, OutputDescriptor, Option<String>)> {
        let Some(handle) = node.text("@handle").filter(|_| self.program.source.native) else {
            return Vec::new();
        };
        let Some(descriptor) = spec.map(descriptor) else {
            return Vec::new();
        };
        value_outputs(descriptor.outputs)
            .filter_map(|output| {
                let name = format_smolstr!("&{handle}.{}", output.key);
                let (Local::Expr(Expr::Direct(path)), "") = scope.lookup(&name)? else {
                    return None;
                };
                let default = descriptor
                    .ports
                    .iter()
                    .find(|port| port.property == output.key)
                    .and_then(|port| port.default.clone());
                Some((*path, output, default))
            })
            .collect()
    }

    pub(super) fn bind_native_output(
        &mut self,
        span: Span,
        identity: &Identity,
        path: PathId,
        output: &OutputDescriptor,
        authored: Option<Expr>,
        controller_outputs: &mut Vec<(SmolStr, PathId)>,
    ) -> Checked<()> {
        let mut value = authored.unwrap_or_else(|| {
            Expr::literal(
                if output.owner == OutputOwner::Controller && output.kind == "Bool" {
                    Bool(false)
                } else {
                    Null
                },
            )
        });
        if output.owner == OutputOwner::Controller {
            let name = format_smolstr!("controller-output.{path:?}.{:?}", identity.key);
            let sample = self.program.intern(
                self.store,
                Some(self.namespace),
                &name,
                PathOrigin::Token,
                span,
            )?;
            self.scoped_tokens.insert(sample);
            controller_outputs.push((SmolStr::new(&output.key), sample));
            // A sample object distinguishes an accepted null from an unattached controller.
            let sample = Expr::Direct(sample);
            value = Expr::select(sample.clone(), sample.project("value"), value);
        }
        self.queue_scoped_computed(path, value, span)
    }

    pub(super) fn part_output_value(
        &self,
        children: &[Desired],
        output: &OutputDescriptor,
    ) -> Checked<Option<Expr>> {
        let mut pending = children.iter().rev().collect::<SmallVec<[_; 8]>>();
        let mut source = None;
        while let Some(child) = pending.pop() {
            if child.node.style.part.as_deref() == Some(&output.source) {
                child.node.span.ensure(
                    source.is_none(),
                    "ambiguous native value output source part",
                )?;
                source = Some(&child.node);
            }
            if !self
                .program
                .custom_tag(&child.node.tag)
                .is_some_and(|tag| tag.is_part_boundary())
            {
                pending.extend(child.children.iter().rev());
            }
        }
        Ok(source
            .and_then(|node| node.properties().rfind(|(_, prop)| prop.0 == output.key))
            .map(|(_, Property(_, value, _))| handler_value(value)))
    }
}
