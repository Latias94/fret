#![cfg(feature = "devtools")]

use fret_core::input::{KeyCode, KeyStroke, Modifiers, PhysicalKey};
use fret_core::layout::{Display, LayoutPass, Length, Size, ViewportMetrics};
use fret_core::paint::{PaintCache, extract_draw_list};
use fret_core::semantics::SemanticsFlags;
use fret_core::text::TextLayoutCache;
use fret_core::{
    DirtyFlags, InputEvent, NodeId, NodeKind, PointerButton, PointerId, PseudoState, UiTree,
};
use fret_data::blueprint::parse_blueprint_with_file_id;
use fret_data::patch::{MountedBlueprint, mount_blueprint};
use fret_data::{
    BlueprintDraft, DataStore, MountId, NodeAddress, PatchOp, PathPrivacy, SandboxLimit,
    SandboxPolicy, UiValue, ValidationKind,
};
use fret_render::{BatchBreakReason, Color, DrawCmd, DrawList, Rect};
use fret_widgets::devtools::{
    VisualAction, VisualBatchTrace, VisualInspector, VisualInspectorError,
};

const SCENE: &str = r##"
style "#target" { bg "#303030"; }
style "#target:hover" { bg "#4080d0"; }
style "#target:focus" { bg "#a06020"; }
style "#target:focus-visible" { border-color "#80c0a0"; }
template "Scene" {
    box width=640 height=600 align-items="end" {
        box id="target" width=100 height=80 margin=6 border-width=2 padding=4 pointer-filter="ignore-tree"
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
        Self::from_source(SCENE)
    }

    fn from_source(source: &str) -> Self {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let blueprint = parse_blueprint_with_file_id(source, FILE).unwrap();
        let mounted = mount_blueprint(&mut tree, &mut store, blueprint, "Scene", None).unwrap();
        let target = tree.children(tree.children(mounted.root())[0])[0];
        let inspector = VisualInspector::mount(&mut tree, mounted.root(), &mut store).unwrap();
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
        self.tree.layout(
            LayoutPass::new(ViewportMetrics::new([640.0, 600.0])).with_measure(
                &mut |_, kind, _, known, _| {
                    let text = kind.text_content().is_some();
                    Size {
                        width: known.width.unwrap_or(if text { 32.0 } else { 0.0 }),
                        height: known.height.unwrap_or(if text { 14.0 } else { 0.0 }),
                    }
                },
            ),
        );
    }

    fn send(&mut self, event: InputEvent) -> bool {
        let root = self.mounted.root();
        self.inspector
            .pick_input(
                &mut self.tree,
                &mut self.store,
                &mut [&mut self.mounted],
                root,
                &event,
            )
            .unwrap()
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
                self.tree.dispatch(root, event, Default::default()).target,
                Some(button.id)
            );
        }
        let actions: Vec<_> = self.tree.drain_actions().collect();
        let [action] = actions.as_slice() else {
            panic!("unexpected Inspector actions {actions:?}")
        };
        self.inspector
            .handle_action(
                &mut self.tree,
                &mut self.store,
                &mut [&mut self.mounted],
                action,
            )
            .unwrap()
    }

    fn pick_target(&mut self) {
        let panel = self.inspector.root();
        let root = self.mounted.root();
        assert_eq!(self.click("Pick"), VisualAction::Handled);
        assert_eq!(self.tree.style(panel).unwrap().display, Display::None);
        let bounds = self.tree.visual_bounds(self.target).unwrap();
        let point = [bounds.x + 20.0, bounds.y + 20.0];
        assert_ne!(
            self.tree.hit_test(root, [point[0], point[1]]),
            Some(self.target)
        );
        for event in pointer_click(point) {
            assert!(self.send(event));
        }
        assert_eq!(self.inspector.selected(), Some(self.target));
        assert_eq!(self.tree.style(panel).unwrap().display, Display::Flex);
        assert!(self.tree.pending_actions().is_empty());
    }

    fn edit(&mut self, name: &str, literal: &str) -> Result<(), VisualInspectorError> {
        self.inspector.edit(
            &mut self.tree,
            &mut self.store,
            &mut [&mut self.mounted],
            name,
            literal,
        )
    }

    fn value(&self, field: &str) -> &str {
        let path = self
            .store
            .find_path(&self.inspector.namespace().qualify(field))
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
        InputEvent::PointerDown {
            id,
            button,
            point: [x, y],
        },
        InputEvent::PointerUp {
            id,
            button,
            point: [x, y],
        },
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
    let _ = scene
        .store
        .set(secret, UiValue::Str("private payload".into()));
    assert!(scene.store.set_privacy(secret, PathPrivacy::Secret));

    scene.pick_target();
    scene.layout();
    let boxes = scene.tree.box_model(target).unwrap().rects();
    assert_eq!(boxes.map(|bounds| bounds.width), [112.0, 100.0, 96.0, 88.0]);
    let highlights = overlay_nodes(&scene.tree, root, panel);
    assert_eq!(highlights.len(), 4);
    assert!(
        highlights
            .iter()
            .zip(boxes)
            .all(|(&id, expected)| scene.tree.visual_bounds(id) == Some(expected))
    );
    let mut list = DrawList::new();
    let mut text = TextLayoutCache::new();
    extract_draw_list(
        &scene.tree,
        root,
        &mut text,
        &mut PaintCache::new(),
        1.0,
        &mut list,
    );
    assert_eq!(
        list.commands()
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
    let source = scene.value("source").to_owned();
    let property = scene
        .store
        .find_path(&scene.inspector.namespace().qualify("property"))
        .unwrap();
    assert!(scene.store.set(property, UiValue::Str(" \tbg ".into())));
    assert_eq!(scene.click("Apply"), VisualAction::Handled);
    assert_eq!(scene.value("report"), "Applied bg");
    assert_eq!(scene.value("source"), source);
    assert_eq!(scene.color(), Color::from_srgb8(57, 90, 145, 255));
    assert_eq!(scene.tree.parent(child), Some(target));
    for (name, value) in [
        ("\tbg\u{2003}", "\"#456789\""),
        ("padding-start", "19"),
        ("padding", "12"),
    ] {
        scene.edit(name, value).unwrap();
    }
    let color = Color::from_srgb8(69, 103, 137, 255);
    assert_eq!(scene.color(), color);
    assert_eq!(scene.click("Export diff"), VisualAction::Handled);
    let span = scene.mounted.source_span(target).unwrap();
    let kdl = scene.value("export");
    assert!(kdl.contains(&format!("Source file {FILE}, byte {}", span.start)));
    let diff =
        parse_blueprint_with_file_id(&format!("template \"Diff\" {{\n{kdl}}}"), FILE).unwrap();
    let props: Vec<_> = diff.declarations[0].children[0]
        .entries
        .iter()
        .filter(|entry| entry.name.as_deref() != Some("id"))
        .cloned()
        .collect();
    assert_eq!(
        props
            .iter()
            .filter_map(|entry| entry.name.as_deref())
            .collect::<Vec<_>>(),
        ["background", "padding-start", "padding"]
    );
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

    assert_eq!(scene.click("Close"), VisualAction::Close);
    scene
        .inspector
        .close(
            &mut scene.tree,
            &mut scene.store,
            &mut [&mut scene.mounted],
            &mut text,
        )
        .unwrap();
    assert!(scene.tree.layers().paint_order().next().is_none());
    assert!(scene.tree.kind(panel).is_none());
    assert_eq!(scene.tree.parent(child), Some(target));
}

#[test]
fn only_fresh_non_shortcut_escape_cancels_visual_inspector_picking() {
    let mut scene = Scene::new();
    scene.pick_target();
    let panel = scene.inspector.root();
    assert_eq!(scene.click("Pick"), VisualAction::Handled);
    assert_eq!(scene.tree.style(panel).unwrap().display, Display::None);

    let escape = |modifiers, repeat| InputEvent::KeyDown {
        stroke: KeyStroke {
            key: KeyCode::Escape,
            modifiers,
            physical_key: Some(PhysicalKey(0x29)),
        },
        repeat,
    };
    for (modifiers, repeat) in [
        (Modifiers::PRIMARY, false),
        (
            Modifiers {
                alt: true,
                ..Modifiers::default()
            },
            false,
        ),
        (Modifiers::default(), true),
    ] {
        assert!(!scene.send(escape(modifiers, repeat)));
        assert_eq!(scene.tree.style(panel).unwrap().display, Display::None);
    }
    assert!(scene.send(escape(Modifiers::default(), false)));

    assert_eq!(scene.tree.style(panel).unwrap().display, Display::Flex);
    assert!(scene.tree.layers().contains(panel));
    assert_eq!(scene.inspector.selected(), Some(scene.target));
}

#[test]
fn inspector_reports_a_retired_surface_during_outline_refresh() {
    let mut scene = Scene::new();
    let root = scene.mounted.root();
    assert!(scene.tree.remove_subtree(root));
    assert!(matches!(
        scene.inspector.sync_outline(&mut scene.tree),
        Err(fret_core::TreeError::MissingNode)
    ));
}

#[test]
fn visual_inspector_toggles_both_focus_pseudo_states() {
    for initial in [
        PseudoState::empty(),
        PseudoState::FOCUSED,
        PseudoState::FOCUS_VISIBLE,
    ] {
        let mut scene = Scene::new();
        scene.pick_target();
        scene.tree.set_pseudo_state(scene.target, initial, true);
        let border = scene.tree.style(scene.target).unwrap().border_color;

        assert_eq!(scene.click("Focus"), VisualAction::Handled);
        assert_eq!(scene.color(), Color::from_srgb8(160, 96, 32, 255));
        assert_eq!(
            scene.tree.style(scene.target).unwrap().border_color,
            Color::from_srgb8(128, 192, 160, 255)
        );
        assert_eq!(scene.click("Focus"), VisualAction::Handled);
        assert_eq!(scene.color(), Color::from_srgb8(48, 48, 48, 255));
        assert_eq!(scene.tree.style(scene.target).unwrap().border_color, border);
        assert_eq!(scene.tree.pseudo_state(scene.target), initial);
    }
}

#[test]
fn visual_inspector_exports_escaped_kdl_strings() {
    let mut scene = Scene::from_source(
        r#"
template "Scene" {
    box width=640 height=600 align-items="end" {
        "quoted node" id="a'\"\\\t\n\r\u{0}\b\u{b}\f\u{7f}\u{85}\u{200e}\u{2028}\u{2029}\u{202e}\u{2066}\u{feff} é" width=100 height=80 pointer-filter="ignore-tree"
    }
}
"#,
    );
    scene.pick_target();
    scene
        .edit("value", r#""one \"quoted\" line\nnext""#)
        .unwrap();

    let diff = scene.inspector.export_diff();
    assert_eq!(diff.lines().count(), 2);
    let parsed =
        parse_blueprint_with_file_id(&format!("template \"Diff\" {{\n{diff}}}"), FILE).unwrap();
    let node = &parsed.declarations[0].children[0];
    assert_eq!(node.tag, "quoted node");
    assert_eq!(
        node.prop("id").unwrap().as_str(),
        scene.tree.key(scene.target)
    );
    assert_eq!(
        node.prop("value").unwrap().as_str(),
        Some("one \"quoted\" line\nnext")
    );
}

#[test]
fn visual_inspector_rejects_identity_and_multiline_edits() {
    let mut scene = Scene::new();
    scene.pick_target();
    scene.edit("width", "120").unwrap();
    let before = scene.inspector.export_diff();
    for (name, literal) in [
        (" id ", "\"replacement\""),
        ("\tkey ", "\"replacement\""),
        (" \t", "200"),
        ("bind:width", "200"),
        ("value", "\"\"\"\nfirst\nsecond\n\"\"\""),
        ("value", "#\"\"\"\r\nfirst\r\nsecond\r\n\"\"\"#"),
        ("value", "\"\"\"\u{2028}first\u{2028}second\u{2028}\"\"\""),
    ] {
        assert!(matches!(
            scene.edit(name, literal),
            Err(VisualInspectorError::Property)
        ));
    }
    assert!(scene.edit("width", "120 /- height=999").is_err());
    assert_eq!(scene.tree.key(scene.target), Some("target"));
    assert_eq!(
        scene.tree.style(scene.target).unwrap().width,
        Length::Px(120.0)
    );
    assert_eq!(scene.inspector.export_diff(), before);
}

#[test]
fn visual_inspector_reopen_restores_declared_panel_defaults() {
    let mut scene = Scene::new();
    scene.pick_target();
    let mut breaks = fret_render::BatchBreakCounts::default();
    for reason in [
        fret_render::BatchBreakReason::PipelineKind,
        fret_render::BatchBreakReason::HardwareScissor,
    ] {
        breaks.record(reason);
    }
    scene
        .inspector
        .set_stats(&mut scene.store, Default::default(), breaks);
    for (field, value) in [("property", "width"), ("literal", "140")] {
        let path = scene
            .store
            .find_path(&scene.inspector.namespace().qualify(field))
            .unwrap();
        assert!(scene.store.set(path, UiValue::Str(value.into())));
    }
    assert_eq!(scene.click("Apply"), VisualAction::Handled);
    assert_eq!(scene.click("Export diff"), VisualAction::Handled);
    let defaults = [
        ("selection", "Pick a node"),
        ("source", ""),
        ("stats", ""),
        ("property", "background"),
        ("literal", "\"#395a91\""),
        ("report", ""),
        ("export", ""),
    ];
    for (field, default) in defaults {
        assert_ne!(scene.value(field), default, "{field}");
    }

    assert_eq!(scene.click("Close"), VisualAction::Close);
    scene
        .inspector
        .close(
            &mut scene.tree,
            &mut scene.store,
            &mut [&mut scene.mounted],
            &mut TextLayoutCache::new(),
        )
        .unwrap();
    scene.inspector =
        VisualInspector::mount(&mut scene.tree, scene.mounted.root(), &mut scene.store).unwrap();
    for (field, default) in defaults {
        assert_eq!(scene.value(field), default, "{field}");
    }
    assert_eq!(scene.inspector.selected(), None);
    assert!(scene.inspector.export_diff().is_empty());
    assert_eq!(
        scene.tree.style(scene.target).unwrap().width,
        Length::Px(140.0)
    );
}

#[test]
fn simultaneous_inspectors_keep_independent_panel_state_and_ignore_removed_selection() {
    let mut scene = Scene::new();
    scene.pick_target();
    let mut other =
        VisualInspector::mount(&mut scene.tree, scene.mounted.root(), &mut scene.store).unwrap();
    assert_ne!(scene.inspector.namespace(), other.namespace());
    let stats = fret_core::observe::CoreFrameStats::default().with(|stats| {
        stats.live_nodes = 97;
    });
    other.set_stats(&mut scene.store, stats, Default::default());
    assert_eq!(scene.value("stats"), "");
    let path = scene
        .store
        .find_path(&other.namespace().qualify("stats"))
        .unwrap();
    assert!(
        scene
            .store
            .get(path)
            .unwrap()
            .as_str()
            .unwrap()
            .starts_with("97 nodes")
    );
    assert!(scene.tree.remove_subtree(scene.target));
    assert!(matches!(
        scene.edit("width", "44"),
        Err(VisualInspectorError::NoSelection)
    ));
    other.flush(&mut scene.tree, &mut scene.store).unwrap();
    let mut text = TextLayoutCache::new();
    other
        .close(
            &mut scene.tree,
            &mut scene.store,
            &mut [&mut scene.mounted],
            &mut text,
        )
        .unwrap();
    assert_eq!(scene.store.get(path), None);
    assert!(scene.tree.kind(scene.inspector.root()).is_some());
}

fn overlay_nodes(tree: &UiTree, surface: NodeId, panel: NodeId) -> Vec<NodeId> {
    tree.surface_layers(surface)
        .filter(|layer| layer.root != panel)
        .flat_map(|layer| tree.children(layer.root).iter().copied())
        .collect()
}

#[test]
fn one_inspector_routes_each_pick_preview_and_edit_to_its_own_mount() {
    let mut scene = Scene::new();
    let root = scene.mounted.root();
    let namespace = MountId("twin".into());
    let blueprint = parse_blueprint_with_file_id(SCENE, FILE).unwrap();
    let mut twin = mount_blueprint(
        &mut scene.tree,
        &mut scene.store,
        blueprint,
        "Scene",
        Some(namespace.clone()),
    )
    .unwrap();
    scene.tree.append_child(root, twin.root()).unwrap();
    let target = scene.tree.children(scene.tree.children(twin.root())[0])[0];
    assert_eq!(
        twin.source_span(target),
        scene.mounted.source_span(scene.target)
    );

    scene.pick_target();
    scene.edit("width", "111").unwrap();
    assert_eq!(scene.click("Hover"), VisualAction::Handled);
    assert_eq!(scene.color(), Color::from_srgb8(64, 128, 208, 255));

    scene
        .inspector
        .select(
            &mut scene.tree,
            &mut scene.store,
            &mut [&mut twin, &mut scene.mounted],
            Some(target),
        )
        .unwrap();
    assert_eq!(scene.inspector.selected(), Some(target));
    assert_eq!(scene.color(), Color::from_srgb8(48, 48, 48, 255));
    let background = twin.property_source(target, "background").unwrap();
    assert_eq!(
        scene.value("source"),
        format!(
            "twin · Source {FILE} · bytes {}–{}",
            background.start,
            background.start + background.len,
        )
    );
    scene
        .inspector
        .edit(
            &mut scene.tree,
            &mut scene.store,
            &mut [&mut scene.mounted, &mut twin],
            "width",
            "222",
        )
        .unwrap();
    assert_eq!(
        scene.tree.style(scene.target).unwrap().width,
        Length::Px(111.0)
    );
    assert_eq!(scene.tree.style(target).unwrap().width, Length::Px(222.0));
    let diff = scene.inspector.export_diff();
    assert!(diff.contains(&format!("mount {:?}", scene.mounted.namespace().0.as_str())));
    assert!(diff.contains("mount \"twin\""));
    assert!(diff.contains("width=111"));
    assert!(diff.contains("width=222"));
}

#[test]
fn visual_edits_preserve_the_active_mounts_sandbox_limits() {
    let mut scene = Scene::new();
    let namespace = MountId("mod.sandboxed".into());
    let mut policy = SandboxPolicy::for_mount(namespace.clone());
    policy.limits.max_string_bytes = 24;
    let draft = BlueprintDraft::new(
        parse_blueprint_with_file_id("template Scene { box id=target width=10; }", FILE).unwrap(),
    );
    let mut sandboxed = draft
        .mount(
            &mut scene.tree,
            &mut scene.store,
            "Scene",
            Some(namespace),
            &policy,
        )
        .unwrap();
    scene
        .tree
        .append_child(scene.mounted.root(), sandboxed.root())
        .unwrap();
    let target = scene.tree.children(sandboxed.root())[0];
    let mut mounts = [&mut scene.mounted, &mut sandboxed];
    scene
        .inspector
        .select(&mut scene.tree, &mut scene.store, &mut mounts, Some(target))
        .unwrap();
    scene
        .inspector
        .edit(
            &mut scene.tree,
            &mut scene.store,
            &mut mounts,
            "width",
            "23",
        )
        .unwrap();
    let before = scene.inspector.export_diff();
    let result = scene.inspector.edit(
        &mut scene.tree,
        &mut scene.store,
        &mut mounts,
        "aria-label",
        r#""This exceeds the original string budget""#,
    );
    assert!(
        matches!(result, Err(VisualInspectorError::Patch(issues)) if matches!(issues.as_slice(), [issue] if issue.kind == ValidationKind::Limit(SandboxLimit::StringBytes)))
    );
    assert_eq!(scene.tree.style(target).unwrap().width, Length::Px(23.0));
    assert_eq!(scene.tree.semantic_node(target).unwrap().label, None);
    assert_eq!(scene.inspector.export_diff(), before);
}

#[test]
fn the_hierarchy_selects_hidden_descendants_without_changing_input_or_display() {
    let mut scene = Scene::from_source(
        r#"
        template Scene {
            box id=parent width=640 height=600 {
                box id=hidden display=none {
                    box id=child width=70 pointer-filter=ignore-tree
                }
                box id=passive width=40 height=40 pointer-filter=ignore-tree
            }
        }
    "#,
    );
    let hidden = scene.target;
    let child = scene.tree.children(hidden)[0];
    let parent = scene.tree.parent(hidden).unwrap();
    let passive = scene.tree.children(parent)[1];
    scene.layout();
    let passive_bounds = scene.tree.visual_bounds(passive).unwrap();
    let point = [passive_bounds.x + 5.0, passive_bounds.y + 5.0];
    assert_ne!(
        scene.tree.hit_test(scene.mounted.root(), point),
        Some(passive)
    );
    assert_eq!(scene.click("Tree"), VisualAction::Handled);
    assert_eq!(scene.click("Expand parent"), VisualAction::Handled);
    assert_eq!(
        scene.click("passive · pointer-filter:ignore-tree"),
        VisualAction::Handled
    );
    assert_eq!(scene.inspector.selected(), Some(passive));
    assert_eq!(
        scene.click("Expand hidden · display:none"),
        VisualAction::Handled
    );
    assert_eq!(
        scene.click("child · pointer-filter:ignore-tree"),
        VisualAction::Handled
    );
    assert_eq!(scene.inspector.selected(), Some(child));
    scene.edit("width", "91").unwrap();
    assert_eq!(scene.tree.style(child).unwrap().width, Length::Px(91.0));
    assert_eq!(scene.tree.style(hidden).unwrap().display, Display::None);
    assert_eq!(
        scene.tree.style(child).unwrap().pointer_filter,
        fret_core::PointerFilter::IgnoreTree
    );
    assert!(
        scene
            .inspector
            .snapshot(&scene.tree)
            .nodes
            .iter()
            .all(|node| node.id != child)
    );
    assert_eq!(
        scene.click("Collapse hidden · display:none"),
        VisualAction::Handled
    );
    scene.layout();
    assert!(
        !scene
            .tree
            .snapshot(fret_core::observe::SnapshotMode::Inspector)
            .nodes
            .iter()
            .any(|node| {
                node.semantics.label.as_deref() == Some("child · pointer-filter:ignore-tree")
            })
    );
}

#[test]
fn diagnostic_switches_render_noninteractive_layout_clip_heat_and_batch_marks() {
    let mut scene = Scene::from_source(
        r#"
        template Scene {
            box width=640 height=600 align-items=end {
                box id=clip width=100 height=80 margin=6 clip-children=#true {
                    box width=180 height=30
                }
            }
        }
    "#,
    );
    let surface = scene.mounted.root();
    let panel = scene.inspector.root();
    scene.tree.set_observer(Some(scene.inspector.observer()));
    scene.layout();
    let bounds = scene.tree.visual_bounds(scene.target).unwrap();
    assert!(overlay_nodes(&scene.tree, surface, panel).is_empty());
    assert_eq!(scene.click("Layout"), VisualAction::Handled);
    assert_eq!(scene.click("Clips"), VisualAction::Handled);
    assert_eq!(scene.click("Dirty"), VisualAction::Handled);
    assert_eq!(scene.click("Batches"), VisualAction::Handled);
    for _ in 0..3 {
        scene.tree.mark_dirty(scene.target, DirtyFlags::PAINT);
    }
    let batch = Rect::new(420.0, 380.0, 80.0, 30.0);
    scene.inspector.set_batch_trace([
        VisualBatchTrace {
            rect: batch,
            instance_start: 8,
            reason: BatchBreakReason::HardwareScissor,
        },
        VisualBatchTrace {
            rect: Rect::new(f32::NAN, 0.0, 10.0, 10.0),
            instance_start: 9,
            reason: BatchBreakReason::OverlapOrder,
        },
    ]);
    assert!(
        scene
            .inspector
            .sync(&mut scene.tree, &mut scene.store)
            .unwrap()
    );
    scene.layout();
    assert!(
        !scene
            .inspector
            .sync(&mut scene.tree, &mut scene.store)
            .unwrap()
    );
    let marks = overlay_nodes(&scene.tree, surface, panel);
    for (rect, channel, color) in [
        (bounds, false, Color::from_srgb8(88, 189, 228, 255)),
        (bounds, false, Color::from_srgb8(224, 94, 226, 255)),
        (
            bounds,
            true,
            Color::from_srgb8(255, 96, 62, 255).modulate_alpha(0.12 + 3.0 * 0.035),
        ),
        (batch, false, Color::from_srgb8(105, 226, 171, 255)),
    ] {
        assert!(
            marks.iter().any(|&node| {
                let style = scene.tree.style(node).unwrap();
                scene.tree.visual_bounds(node) == Some(rect)
                    && if channel {
                        style.background == color
                    } else {
                        style.border_color == color
                    }
            }),
            "missing mark at {rect:?} with {color:?}"
        );
    }
    assert!(marks.iter().all(|&node| {
        scene
            .tree
            .semantic_flags(node)
            .contains(SemanticsFlags::DEBUG_OVERLAY)
    }));
    assert!(
        marks
            .iter()
            .all(|&node| scene.tree.style(node).unwrap().pointer_filter
                == fret_core::PointerFilter::IgnoreTree)
    );
    for label in ["Layout", "Clips", "Dirty", "Batches"] {
        assert_eq!(scene.click(label), VisualAction::Handled);
    }
    assert!(
        scene
            .inspector
            .sync(&mut scene.tree, &mut scene.store)
            .unwrap()
    );
    assert!(overlay_nodes(&scene.tree, surface, panel).is_empty());
}
