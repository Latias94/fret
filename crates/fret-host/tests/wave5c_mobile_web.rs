use fret_base::{BaseRuntime, UiSurfaceRuntime};
use fret_core::{
    ClipboardIntent, FocusMode, FrameClockSample, InputEvent, KeyCode, KeyStroke, NodeId, NodeKind,
    NodeStyle, SurfaceMapping, UiTree,
    input::ShortcutPlatform,
    layout::{Length, ViewportMetrics},
    paint::PaintCache,
    semantics::{ControlSemantics, SemanticsFlags, SemanticsNode, SemanticsRole},
    text::{EnterKeyHint, ImePurpose, InputMode, TextEditConfig, TextLayoutCache, Utf16Range},
};
use fret_data::{
    DataStore, SurfaceEnvironment, UiValue, ValueKey,
    frame::{SurfaceFrame, SurfaceFrameInput},
    parse_blueprint,
    patch::VirtualItemKey,
};
use fret_host::{
    browser::{
        AriaId, BrowserCoordinates, BrowserInput, BrowserInputPhase, BrowserKeyDown,
        BrowserTextEdit, ClipboardEventData, ImeProxySnapshot, dispatch_activated_clipboard,
        native_clipboard,
    },
    driver_core::mobile_frame,
};
use fret_render::{DrawList, Rect};
use unicode_segmentation::UnicodeSegmentation;

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen]
pub fn verify_mobile_browser_contracts() {
    animated_keyboard_and_rotation_reflow_and_reveal_an_active_preedit();
    proxy_uses_synchronous_hit_testing_and_css_geometry_at_high_dpi();
    safari_trailing_enter_and_dom_text_delivery_are_single_owner();
    native_clipboard_and_activation_dispatch_preserve_editor_revision();
    password_editor_does_not_mirror_or_copy_its_draft();
    aria_is_lazy_merges_textfield_and_keys_recycled_rows_by_business_identity();
}

#[test]
fn animated_keyboard_and_rotation_reflow_and_reveal_an_active_preedit() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut controls = BaseRuntime::default();
    let mut text = test_text();
    let mut paint_cache = PaintCache::default();
    let mut draw_list = DrawList::new();
    let mut mount = controls
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(
                r#"
@fret(1)
template Tablet {
    box {
        width: 100%; height: 100%; scroll-axis: "vertical"; flex-direction: "column";
        box { height: 250px; flex-shrink: 0 }
        text_input {
            width: 100%; height: 36px; flex-shrink: 0; value: "Draft";
            input-mode: "search"; enter-key-hint: "search"
        }
        box { height: $(env.keyboard-inset-bottom); flex-shrink: 0 }
    }
}
"#,
            )
            .unwrap(),
            "Tablet",
            Default::default(),
        )
        .unwrap();
    let root = mount.root();
    let scroller = tree.children(root)[0];
    let editor = tree.children(scroller)[1];
    let mut update = |tree: &mut UiTree,
                      store: &mut DataStore,
                      text: &mut TextLayoutCache,
                      epoch,
                      size: [f32; 2],
                      inset| {
        let mapping = mapping(size, 2.0);
        let mut env = SurfaceEnvironment::for_mapping(mapping);
        env.keyboard_inset_bottom = inset;
        env.pointer_coarse = true;
        let input =
            SurfaceFrameInput::new(root, env.viewport, 2.0, 0.0).with_clock(FrameClockSample {
                frame_epoch: epoch,
                dt_seconds: 0.016,
                monotonic_ns: epoch * 16_000_000,
            });
        let runtime = UiSurfaceRuntime::new(
            SurfaceFrame {
                tree,
                store,
                text,
                paint_cache: &mut paint_cache,
                draw_list: &mut draw_list,
            },
            &mut controls,
        );
        assert!(
            mobile_frame(runtime, input, mapping, env, |runtime| runtime
                .flush([&mut mount]))
            .unwrap()
            .repainted
        );
        assert_eq!(
            tree.surface_mapping(root).unwrap().logical_size(),
            [size[0], size[1] - inset]
        );
        assert_eq!(tree.bounds(editor).unwrap().width, size[0]);
        let keyboard = store
            .surface_environment_path(tree.id(), root, "$env.keyboard-inset-bottom")
            .unwrap();
        assert_eq!(
            store.public_value(keyboard),
            Some(&UiValue::Length(Length::Px(inset)))
        );
    };
    update(&mut tree, &mut store, &mut text, 1, [320.0, 480.0], 0.0);
    assert!(tree.set_focus_in(root, editor));
    let mut browser = BrowserInput::default();
    browser
        .ime
        .synchronize(&tree, root, &mut text, Default::default())
        .unwrap();
    assert!(browser.ime.composition_start(&mut tree, root));
    assert!(
        browser
            .ime
            .composition_update(&mut tree, root, "かな😊", Some(Utf16Range::new(2, 4)))
    );
    let occupant = tree.occupant_id(editor);
    let marked = tree.marked_range_utf16(editor).unwrap();
    let draft = tree.text_edit(editor).unwrap().draft().to_owned();
    let revision = tree.text_edit(editor).unwrap().doc_revision();
    for (index, (size, inset)) in [
        ([320.0, 480.0], 30.0),
        ([320.0, 480.0], 230.0),
        ([480.0, 320.0], 160.0),
        ([480.0, 320.0], 80.0),
        ([480.0, 320.0], 0.0),
    ]
    .into_iter()
    .enumerate()
    {
        update(
            &mut tree,
            &mut store,
            &mut text,
            index as u64 + 2,
            size,
            inset,
        );
        assert_eq!(tree.occupant_id(editor), occupant);
        assert_eq!(tree.focused(), Some(editor));
        assert_eq!(tree.marked_range_utf16(editor), Some(marked));
        let edit = tree.text_edit(editor).unwrap();
        assert_eq!(edit.draft(), draft);
        assert_eq!(edit.doc_revision(), revision);
        let caret = browser
            .ime
            .synchronize(&tree, root, &mut text, Default::default())
            .unwrap();
        assert_eq!(caret.input_mode, "search");
        assert_eq!(caret.enter_key_hint, Some("search"));
        assert!(caret.surrounding.is_none());
        let bounds = tree.visual_bounds(editor).unwrap();
        assert!(
            bounds.y >= 0.0 && bounds.y + bounds.height <= size[1] - inset,
            "{bounds:?}"
        );
        assert!(
            caret.caret_css.y >= 0.0
                && caret.caret_css.y + caret.caret_css.height <= size[1] - inset
        );
        if inset >= 160.0 {
            assert!(tree.scroll_offset(scroller)[1] > 0.0);
        }
    }
    assert!(
        browser
            .ime
            .composition_end(&mut tree, root, "仮名😊", 120_000_000)
    );
    assert!(tree.text_edit(editor).unwrap().draft().contains("仮名😊"));
    assert!(tree.marked_range_utf16(editor).is_none());
}

#[test]
fn proxy_uses_synchronous_hit_testing_and_css_geometry_at_high_dpi() {
    let value = "👩‍🔬e\u{301}".repeat(48);
    let (mut tree, root, editor, mut text) = editor_fixture(
        &value,
        TextEditConfig::default().with(|config| {
            config.input_mode = Some(InputMode::Decimal);
            config.enter_key_hint = Some(EnterKeyHint::Done);
        }),
    );
    let mut browser = BrowserInput::default();
    let mut focus = None;
    assert!(
        !browser
            .ime
            .focus_on_pointer_down(&tree, root, [250.0, 60.0], |_| panic!(
                "canvas hit received keyboard focus"
            ))
    );
    assert!(
        browser
            .ime
            .focus_on_pointer_down(&tree, root, [6.0, 6.0], |target| focus = Some(target))
    );
    assert_eq!(focus, tree.occupant_id(editor));
    let caret = "👩‍🔬e\u{301}".encode_utf16().count() * 24;
    assert!(tree.set_text_selection_utf16(editor, [caret + 5, caret]));
    let coordinates = BrowserCoordinates {
        canvas_origin: [20.0, 34.0],
        visual_viewport_offset: [3.0, 10.0],
    };
    let snapshot = browser
        .ime
        .synchronize(&tree, root, &mut text, coordinates)
        .unwrap();
    assert_eq!(
        snapshot.caret_css,
        tree.ime_query(root, &mut text)
            .unwrap()
            .cursor_area
            .translated([17.0, 24.0])
    );
    assert_eq!(ImeProxySnapshot::FONT_SIZE_PX, 16);
    assert_eq!(snapshot.input_mode, "decimal");
    assert_eq!(snapshot.enter_key_hint, Some("done"));
    let mirror = snapshot.surrounding.unwrap();
    assert_eq!(mirror.text.graphemes(true).count(), 64);
    assert!(mirror.selection_backward);
    assert_eq!(
        mirror.document_start_utf16 + mirror.selection_utf16.start,
        caret
    );
    assert_eq!(mirror.selection_utf16.end - mirror.selection_utf16.start, 5);
}

#[test]
fn safari_trailing_enter_and_dom_text_delivery_are_single_owner() {
    let (mut tree, root, editor, mut text) = editor_fixture("", TextEditConfig::default());
    let mut browser = BrowserInput::default();
    browser
        .ime
        .synchronize(&tree, root, &mut text, Default::default())
        .unwrap();
    let key = |key| KeyStroke::logical(key, Default::default());
    let shortcuts = ShortcutPlatform::MacOs;
    for printable in [
        KeyCode::Character("e".into()),
        KeyCode::Space,
        KeyCode::Numpad1,
    ] {
        assert_eq!(
            browser.key_down(key(printable), false, false, 0, shortcuts),
            BrowserKeyDown::BrowserDefault
        );
    }
    assert_eq!(tree.text_edit(editor).unwrap().draft(), "");
    for (phase, consumed) in [
        (BrowserInputPhase::BeforeInput { cancelable: false }, false),
        (BrowserInputPhase::Input, true),
    ] {
        assert_eq!(
            browser
                .ime
                .text_input(
                    &mut tree,
                    root,
                    phase,
                    BrowserTextEdit::Insert("e\u{301}"),
                    0
                )
                .consumed,
            consumed
        );
    }
    assert!(browser.ime.composition_start(&mut tree, root));
    assert!(browser.ime.composition_update(&mut tree, root, "に", None));
    assert_eq!(
        browser.key_down(key(KeyCode::Enter), false, true, 1, shortcuts),
        BrowserKeyDown::BrowserDefault
    );
    assert!(browser.ime.composition_end(&mut tree, root, "日本", 2));
    assert!(
        !browser
            .ime
            .text_input(
                &mut tree,
                root,
                BrowserInputPhase::Input,
                BrowserTextEdit::Composition,
                2
            )
            .consumed
    );
    assert_eq!(
        browser.key_down(key(KeyCode::Enter), false, false, 3, shortcuts),
        BrowserKeyDown::PreventDefault
    );
    assert_eq!(
        browser.key_down(key(KeyCode::Enter), true, false, 4, shortcuts),
        BrowserKeyDown::PreventDefault
    );
    assert!(browser.ime.swallow_key_up(&KeyCode::Enter));
    assert_eq!(tree.text_edit(editor).unwrap().draft(), "e\u{301}日本");
    assert!(matches!(
        browser.key_down(key(KeyCode::Enter), false, false, 5, shortcuts),
        BrowserKeyDown::Dispatch(_)
    ));

    assert!(browser.ime.composition_start(&mut tree, root));
    assert!(browser.ime.composition_update(&mut tree, root, "古", None));
    tree.set_text_authoritative(editor, "external").unwrap();
    assert!(!browser.ime.composition_end(&mut tree, root, "stale", 6));
    assert_eq!(tree.text_edit(editor).unwrap().draft(), "external");
}

#[derive(Default)]
struct Clipboard {
    text: Option<String>,
    allow_write: bool,
}

impl ClipboardEventData for Clipboard {
    fn read_text(&mut self) -> Option<String> {
        self.text.clone()
    }
    fn write_text(&mut self, text: &str) -> bool {
        if self.allow_write {
            self.text = Some(text.into());
        }
        self.allow_write
    }
}

#[test]
fn native_clipboard_and_activation_dispatch_preserve_editor_revision() {
    let (mut tree, root, editor, _) = editor_fixture("hello world", TextEditConfig::default());
    let mut browser = BrowserInput::default();
    let key = KeyStroke::logical(
        KeyCode::Character("c".into()),
        ShortcutPlatform::MacOs.primary_modifiers(),
    );
    assert_eq!(
        browser.key_down(key, false, false, 0, ShortcutPlatform::MacOs),
        BrowserKeyDown::BrowserDefault
    );
    assert!(tree.set_text_selection_utf16(editor, [0, 5]));
    let mut clipboard = Clipboard::default();
    assert!(!native_clipboard(
        &mut tree,
        root,
        ClipboardIntent::Cut,
        &mut clipboard
    ));
    assert_eq!(tree.text_edit(editor).unwrap().draft(), "hello world");
    clipboard.allow_write = true;
    assert!(native_clipboard(
        &mut tree,
        root,
        ClipboardIntent::Copy,
        &mut clipboard
    ));
    assert_eq!(clipboard.text.as_deref(), Some("hello"));
    assert!(native_clipboard(
        &mut tree,
        root,
        ClipboardIntent::Cut,
        &mut clipboard
    ));
    assert_eq!(tree.text_edit(editor).unwrap().draft(), " world");
    assert!(native_clipboard(
        &mut tree,
        root,
        ClipboardIntent::Paste,
        &mut clipboard
    ));
    assert_eq!(tree.text_edit(editor).unwrap().draft(), "hello world");

    let dispatch = |tree: &mut UiTree| tree.request_clipboard(root, ClipboardIntent::Paste);
    let stale =
        dispatch_activated_clipboard(&mut tree, true, dispatch, |_, request| request).unwrap();
    assert!(tree.set_text_selection_utf16(editor, [0, 1]));
    assert!(!tree.apply_clipboard_paste(stale, "stale"));
    assert!(
        dispatch_activated_clipboard::<()>(
            &mut tree,
            false,
            |_| panic!("dispatch without activation"),
            |_, _| panic!("clipboard without activation")
        )
        .is_none()
    );
    assert_eq!(
        dispatch_activated_clipboard(&mut tree, true, dispatch, |tree, request| tree
            .apply_clipboard_paste(request, "H")),
        Some(true)
    );
    assert_eq!(tree.text_edit(editor).unwrap().draft(), "Hello world");
}

#[test]
fn password_editor_does_not_mirror_or_copy_its_draft() {
    let (mut tree, root, editor, mut text) = editor_fixture(
        "private",
        TextEditConfig::default().with(|config| config.ime_purpose = ImePurpose::Password),
    );
    let mut semantics = SemanticsNode::new(SemanticsRole::TextInput);
    semantics.flags.insert(SemanticsFlags::SECRET);
    tree.node_mut(editor)
        .unwrap()
        .set_semantics(Some(semantics))
        .unwrap();
    let mut browser = BrowserInput::default();
    assert!(tree.set_text_selection_utf16(editor, [0, 7]));
    let proxy = browser
        .ime
        .synchronize(&tree, root, &mut text, Default::default())
        .unwrap();
    assert!(proxy.surrounding.unwrap().text.is_empty());
    let mut clipboard = Clipboard {
        text: Some("previous".into()),
        allow_write: true,
    };
    assert!(!native_clipboard(
        &mut tree,
        root,
        ClipboardIntent::Copy,
        &mut clipboard
    ));
    assert_eq!(clipboard.text.as_deref(), Some("previous"));
}

#[test]
fn aria_is_lazy_merges_textfield_and_keys_recycled_rows_by_business_identity() {
    let (mut tree, root, editor, _) = editor_fixture("", TextEditConfig::default());
    tree.set_control_semantics(
        editor,
        Some(ControlSemantics {
            role: SemanticsRole::TextInput,
            label: Some("Name".into()),
            ..Default::default()
        }),
    );
    let first = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let second = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let mut browser = BrowserInput::default();
    let proxy = tree.occupant_id(editor);
    let coordinates = BrowserCoordinates {
        canvas_origin: [5.0, 8.0],
        ..Default::default()
    };
    let asleep = browser.aria.project(&tree, root, coordinates, proxy, |_| {
        panic!("traversed before activation")
    });
    assert!(asleep.nodes.is_empty() && asleep.ime_proxy.is_none());
    let tab = KeyStroke::logical(KeyCode::Tab, Default::default());
    assert!(matches!(
        browser.key_down(tab, false, false, 0, ShortcutPlatform::Control),
        BrowserKeyDown::Dispatch(_)
    ));
    let key = |name: &'static str| VirtualItemKey::Row(ValueKey::Str(name.into()));
    let project = |tree: &UiTree, slot, item| {
        browser
            .aria
            .project(tree, root, coordinates, proxy, |candidate| {
                (candidate == slot).then(|| (root, key(item)))
            })
    };
    let before = project(&tree, first, "alpha");
    assert_eq!(before.focus, Some(AriaId::ImeProxy));
    assert_eq!(
        before
            .ime_proxy
            .as_ref()
            .unwrap()
            .semantics
            .label
            .as_deref(),
        Some("Name")
    );
    assert!(!before.nodes.iter().any(|node| node.target.node == editor));
    assert_eq!(before.nodes[0].css_transform(), "translate3d(5px, 8px, 0)");
    let first_target = tree.occupant_id(first).unwrap();
    let first_id = before
        .nodes
        .iter()
        .find(|node| node.target == first_target)
        .unwrap()
        .id
        .clone();
    tree.retire_occupant(first).unwrap();
    let moved = project(&tree, second, "alpha");
    assert_eq!(
        moved
            .nodes
            .iter()
            .find(|node| node.target.node == second)
            .unwrap()
            .id,
        first_id
    );
    let reused = project(&tree, first, "beta");
    assert_ne!(
        reused
            .nodes
            .iter()
            .find(|node| node.target.node == first)
            .unwrap()
            .id,
        first_id
    );
    assert!(!browser.aria.focus_from_dom(&mut tree, root, first_target));
    let focus_reconciliation = browser.aria.focus_reconciliation();
    assert!(!focus_reconciliation());
    assert_eq!(
        browser.aria.reconcile_focus(|| {
            assert!(focus_reconciliation());
            assert!(
                browser
                    .aria
                    .reconcile_focus(|| panic!("re-entered focus reconciliation"))
                    .is_none()
            );
            browser.aria.focus_from_dom(&mut tree, root, proxy.unwrap())
        }),
        Some(false)
    );
    assert!(!focus_reconciliation());
}

fn mapping(size: [f32; 2], scale: f32) -> SurfaceMapping {
    let extent = size.map(|axis| axis * scale);
    SurfaceMapping::new(
        extent,
        Rect::new(0.0, 0.0, extent[0], extent[1]),
        scale,
        scale,
        [0.0; 4],
    )
}

fn editor_fixture(
    value: &str,
    config: TextEditConfig,
) -> (UiTree, NodeId, NodeId, TextLayoutCache) {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let editor = tree
        .spawn_child(
            root,
            NodeKind::Text(value.into()),
            NodeStyle::default().with(|style| {
                style.width = Length::Px(200.0);
                style.height = Length::Px(32.0);
                style.focus_mode = FocusMode::All;
            }),
        )
        .unwrap();
    tree.set_text_input(editor, Some(config));
    assert!(tree.set_focus_in(root, editor));
    let mut text = test_text();
    let extent = [300.0, 100.0];
    SurfaceFrameInput::new(root, ViewportMetrics::new(extent), 3.0, 0.0)
        .with_mapping(mapping(extent, 3.0))
        .layout(&mut tree, &mut text);
    (tree, root, editor, text)
}

fn test_text() -> TextLayoutCache {
    let mut text = TextLayoutCache::new();
    assert!(text.register_font_bytes(ttf_noto_sans::REGULAR) > 0);
    text
}
