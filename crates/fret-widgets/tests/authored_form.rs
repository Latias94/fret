use fret_core::{
    ActiveInputDevice, EditMode, EditPhase, InputEvent, InputResponse, KeyCode, KeyStroke,
    Modifiers, NavDirection, NodeId, PathId, PointerButton, PointerId, SeatId, UiAction, UiTree,
    UiValue,
};
use fret_core::{
    input::PointerPhase,
    layout::{LayoutPass, ViewportMetrics},
    paint::PaintCache,
    semantics::{
        SemanticActionRequest, SemanticsActions as A, SemanticsFlags as F, SemanticsNode,
        SemanticsRole as R,
    },
    text::TextLayoutCache,
};
use fret_data::{
    DataStore,
    frame::{SurfaceFrame, SurfaceFrameInput},
    parse_blueprint,
    patch::{MountOptions, MountedBlueprint, patch_blueprint},
};
use fret_render::{DrawList, Rect};
use fret_widgets::{EditHistory, TransactionCoalescer, UiSurfaceRuntime, WIDGET_TAGS, Widgets};

const FORM: &str = r##"
style ".field" { flex-direction column; gap 3; }
style ".input-group" { align-items center; gap 4; }
style ".fields" { width 200; flex-direction column; gap 8; }
style ".page" { gap 20; }

template Field {
    box id=field class=field {
        slot caption id=field-caption
        slot default id=field-control
    }
}

template InputGroup {
    box id=input-group class=input-group {
        slot default id=group-control
    }
}

template Fields {
    param amount
    param level
    param preset
    param enabled
    param title

    use Field id=amount-field {
        slot caption { text "Amount" id=amount-label height=16; }
        drag_number id=amount bind:value="{amount}" min=0 max=100 step=2 focusable=#false flex-direction=column {
            use InputGroup id=amount-group {
                button "−" id=amount-down part=decrease width=26 height=24
                box id=amount-handle part=handle width=10 height=24
                text id=amount-input part=input labelled-by="#amount-label" width=72 height=24
                button "+" id=amount-up part=increase width=26 height=24
            }
            text "" id=amount-feedback part=feedback height=16
        }
    }

    use Field id=level-field {
        slot caption { text "Level" id=level-label height=16; }
        slider id=level labelled-by="#level-label" bind:value="{level}" min=0 max=100 step=5 width=120 height=24 {
            box id=level-track part=track width=120 height=24 {
                box id=level-fill part=fill height=4 pointer-filter=ignore-tree
                box id=level-thumb part=thumb width=16 height=20
            }
        }
    }

    use Field id=preset-field {
        slot caption { text "Preset" id=preset-label height=16; }
        dropdown id=preset bind:value="{preset}" width=152 height=24 focusable=#false {
            text id=preset-trigger part=trigger labelled-by="#preset-label" width=152 height=24
            box id=preset-popup part=popup width=132 height=48 flex-direction=column {
                box id=balanced part=option value="balanced" aria-label="Balanced" width=132 height=24
                box id=quality part=option value="quality" aria-label="Quality" width=132 height=24
            }
        }
    }

    use Field id=enabled-field {
        slot caption { text "Enabled" id=enabled-label height=16; }
        toggle id=enabled role=switch labelled-by="#enabled-label" bind:checked="{enabled}" width=48 height=24
    }

    use Field id=title-field {
        slot caption { text "Name" id=title-label height=16; }
        text_input id=title labelled-by="#title-label" bind:value="{title}" commit=enter width=180 height=24
    }
}

template Settings {
    box id=settings flex-direction=column padding=8 gap=12 width="100%" height="100%" {
        tabs id=tabs bind:value="{page}" flex-direction=column gap=8 {
            box id=strip part=strip gap=8 {
                text "General" id=general part=tab width=96 height=28
                text "Advanced" id=advanced part=tab width=96 height=28
            }
            box id=panels flex-direction=column {
                box id=general part=panel class=page {
                    box id=video class=fields {
                        use Fields id=fields amount="{video.amount}" level="{video.level}" preset="{video.preset}" enabled="{video.enabled}" title="{video.title}"
                    }
                    box id=audio class=fields {
                        use Fields id=fields amount="{audio.amount}" level="{audio.level}" preset="{audio.preset}" enabled="{audio.enabled}" title="{audio.title}"
                    }
                }
                box id=advanced part=panel class=page {
                    box id=network class=fields {
                        use Fields id=fields amount="{network.amount}" level="{network.level}" preset="{network.preset}" enabled="{network.enabled}" title="{network.title}"
                    }
                    box id=storage class=fields {
                        use Fields id=fields amount="{storage.amount}" level="{storage.level}" preset="{storage.preset}" enabled="{storage.enabled}" title="{storage.title}"
                    }
                }
            }
        }
        modal id=confirm bind:open="{confirm_open}" width=96 height=28 {
            button "Review" id=review part=trigger width=96 height=28
            box id=dialog part=popup role=dialog aria-label="Review settings" width=200 height=80 padding=8 {
                button "Close" id=close part=close autofocus=#true width=72 height=24
            }
        }
    }
}
"##;

const GROUPS: [&str; 4] = ["video", "audio", "network", "storage"];

fn seed(group: &str, index: usize) -> [(String, UiValue); 5] {
    [
        (format!("{group}.amount"), UiValue::I64(10 + index as i64)),
        (
            format!("{group}.level"),
            UiValue::F64(20.0 + index as f64 * 10.0),
        ),
        (format!("{group}.preset"), "balanced".into()),
        (format!("{group}.enabled"), UiValue::Bool(false)),
        (format!("{group}.title"), group.into()),
    ]
}

struct StoreEdit {
    path: PathId,
    before: UiValue,
    after: UiValue,
}

struct Form {
    tree: UiTree,
    store: DataStore,
    mount: MountedBlueprint,
    widgets: Widgets,
    text: TextLayoutCache,
    paint_cache: PaintCache,
    draw_list: DrawList,
    edit: TransactionCoalescer<PathId, UiValue>,
    history: EditHistory<StoreEdit>,
}

impl Form {
    fn new() -> Self {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        for (index, group) in GROUPS.into_iter().enumerate() {
            for (name, value) in seed(group, index) {
                let path = store.path(&name);
                assert!(store.set(path, value));
            }
        }
        let page = store.path("page");
        let open = store.path("confirm_open");
        assert!(store.set(page, "general".into()));
        assert!(store.set(open, UiValue::Bool(false)));
        let mount = parse_blueprint(FORM)
            .unwrap()
            .compile(WIDGET_TAGS)
            .unwrap()
            .mount(
                &mut tree,
                &mut store,
                "Settings",
                MountOptions {
                    track_changes: true,
                    ..Default::default()
                },
            )
            .unwrap();
        let mut form = Self {
            tree,
            store,
            mount,
            widgets: Widgets::default(),
            text: TextLayoutCache::new(),
            paint_cache: PaintCache::new(),
            draw_list: DrawList::new(),
            edit: TransactionCoalescer::default(),
            history: EditHistory::default(),
        };
        form.flush();
        form
    }

    fn flush(&mut self) {
        let input = SurfaceFrameInput::new(
            self.mount.root(),
            ViewportMetrics::new([520.0, 416.0]),
            1.0,
            0.0,
        );
        let mut runtime = UiSurfaceRuntime {
            frame: SurfaceFrame {
                tree: &mut self.tree,
                store: &mut self.store,
                text: &mut self.text,
                paint_cache: &mut self.paint_cache,
                draw_list: &mut self.draw_list,
            },
            widgets: &mut self.widgets,
        };
        runtime.flush([&mut self.mount]).unwrap();
        runtime.finish(input, |input, tree, text| {
            input.layout(tree, text);
            None
        });
    }

    fn node(&self, scope: &str, id: &str) -> NodeId {
        let scope_root = self
            .tree
            .find_by_key(self.mount.root(), scope)
            .unwrap_or_else(|| panic!("missing scope {scope}"));
        self.tree
            .find_by_key(scope_root, id)
            .unwrap_or_else(|| panic!("missing {scope}/{id}"))
    }

    fn semantics(&self, scope: &str, id: &str) -> SemanticsNode {
        self.tree.semantic_node(self.node(scope, id)).unwrap()
    }

    fn bounds(&self, scope: &str, id: &str) -> Rect {
        let rect = self.tree.visual_bounds(self.node(scope, id)).unwrap();
        assert!(
            rect.width > 0.0 && rect.height > 0.0,
            "empty bounds for {scope}/{id}"
        );
        rect
    }

    fn value(&self, name: &str) -> &UiValue {
        self.store.get(self.store.find_path(name).unwrap()).unwrap()
    }

    fn set(&mut self, name: &str, value: UiValue) {
        let path = self.store.find_path(name).unwrap();
        assert!(self.store.set(path, value), "host write {name}");
    }

    fn apply_actions(&mut self) {
        for action in self.store.drain_actions(&mut self.tree) {
            let UiAction::SetPath {
                path, mode, phase, ..
            } = action
            else {
                panic!("unexpected form action: {action:?}");
            };
            match phase {
                EditPhase::Begin => {
                    assert!(self.edit.begin(path, self.store.get(path).unwrap().clone()));
                }
                EditPhase::Live => {
                    let baseline = &self
                        .edit
                        .get(&path)
                        .expect("live edit without begin")
                        .before;
                    let value = mode.apply_to(baseline).unwrap();
                    let _ = self.store.set(path, value.clone());
                    self.edit.live(&path, value);
                }
                EditPhase::Commit => {
                    let before = self
                        .edit
                        .finish(&path)
                        .map_or_else(|| self.store.get(path).unwrap().clone(), |edit| edit.before);
                    let after = mode.apply_to(&before).unwrap();
                    let _ = self.store.set(path, after.clone());
                    if before != after {
                        self.history.push([StoreEdit {
                            path,
                            before,
                            after,
                        }]);
                    }
                }
                EditPhase::Cancel => {
                    let edit = self.edit.finish(&path).expect("cancel without begin");
                    let _ = self.store.set(path, edit.before);
                }
            }
        }
        self.flush();
    }

    fn send(&mut self, event: InputEvent) -> InputResponse {
        let response =
            self.widgets
                .dispatch(&mut self.tree, self.mount.root(), event, Default::default());
        self.apply_actions();
        response
    }

    fn key(&mut self, key: KeyCode) -> InputResponse {
        self.send(InputEvent::KeyDown {
            stroke: KeyStroke::logical(key, Modifiers::default()),
            repeat: false,
        })
    }

    fn pointer(&mut self, phase: PointerPhase, point: [f32; 2]) {
        assert!(
            self.send(phase.at(PointerId::Mouse, point)).consumed,
            "{phase:?} at {point:?}"
        );
    }

    fn click(&mut self, scope: &str, id: &str) {
        let rect = self.bounds(scope, id);
        let point = [rect.x + rect.width * 0.5, rect.y + rect.height * 0.5];
        self.pointer(PointerPhase::Down(PointerButton::Primary), point);
        self.pointer(PointerPhase::Up(PointerButton::Primary), point);
    }

    fn semantic_action(&mut self, scope: &str, id: &str, action: A, numeric: Option<f64>) -> bool {
        let request = SemanticActionRequest::new(&self.tree, self.node(scope, id), action, numeric);
        let handled = self
            .widgets
            .run_semantic_action(&mut self.tree, self.mount.root(), request);
        self.apply_actions();
        handled
    }

    fn undo(&mut self) {
        assert!(self.history.undo(|edits| {
            for edit in edits.iter().rev() {
                assert!(self.store.set(edit.path, edit.before.clone()));
            }
            true
        }));
        self.flush();
    }

    fn redo(&mut self) {
        assert!(self.history.redo(|edits| {
            for edit in edits {
                assert!(self.store.set(edit.path, edit.after.clone()));
            }
            true
        }));
        self.flush();
    }
}

#[test]
fn authored_toggles_follow_the_winning_checked_value_and_write_permission() {
    let source = r#"
        extern model.flag bool
        extern model.mirror bool
        style ".marker.filled" { opacity 0.25; }
        template Control {
            toggle bind:checked="{model.flag}" width=80 height=24 ...rest {
                box class=marker class:filled="{$self.checked == true}" width=10 height=10
            }
        }
        template Main {
            box flex-direction=column {
                box id=literal { use Control role=checkbox checked=#true; }
                box id=one-way { use Control role=switch checked="{model.mirror}"; }
                box id=two-way { use Control role=checkbox; }
                toggle id=free width=80 height=24
            }
        }
    "#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let [flag, mirror] = ["model.flag", "model.mirror"].map(|name| store.path(name));
    assert!(store.set(flag, false.into()));
    assert!(store.set(mirror, false.into()));
    let mut mount = parse_blueprint(source)
        .unwrap()
        .compile(WIDGET_TAGS)
        .unwrap()
        .mount(
            &mut tree,
            &mut store,
            "Main",
            MountOptions {
                track_changes: true,
                ..Default::default()
            },
        )
        .unwrap();
    let root = mount.root();
    let control = |name| tree.children(tree.find_by_key(root, name).unwrap())[0];
    let [literal, one_way, two_way] = ["literal", "one-way", "two-way"].map(control);
    let free = tree.find_by_key(root, "free").unwrap();
    let mut widgets = Widgets::default();
    let mut sync = |tree: &mut UiTree, store: &mut DataStore, widgets: &mut Widgets| {
        mount.flush(tree, store).unwrap();
        let delta = mount.take_delta(store);
        widgets.sync_mount(tree, store, &mount, &delta);
        widgets.sync_store(tree, store);
    };
    sync(&mut tree, &mut store, &mut widgets);
    tree.layout(LayoutPass::new(ViewportMetrics::new([160.0, 120.0])));

    let checked = |tree: &UiTree, node| tree.semantic_flags(node).contains(F::CHECKED);
    let indicator = |tree: &UiTree, node| tree.style(tree.children(node)[0]).unwrap().opacity;
    let activate = |widgets: &mut Widgets, tree: &mut UiTree, target| {
        let request = SemanticActionRequest::new(tree, target, A::ACTIVATE, None);
        widgets.run_semantic_action(tree, root, request)
    };
    for (node, role, expected, opacity) in [
        (literal, R::CheckBox, true, 0.25),
        (one_way, R::Switch, false, 1.0),
    ] {
        let seat = SeatId(2);
        assert_eq!(tree.semantic_node(node).unwrap().role, role);
        assert!(tree.set_focus_for_seat(root, seat, node));
        let _ = widgets.dispatch(
            &mut tree,
            root,
            InputEvent::Confirm {
                seat,
                device: ActiveInputDevice::Gamepad,
            },
            Default::default(),
        );
        let _ = activate(&mut widgets, &mut tree, node);
        assert_eq!(checked(&tree, node), expected);
        assert_eq!(indicator(&tree, node), opacity);
        assert!(store.drain_actions(&mut tree).is_empty());
    }
    assert!(store.set(mirror, true.into()));
    sync(&mut tree, &mut store, &mut widgets);
    assert!(checked(&tree, one_way));
    assert_eq!(indicator(&tree, one_way), 0.25);

    assert!(activate(&mut widgets, &mut tree, two_way));
    assert!(!checked(&tree, two_way));
    let actions = store.drain_actions(&mut tree);
    assert!(matches!(actions.as_slice(), [UiAction::SetPath {
        path, mode: EditMode::Absolute(UiValue::Bool(true)), phase: EditPhase::Commit, ..
    }] if *path == flag));
    assert!(store.set(flag, true.into()));
    sync(&mut tree, &mut store, &mut widgets);
    assert!(checked(&tree, two_way));
    assert!(activate(&mut widgets, &mut tree, free));
    assert!(checked(&tree, free));
    assert!(store.drain_actions(&mut tree).is_empty());
}

#[test]
fn all_twenty_authored_fields_project_names_and_follow_their_store_paths() {
    let mut form = Form::new();
    for (index, group) in GROUPS.into_iter().enumerate() {
        if group == "network" {
            form.set("page", "advanced".into());
            form.flush();
        }
        for (id, caption, role) in [
            ("amount-input", "amount-label", R::SpinButton),
            ("level", "level-label", R::Slider),
            ("preset-trigger", "preset-label", R::ComboBox),
            ("enabled", "enabled-label", R::Switch),
            ("title", "title-label", R::TextInput),
        ] {
            let node = form.semantics(group, id);
            assert_eq!(node.role, role, "{group}/{id}");
            assert_eq!(
                node.labelled_by,
                Some(form.node(group, caption)),
                "{group}/{id}"
            );
            assert!(!node.flags.contains(F::HIDDEN), "{group}/{id}");
        }
        assert_eq!(
            form.semantics(group, "amount-input").numeric.unwrap().value,
            10.0 + index as f64
        );
        assert_eq!(
            form.semantics(group, "level").numeric.unwrap().value,
            20.0 + index as f64 * 10.0
        );
        assert_eq!(
            form.semantics(group, "preset-trigger").value.as_deref(),
            Some("Balanced")
        );
        assert!(!form.semantics(group, "enabled").flags.contains(F::CHECKED));
        assert_eq!(form.semantics(group, "title").value.as_deref(), Some(group));
    }

    for (name, value) in [
        ("storage.amount", UiValue::I64(42)),
        ("storage.level", UiValue::F64(65.0)),
        ("storage.preset", "quality".into()),
        ("storage.enabled", UiValue::Bool(true)),
        ("storage.title", "Backup".into()),
    ] {
        form.set(name, value);
    }
    form.flush();
    assert_eq!(
        form.semantics("storage", "amount-input")
            .numeric
            .unwrap()
            .value,
        42.0
    );
    assert_eq!(
        form.semantics("storage", "level").numeric.unwrap().value,
        65.0
    );
    assert_eq!(
        form.semantics("storage", "preset-trigger").value.as_deref(),
        Some("Quality")
    );
    assert!(
        form.semantics("storage", "enabled")
            .flags
            .contains(F::CHECKED)
    );
    assert_eq!(
        form.semantics("storage", "title").value.as_deref(),
        Some("Backup")
    );
    assert_eq!(
        form.semantics("network", "title").value.as_deref(),
        Some("network")
    );
    assert!(form.tree.pending_actions().is_empty());
}

#[test]
fn authored_controls_route_pointer_keyboard_and_semantic_input() {
    let mut form = Form::new();
    form.click("video", "amount-up");
    assert_eq!(form.value("video.amount"), &UiValue::I64(12));
    form.click("video", "amount-down");
    assert_eq!(form.value("video.amount"), &UiValue::I64(10));
    form.click("video", "amount-input");
    assert!(form.send(InputEvent::TextCommit("28".into())).consumed);
    assert!(form.key(KeyCode::Enter).consumed);
    assert_eq!(form.value("video.amount"), &UiValue::I64(28));
    assert_eq!(form.value("audio.amount"), &UiValue::I64(11));

    assert!(form.semantic_action("video", "level", A::SET_VALUE, Some(55.0)));
    assert_eq!(form.value("video.level"), &UiValue::F64(55.0));
    assert!(form.semantic_action("video", "enabled", A::ACTIVATE, None));
    assert_eq!(form.value("video.enabled"), &UiValue::Bool(true));
    assert!(
        form.semantics("video", "enabled")
            .flags
            .contains(F::CHECKED)
    );

    assert!(
        form.semantics("video", "preset-popup")
            .flags
            .contains(F::HIDDEN)
    );
    assert!(form.semantic_action("video", "preset-trigger", A::EXPAND, None));
    let popup = form.semantics("video", "preset-popup");
    assert_eq!(popup.role, R::ListBox);
    assert!(!popup.flags.contains(F::HIDDEN));
    let trigger = form.semantics("video", "preset-trigger");
    assert!(trigger.flags.contains(F::EXPANDED));
    assert_eq!(
        trigger.active_descendant,
        Some(form.node("video", "balanced"))
    );
    assert!(form.key(KeyCode::Arrow(NavDirection::Down)).consumed);
    assert_eq!(form.tree.focused(), Some(form.node("video", "quality")));
    assert!(form.key(KeyCode::Enter).consumed);
    assert_eq!(form.value("video.preset").as_str(), Some("quality"));
    assert_eq!(
        form.semantics("video", "preset-trigger").value.as_deref(),
        Some("Quality")
    );
    assert_eq!(
        form.tree.focused(),
        Some(form.node("video", "preset-trigger"))
    );
    assert!(
        form.semantics("video", "preset-popup")
            .flags
            .contains(F::HIDDEN)
    );
}

#[test]
fn authored_number_handle_scrubs_and_a_rejected_step_restores_the_store_value() {
    let mut form = Form::new();
    let bounds = form.bounds("video", "amount-handle");
    let start = [
        bounds.x + bounds.width * 0.5,
        bounds.y + bounds.height * 0.5,
    ];
    let crossed = [start[0] + 8.0, start[1]];
    let end = [crossed[0] + 8.0, crossed[1]];
    form.pointer(PointerPhase::Down(PointerButton::Primary), start);
    form.pointer(PointerPhase::Move([8.0, 0.0]), crossed);
    assert_eq!(form.value("video.amount"), &UiValue::I64(14));
    form.pointer(PointerPhase::Move([8.0, 0.0]), end);
    assert_eq!(form.value("video.amount"), &UiValue::I64(22));
    form.pointer(PointerPhase::Up(PointerButton::Primary), end);
    assert_eq!(form.history.undo_len(), 1);
    form.undo();

    let step = form.node("video", "amount-up");
    let request = SemanticActionRequest::new(&form.tree, step, A::ACTIVATE, None);
    assert!(
        form.widgets
            .run_semantic_action(&mut form.tree, form.mount.root(), request,)
    );
    let actions = form.store.drain_actions(&mut form.tree);
    assert!(matches!(
        actions.as_slice(),
        [UiAction::SetPath {
            phase: EditPhase::Commit,
            ..
        }]
    ));
    assert_eq!(
        form.semantics("video", "amount-input")
            .numeric
            .unwrap()
            .value,
        12.0
    );
    form.flush();
    assert_eq!(
        form.semantics("video", "amount-input")
            .numeric
            .unwrap()
            .value,
        10.0
    );
    assert_eq!(form.value("video.amount"), &UiValue::I64(10));
}

#[test]
fn authored_submenu_preserves_row_sizes_and_emits_check_and_keyed_selection() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut widgets = Widgets::default();
    let checked = store.path("snap");
    let selected = store.path("mode");
    assert!(store.set(checked, UiValue::Bool(false)));
    assert!(store.set(selected, "draft".into()));
    let mut mount = parse_blueprint(r#"
        template Main {
            menu id=menu bind:value="{mode}" {
                button "Modes" part=trigger id=trigger width=120 height=42
                box part=popup id=popup width=92 flex-direction=column {
                    box part=submenu id=options aria-label=Modes width=90 height=19 {
                        box part=popup id=nested width=115 flex-direction=column {
                            box part=option id=draft value=draft aria-label=Mode width=110 height=21
                            box part=option id=final value=final aria-label=Mode width=110 height=25
                            box part=check id=snap bind:checked="{snap}" aria-label="Snap" on-change="tools.snap" arg="menu" width=110 height=29
                        }
                    }
                }
            }
        }
    "#).unwrap().compile(WIDGET_TAGS).unwrap().mount(&mut tree, &mut store, "Main", MountOptions { track_changes: true, ..Default::default() }).unwrap();
    let root = mount.root();
    let mut text = TextLayoutCache::new();
    let mut paint_cache = PaintCache::new();
    let mut draw_list = DrawList::new();
    let input = SurfaceFrameInput::new(root, ViewportMetrics::new([440.0, 240.0]), 1.0, 0.0);
    let mut step = |tree: &mut UiTree, store: &mut DataStore, widgets: &mut Widgets| {
        UiSurfaceRuntime {
            frame: SurfaceFrame {
                tree,
                store,
                text: &mut text,
                paint_cache: &mut paint_cache,
                draw_list: &mut draw_list,
            },
            widgets,
        }
        .step(input, [&mut mount])
        .unwrap();
    };
    step(&mut tree, &mut store, &mut widgets);
    let trigger = tree.find_by_key(root, "trigger").unwrap();
    let options = tree.find_by_key(root, "options").unwrap();
    let nested = tree.find_by_key(root, "nested").unwrap();
    let check = tree.find_by_key(root, "snap").unwrap();
    let final_choice = tree.find_by_key(root, "final").unwrap();
    let activate = |widgets: &mut Widgets, tree: &mut UiTree, target, action| {
        let request = SemanticActionRequest::new(tree, target, action, None);
        assert!(widgets.run_semantic_action(tree, root, request));
    };
    activate(&mut widgets, &mut tree, trigger, A::EXPAND);
    step(&mut tree, &mut store, &mut widgets);
    activate(&mut widgets, &mut tree, options, A::EXPAND);
    step(&mut tree, &mut store, &mut widgets);
    assert_eq!(tree.bounds(final_choice).unwrap().height, 25.0);
    assert_eq!(tree.bounds(check).unwrap().height, 29.0);
    activate(&mut widgets, &mut tree, check, A::ACTIVATE);
    let actions = store.drain_actions(&mut tree);
    assert!(
        matches!(actions.as_slice(), [UiAction::SetPath { path, phase: EditPhase::Commit, .. }, UiAction::Trigger { action, payload: Some(value), .. }] if *path == checked && store.action_interner().resolve(*action) == Some("tools.snap") && value.as_str() == Some("menu"))
    );
    assert!(tree.layers().contains(nested));
    assert!(tree.semantic_flags(check).contains(F::CHECKED));
    assert!(store.set(checked, UiValue::Bool(true)));
    step(&mut tree, &mut store, &mut widgets);
    activate(&mut widgets, &mut tree, final_choice, A::ACTIVATE);
    assert!(!tree.layers().contains(nested));
    assert!(
        matches!(store.drain_actions(&mut tree).as_slice(), [UiAction::SetPath { path, mode: fret_core::EditMode::Absolute(value), .. }] if *path == selected && value.as_str() == Some("final"))
    );
}

#[test]
fn authored_tabs_and_modal_manage_focus_visibility_and_bindings() {
    let mut form = Form::new();
    assert_eq!(form.semantics("tabs", "strip").role, R::Tabs);
    assert!(
        form.semantics("strip", "general")
            .flags
            .contains(F::SELECTED)
    );
    assert!(
        form.semantics("panels", "advanced")
            .flags
            .contains(F::HIDDEN)
    );
    form.click("strip", "general");
    assert!(form.key(KeyCode::Arrow(NavDirection::Right)).consumed);
    assert_eq!(form.value("page").as_str(), Some("advanced"));
    assert_eq!(form.tree.focused(), Some(form.node("strip", "advanced")));
    let tab = form.semantics("strip", "advanced");
    assert_eq!(tab.role, R::Tab);
    assert!(tab.flags.contains(F::SELECTED));
    assert_eq!(tab.controls, [form.node("panels", "advanced")]);
    assert!(
        form.semantics("panels", "general")
            .flags
            .contains(F::HIDDEN)
    );
    assert!(
        !form
            .semantics("panels", "advanced")
            .flags
            .contains(F::HIDDEN)
    );

    assert!(
        form.semantics("confirm", "dialog")
            .flags
            .contains(F::HIDDEN)
    );
    form.click("confirm", "review");
    assert_eq!(form.value("confirm_open"), &UiValue::Bool(true));
    let dialog = form.semantics("confirm", "dialog");
    assert_eq!(dialog.role, R::Dialog);
    assert!(dialog.flags.contains(F::MODAL));
    assert_eq!(form.tree.focused(), Some(form.node("confirm", "close")));
    assert!(!form.semantic_action("network", "enabled", A::ACTIVATE, None));
    assert_eq!(form.value("network.enabled"), &UiValue::Bool(false));
    assert!(form.key(KeyCode::Escape).consumed);
    assert_eq!(form.value("confirm_open"), &UiValue::Bool(true));
    let attempt = form.tree.drain_dismiss_attempts().next().unwrap();
    assert!(form.tree.resolve_dismiss_attempt(attempt, true));
    form.apply_actions();
    assert_eq!(form.value("confirm_open"), &UiValue::Bool(false));
    assert_eq!(form.tree.focused(), Some(form.node("confirm", "review")));
    assert!(
        form.semantics("confirm", "dialog")
            .flags
            .contains(F::HIDDEN)
    );

    form.set("confirm_open", UiValue::Bool(true));
    form.flush();
    assert!(form.semantics("confirm", "dialog").flags.contains(F::MODAL));
    form.click("confirm", "close");
    assert_eq!(form.value("confirm_open"), &UiValue::Bool(false));
    assert!(
        form.semantics("confirm", "dialog")
            .flags
            .contains(F::HIDDEN)
    );
}

#[test]
fn live_reload_preserves_the_draft_and_undo_reaches_the_authored_slider() {
    let mut form = Form::new();
    let initial_fill = form.bounds("video", "level-fill").width;
    let thumb = form.bounds("video", "level-thumb");
    let track = form.bounds("video", "level-track");
    let start = [thumb.x + thumb.width * 0.5, thumb.y + thumb.height * 0.5];
    let middle = [start[0] + 30.0, start[1]];
    let end = [track.x + track.width + 10.0, start[1]];
    form.pointer(PointerPhase::Down(PointerButton::Primary), start);
    form.pointer(PointerPhase::Move([middle[0] - start[0], 0.0]), middle);
    let live = form.value("video.level").as_f64().unwrap();
    assert!((20.0..100.0).contains(&live) && live > 20.0);
    form.pointer(PointerPhase::Move([end[0] - middle[0], 0.0]), end);
    assert_eq!(form.value("video.level"), &UiValue::F64(100.0));
    assert_eq!(form.history.undo_len(), 0);
    form.pointer(PointerPhase::Up(PointerButton::Primary), end);
    assert_eq!(form.history.undo_len(), 1);
    let full_fill = form.bounds("video", "level-fill").width;
    assert!(full_fill > initial_fill);

    form.click("video", "title");
    assert!(
        form.send(InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Character("a".into()), Modifiers::PRIMARY),
            repeat: false,
        })
        .consumed
    );
    assert!(
        form.send(InputEvent::TextCommit("Edited profile".into()))
            .consumed
    );
    assert_eq!(form.value("video.title").as_str(), Some("video"));
    let updated = FORM
        .replace("id=amount-feedback ", "id=number-feedback ")
        .replace(
            "text \"Name\" id=title-label",
            "text \"Profile name\" id=title-label",
        );
    patch_blueprint(
        &mut form.tree,
        &mut form.store,
        &mut form.mount,
        parse_blueprint(&updated).unwrap(),
    )
    .unwrap();
    form.flush();
    assert_eq!(
        form.semantics("video", "title-label").label.as_deref(),
        Some("Profile name")
    );
    assert_eq!(form.tree.focused(), Some(form.node("video", "title")));
    assert_eq!(
        form.semantics("video", "title").value.as_deref(),
        Some("Edited profile")
    );
    assert_eq!(
        form.semantics("video", "level").numeric.unwrap().value,
        100.0
    );

    form.undo();
    assert_eq!(form.value("video.level"), &UiValue::F64(20.0));
    assert_eq!(
        form.semantics("video", "level").numeric.unwrap().value,
        20.0
    );
    assert_eq!(form.bounds("video", "level-fill").width, initial_fill);
    assert_eq!(form.value("audio.level"), &UiValue::F64(30.0));
    assert_eq!(form.history.undo_len(), 0);
    form.redo();
    assert_eq!(form.value("video.level"), &UiValue::F64(100.0));
    assert_eq!(form.bounds("video", "level-fill").width, full_fill);
    assert!(form.key(KeyCode::Enter).consumed);
    assert_eq!(form.value("video.title").as_str(), Some("Edited profile"));
    form.undo();
    assert_eq!(form.value("video.title").as_str(), Some("video"));
    assert_eq!(
        form.semantics("video", "title").value.as_deref(),
        Some("video")
    );

    form.click("video", "amount-input");
    assert!(form.send(InputEvent::TextCommit("invalid".into())).consumed);
    assert_eq!(form.value("video.amount"), &UiValue::I64(10));
    assert!(
        form.semantics("video", "amount-input")
            .flags
            .contains(F::INVALID)
    );
    assert!(
        form.semantics("video", "number-feedback")
            .label
            .is_some_and(|label| !label.is_empty())
    );
    assert!(form.key(KeyCode::Escape).consumed);
    assert!(
        !form
            .semantics("video", "amount-input")
            .flags
            .contains(F::INVALID)
    );
    assert_eq!(form.history.undo_len(), 1);
}
