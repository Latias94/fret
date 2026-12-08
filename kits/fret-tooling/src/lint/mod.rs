mod accessibility;
mod bindings;
mod cascade;
mod controls;
mod icons;
mod keyed;
mod linked;
#[cfg(test)]
mod lint_tests;
mod naming;
mod overlays;
mod parts;
mod styles;

use fret_data::{
    BlueprintEntry, BlueprintNode, PropExpr, SourceSpan, UiBlueprint, UiValue,
    patch::CustomTagSpec, schema::TypeGraph,
};

use crate::{Diagnostic, RelatedSpan, compiler_diagnostics::Palettes};

use self::cascade::StyleIndex;
use self::parts::{template, template_call};

pub(crate) use naming::{check as naming_lints, filename_warning};
pub(crate) use parts::rejected_duplicate_parts;

pub(crate) fn skin_contracts(
    blueprint: &UiBlueprint,
    uri: &str,
    tags: &[CustomTagSpec],
    palettes: &Palettes,
    types: Option<&TypeGraph>,
) -> Vec<Diagnostic> {
    let mut lint = SkinLint {
        blueprint,
        uri,
        diagnostics: Vec::new(),
    };
    let index = StyleIndex::new(blueprint);
    lint.shared_styles(palettes);
    for collision in index.collisions() {
        lint.state_override(collision);
    }
    let mut diagnostics = controls::check_controls(&mut lint, &index, tags);
    for hit in keyed::narrowed_bindings(blueprint, tags, types) {
        lint.keyed_value(hit);
    }
    lint.rtl_icons(&blueprint.declarations, &index, None, false);
    lint.inline_scroll_containment(tags);
    lint.linked_contracts(tags, types);
    diagnostics.extend(lint.diagnostics);
    diagnostics
}

struct SkinLint<'a> {
    blueprint: &'a UiBlueprint,
    uri: &'a str,
    diagnostics: Vec<Diagnostic>,
}

impl<'a> SkinLint<'a> {
    fn warning(
        &self,
        span: SourceSpan,
        code: &'static str,
        message: impl Into<String>,
        fix: &str,
    ) -> Diagnostic {
        Diagnostic::warning(
            self.blueprint,
            span,
            self.uri,
            code,
            message.into(),
            fix.into(),
        )
    }

    fn warn(
        &mut self,
        span: SourceSpan,
        code: &'static str,
        message: impl Into<String>,
        fix: &str,
    ) {
        self.diagnostics
            .push(self.warning(span, code, message, fix));
    }

    fn related(&self, span: SourceSpan, message: impl Into<String>) -> RelatedSpan {
        RelatedSpan::at(
            self.blueprint.source_snapshot(span.file_id),
            span,
            self.uri,
            message,
        )
    }

    fn warn_once(&mut self, item: Diagnostic) {
        if !self
            .diagnostics
            .iter()
            .any(|other| (other.code, &other.uri, other.span) == (item.code, &item.uri, item.span))
        {
            self.diagnostics.push(item);
        }
    }
}

fn descendants(nodes: &[BlueprintNode]) -> Box<dyn Iterator<Item = &BlueprintNode> + '_> {
    Box::new(
        nodes
            .iter()
            .flat_map(|node| std::iter::once(node).chain(descendants(&node.children))),
    )
}

fn text(entry: Option<&BlueprintEntry>) -> Option<&str> {
    entry?.as_str()
}

fn not_rendered(node: &BlueprintNode) -> bool {
    literal_bool(node.prop("when"), false)
        || literal_bool(node.prop("aria-hidden"), true)
        || text(node.prop("display")) == Some("none")
}

fn has_part(node: &BlueprintNode, name: &str) -> bool {
    text(node.prop("part")) == Some(name) || node.prop(&format!("@export-part:{name}")).is_some()
}

fn literal_bool(entry: Option<&BlueprintEntry>, expected: bool) -> bool {
    matches!(entry.map(|entry| &entry.value), Some(PropExpr::Literal(UiValue::Bool(value))) if *value == expected)
}

fn emit_action<'a>(blueprint: &'a UiBlueprint, emit: &'a BlueprintNode) -> Option<&'a str> {
    let target = emit.arg(0)?;
    if let Some(action) = target.as_str() {
        return Some(action);
    }
    if target.annotation.as_deref() == Some("@emit-bare")
        && let PropExpr::Expression(alias) = &target.value
        && !alias.starts_with("self::")
    {
        return blueprint
            .declarations("action")
            .find(|decl| {
                decl.span.file_id == emit.span.file_id
                    && decl
                        .arg(0)
                        .and_then(|entry| entry.annotation.as_deref().or_else(|| entry.as_str()))
                        == Some(alias.as_str())
            })
            .and_then(|decl| decl.arg(0)?.as_str());
    }
    None
}
