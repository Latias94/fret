//! Native control and layout proofs through the Route Ω compiler and ABI v1 mount.

#![cfg(feature = "source")]

use fret_compiler::{CompileOptions, MemoryPackageFs, compile_package};
use fret_core::{
    ChangeSource, CommitPolicy, EditMode, EditPhase, NodeId, NodeKind, NodeStyle, PseudoState,
    SeatId, UiAction, UiTree, ValueEdit,
    layout::{AxisSizing, DisplayMode, LayoutPass, Length, Overflow, ViewportMetrics},
};
use fret_data::{
    DataStore, PathId, UiValue,
    omega::{MountedOmegaBundle, OmegaBundle, OmegaMountOptions},
};
use fret_loader::{EntryPortKind, LEN_TAG_DP, MountProfile, blake3_64};
use fret_render::Color;

const BUTTON: (&str, &str) = (
    "button.fret",
    include_str!("fixtures/native_proofs/button.fret"),
);
const CONFIRM: (&str, &str) = (
    "confirm_dialog.fret",
    include_str!("fixtures/native_proofs/confirm_dialog.fret"),
);
const TOOLTIP: (&str, &str) = (
    "tooltip.fret",
    include_str!("fixtures/native_proofs/tooltip.fret"),
);
const PALETTE: (&str, &str) = (
    "command_palette.fret",
    include_str!("fixtures/native_proofs/command_palette.fret"),
);
const TABLE: (&str, &str) = (
    "data_table.fret",
    include_str!("fixtures/native_proofs/data_table.fret"),
);
const INSPECTOR: (&str, &str) = (
    "workbench_inspector.fret",
    include_str!("fixtures/native_proofs/workbench_inspector.fret"),
);
const DOCK: (&str, &str) = (
    "dock_tab_bar.fret",
    include_str!("fixtures/native_proofs/dock_tab_bar.fret"),
);
const COEXISTENCE: &str = include_str!("fixtures/native_proofs/coexistence.fret");
const HUD: &str = include_str!("fixtures/native_proofs/phantom_hud.fret");

fn bundle(source: &str, fixture: Option<(&str, &str)>) -> OmegaBundle {
    let mut fs = MemoryPackageFs::new();
    fs.insert_text(
        "fret.toml",
        "[package]\nname = 'native_proof'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/main.fret'\n",
    );
    if let Some((name, source)) = fixture {
        fs.insert_text(format!("src/{name}"), source);
    }
    fs.insert_text("src/main.fret", source);
    let compiled = compile_package(&fs, "", None, &CompileOptions::default());
    let bytes = compiled.fretb.unwrap_or_else(|| {
        panic!(
            "compile {}: {:#?}",
            fixture.map_or("main.fret", |(name, _)| name),
            compiled.diagnostics
        )
    });
    OmegaBundle::from_fretb(&bytes, &MountProfile::default()).expect("load verified proof bundle")
}

fn compile_bundle(source: &str, fixture: Option<(&str, &str)>) -> OmegaBundle {
    bundle(source, fixture)
}

struct Scene {
    tree: UiTree,
    store: DataStore,
    mounted: MountedOmegaBundle,
}

impl Scene {
    fn mount(
        bundle: &OmegaBundle,
        entry: &str,
        inputs: &[(&str, UiValue)],
        actions: &[&str],
    ) -> Self {
        Self::mount_with_roles(bundle, entry, inputs, actions, &[])
    }

    fn mount_with_roles(
        bundle: &OmegaBundle,
        entry: &str,
        inputs: &[(&str, UiValue)],
        actions: &[&str],
        input_roles: &[(smol_str::SmolStr, SeatId)],
    ) -> Self {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let paths: Vec<_> = inputs
            .iter()
            .map(|(name, value)| {
                let path = store.path(name);
                assert!(store.set(path, value.clone()), "initialize {name}");
                path
            })
            .collect();
        let mounted = bundle
            .mount(
                entry,
                &mut tree,
                &mut store,
                OmegaMountOptions {
                    extern_paths: &paths,
                    actions,
                    input_roles,
                    ..Default::default()
                },
            )
            .unwrap_or_else(|error| panic!("mount {entry}: {error:?}"));
        Self {
            tree,
            store,
            mounted,
        }
    }

    fn node(&self, handle: &str) -> NodeId {
        self.mounted
            .named_node(handle)
            .unwrap_or_else(|| panic!("missing &{handle}"))
    }

    fn part(&self, owner: NodeId, part: &str) -> NodeId {
        fn find(scene: &Scene, owner: NodeId, part: &str) -> Option<NodeId> {
            if scene.mounted.part(owner) == Some(part) {
                return Some(owner);
            }
            scene
                .tree
                .children(owner)
                .iter()
                .find_map(|&child| find(scene, child, part))
        }
        find(self, owner, part).unwrap_or_else(|| panic!("missing part {part} under {owner:?}"))
    }

    fn text(&self, node: NodeId) -> &str {
        self.tree.text_content(node).expect("text node").as_str()
    }

    fn style(&self, node: NodeId) -> NodeStyle {
        self.tree.style(node).expect("mounted node style")
    }

    fn set(&mut self, name: &str, value: UiValue) -> PathId {
        let path = self
            .store
            .find_path(name)
            .unwrap_or_else(|| panic!("missing host path {name}"));
        assert!(self.store.set(path, value), "update {name}");
        path
    }

    fn flush(&mut self) {
        self.mounted
            .flush(&mut self.tree, &mut self.store)
            .expect("flush native proof");
    }

    fn layout(&mut self, size: [f32; 2]) {
        self.tree
            .layout(LayoutPass::new(ViewportMetrics::new(size)));
    }

    fn assert_action(&self, bundle: &OmegaBundle, name: &str) {
        let bus = bundle.host_bus().expect("App host bus");
        let action = (0..bus.header.action_count as usize)
            .filter_map(|index| bus.action(index))
            .find(|desc| desc.key_hash == blake3_64(name.as_bytes()))
            .unwrap_or_else(|| panic!("missing ABI action {name}"));
        let id = self
            .mounted
            .action(action.action_id)
            .expect("admitted host action");
        assert_eq!(self.store.action_interner().resolve(id), Some(name));
    }

    fn assert_wrap(&self, controller: &str) {
        let hash = blake3_64(controller.as_bytes());
        assert!(
            self.mounted
                .controller_wraps()
                .iter()
                .any(|wrap| { wrap.controller_tag_hash == hash && wrap.protocol_hash != 0 }),
            "missing controller protocol for {controller}"
        );
    }
}

fn color(hex: &str) -> Color {
    Color::from_hex(hex).unwrap()
}

fn change(value: &str, trigger: CommitPolicy) -> ValueEdit {
    ValueEdit {
        mode: EditMode::Absolute(value.into()),
        phase: EditPhase::Commit,
        trigger,
        source_kind: ChangeSource::Programmatic,
    }
}

fn assert_edit(tree: &UiTree, node: NodeId, path: PathId, expected: &str) {
    assert!(
        matches!(
            tree.pending_actions(),
            [UiAction::SetPath { source, path: target, mode: EditMode::Absolute(value), phase: EditPhase::Commit, .. }]
            if *source == node && *target == path && value.as_str() == Some(expected)
        ),
        "expected a commit to {path:?}, got {:?}",
        tree.pending_actions()
    );
}

#[test]
fn button_sizes_prefix_and_hover_transition() {
    let bundle = bundle(
        r#"@fret(1)
import { Button, HoldButton } from "./button.fret"
action simple() = "proof.simple"
action keyed(label: String) = "proof.keyed"
export component Proof() {
    col {
        Button &short_button(size: .Compact, tone: .Outline, label: "Save") {
            on press => emit simple()
        }
        Button &icon_button(size: .Icon, label: "Add") {
            on press => emit keyed(label: "new")
            fill prefix { text &plus("+") }
        }
        HoldButton &holding(label: "Hold", duration: 700ms)
    }
}
"#,
        Some(BUTTON),
    );
    let mut scene = Scene::mount(&bundle, "Proof", &[], &["proof.simple", "proof.keyed"]);
    let short = scene.node("short_button");
    let icon = scene.node("icon_button");
    assert_eq!(scene.mounted.part(short), Some("surface"));
    assert_eq!(scene.text(scene.part(short, "caption")), "Save");
    assert_eq!(
        scene.style(short).h,
        Some(AxisSizing::Fixed(Length::Px(20.0)))
    );
    assert_eq!(
        scene.style(icon).w,
        Some(AxisSizing::Fixed(Length::Px(32.0)))
    );
    assert_eq!(scene.text(scene.node("plus")), "+");
    assert!(
        scene
            .tree
            .children(icon)
            .iter()
            .all(|&child| scene.mounted.part(child) != Some("caption")
                || scene.style(child).display_mode == DisplayMode::None)
    );
    assert_eq!(
        scene
            .mounted
            .part(scene.tree.children(scene.node("holding"))[0]),
        Some("trigger")
    );
    scene.assert_action(&bundle, "proof.simple");
    scene.assert_action(&bundle, "proof.keyed");
    scene.assert_wrap("headless::Button");

    let start = color("#38262a");
    let end = color("#67403a");
    assert_eq!(scene.style(short).background, start);
    scene
        .tree
        .set_pseudo_state(short, PseudoState::HOVERED, true);
    scene.flush();
    assert_eq!(scene.style(short).background, start);
    assert!(scene.tree.tick_animations(0.04));
    let middle = scene.style(short).background;
    assert_ne!(middle, start);
    assert_ne!(middle, end);
    let _ = scene.tree.tick_animations(0.04);
    assert_eq!(scene.style(short).background, end);
}

#[test]
fn button_caller_root_override_reaches_the_wrapped_node() {
    let bundle = bundle(
        r#"@fret(1)
import { Button } from "./button.fret"
export component Proof() {
    Button &custom_width(label: "Save", w: 91dp)
}
"#,
        Some(BUTTON),
    );
    let scene = Scene::mount(&bundle, "Proof", &[], &[]);
    assert_eq!(
        scene.style(scene.node("custom_width")).w,
        Some(AxisSizing::Fixed(Length::Px(91.0)))
    );
}

#[test]
fn hold_button_projects_duration_and_cancel_distance() {
    let bundle = bundle(BUTTON.1, None);
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = bundle
        .mount(
            "HoldButton",
            &mut tree,
            &mut store,
            OmegaMountOptions {
                parameters: &[
                    ("label", "Charge".into()),
                    ("duration", UiValue::F64(700.0)),
                ],
                ..Default::default()
            },
        )
        .unwrap();
    let trigger = mount.named_node("hold_button").unwrap();
    assert_eq!(mount.part(trigger), Some("trigger"));
    assert_eq!(
        tree.text_content(tree.children(trigger)[0])
            .unwrap()
            .as_str(),
        "Charge"
    );
    let distance = UiValue::U64((u64::from(LEN_TAG_DP) << 32) | u64::from(9.0_f32.to_bits()));
    for (name, value) in [
        ("hold_duration", UiValue::F64(700.0)),
        ("cancel_distance", distance),
    ] {
        let port = mount
            .entry_ports()
            .iter()
            .find(|port| {
                port.port_kind == EntryPortKind::Out
                    && port.port_name_hash == blake3_64(name.as_bytes())
            })
            .unwrap_or_else(|| panic!("missing output {name}"));
        assert_eq!(mount.output(port.port_id), Some(&value));
    }
}

#[test]
fn confirm_dialog_projects_open_state_and_safe_action() {
    let bundle = bundle(
        r#"@fret(1)
import { ConfirmDialog } from "./confirm_dialog.fret"
extern opened: Bool = "proof.opened"
export component Proof() {
    ConfirmDialog &confirm(open <=> opened, title: "Discard draft?") {
        fill body { text &body_copy("Changes will be lost.") }
    }
}
"#,
        Some(CONFIRM),
    );
    let mut scene = Scene::mount(&bundle, "Proof", &[("proof.opened", true.into())], &[]);
    let root = scene.node("confirm");
    let panel = scene.part(root, "content");
    let cancel = scene.part(panel, "safe_action");
    assert_eq!(
        scene.text(scene.part(panel, "description")),
        "Discard draft?"
    );
    assert_eq!(scene.text(scene.node("body_copy")), "Changes will be lost.");
    assert_eq!(scene.text(scene.tree.children(cancel)[0]), "Cancel");
    assert_eq!(scene.tree.portal_host(panel).unwrap().panel(), root);
    scene.set("proof.opened", false.into());
    scene.flush();
    assert_eq!(scene.style(panel).display_mode, DisplayMode::None);
    scene.set("proof.opened", true.into());
    scene.flush();
    assert_eq!(scene.part(root, "safe_action"), cancel);
    assert_eq!(scene.style(panel).display_mode, DisplayMode::Auto);
}

#[test]
fn alert_dialog_replaces_confirm_slot_and_keeps_safe_action() {
    let bundle = bundle(
        r#"@fret(1)
import { AlertDialog } from "./confirm_dialog.fret"
export component Proof() {
    AlertDialog &alert(open: true, title: "Delete export?", description: "This cannot be undone.") {
        fill actions { text &replacement("Archive instead") }
    }
}
"#,
        Some(CONFIRM),
    );
    let scene = Scene::mount(&bundle, "Proof", &[], &[]);
    let footer = scene.part(scene.node("alert"), "footer");
    let cancel = scene.part(footer, "safe_action");
    let replacement = scene.node("replacement");
    assert_eq!(scene.tree.children(footer), &[cancel, replacement]);
    assert_eq!(scene.text(scene.tree.children(cancel)[0]), "Cancel");
    assert_eq!(scene.text(replacement), "Archive instead");
}

#[test]
fn tooltip_and_hover_card_keep_their_trigger_and_anchor() {
    let bundle = bundle(
        r#"@fret(1)
import { Tooltip, HoverCard } from "./tooltip.fret"
extern readonly help: String = "proof.help"
export component Proof() {
    col {
        Tooltip &tooltip(message: help, open: true)
        HoverCard &hover(title: "Preview report", description: "Three pages", delay: 250ms, open: true) {
            fill trigger { text &report("Report") }
            fill { text &preview("April") }
        }
    }
}
"#,
        Some(TOOLTIP),
    );
    let mut scene = Scene::mount(
        &bundle,
        "Proof",
        &[("proof.help", "Keyboard help".into())],
        &[],
    );
    let tooltip = scene.node("tooltip");
    let trigger = scene.part(tooltip, "trigger");
    let content = scene.part(tooltip, "content");
    assert_eq!(scene.text(scene.tree.children(content)[0]), "Keyboard help");
    assert_eq!(scene.tree.portal_host(content).unwrap().panel(), tooltip);
    scene.layout([640.0, 480.0]);
    let trigger_box = scene.tree.visual_bounds(trigger).unwrap();
    let overlay = scene.tree.layer_placement(content).unwrap();
    assert!(
        matches!(overlay.target, fret_core::behaviors::PlacementTarget::Anchor(anchor) if anchor == trigger)
    );
    assert_eq!(overlay.bounds.y, trigger_box.y + trigger_box.height);

    let hover = scene.node("hover");
    assert_eq!(
        scene.tree.children(scene.part(hover, "trigger")),
        &[scene.node("report")]
    );
    let hover_panel = scene.part(hover, "content");
    let children = scene.tree.children(hover_panel);
    assert_eq!(scene.text(children[0]), "Preview report");
    assert_eq!(scene.text(children[1]), "Three pages");
    assert_eq!(children[2], scene.node("preview"));
    let hover_bundle = compile_bundle(
        r#"@fret(1)
export { HoverCard } from "./tooltip.fret"
"#,
        Some(TOOLTIP),
    );
    let hover_scene = Scene::mount(&hover_bundle, "HoverCard", &[], &[]);
    let delay = hover_scene
        .mounted
        .entry_ports()
        .iter()
        .find(|port| {
            port.port_kind == EntryPortKind::Out && port.port_name_hash == blake3_64(b"open_delay")
        })
        .expect("hover-card delay output");
    assert_eq!(
        hover_scene.mounted.output(delay.port_id),
        Some(&UiValue::F64(400.0))
    );
    scene.set("proof.help", "".into());
    scene.flush();
    assert_eq!(scene.style(content).display_mode, DisplayMode::None);
    assert_eq!(scene.part(tooltip, "trigger"), trigger);
}

#[test]
fn command_palette_projects_keyed_items_shortcuts_and_query_channel() {
    let bundle = bundle(
        r#"@fret(1)
import { CommandPalette } from "./command_palette.fret"
extern query: String = "proof.query"
action selected(id: RowKey) = "proof.selected"
export component Proof() {
    CommandPalette &palette(presentation: .Embedded, open: true, query <=> query, items: [
        { id: 1u64, label: "Build project", shortcut: "Ctrl+B" },
        { id: 2u64, label: "Run tests", shortcut: "Ctrl+T" },
    ]) {
        on select(id) => emit selected(id: id)
        fill footer { text &instructions("Enter to select") }
    }
}
"#,
        Some(PALETTE),
    );
    let mut scene = Scene::mount(
        &bundle,
        "Proof",
        &[("proof.query", "build".into())],
        &["proof.selected"],
    );
    let palette = scene.node("palette");
    let results = scene.part(palette, "results");
    let options: Vec<_> = scene
        .tree
        .children(results)
        .iter()
        .copied()
        .filter(|&node| scene.mounted.part(node) == Some("option"))
        .collect();
    assert_eq!(options.len(), 2);
    for (&option, (label, shortcut)) in options
        .iter()
        .zip([("Build project", "Ctrl+B"), ("Run tests", "Ctrl+T")])
    {
        assert_eq!(scene.text(scene.part(option, "option_label")), label);
        assert_eq!(scene.text(scene.part(option, "shortcut")), shortcut);
    }
    assert_eq!(scene.text(scene.node("instructions")), "Enter to select");
    let search = scene.part(palette, "input");
    assert_eq!(scene.text(search), "build");
    let binding = scene
        .mounted
        .node_write_binding(search, "value")
        .expect("search write channel");
    assert_eq!(binding.path, scene.store.find_path("proof.query").unwrap());
    assert_eq!(binding.commit, CommitPolicy::Change);
    assert!(
        scene
            .tree
            .edit_bound_value(search, "value", change("test", CommitPolicy::Change))
    );
    assert_edit(&scene.tree, search, binding.path, "test");
    scene.set("proof.query", "test".into());
    scene.flush();
    assert_eq!(scene.text(search), "test");
    scene.assert_action(&bundle, "proof.selected");
}

#[test]
fn data_table_projects_keyed_rows_and_last_row_geometry() {
    let bundle = bundle(
        r#"@fret(1)
import { DataTable } from "./data_table.fret"
export component Proof() {
    DataTable &table(card: true, selected: 2u64, columns: [{ id: 1u64, label: "Region" }], rows: [
        { id: 1u64, cells: [{ id: 1u64, label: "North" }] },
        { id: 2u64, cells: [{ id: 1u64, label: "South" }] },
    ]) {
        fill header { text &header("Regions") }
    }
}
"#,
        Some(TABLE),
    );
    let scene = Scene::mount(&bundle, "Proof", &[], &[]);
    let table = scene.node("table");
    assert_eq!(scene.text(scene.part(table, "column")), "Region");
    assert_eq!(scene.text(scene.node("header")), "Regions");
    assert_eq!(scene.style(table).border_width, 0.0);
    let viewport = scene.part(table, "viewport");
    assert_eq!(scene.style(viewport).overflow_y, Overflow::Scroll);
    let rows: Vec<_> = scene
        .tree
        .children(viewport)
        .iter()
        .copied()
        .filter(|&node| scene.mounted.part(node) == Some("row"))
        .collect();
    assert_eq!(rows.len(), 2);
    assert_eq!(scene.text(scene.part(rows[0], "cell")), "North");
    assert_eq!(scene.text(scene.part(rows[1], "cell")), "South");
    assert_eq!(scene.style(rows[0]).background, color("#37242b"));
    assert_eq!(scene.style(rows[1]).background, color("#c28275"));
    for (row, display) in [(rows[0], DisplayMode::Auto), (rows[1], DisplayMode::None)] {
        let divider = scene.tree.children(row)[1];
        assert_eq!(scene.style(divider).display_mode, display);
    }
}

#[test]
fn data_table_reloads_between_caller_empty_and_eager_rows() {
    let build = |fill| {
        bundle(
            &format!(
                r#"@fret(1)
import {{ DataTable }} from "./data_table.fret"
export component Proof() {{
    DataTable &table(rows: [{{ id: 1u64, cells: [{{ id: 1u64, label: "North" }}] }}]) {{ {fill} }}
}}
"#
            ),
            Some(TABLE),
        )
    };
    let supplied = build(r#"fill row { text &supplied("Supplied") }"#);
    let empty = build("fill row {}");
    let eager = build("");
    let mut scene = Scene::mount(&supplied, "Proof", &[], &[]);
    let viewport = scene.part(scene.node("table"), "viewport");
    let supplied = scene.node("supplied");
    assert_eq!(scene.tree.children(viewport), &[supplied]);
    assert_eq!(scene.text(supplied), "Supplied");
    for (bundle, children) in [(&empty, 0), (&eager, 2)] {
        scene
            .mounted
            .reload(
                bundle,
                "Proof",
                &mut scene.tree,
                &mut scene.store,
                OmegaMountOptions::default(),
            )
            .unwrap();
        assert_eq!(scene.part(scene.node("table"), "viewport"), viewport);
        assert_eq!(scene.tree.children(viewport).len(), children);
        assert!(scene.tree.kind(supplied).is_none());
    }
    let row = scene.part(viewport, "row");
    assert_eq!(scene.text(scene.part(row, "cell")), "North");
}

#[test]
fn data_table_projects_each_cell_into_its_row() {
    let bundle = bundle(
        r#"@fret(1)
import { DataTable } from "./data_table.fret"
export component Proof() {
    DataTable &table(rows: [
        { id: 42u64, cells: [{ id: 1u64, label: "Default cell" }] },
        { id: 57u64, cells: [{ id: 2u64, label: "Another default" }] },
    ])
}
"#,
        Some(TABLE),
    );
    let scene = Scene::mount(&bundle, "Proof", &[], &[]);
    let viewport = scene.part(scene.node("table"), "viewport");
    let rows: Vec<_> = scene
        .tree
        .children(viewport)
        .iter()
        .copied()
        .filter(|&node| scene.mounted.part(node) == Some("row"))
        .collect();
    let [first, second]: [NodeId; 2] = rows.try_into().expect("two table rows");
    for (row, expected) in [(first, "Default cell"), (second, "Another default")] {
        assert_eq!(scene.mounted.part(row), Some("row"));
        assert_eq!(scene.text(scene.part(row, "cell")), expected);
    }
}

#[test]
fn inspector_keeps_enter_write_channel_and_keyed_editor_across_reload() {
    let build = |rows| {
        bundle(
            &format!(
                r#"@fret(1)
import {{ PropertyInspector }} from "./workbench_inspector.fret"
extern editor: String = "editor.name"
export component Proof() {{
    PropertyInspector &inspector(edited_key: 2u64, editor <=> editor, rows: [{rows}])
}}
"#
            ),
            Some(INSPECTOR),
        )
    };
    let initial = build(
        r#"{ id: 1u64, label: "Lighting", section: true }, { id: 2u64, label: "Name", mixed: true }, { id: 3u64, label: "Tint", color: #ff0000 }"#,
    );
    let reordered = build(
        r#"{ id: 2u64, label: "Name" }, { id: 3u64, label: "Tint", color: #00ff00 }, { id: 1u64, label: "Lighting", section: true }"#,
    );
    let mut scene = Scene::mount(
        &initial,
        "Proof",
        &[("editor.name", "".into())],
        &["fret.inspector.fold"],
    );
    let root = scene.node("inspector");
    let filter = scene.part(root, "filter");
    let sections = scene.part(root, "sections");
    let visible_row = |scene: &Scene, part| {
        let rows: Vec<_> = scene
            .tree
            .children(sections)
            .iter()
            .copied()
            .filter(|&node| {
                scene.mounted.part(node) == Some(part)
                    && scene.style(node).display_mode == DisplayMode::Auto
            })
            .collect();
        assert_eq!(rows.len(), 1, "expected one visible {part} row");
        rows[0]
    };
    let edited_row = |scene: &Scene| {
        scene
            .tree
            .children(sections)
            .iter()
            .copied()
            .find(|&node| {
                scene.mounted.part(node) == Some("property")
                    && scene.style(node).display_mode == DisplayMode::Auto
                    && scene.style(scene.part(node, "input")).display_mode == DisplayMode::Auto
            })
            .expect("visible edited row")
    };
    let section = visible_row(&scene, "section");
    assert_eq!(scene.text(scene.tree.children(section)[0]), "Lighting");
    scene.assert_action(&initial, "fret.inspector.fold");
    let row = edited_row(&scene);
    let editor = scene.part(row, "input");
    let hint = scene.part(row, "mixed_hint");
    assert_eq!(scene.style(hint).display_mode, DisplayMode::Auto);
    assert_eq!(scene.text(hint), "—");
    let swatch = scene
        .tree
        .children(sections)
        .iter()
        .copied()
        .filter(|&node| {
            node != row
                && scene.mounted.part(node) == Some("property")
                && scene.style(node).display_mode == DisplayMode::Auto
        })
        .map(|node| scene.part(node, "swatch"))
        .next()
        .expect("tint swatch");
    assert_eq!(scene.style(swatch).background, color("#ff0000"));
    let path = scene.store.find_path("editor.name").unwrap();
    let binding = scene
        .mounted
        .node_write_binding(editor, "value")
        .expect("editor write channel");
    assert_eq!(binding.path, path);
    assert_eq!(binding.commit, CommitPolicy::Enter);
    assert!(
        !scene
            .tree
            .edit_bound_value(editor, "value", change("Atlas", CommitPolicy::Change))
    );
    assert!(scene.tree.pending_actions().is_empty());
    assert!(
        scene
            .tree
            .edit_bound_value(editor, "value", change("Atlas", CommitPolicy::Enter))
    );
    assert_edit(&scene.tree, editor, path, "Atlas");
    scene.set("editor.name", "Atlas".into());
    scene
        .mounted
        .reload(
            &reordered,
            "Proof",
            &mut scene.tree,
            &mut scene.store,
            OmegaMountOptions {
                extern_paths: &[path],
                actions: &["fret.inspector.fold"],
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(scene.part(root, "filter"), filter);
    assert_eq!(visible_row(&scene, "section"), section);
    assert_eq!(scene.part(edited_row(&scene), "input"), editor);
    assert_eq!(scene.style(hint).display_mode, DisplayMode::None);
    assert_eq!(scene.style(swatch).background, color("#00ff00"));
    assert_eq!(
        scene.mounted.node_write_binding(editor, "value"),
        Some(binding)
    );
    assert_eq!(scene.text(editor), "Atlas");
    let material = scene
        .mounted
        .material_layouts()
        .iter()
        .find(|layout| layout.material_name_hash == blake3_64(b"editor.sv_material"))
        .expect("reflected color field material");
    assert!(material.byte_size > 0);
}

#[test]
fn dock_tabs_keep_order_selection_dirty_parts_and_fills() {
    let bundle = bundle(
        r#"@fret(1)
import { DockTabBar } from "./dock_tab_bar.fret"
export component Proof() {
    DockTabBar &dock(active: 1u64, tabs: [
        { id: 1u64, label: "Log", closable: true, dirty: true },
        { id: 2u64, label: "Scene", dirty: true },
        { id: 3u64, label: "Assets", closable: true },
    ]) {
        fill tools { text &tool("Search") }
        fill panels { text &panel("Messages") }
    }
}
"#,
        Some(DOCK),
    );
    let mut scene = Scene::mount(&bundle, "Proof", &[], &["fret-ui-studio.dock.close"]);
    let dock = scene.node("dock");
    assert_eq!(scene.text(scene.node("tool")), "Search");
    assert_eq!(scene.text(scene.node("panel")), "Messages");
    let strip = scene.part(dock, "strip");
    let &[logs, fixed, clean] = scene.tree.children(strip) else {
        panic!("expected three tabs")
    };
    for (tab, label, opacity, close_display) in [
        (logs, "Log", 1.0, DisplayMode::Auto),
        (fixed, "Scene", 1.0, DisplayMode::None),
        (clean, "Assets", 0.0, DisplayMode::Auto),
    ] {
        assert_eq!(scene.text(scene.part(tab, "label")), label);
        assert_eq!(
            scene.style(scene.part(tab, "dirty_indicator")).opacity,
            opacity
        );
        assert_eq!(
            scene.style(scene.part(tab, "close")).display_mode,
            close_display
        );
    }
    assert_eq!(scene.style(logs).background, color("#583734"));
    assert_eq!(scene.style(fixed).background, color("#2a171e"));
    let fixed_dot = scene.part(fixed, "dirty_indicator");
    scene
        .tree
        .set_pseudo_state(logs, PseudoState::HOVERED, true);
    scene
        .tree
        .set_pseudo_state(fixed, PseudoState::HOVERED, true);
    scene
        .tree
        .set_pseudo_state(logs, PseudoState::HOVERED, true);
    scene.flush();
    assert_eq!(scene.style(fixed).background, color("#67403a"));
    assert_eq!(scene.style(fixed_dot).opacity, 1.0);
    assert_eq!(
        scene.style(scene.part(logs, "dirty_indicator")).opacity,
        0.0
    );
    scene.assert_action(&bundle, "fret-ui-studio.dock.close");
    scene.assert_wrap("headless::Tabs");
}

#[test]
fn coexistence_switches_lexical_palettes_without_remounting_settings() {
    let bundle = bundle(COEXISTENCE, None);
    let mut scene = Scene::mount(
        &bundle,
        "Fixture",
        &[
            ("preview.light", false.into()),
            ("preview.settings.opened", false.into()),
            ("preview.settings.project_name", "Atlas".into()),
            ("preview.settings.sample_count", 8.0.into()),
        ],
        &[
            "preview.settings.open",
            "preview.settings.close",
            "preview.settings.save",
        ],
    );
    let window = scene.node("studio_window");
    let gallery = scene.node("gallery");
    let settings = scene.node("settings");
    let name = scene.part(scene.node("settings_name"), "input");
    let samples = scene.part(scene.node("settings_samples"), "input");
    assert_eq!(scene.style(settings).display_mode, DisplayMode::None);
    assert_eq!(scene.style(window).background, color("#131821"));
    assert_eq!(scene.style(gallery).background, color("#131821"));
    let trigger = scene.node("settings_trigger");
    assert_eq!(scene.style(trigger).background, color("#28202e"));
    scene.set("preview.light", true.into());
    scene.set("preview.settings.opened", true.into());
    scene.flush();
    assert_eq!(scene.node("gallery"), gallery);
    assert_eq!(scene.node("settings"), settings);
    assert_eq!(scene.style(window).background, color("#e2ecff"));
    assert_eq!(scene.style(gallery).background, color("#e2ecff"));
    assert_eq!(scene.style(trigger).background, color("#fff1f5"));
    assert_eq!(scene.style(settings).background, color("#fff1f5"));
    assert_eq!(scene.tree.portal_host(settings).unwrap().panel(), window);
    assert_eq!(scene.style(settings).display_mode, DisplayMode::Auto);
    assert_eq!(scene.text(name), "Atlas");
    assert_eq!(scene.text(samples), "8");
    scene.set("preview.settings.sample_count", 16.0.into());
    scene.flush();
    assert_eq!(scene.text(samples), "16");
    let path = scene
        .store
        .find_path("preview.settings.project_name")
        .unwrap();
    assert!(
        scene
            .tree
            .edit_bound_value(name, "value", change("Rift", CommitPolicy::Change))
    );
    assert_edit(&scene.tree, name, path, "Rift");
    for action in [
        "preview.settings.open",
        "preview.settings.close",
        "preview.settings.save",
    ] {
        scene.assert_action(&bundle, action);
    }
}

#[test]
fn phantom_hud_projects_host_branches_meters_skill_wheel_and_render_slot() {
    let bundle = bundle(HUD, None);
    let actions = [
        "phantom.strike",
        "phantom.relay",
        "phantom.wheel",
        "phantom.pause",
        "phantom.ultimate",
    ];
    let mut scene = Scene::mount_with_roles(
        &bundle,
        "PhantomHud",
        &[
            ("hud.hp_bar", UiValue::Length(Length::Percent(75.0))),
            ("hud.hp_label", "075".into()),
            ("hud.sentinel_bar", UiValue::Length(Length::Percent(63.0))),
            ("hud.cooldown_label", "Ready".into()),
            ("hud.skill_label", "Rift".into()),
            ("hud.hold_bar", UiValue::Length(Length::Px(38.0))),
            ("hud.dialogue", true.into()),
            ("hud.cutin", true.into()),
            ("hud.paused", true.into()),
            ("hud.wheel", true.into()),
            ("hud.line", "Hold the line.".into()),
            ("hud.gamepad", false.into()),
        ],
        &actions,
        &[("hud".into(), SeatId(1))],
    );
    let arena = scene.node("arena");
    assert_eq!(
        scene.tree.kind(arena),
        Some(&NodeKind::RenderSlot { id: 8 })
    );
    assert_eq!(scene.text(scene.node("health_label")), "075");
    assert_eq!(scene.text(scene.node("dialogue_copy")), "Hold the line.");
    scene.assert_wrap("headless::HoldButton");
    scene.assert_wrap("headless::RadialMenu");
    let wheel = scene.node("wheel");
    let names: Vec<_> = scene
        .tree
        .children(wheel)
        .iter()
        .copied()
        .filter(|&node| scene.mounted.part(node) == Some("item"))
        .map(|node| scene.text(scene.tree.children(node)[0]))
        .collect();
    assert_eq!(
        names,
        [
            "EDGE", "WARP", "ECHO", "VEIL", "PARRY", "FLARE", "LANCE", "TRACE"
        ]
    );
    let ultimate = scene.node("ultimate");
    assert_eq!(
        scene.text(scene.tree.children(scene.part(ultimate, "trigger"))[0]),
        "SEVER THE RIFT"
    );
    let pause = scene.node("pause_banner");
    let cutin = scene.node("cutin");
    assert_eq!(scene.text(scene.node("pause_copy")), "ARENA PAUSED");
    assert_eq!(scene.style(cutin).opacity, 0.0);
    assert!(scene.tree.tick_animations(0.08));
    assert!((scene.style(cutin).opacity - 0.5).abs() < 0.001);
    for action in actions {
        scene.assert_action(&bundle, action);
    }
    scene.set("hud.paused", false.into());
    scene.set("hud.wheel", false.into());
    scene.set("hud.hp_bar", UiValue::Length(Length::Percent(50.0)));
    scene.set("hud.hp_label", "050".into());
    scene.set("hud.gamepad", true.into());
    scene.flush();
    assert_eq!(scene.node("arena"), arena);
    assert_eq!(scene.style(pause).display_mode, DisplayMode::None);
    assert_eq!(scene.style(wheel).display_mode, DisplayMode::None);
    assert_eq!(
        scene.style(scene.node("health_meter")).w,
        Some(AxisSizing::Percent(50.0))
    );
    assert_eq!(scene.text(scene.node("health_label")), "050");
    assert_eq!(
        scene.text(scene.node("charge_prompt")),
        "HOLD  A  /  ULTIMATE"
    );
}
