//! Fixtures for the retained runtime's already-linked declarations and bindings.

use std::cell::RefCell;
use std::sync::atomic::{AtomicUsize, Ordering};

use rustc_hash::FxHashMap;
use smol_str::SmolStr;

use super::{CompiledModule, ExprMode};
use crate::{
    BlueprintEntry, BlueprintNode, PathInterner, PropExpr, SourceSpan, UiBlueprint, UiValue,
    expr::CompiledExpr,
};

#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct FixtureBindings {
    paths: Vec<SmolStr>,
    expressions: FxHashMap<(ExprMode, SmolStr, SourceSpan), CompiledExpr>,
    pub(crate) types: FxHashMap<SourceSpan, SmolStr>,
}

impl FixtureBindings {
    pub(super) fn register(&self, module: &mut CompiledModule) {
        for path in &self.paths {
            module.symbols.intern(path);
        }
        module.expressions.clone_from(&self.expressions);
    }
}

#[derive(Default)]
pub(crate) struct BlueprintFixture {
    paths: RefCell<PathInterner>,
    bindings: RefCell<FixtureBindings>,
}

impl BlueprintFixture {
    pub(crate) fn finish(self, declarations: impl Into<Vec<BlueprintNode>>) -> UiBlueprint {
        let mut bindings = self.bindings.into_inner();
        bindings.paths = self
            .paths
            .into_inner()
            .entries()
            .map(|(_, _, text)| text.into())
            .collect();
        UiBlueprint {
            declarations: declarations.into(),
            fixture_bindings: Some(Box::new(bindings)),
            ..UiBlueprint::default()
        }
    }

    pub(crate) fn path(&self, name: &str) -> CompiledExpr {
        CompiledExpr::Direct(self.paths.borrow_mut().intern(name))
    }

    pub(crate) fn read(&self, field: &str, path: &str) -> BlueprintEntry {
        self.expression(Some(field), self.path(path))
    }

    pub(crate) fn expression(&self, field: Option<&str>, expr: CompiledExpr) -> BlueprintEntry {
        let span = location();
        let mut bindings = self.bindings.borrow_mut();
        let name: SmolStr = format!("binding-{}", bindings.expressions.len()).into();
        bindings
            .expressions
            .insert((ExprMode::Value, name.clone(), span), expr);
        BlueprintEntry {
            name: field.map(Into::into),
            value: PropExpr::Expression(name),
            annotation: None,
            span,
        }
    }

    pub(crate) fn write(&self, field: &str, name: &str, expr: CompiledExpr) -> BlueprintEntry {
        let span = location();
        self.bindings
            .borrow_mut()
            .expressions
            .insert((ExprMode::Target, name.into(), span), expr);
        BlueprintEntry {
            name: Some(field.into()),
            value: PropExpr::WriteTarget(name.into()),
            annotation: None,
            span,
        }
    }

    pub(crate) fn target(&self, name: &str) -> BlueprintEntry {
        let entry = arg(name);
        self.bindings
            .borrow_mut()
            .expressions
            .insert((ExprMode::Target, name.into(), entry.span), self.path(name));
        entry
    }

    pub(crate) fn typed(&self, node: BlueprintNode, ty: &str) -> BlueprintNode {
        self.bindings
            .borrow_mut()
            .types
            .insert(node.span, ty.into());
        node
    }
}

pub(crate) fn node(
    tag: &str,
    entries: impl Into<std::sync::Arc<[BlueprintEntry]>>,
    children: impl Into<Vec<BlueprintNode>>,
) -> BlueprintNode {
    BlueprintNode {
        tag: tag.into(),
        entries: entries.into(),
        children: children.into(),
        span: location(),
        exported: false,
        has_block: true,
    }
}

pub(crate) fn template(name: &str, children: impl Into<Vec<BlueprintNode>>) -> BlueprintNode {
    node("template", [arg(name)], children)
}

pub(crate) fn arg(value: impl Into<UiValue>) -> BlueprintEntry {
    literal(None, value)
}

pub(crate) fn prop(name: &str, value: impl Into<UiValue>) -> BlueprintEntry {
    literal(Some(name), value)
}

pub(crate) fn literal(name: Option<&str>, value: impl Into<UiValue>) -> BlueprintEntry {
    BlueprintEntry {
        name: name.map(Into::into),
        value: PropExpr::Literal(value.into()),
        annotation: None,
        span: location(),
    }
}

pub(crate) fn annotation(mut entry: BlueprintEntry, text: &str) -> BlueprintEntry {
    entry.annotation = Some(text.into());
    entry
}

pub(crate) fn state(name: &str, kind: &str, value: impl Into<UiValue>) -> BlueprintNode {
    node("state", [arg(name), arg(value), prop("type", kind)], [])
}

pub(crate) fn px(value: f32) -> UiValue {
    UiValue::Length(fret_core::layout::Length::Px(value))
}

pub(crate) fn percent(value: f32) -> UiValue {
    UiValue::Length(fret_core::layout::Length::Percent(value))
}

fn location() -> SourceSpan {
    static NEXT_SPAN: AtomicUsize = AtomicUsize::new(1);
    SourceSpan {
        file_id: 0,
        start: NEXT_SPAN.fetch_add(1, Ordering::Relaxed),
        len: 1,
    }
}
