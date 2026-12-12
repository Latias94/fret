#[cfg(not(target_arch = "wasm32"))]
use accesskit_consumer::{NodeRef, TreeChangeHandler};
#[cfg(not(target_arch = "wasm32"))]
use fret_core::NodeId;
use fret_core::{InputEvent, KeyCode, KeyStroke, UiValue};
use fret_test::{Finder, FretTester};

#[track_caller]
pub(super) fn unique(ui: &FretTester, finder: Finder<'_>) -> fret_core::NodeId {
    let matches = finder.find(&ui.snapshot());
    let &[node] = matches.as_slice() else {
        panic!("expected one match for {finder:?}, got {matches:?}");
    };
    node
}

pub(super) fn record<const N: usize>(fields: [(&str, UiValue); N]) -> UiValue {
    UiValue::Object(std::sync::Arc::new(
        fields
            .into_iter()
            .map(|(key, value)| (key.into(), value))
            .collect(),
    ))
}

#[track_caller]
pub(super) fn control_for_part(ui: &FretTester, node: fret_core::NodeId) -> fret_base::ControlId {
    ui.base
        .part_owner(node)
        .expect("part needs a controller")
        .control
}

pub(super) fn inspector_model_types() -> &'static str {
    include_str!("../../../../crates/fret-inspector/tests/fixtures/inspector_model.fret")
        .strip_prefix("@fret(1)")
        .unwrap()
}

pub(super) fn inspector_store(
    document: fret_inspector::DocumentId,
    targets: Vec<fret_inspector::TargetId>,
) -> fret_data::DataStore {
    let mut store = fret_data::DataStore::new();
    let selection = fret_inspector::InspectorModel { document, targets }.to_value();
    let mut studio_model = selection.as_object().unwrap().clone();
    studio_model.insert("groups".into(), UiValue::List([].into()));
    for (name, value) in [
        ("selection", selection),
        ("rows", UiValue::List([].into())),
        ("studio_model", studio_model.into()),
    ] {
        let path = store.path(name);
        assert!(store.set(path, value));
    }
    store
}

pub(super) fn key(ui: &mut FretTester, code: KeyCode) {
    ui.dispatch(InputEvent::KeyDown {
        stroke: KeyStroke::logical(code, Default::default()),
        repeat: false,
    });
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn node(ui: &FretTester, key: &str) -> NodeId {
    ui.tree
        .find_by_key(ui.root(), key)
        .unwrap_or_else(|| panic!("missing {key}"))
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) struct IgnoreChanges;

#[cfg(not(target_arch = "wasm32"))]
impl TreeChangeHandler for IgnoreChanges {
    fn node_added(&mut self, _: &NodeRef<'_>) {}
    fn node_removed(&mut self, _: &NodeRef<'_>) {}
    fn node_updated(&mut self, _: &NodeRef<'_>, _: &NodeRef<'_>) {}
    fn focus_moved(&mut self, _: Option<&NodeRef<'_>>, _: Option<&NodeRef<'_>>) {}
}
