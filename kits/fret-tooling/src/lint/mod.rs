mod accessibility;
mod bindings;
mod cascade;
mod controls;
mod expressions;
mod icons;
mod imports;
mod keyed;
mod layout;
mod linked;
#[cfg(test)]
mod lint_tests;
mod naming;
mod numeric_direction;
mod overlays;
mod parts;
mod styles;

use std::collections::BTreeMap;

use fret_data::{
    BlueprintEntry, BlueprintNode, PropExpr, SourceSpan, UiBlueprint, UiValue,
    patch::CustomTagSpec, schema::TypeGraph,
};

use crate::{
    ByteSpan, Diagnostic, RelatedSpan, compiler_diagnostics::Palettes,
    machine_fix::lint_edits::FixSites,
};

use self::parts::{template, template_call};
use self::{accessibility::ResizeCursors, cascade::StyleIndex};

pub(crate) use naming::{check as naming_lints, filename_warning};
pub(crate) use parts::rejected_duplicate_parts;

const FIXED_POPUP_HEIGHT: &str = "W105_FIXED_POPUP_SCROLL_HEIGHT";
const DUPLICATE_RTL_FLIP: &str = "W120_DUPLICATE_RTL_ICON_FLIP";
const RTL_FLIP_HINT: &str = "keep a single RTL transform on this icon";

#[derive(Debug, Default)]
pub(crate) struct SkinChecks<'a> {
    resize_cursors: ResizeCursors<'a>,
    indexes: Vec<(&'a UiBlueprint, StyleIndex<'a>)>,
    warnings: BTreeMap<String, BTreeMap<(ByteSpan, &'static str), Diagnostic>>,
}

impl<'a> SkinChecks<'a> {
    pub(crate) fn check(
        &mut self,
        blueprint: &'a UiBlueprint,
        uri: &'a str,
        tags: &[CustomTagSpec],
        palettes: &Palettes,
        types: Option<&TypeGraph>,
    ) -> Vec<Diagnostic> {
        self.resize_cursors.begin_blueprint();
        let index = StyleIndex::new(blueprint);
        let mut diagnostics = Vec::new();
        for issue in skin_contracts(
            blueprint,
            uri,
            tags,
            palettes,
            types,
            &index,
            &mut self.resize_cursors,
        ) {
            if matches!(issue.code, FIXED_POPUP_HEIGHT | DUPLICATE_RTL_FLIP) {
                self.warnings
                    .entry(issue.uri.clone())
                    .or_default()
                    .entry((issue.span, issue.code))
                    .and_modify(|previous| {
                        if previous.edits != issue.edits {
                            omit_style_edit(previous);
                        }
                    })
                    .or_insert(issue);
            } else {
                diagnostics.push(issue);
            }
        }
        self.indexes.push((blueprint, index));
        diagnostics
    }

    pub(crate) fn diagnostics(mut self) -> Vec<Diagnostic> {
        let mut diagnostics = self.resize_cursors.diagnostics();
        if self.warnings.is_empty() {
            return diagnostics;
        }
        // Another entry may supply a fallback style even when it has no warning of its own.
        for (blueprint, index) in self.indexes {
            for node in index.nodes() {
                let uri = blueprint
                    .source_snapshot(node.span.file_id)
                    .and_then(|source| source.uri())
                    .map_or("<source>", |uri| uri.as_str());
                let Some(warnings) = self.warnings.get_mut(uri) else {
                    continue;
                };
                for (property, code) in [
                    ("height", FIXED_POPUP_HEIGHT),
                    ("rotation", DUPLICATE_RTL_FLIP),
                ] {
                    if let Some(entry) = node.prop(property)
                        && let Some(issue) = warnings.get_mut(&(entry.span.into(), code))
                        && !issue.edits.is_empty()
                        && index.for_node(node).could_style(property, |entry| {
                            property == "rotation" || overlays::fixed_height(&entry.value)
                        })
                    {
                        omit_style_edit(issue);
                    }
                }
            }
        }
        diagnostics.extend(self.warnings.into_values().flat_map(BTreeMap::into_values));
        diagnostics
    }
}

fn omit_style_edit(issue: &mut Diagnostic) {
    issue.edits.clear();
    issue.applicability = None;
    if issue.code == DUPLICATE_RTL_FLIP {
        issue.fix = Some(RTL_FLIP_HINT.into());
    }
}

fn skin_contracts<'a>(
    blueprint: &'a UiBlueprint,
    uri: &'a str,
    tags: &[CustomTagSpec],
    palettes: &Palettes,
    types: Option<&TypeGraph>,
    index: &StyleIndex<'a>,
    resize_cursors: &mut ResizeCursors<'a>,
) -> Vec<Diagnostic> {
    let mut lint = SkinLint {
        blueprint,
        uri,
        diagnostics: Vec::new(),
        fixes: FixSites::default(),
    };
    lint.shared_styles(palettes);
    lint.parent_text_color_not_inherited(index);
    lint.unexported_imported_classes(index);
    lint.sluggish_active_transitions(index);
    lint.fixed_line_height_with_scalable_font(index, palettes);
    lint.selectable_in_style_rule();
    lint.node_only_prop_in_style_rule();
    lint.progress_fractional_value();
    lint.expressions(types);
    if let Some(types) = types {
        lint.enum_selector_variants(types, index, tags);
    }
    for collision in index.collisions() {
        lint.state_override(collision);
    }
    for conflict in index.state_conflicts() {
        lint.state_conflict(conflict);
    }
    let mut diagnostics = controls::check_controls(&mut lint, index, tags, resize_cursors);
    if let Some(types) = types {
        lint.craft_layout(index, types);
        lint.unused_imports(tags, index);
    }
    for hit in keyed::narrowed_bindings(blueprint, tags, types) {
        lint.keyed_value(hit);
    }
    lint.rtl_icons(&blueprint.declarations, index, None, false);
    lint.inline_scroll_containment(tags);
    lint.linked_contracts(tags, types);
    diagnostics.extend(lint.diagnostics);
    diagnostics
}

struct SkinLint<'a> {
    blueprint: &'a UiBlueprint,
    uri: &'a str,
    diagnostics: Vec<Diagnostic>,
    fixes: FixSites,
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
