use std::{collections::HashSet, num::NonZeroU32, sync::Arc};

use fret_core::{
    EditMode, EditPhase, InputEvent, KeyCode, KeyStroke, NavDirection, NodeId, NodeKind,
    PseudoState, UiAction, UiTree, UiValue,
    behaviors::RowKey,
    input::{DropZone, Modifiers, PointerButton, PointerId, PointerPhase, ShortcutPlatform},
    layout::{Length, ViewportMetrics},
    paint::PaintCache,
    semantics::{SemanticsFlags, SemanticsRole},
    text::{TextLayoutCache, TextOverflow, TextStyle},
};
use fret_data::{
    ColorScheme, DataStore, SurfaceEnvironment,
    asset::{AssetBytes, AssetUri, LoadOutcome, MemoryAssetProvider, PackageRoots, load_blueprint},
    frame::{SurfaceFrame, SurfaceFrameInput},
    patch::{EnvironmentScope, MountOptions, MountedBlueprint},
};
use fret_render::{Color, DrawCmd, DrawList, IconStyle, StrokeLineCap, StrokeLineJoin};
use fret_widgets::{
    UiSurfaceRuntime, WIDGET_TAGS, Widgets,
    primitives::{TreeDrop, TreeModel, TreeRow},
};

const METRICS: [f32; 2] = [240.0, 148.0];
const ROW_HEIGHT: f32 = 22.0;

struct Studio {
    tree: UiTree,
    store: DataStore,
    widgets: Widgets,
    mount: MountedBlueprint,
    text: TextLayoutCache,
    paint: PaintCache,
    draw: DrawList,
}

impl Studio {
    fn mount(rows: impl IntoIterator<Item = UiValue>, options: &str) -> Self {
        let mut roots = PackageRoots::new();
        roots.insert("@fret-ui/studio").unwrap();
        roots.insert("@fret-ui/icons").unwrap();
        let mut assets = MemoryAssetProvider::new(roots);
        for (uri, bytes) in [
            (
                "@fret-ui/icons/index.fret",
                include_bytes!("../../../registries/fret-ui-icons/index.fret").as_slice(),
            ),
            (
                "@fret-ui/studio/components/tree_outliner.fret",
                include_bytes!("../../../registries/fret-ui-studio/components/tree_outliner.fret")
                    .as_slice(),
            ),
            (
                "@fret-ui/studio/components/inspector_section.fret",
                include_bytes!(
                    "../../../registries/fret-ui-studio/components/inspector_section.fret"
                )
                .as_slice(),
            ),
            (
                "@fret-ui/studio/components/split_panel.fret",
                include_bytes!("../../../registries/fret-ui-studio/components/split_panel.fret")
                    .as_slice(),
            ),
            (
                "@fret-ui/studio/themes/dark.fret",
                include_bytes!("../../../registries/fret-ui-studio/themes/dark.fret").as_slice(),
            ),
            (
                "@fret-ui/studio/themes/light.fret",
                include_bytes!("../../../registries/fret-ui-studio/themes/light.fret").as_slice(),
            ),
            (
                "@fret-ui/studio/themes/high-contrast.fret",
                include_bytes!("../../../registries/fret-ui-studio/themes/high-contrast.fret")
                    .as_slice(),
            ),
        ] {
            assets.insert(uri, AssetBytes::Static(bytes)).unwrap();
        }
        let source = format!(
            r#"
            theme dark color-scheme=dark {{ import "@fret-ui/studio/themes/dark.fret"; }}
            theme light color-scheme=light {{ import "@fret-ui/studio/themes/light.fret"; }}
            theme high-contrast high-contrast=#true {{ import "@fret-ui/studio/themes/high-contrast.fret"; }}
            import "@fret-ui/studio/components/tree_outliner.fret"
            import "@fret-ui/studio/components/split_panel.fret"
            template Fixture {{
                box id=host width="100%" height=148 flex-direction=column {{
                    use "SplitPanel" {{
                        slot first {{
                            use "TreeOutliner" rows="{{rows}}" view_height="100%" {options}
                        }}
                    }}
                }}
            }}
            "#,
        );
        assets
            .insert(
                "fixture.fret",
                AssetBytes::Shared(Arc::from(source.into_bytes())),
            )
            .unwrap();
        let LoadOutcome::Ready(blueprint) =
            load_blueprint(&mut assets, &AssetUri::new("fixture.fret").unwrap()).unwrap()
        else {
            panic!("Studio fixture assets must be ready");
        };
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let source = store.path("rows");
        assert!(store.set(source, UiValue::List(rows.into_iter().collect())));
        let mount = blueprint
            .compile(WIDGET_TAGS)
            .unwrap()
            .mount(
                &mut tree,
                &mut store,
                "Fixture",
                MountOptions {
                    track_changes: true,
                    environment: EnvironmentScope::Initial(studio_environment(
                        ColorScheme::Dark,
                        false,
                    )),
                    ..Default::default()
                },
            )
            .unwrap();
        let mut ui = Self {
            tree,
            store,
            widgets: Widgets::default(),
            mount,
            text: TextLayoutCache::new(),
            paint: PaintCache::new(),
            draw: DrawList::new(),
        };
        ui.step();
        ui
    }

    fn step(&mut self) {
        let root = self.mount.root();
        UiSurfaceRuntime {
            frame: SurfaceFrame {
                tree: &mut self.tree,
                store: &mut self.store,
                text: &mut self.text,
                paint_cache: &mut self.paint,
                draw_list: &mut self.draw,
            },
            widgets: &mut self.widgets,
        }
        .step(
            SurfaceFrameInput::new(root, ViewportMetrics::new(METRICS), 1.0, 0.0),
            [&mut self.mount],
        )
        .unwrap();
    }

    fn node(&self, key: &str) -> NodeId {
        self.tree.find_by_key(self.mount.root(), key).unwrap()
    }

    fn row(&self, key: &str) -> NodeId {
        self.widgets
            .tree_row(self.node("outline"), key)
            .unwrap_or_else(|| panic!("{key} must be resident"))
    }

    fn key(&mut self, key: KeyCode, modifiers: Modifiers) {
        assert!(
            self.widgets
                .dispatch(
                    &mut self.tree,
                    self.mount.root(),
                    InputEvent::KeyDown {
                        stroke: KeyStroke::logical(key, modifiers),
                        repeat: false,
                    },
                    Default::default(),
                )
                .consumed
        );
    }
}

fn studio_environment(scheme: ColorScheme, high_contrast: bool) -> SurfaceEnvironment {
    SurfaceEnvironment {
        color_scheme: Some(scheme),
        high_contrast,
        ..SurfaceEnvironment::new(ViewportMetrics::new(METRICS), 1.0, 1.0)
    }
}

fn row(id: &str, parent: Option<&str>, expanded: bool) -> UiValue {
    UiValue::Object(Arc::new(
        [
            ("id".into(), id.into()),
            ("label".into(), id.into()),
            ("parent".into(), parent.map_or(UiValue::Null, Into::into)),
            ("expanded".into(), expanded.into()),
        ]
        .into(),
    ))
}

#[test]
fn deselected_outliner_row_paints_its_keyboard_focus_ring() {
    let mut ui = Studio::mount([row("first", None, false), row("second", None, false)], "");
    let root = ui.mount.root();
    let first = ui.row("first");
    let second = ui.row("second");
    ui.tree.set_shortcut_platform(ShortcutPlatform::Control);
    assert!(ui.tree.set_focus_in(root, first));
    ui.key(KeyCode::Space, Modifiers::default());
    assert!(ui.tree.pseudo_state(first).contains(PseudoState::SELECTED));
    let outline = ui.node("outline");
    let ring_part = ui.widgets.part(outline, "focus-ring").unwrap();
    let expected = ui.tree.style(ring_part).unwrap().decoration.unwrap();
    assert_eq!(
        ui.tree.style(first).unwrap().decoration.as_ref(),
        Some(&expected)
    );

    ui.key(
        KeyCode::Space,
        Modifiers {
            ctrl: true,
            ..Default::default()
        },
    );
    ui.step();
    assert_eq!(ui.tree.focused(), Some(first));
    let state = ui.tree.pseudo_state(first);
    assert!(state.contains(PseudoState::FOCUS_VISIBLE));
    assert!(!state.contains(PseudoState::SELECTED));
    assert_eq!(
        ui.tree.style(first).unwrap().decoration.as_ref(),
        Some(&expected)
    );
    assert!(expected.ring_width > 0.0 && expected.ring_color.a > 0.0);
    let bounds = ui.tree.bounds(first).unwrap();
    assert!(ui.draw.commands().iter().any(|command| matches!(command,
        DrawCmd::SdfQuad { bounds: quad, paint: Some(paint), .. }
            if *quad == bounds && ui.draw.quad_paint(*paint)
                .and_then(|paint| ui.draw.decoration(paint.decoration?)) == Some(expected.as_view())
    )));

    ui.key(KeyCode::Arrow(NavDirection::Down), Modifiers::default());
    assert_eq!(ui.tree.focused(), Some(second));
    assert!(ui.tree.style(first).unwrap().decoration.is_none());
    assert_eq!(ui.tree.style(second).unwrap().decoration, Some(expected));
}

#[test]
fn official_outliner_virtual_rows_switch_between_hover_and_selected_hover() {
    let mut ui = Studio::mount([row("first", None, false), row("second", None, false)], "");
    let root = ui.mount.root();
    let outline = ui.node("outline");
    let first = ui.row("first");
    let second = ui.row("second");
    let style = |name| {
        ui.tree
            .style(ui.widgets.part(outline, name).unwrap())
            .unwrap()
    };
    let rest = style("row");
    let hovered = style("hover-row");
    let selected = style("selected-row");
    let selected_hovered = style("selected-hover-row");
    assert_ne!(rest.background, hovered.background);
    assert_ne!(selected.background, selected_hovered.background);
    assert_eq!(selected.border_color, selected_hovered.border_color);
    assert!(selected.border_color.a > 0.0);

    let center = |row| {
        let rect = ui.tree.visual_bounds(row).unwrap();
        [rect.x + rect.width * 0.75, rect.y + rect.height * 0.5]
    };
    let first_point = center(first);
    let second_point = center(second);
    let pointer = PointerId::Mouse;
    let dispatch = |ui: &mut Studio, event| {
        ui.widgets
            .dispatch(&mut ui.tree, root, event, Default::default())
    };
    assert_eq!(ui.tree.style(first).unwrap().background, rest.background);
    dispatch(
        &mut ui,
        PointerPhase::Move([8.0, 0.0]).at(pointer, first_point),
    );
    assert_eq!(ui.tree.style(first).unwrap().background, hovered.background);
    for phase in [
        PointerPhase::Down(PointerButton::Primary),
        PointerPhase::Up(PointerButton::Primary),
    ] {
        dispatch(&mut ui, phase.at(pointer, first_point));
    }
    assert!(
        ui.tree
            .pseudo_state(first)
            .contains(PseudoState::SELECTED | PseudoState::HOVERED)
    );
    let style = ui.tree.style(first).unwrap();
    assert_eq!(style.background, selected_hovered.background);
    assert_eq!(style.border_color, selected.border_color);

    dispatch(
        &mut ui,
        PointerPhase::Move([0.0, ROW_HEIGHT]).at(pointer, second_point),
    );
    assert_eq!(
        ui.tree.style(first).unwrap().background,
        selected.background
    );
    assert_eq!(
        ui.tree.style(second).unwrap().background,
        hovered.background
    );
    dispatch(&mut ui, InputEvent::PointerLeave { id: pointer });
    assert_eq!(ui.tree.style(second).unwrap().background, rest.background);
}

#[test]
fn new_and_recycled_outliner_labels_use_the_authored_text_style() {
    let mut ui = Studio::mount((0..40).map(|i| row(&format!("row-{i}"), None, false)), "");
    let outline = ui.node("outline");
    let prototype = ui.widgets.part(outline, "label").unwrap();
    let expected = ui.tree.text_style(prototype).unwrap().clone();
    assert!(!expected.wrap);
    assert_eq!(expected.text_overflow, TextOverflow::Ellipsis);
    assert_eq!(expected.max_lines, NonZeroU32::new(1));

    let label_for = |ui: &Studio, key: &str| {
        ui.widgets
            .tree_row_parts(ui.row(key))
            .unwrap()
            .label
            .unwrap()
    };
    let initial_labels: HashSet<_> = (0..5)
        .map(|i| label_for(&ui, &format!("row-{i}")))
        .collect();
    for &label in &initial_labels {
        assert_eq!(ui.tree.text_style(label), Some(&expected));
        ui.tree
            .node_mut(label)
            .unwrap()
            .set_text_style(Some(TextStyle::default()))
            .unwrap();
    }

    let viewport = ui.node("rows");
    assert!(ui.tree.set_scroll_offset(viewport, [0.0, 1000.0]));
    ui.step();
    let labels: HashSet<_> = (35..40)
        .map(|i| label_for(&ui, &format!("row-{i}")))
        .collect();
    assert!(!initial_labels.is_disjoint(&labels));
    for label in labels {
        assert_eq!(ui.tree.text_style(label), Some(&expected));
    }
}

#[test]
fn pooled_outliner_labels_follow_the_surface_palette_from_cold_mount() {
    let mut ui = Studio::mount([row("Scene objects", None, false)], "");
    let root = ui.mount.root();
    let label = ui
        .widgets
        .tree_row_parts(ui.row("Scene objects"))
        .unwrap()
        .label
        .unwrap();
    let prototype = ui.widgets.part(ui.node("outline"), "label").unwrap();
    let prototype_root = ui.node("row-styles");
    let path = ui
        .store
        .find_path(&ui.mount.namespace().qualify("$text.primary"))
        .unwrap();
    let check = |ui: &Studio, [r, g, b]: [u8; 3]| {
        let expected = Color::from_srgb8(r, g, b, 255);
        assert_eq!(
            ui.store.get(path).and_then(UiValue::as_color),
            Some(expected)
        );
        assert_eq!(ui.tree.style(label).unwrap().text_color, expected);
        assert_eq!(ui.tree.style(prototype).unwrap().text_color, expected);
        assert!(!ui.tree.eligibility(prototype_root).is_painted());
        assert!(!ui.tree.eligibility(prototype_root).is_pointer_hittable());
        assert!(
            ui.tree
                .semantic_flags(prototype)
                .contains(SemanticsFlags::HIDDEN)
        );
    };
    check(&ui, [0xf2, 0xf3, 0xf4]);
    ui.store
        .set_surface_environment(&ui.tree, root, studio_environment(ColorScheme::Dark, true));
    ui.step();
    check(&ui, [255; 3]);
    ui.store.set_surface_environment(
        &ui.tree,
        root,
        studio_environment(ColorScheme::Light, false),
    );
    ui.step();
    check(&ui, [0x1c, 0x1d, 0x20]);
}

#[test]
fn batch_remove_covers_selected_descendants_and_repairs_surviving_indices() {
    const CHILDREN: usize = 6_000;
    let child_key = |i| RowKey::new(format!("part-{i}"));
    let children = (0..CHILDREN).map(|i| TreeRow {
        parent: Some("wide".into()),
        ..TreeRow::new(child_key(i), "Part")
    });
    let roots_and_hidden = [
        TreeRow {
            expanded: true,
            ..TreeRow::new("wide", "Wide")
        },
        TreeRow::new("closed", "Closed"),
        TreeRow {
            parent: Some("closed".into()),
            expanded: true,
            ..TreeRow::new("branch", "Branch")
        },
        TreeRow {
            parent: Some("branch".into()),
            ..TreeRow::new("hidden", "Hidden")
        },
        TreeRow::new("tail", "Tail"),
    ];
    let mut model = TreeModel::new(roots_and_hidden.into_iter().chain(children)).unwrap();
    let selected: Vec<_> = (1..CHILDREN - 1)
        .rev()
        .map(child_key)
        .chain([
            "hidden".into(),
            "closed".into(),
            "part-1".into(),
            "missing".into(),
        ])
        .collect();
    let removed = model.remove_many(&selected);
    assert_eq!(removed.len(), CHILDREN + 1);
    assert_eq!(
        &removed[..CHILDREN - 2],
        (1..CHILDREN - 1).map(child_key).collect::<Vec<_>>()
    );
    assert_eq!(&removed[CHILDREN - 2..], ["closed", "branch", "hidden"]);
    assert!(removed.iter().all(|key| model.row(key).is_none()));
    assert_eq!(model.children(None).unwrap(), ["wide", "tail"]);
    assert_eq!(
        model.children(Some("wide")).unwrap(),
        ["part-0", "part-5999"]
    );
    assert_eq!(model.visible(), ["wide", "part-0", "part-5999", "tail"]);
    for (index, key) in model.visible().iter().enumerate() {
        assert_eq!(model.visible_index(key), Some(index));
    }
    assert!(model.remove_many(["missing", "closed"]).is_empty());
    assert!(model.remove_subtree("tail"));
    assert!(model.remove_subtree("part-5999"));
    assert_eq!(model.visible(), ["wide", "part-0"]);
}

#[test]
fn official_outliner_keeps_10k_visible_entities_and_selection_in_the_model() {
    let rows = [
        row("scene", None, true),
        row("group", Some("scene"), true),
        row("parts", Some("group"), true),
    ]
    .into_iter()
    .chain((0..9_997).map(|i| row(&format!("part-{i}"), Some("parts"), false)));
    let options = r#"bind:selection="{selection}" on_select="studio.select" on-context-menu="studio.context""#;
    let fixed_nodes = Studio::mount([], options).tree.len();
    // Six visible rows (124px / 22px), two overscan on either side and one focus pin. Each row owns
    // just its row, disclosure, glyph and label nodes.
    let node_limit = fixed_nodes + 4 * (6 + 4 + 1);
    let mut ui = Studio::mount(rows, options);
    let outline = ui.node("outline");
    let viewport = ui.node("rows");
    assert_eq!(ui.mount.part(viewport), Some("viewport"));
    assert_eq!(
        ui.tree.bounds(viewport).unwrap().height,
        124.0,
        "host {:?}, outliner {:?}, outliner height {:?}, viewport height {:?}",
        ui.tree.bounds(ui.node("host")),
        ui.tree.bounds(ui.node("outliner")),
        ui.tree.style(ui.node("outliner")).unwrap().height,
        ui.tree.style(viewport).unwrap().height,
    );
    assert_eq!(
        ui.widgets.tree_model(outline).unwrap().visible().len(),
        10_000
    );
    assert!(ui.tree.len() <= node_limit);

    let old_parent = ui.row("parts");
    let old_parent_semantics = ui.tree.semantics_id(old_parent);
    let scene = ui.row("scene");
    assert!(ui.tree.set_focus_in(ui.mount.root(), scene));
    ui.key(KeyCode::Space, Modifiers::default());
    let shift = Modifiers {
        shift: true,
        ..Default::default()
    };
    ui.key(KeyCode::PageDown, shift);
    assert_eq!(ui.tree.key(ui.tree.focused().unwrap()), Some("part-3"));
    ui.key(KeyCode::End, shift);
    let path = ui.store.find_path("selection").unwrap();
    let actions = ui.store.drain_actions(&mut ui.tree);
    let selected = actions
        .iter()
        .rev()
        .find_map(|action| match action {
            UiAction::SetPath {
                path: target,
                mode: EditMode::Absolute(UiValue::List(keys)),
                phase: EditPhase::Commit,
                ..
            } if *target == path => Some(Arc::clone(keys)),
            _ => None,
        })
        .expect("selection updates the bound path");
    assert_eq!(selected.len(), 10_000);
    assert!(ui.store.set(path, UiValue::List(selected)));
    assert!(actions.iter().any(|action| matches!(action, UiAction::Trigger {
        action, payload: Some(UiValue::List(keys)), ..
    } if ui.store.action_interner().resolve(*action) == Some("studio.select") && keys.len() == 10_000)));
    ui.step();

    let last = ui.row("part-9996");
    assert_eq!(ui.tree.focused(), Some(last));
    assert_eq!(
        ui.tree.scroll_offset(viewport)[1],
        10_000.0 * ROW_HEIGHT - 124.0
    );
    assert_eq!(ui.widgets.tree_selection(outline).unwrap().len(), 10_000);
    assert!(ui.widgets.tree_row(outline, "parts").is_none());
    assert!(
        ui.tree
            .node_for_semantics_id(old_parent_semantics)
            .is_none()
    );
    let item = ui.tree.semantic_node(last).unwrap();
    assert_eq!(item.role, SemanticsRole::TreeItem);
    assert_eq!(item.level, Some(3));
    assert_eq!(item.position_in_set, Some(9_997));
    assert_eq!(item.size_of_set, Some(9_997));
    assert!(item.flags.contains(SemanticsFlags::SELECTED));
    assert!(
        ui.tree
            .pseudo_state(last)
            .contains(PseudoState::FOCUS_VISIBLE)
    );
    assert_eq!(
        ui.tree.style(last).unwrap().background,
        Color::from_srgb8(0x22, 0x2c, 0x38, 0xff),
    );
    assert!(ui.tree.len() <= node_limit);
    ui.key(KeyCode::Function(10), shift);
    let actions = ui.store.drain_actions(&mut ui.tree);
    assert!(
        actions
            .iter()
            .any(|action| matches!(action, UiAction::Trigger {
        action, command_context: Some(context), point: Some(_), ..
    } if ui.store.action_interner().resolve(*action) == Some("studio.context")
        && context.entity().and_then(UiValue::as_str) == Some("part-9996")))
    );
}

#[test]
fn official_outliner_expands_a_fourth_level_branch_and_uses_the_expanded_binding() {
    let mut ui = Studio::mount(
        [
            row("root", None, false),
            row("section", Some("root"), false),
            row("group", Some("section"), false),
            row("branch", Some("group"), false),
            row("leaf", Some("branch"), false),
        ],
        r#"bind:expanded="{expanded}" on_expand="studio.expand""#,
    );
    let path = ui.store.find_path("expanded").unwrap();
    assert!(ui.store.set(
        path,
        UiValue::List(["root".into(), "section".into(), "group".into()].into())
    ));
    ui.step();
    let branch = ui.row("branch");
    let outline = ui.node("outline");
    let fold = ui.widgets.tree_row_parts(branch).unwrap().fold.unwrap();
    let glyph = ui.tree.children(fold)[0];
    let closed_affine = ui.tree.local_affine(glyph);
    let Some(NodeKind::Icon(chevron)) = ui.tree.kind(glyph) else {
        panic!("expected the official chevron on the recycled row");
    };
    let [stroke] = chevron.paths() else {
        panic!("expected a single chevron stroke");
    };
    let token = ui.mount.namespace().qualify("$icons::icon.chevron-right");
    let expected = ui
        .store
        .find_path(&token)
        .and_then(|path| ui.store.get(path))
        .and_then(UiValue::as_str)
        .expect("the official icon token is available");
    assert_eq!(stroke.data, expected);
    assert_eq!(ui.tree.style(glyph).unwrap().width, Length::Px(14.0));
    assert_eq!(
        stroke.style,
        IconStyle::Stroke {
            width: 1.5 * 24.0 / 14.0,
        }
    );
    assert_eq!(stroke.line_cap, StrokeLineCap::Round);
    assert_eq!(stroke.line_join, StrokeLineJoin::Round);
    assert_eq!(ui.tree.semantic_node(branch).unwrap().level, Some(3));
    assert!(
        ui.tree
            .semantic_node(branch)
            .unwrap()
            .flags
            .contains(SemanticsFlags::COLLAPSED)
    );
    assert!(ui.widgets.tree_row(outline, "leaf").is_none());

    assert!(ui.tree.set_focus_in(ui.mount.root(), branch));
    ui.key(
        KeyCode::Arrow(fret_core::NavDirection::Right),
        Modifiers::default(),
    );
    let actions = ui.store.drain_actions(&mut ui.tree);
    let expanded = actions
        .iter()
        .find_map(|action| match action {
            UiAction::SetPath {
                path: target,
                mode: EditMode::Absolute(UiValue::List(keys)),
                phase: EditPhase::Commit,
                ..
            } if *target == path && keys.iter().any(|value| value.as_str() == Some("branch")) => {
                Some(Arc::clone(keys))
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("branch expansion must publish its keys: {actions:?}"));
    assert!(ui.store.set(path, UiValue::List(expanded)));
    ui.step();
    let leaf = ui.row("leaf");
    let leaf_semantics = ui.tree.semantic_node(leaf).unwrap();
    assert_eq!(leaf_semantics.level, Some(4));
    assert_eq!(leaf_semantics.position_in_set, Some(1));
    assert!(
        ui.tree
            .semantic_node(branch)
            .unwrap()
            .flags
            .contains(SemanticsFlags::EXPANDED)
    );
    assert_ne!(ui.tree.local_affine(glyph), closed_affine);
    let branch_label = ui.widgets.tree_row_parts(branch).unwrap().label.unwrap();
    let leaf_label = ui.widgets.tree_row_parts(leaf).unwrap().label.unwrap();
    assert_eq!(
        ui.tree.bounds(leaf_label).unwrap().x - ui.tree.bounds(branch_label).unwrap().x,
        16.0
    );
    assert!(
        actions
            .iter()
            .any(|action| matches!(action, UiAction::Trigger {
        action, ..
    } if ui.store.action_interner().resolve(*action) == Some("studio.expand")))
    );
}

#[test]
fn official_outliner_routes_rename_delete_and_drop_by_entity() {
    let mut ui = Studio::mount(
        [
            row("first", None, false),
            row("middle", None, false),
            row("last", None, false),
        ],
        r#"drag_kind=41 on_rename="studio.rename" on_delete="studio.delete" on_drop="studio.reorder""#,
    );
    let root = ui.mount.root();
    let outline = ui.node("outline");
    let first = ui.row("first");
    let last = ui.row("last");
    assert!(ui.widgets.set_tree_selection_value(
        &mut ui.tree,
        outline,
        &UiValue::List(["first".into()].into())
    ));
    assert!(ui.tree.set_focus_in(root, first));
    ui.key(KeyCode::Function(2), Modifiers::default());
    ui.key(KeyCode::Delete, Modifiers::default());

    let point = |node, fraction| {
        let bounds = ui.tree.visual_bounds(node).unwrap();
        [
            bounds.x + 0.75 * bounds.width,
            bounds.y + fraction * bounds.height,
        ]
    };
    let from = point(first, 0.5);
    let to = point(last, 0.75);
    for (phase, point) in [
        (PointerPhase::Down(PointerButton::Primary), from),
        (PointerPhase::Move([to[0] - from[0], to[1] - from[1]]), to),
        (PointerPhase::Up(PointerButton::Primary), to),
    ] {
        let _ = ui.widgets.dispatch(
            &mut ui.tree,
            root,
            phase.at(PointerId::Mouse, point),
            Default::default(),
        );
    }
    let actions = ui.store.drain_actions(&mut ui.tree);
    let payload = |name| {
        actions
            .iter()
            .find_map(|action| match action {
                UiAction::Trigger {
                    source,
                    action,
                    payload,
                    ..
                } if *source == outline
                    && ui.store.action_interner().resolve(*action) == Some(name) =>
                {
                    payload.as_ref()
                }
                _ => None,
            })
            .expect("outliner action")
    };
    assert_eq!(payload("studio.rename").as_str(), Some("first"));
    assert_eq!(
        payload("studio.delete").as_list().unwrap(),
        &[UiValue::from("first")]
    );
    let drop = TreeDrop::from_value(payload("studio.reorder")).unwrap();
    assert_eq!(drop.sources[0].as_str(), "first");
    assert_eq!(drop.target.as_str(), "last");
    assert_eq!(drop.zone, DropZone::After);
}
