use fret_core::input::{KeyCode, KeyStroke, Modifiers};
use fret_core::layout::{Display, Size, ViewportMetrics, layout_tree};
use fret_core::paint::extract_draw_list;
use fret_core::semantics::SemanticsFlags;
use fret_core::text::TextLayoutCache;
use fret_core::{InputEvent, NodeId, NodeKind, PointerButton, PointerId, PseudoState, UiTree};
use fret_data::blueprint::parse_blueprint_with_file_id;
use fret_data::patch::{MountedBlueprint, mount_blueprint};
use fret_data::{
    BlueprintDraft, DataStore, NodeAddress, PatchOp, PathPrivacy, SandboxPolicy, UiValue,
};
use fret_render::{Color, DrawCmd, DrawList};
use fret_widgets::inspector::{VisualAction, VisualInspector};

const SCENE: &str = r##"
style "#target" { bg "#303030"; }
style "#target:hover" { bg "#4080d0"; }
template "Scene" {
    box width=640 height=600 align-items="end" {
        box id="target" width=100 height=80 margin=6 border-width=2 padding=4 pointer-events="none"
    }
}
"##;
const FILE: u32 = 42;

struct Scene {
    tree: UiTree,
    store: DataStore,
    mounted: MountedBlueprint,
    inspector: VisualInspector,
    target: NodeId,
}

impl Scene {
    fn new() -> Self {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let blueprint = parse_blueprint_with_file_id(SCENE, FILE).unwrap();
        let mounted = mount_blueprint(&mut tree, &mut store, blueprint, "Scene", None).unwrap();
        let target = tree.children(tree.children(mounted.root())[0])[0];
        let inspector = VisualInspector::mount(&mut tree, &mut store).unwrap();
        Self {
            tree,
            store,
            mounted,
            inspector,
            target,
        }
    }

    fn layout(&mut self) {
        self.inspector
            .flush(&mut self.tree, &mut self.store)
            .unwrap();
        layout_tree(
            &mut self.tree,
            ViewportMetrics::new((640.0, 600.0)),
            |_, kind, _, known, _| {
                let text = kind.text_content().is_some();
                Size {
                    width: known.width.unwrap_or(if text { 32.0 } else { 0.0 }),
                    height: known.height.unwrap_or(if text { 14.0 } else { 0.0 }),
                }
            },
        );
    }

    fn send(&mut self, event: InputEvent) -> bool {
        let root = self.mounted.root();
        self.inspector.pick_input(
            &mut self.tree,
            &mut self.store,
            &mut self.mounted,
            root,
            &event,
        )
    }

    fn click(&mut self, label: &str) -> VisualAction {
        self.layout();
        let button = self
            .tree
            .snapshot(fret_core::observe::SnapshotMode::Inspector)
            .nodes
            .into_iter()
            .find(|node| {
                node.semantics.flags.contains(SemanticsFlags::DEBUG_OVERLAY)
                    && node.semantics.label.as_deref() == Some(label)
            })
            .unwrap_or_else(|| panic!("missing Inspector button {label}"));
        let bounds = button.bounds;
        let root = self.mounted.root();
        for event in pointer_click([
            bounds.x + bounds.width / 2.0,
            bounds.y + bounds.height / 2.0,
        ]) {
            assert!(!self.send(event.clone()));
            assert_eq!(
                self.tree.dispatch_input(root, event).target,
                Some(button.id)
            );
        }
        let actions: Vec<_> = self.tree.drain_actions().collect();
        let [action] = actions.as_slice() else {
            panic!("unexpected Inspector actions {actions:?}")
        };
        self.inspector
            .handle_action(&mut self.tree, &mut self.store, &mut self.mounted, action)
    }

    fn value(&self, field: &str) -> &str {
        let path = self
            .store
            .find_path(&format!("fret.visual.{field}"))
            .unwrap();
        self.store.get(path).and_then(UiValue::as_str).unwrap()
    }

    fn color(&self) -> Color {
        self.tree.style(self.target).unwrap().background
    }
}

fn pointer_click([x, y]: [f32; 2]) -> [InputEvent; 2] {
    let id = PointerId::Mouse;
    let button = PointerButton::Primary;
    [
        InputEvent::PointerDown { id, x, y, button },
        InputEvent::PointerUp { id, x, y, button },
    ]
}

#[test]
fn visual_inspector_picks_previews_patches_and_exports_an_authored_node() {
    let mut scene = Scene::new();
    let target = scene.target;
    let root = scene.mounted.root();
    let panel = scene.inspector.root();
    let child = scene.tree.spawn(NodeKind::Box, Default::default());
    scene.tree.append_child(target, child).unwrap();
    let secret = scene.store.path("host.secret");
    scene
        .store
        .set(secret, UiValue::Str("private payload".into()));
    assert!(scene.store.set_privacy(secret, PathPrivacy::Secret));

    assert_eq!(scene.click("Pick"), VisualAction::Handled);
    assert_eq!(scene.tree.style(panel).unwrap().display, Display::None);
    let bounds = scene.tree.visual_bounds(target).unwrap();
    let point = [bounds.x + 20.0, bounds.y + 20.0];
    assert_ne!(scene.tree.hit_test(root, point[0], point[1]), Some(target));
    for event in pointer_click(point) {
        assert!(scene.send(event));
    }
    assert_eq!(scene.inspector.selected(), Some(target));
    assert_eq!(scene.tree.style(panel).unwrap().display, Display::Flex);
    assert!(scene.tree.pending_actions().is_empty());
    scene.layout();
    let boxes = scene.tree.box_model(target).unwrap();
    assert_eq!(boxes.map(|bounds| bounds.width), [112.0, 100.0, 96.0, 88.0]);
    let highlights: Vec<_> = scene
        .tree
        .layers()
        .paint_order()
        .filter(|layer| layer.root != panel)
        .map(|layer| layer.root)
        .collect();
    assert_eq!(highlights.len(), 4);
    assert!(
        highlights
            .iter()
            .zip(boxes)
            .all(|(&id, expected)| scene.tree.visual_bounds(id) == Some(expected))
    );
    let mut list = DrawList::new();
    let mut text = TextLayoutCache::new();
    extract_draw_list(&scene.tree, root, &mut text, 1.0, &mut list);
    assert_eq!(
        list.commands
            .iter()
            .filter(
                |cmd| matches!(cmd, DrawCmd::SdfQuad { fill, .. } if (fill.a - 0.08).abs() < 0.001)
            )
            .count(),
        4
    );
    assert!(
        scene
            .inspector
            .snapshot(&scene.tree)
            .nodes
            .iter()
            .all(|node| !node.semantics.flags.contains(SemanticsFlags::DEBUG_OVERLAY))
    );
    let panel_bounds = scene.tree.visual_bounds(panel).unwrap();
    assert_ne!(
        scene
            .tree
            .inspect_hit_test(root, [panel_bounds.x + 1.0, panel_bounds.y + 1.0]),
        Some(panel)
    );

    let span = scene.mounted.property_source(target, "background").unwrap();
    assert_eq!(span.file_id, FILE);
    assert!(SCENE[span.start..span.start + span.len].contains("#303030"));
    assert_eq!(scene.click("Hover"), VisualAction::Handled);
    let hover = scene.mounted.property_source(target, "bg").unwrap();
    assert!(SCENE[hover.start..hover.start + hover.len].contains("#4080d0"));
    assert_eq!(scene.color(), Color::from_srgb8(64, 128, 208, 255));
    assert!(
        !scene
            .tree
            .pseudo_state(target)
            .contains(PseudoState::HOVERED)
    );
    assert_eq!(scene.click("Reset"), VisualAction::Handled);
    assert_eq!(scene.color(), Color::from_srgb8(48, 48, 48, 255));

    assert_eq!(scene.click("Snapshot"), VisualAction::Handled);
    assert!(scene.value("report").contains("host.secret = [redacted]"));
    assert!(!scene.value("report").contains("private payload"));
    assert_eq!(scene.click("Apply"), VisualAction::Handled);
    let color = Color::from_srgb8(57, 90, 145, 255);
    assert_eq!(scene.color(), color);
    assert_eq!(scene.tree.parent(child), Some(target));
    for (name, value) in [("padding-start", "19"), ("padding", "12")] {
        scene
            .inspector
            .edit(
                &mut scene.tree,
                &mut scene.store,
                &mut scene.mounted,
                name,
                value,
            )
            .unwrap();
    }
    assert_eq!(scene.click("Export diff"), VisualAction::Handled);
    let span = scene.mounted.source_span(target).unwrap();
    let kdl = scene.value("export");
    assert!(kdl.contains(&format!("Source file {FILE}, byte {}", span.start)));
    let diff =
        parse_blueprint_with_file_id(&format!("template \"Diff\" {{\n{kdl}}}"), FILE).unwrap();
    let props = diff.declarations[0].children[0]
        .entries
        .iter()
        .filter(|entry| entry.name.as_deref() != Some("id"))
        .cloned()
        .collect();
    let mut copy = Scene::new();
    BlueprintDraft::from_mounted(&copy.mounted)
        .apply(
            &mut copy.tree,
            &mut copy.store,
            &mut copy.mounted,
            &SandboxPolicy::trusted(),
            [PatchOp::UpdateProps {
                target: NodeAddress::SourceSpan(span),
                props,
            }],
        )
        .unwrap();
    assert_eq!(copy.color(), color);
    assert_eq!(
        copy.tree.style(copy.target).unwrap().padding,
        scene.tree.style(target).unwrap().padding
    );

    assert_eq!(scene.click("Pick"), VisualAction::Handled);
    assert!(scene.send(InputEvent::KeyDown {
        stroke: KeyStroke {
            key: KeyCode::Escape,
            modifiers: Modifiers::default()
        },
        repeat: false,
    }));
    assert_eq!(scene.inspector.selected(), Some(target));
    assert_eq!(scene.click("Close"), VisualAction::Close);
    scene.inspector.close(
        &mut scene.tree,
        &mut scene.store,
        &mut scene.mounted,
        &mut text,
    );
    assert!(scene.tree.layers().paint_order().next().is_none());
    assert!(scene.tree.kind(panel).is_none());
    assert_eq!(scene.tree.parent(child), Some(target));
}
