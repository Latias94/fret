#[cfg(not(target_arch = "wasm32"))]
use accesskit_consumer::{NodeRef, TreeChangeHandler};
#[cfg(not(target_arch = "wasm32"))]
use fret_core::NodeId;
use fret_core::{InputEvent, KeyCode, KeyStroke};
use fret_test::FretTester;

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
