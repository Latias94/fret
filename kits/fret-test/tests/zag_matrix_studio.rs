#![forbid(unsafe_code)]
#![cfg(feature = "surface-audit")]

//! Studio conformance through the built-in skins and the headless host boundary.

use std::time::Duration;

use fret_a11y::{
    Accessibility, ActionResult, GraftTarget,
    accesskit::{Action, ActionRequest, Node, NodeId as AccessId, TreeId, TreeUpdate},
};
use fret_base::{PartId, WriteOutcome, WriteRejection};
use fret_core::{
    InputEvent, KeyCode, KeyStroke, Modifiers, NodeId, PointerButton, PointerId, UiAction,
    input::PointerPhase, semantics::SemanticsRole, text::TextLayoutCache,
};
use fret_data::{DataStore, UiValue};
use fret_test::FretTester;

#[path = "zag_matrix_studio/collections.rs"]
mod collections;
#[path = "zag_matrix_studio/color.rs"]
mod color;
#[path = "zag_matrix_studio/menus.rs"]
mod menus;
#[path = "zag_matrix_studio/numbers.rs"]
mod numbers;
#[path = "zag_matrix_studio/workbench.rs"]
mod workbench;

const SIZE: (f32, f32) = (560.0, 520.0);
const FRAME: Duration = Duration::from_millis(16);

fn mount(imports: &str, body: &str, values: &[(&str, UiValue)]) -> FretTester {
    let source = format!(
        r#"@fret(1)
import {{ StudioTokens }} from "@fret_ui/studio/themes/dark.fret"
import {{ studio_high_contrast }} from "@fret_ui/studio/themes/high_contrast.fret"
{imports}
export component Main() {{
    col(w: 100vw, h: 100vh, pad: 12px, gap: 10px)
        @theme(apply: $env.prefers_high_contrast ? studio_high_contrast : StudioTokens) {{
        {body}
    }}
}}
"#
    );
    let blueprint = crate::package_fixtures::fixture(&source);
    let mut store = DataStore::new();
    for (name, value) in values {
        let path = store.path(name);
        let _ = store.set(path, value.clone());
    }
    let mut ui = FretTester::mount_with_store(
        blueprint,
        "Main",
        SIZE,
        &fret_tooling::standard_tags(),
        store,
    )
    .unwrap();
    tick(&mut ui);
    ui
}

fn tick(ui: &mut FretTester) {
    ui.pump(FRAME).unwrap();
}

fn keyed(ui: &FretTester, key: &str) -> NodeId {
    ui.tree
        .find_by_key(ui.root(), key)
        .unwrap_or_else(|| panic!("missing key {key:?}"))
}

#[track_caller]
fn control_part(ui: &FretTester, tag: &str, part: &'static str) -> NodeId {
    let mount = ui.mounted().unwrap();
    let mut nodes = mount.live_nodes().filter_map(|node| {
        (mount.tag(node) == Some(tag))
            .then(|| ui.base.control(node))
            .flatten()
            .and_then(|id| ui.base.state(id))
            .and_then(|control| control.part(PartId(part)))
    });
    let node = nodes
        .next()
        .unwrap_or_else(|| panic!("missing {tag}.{part}"));
    assert!(nodes.next().is_none(), "multiple {tag}.{part} nodes");
    node
}

fn labelled(ui: &FretTester, label: &str) -> NodeId {
    labelled_role(ui, label, None)
}

#[track_caller]
fn labelled_role(ui: &FretTester, label: &str, role: Option<SemanticsRole>) -> NodeId {
    let found: Vec<_> = ui
        .tree
        .node_ids()
        .filter(|&node| {
            ui.tree.semantic_node(node).is_some_and(|sem| {
                sem.label.as_deref() == Some(label)
                    && role.map_or_else(|| ui.tree.is_available(node), |role| sem.role == role)
            })
        })
        .collect();
    let [node] = found.as_slice() else {
        panic!("expected one available node labelled {label:?}, got {found:?}");
    };
    *node
}

fn center(ui: &FretTester, node: NodeId) -> [f32; 2] {
    let rect = ui.tree.visual_bounds(node).expect("laid-out node");
    assert!(rect.width > 0.0 && rect.height > 0.0, "empty {node:?}");
    [rect.x + rect.width * 0.5, rect.y + rect.height * 0.5]
}

fn pointer(ui: &mut FretTester, phase: PointerPhase, point: [f32; 2]) {
    ui.dispatch(phase.at(PointerId::Mouse, point));
}

fn down(ui: &mut FretTester, point: [f32; 2]) {
    pointer(ui, PointerPhase::Move([0.0; 2]), point);
    pointer(ui, PointerPhase::Down(PointerButton::Primary), point);
}

fn up(ui: &mut FretTester, point: [f32; 2]) {
    pointer(ui, PointerPhase::Up(PointerButton::Primary), point);
}

fn move_to(ui: &mut FretTester, from: [f32; 2], to: [f32; 2]) {
    pointer(
        ui,
        PointerPhase::Move([to[0] - from[0], to[1] - from[1]]),
        to,
    );
}

fn click(ui: &mut FretTester, node: NodeId) {
    let point = center(ui, node);
    down(ui, point);
    up(ui, point);
    tick(ui);
}

fn press(ui: &mut FretTester, code: KeyCode) {
    key(ui, code, Modifiers::default());
}

fn key(ui: &mut FretTester, code: KeyCode, modifiers: Modifiers) {
    let stroke = KeyStroke::logical(code, modifiers);
    ui.dispatch(InputEvent::KeyDown {
        stroke: stroke.clone(),
        repeat: false,
    });
    ui.dispatch(InputEvent::KeyUp { stroke });
    tick(ui);
}

fn replace_text(ui: &mut FretTester, editor: NodeId, value: &str) {
    assert_eq!(ui.tree.focused(), Some(editor));
    let length = ui
        .tree
        .text_edit(editor)
        .unwrap()
        .draft()
        .encode_utf16()
        .count();
    let _ = ui.tree.set_text_selection_utf16(editor, [0, length]);
    assert!(ui.dispatch(InputEvent::TextCommit(value.into())).consumed);
    tick(ui);
}

fn accept(ui: &mut FretTester, action: &UiAction, canonical: UiValue) -> bool {
    ui.acknowledge_base_write(
        action,
        WriteOutcome::Accepted {
            canonical,
            revision: 10,
        },
    )
}

fn reject(ui: &mut FretTester, action: &UiAction) -> bool {
    ui.acknowledge_base_write(
        action,
        WriteOutcome::Rejected(WriteRejection {
            code: "host-veto".into(),
            message: "The workbench refused this edit".into(),
        }),
    )
}

struct AccessFrame {
    bridge: Accessibility,
    update: TreeUpdate,
}

impl AccessFrame {
    fn read(ui: &FretTester) -> Self {
        let mut bridge = Accessibility::default();
        bridge.set_active(true);
        let [update]: [_; 1] = bridge
            .update(
                &ui.tree,
                ui.root(),
                &mut TextLayoutCache::new(),
                GraftTarget {
                    tree_id: TreeId::ROOT,
                    scale: 1.0,
                },
            )
            .try_into()
            .expect("full AccessKit projection");
        Self { bridge, update }
    }

    fn id(&self, node: NodeId) -> AccessId {
        self.bridge
            .published_id(node)
            .expect("published AccessKit node")
    }

    fn node(&self, node: NodeId) -> &Node {
        let id = self.id(node);
        self.update
            .nodes
            .iter()
            .find_map(|(candidate, node)| (*candidate == id).then_some(node))
            .expect("node in AccessKit update")
    }

    fn perform(&self, ui: &mut FretTester, node: NodeId, action: Action) {
        let result = self.bridge.action(
            &mut ui.tree,
            ActionRequest {
                action,
                target_tree: TreeId::ROOT,
                target_node: self.id(node),
                data: None,
            },
        );
        match result {
            ActionResult::Widget(request) => assert!(ui.run_semantic_action(request)),
            ActionResult::Handled => {}
            other => panic!("AccessKit {action:?} failed: {other:?}"),
        }
        tick(ui);
    }
}

#[path = "../../fret-ui-assets/tests/fixtures/packages.rs"]
mod package_fixtures;
