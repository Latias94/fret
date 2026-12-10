use fret_core::behaviors::{DismissReason, Layer, LayerKind, Placement, PlacementTarget};
use fret_core::input::PointerPhase;
use fret_core::layout::{LayoutPass, ViewportMetrics};
use fret_core::paint::{PaintCache, extract_draw_list};
use fret_core::text::{TextEditConfig, TextLayoutCache};
use fret_core::{FocusMode, InputEvent, PointerButton, PointerId, UiTree};
use fret_data::{DataStore, UiValue, parse_blueprint, patch::mount_blueprint};
use fret_render::{Color, DrawCmd, DrawList, Rect};

#[test]
fn changing_an_open_layers_scrim_and_placement_retains_the_session_and_dismissal() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let name = store.path("project_name");
    let initial = Color::from_srgb8(0, 0, 0, 96);
    let edited = Color::from_srgb8(0, 20, 30, 160);
    assert!(store.set(name, UiValue::Str("Saved".into())));
    let source = parse_blueprint(
        r#"@fret(1)
extern project_name: String = "project_name"
export component Main() {
    col {
        frame &trigger(w: 70px, h: 24px, hit: .opaque) { text("Open") }
        col &settings(w: 120px, h: 70px) {
            text &project(value <=> project_name using .enter, w: 90px, h: 24px, hit: .opaque)
        }
    }
}
"#,
    )
    .unwrap();
    let mut mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let root = mount.root();
    let trigger = mount.named_node("trigger").unwrap();
    let modal = mount.named_node("settings").unwrap();
    let editor = mount.named_node("project").unwrap();
    for node in [trigger, editor] {
        tree.set_control_focus_mode(node, Some(FocusMode::All));
    }
    tree.set_text_input(editor, Some(TextEditConfig::default()));
    assert_eq!(mount.write_binding(editor, "value").unwrap().path, name);
    let mut layer = Layer::new(modal, LayerKind::Modal).with(|layer| {
        layer.placement = Some(Placement::default());
        layer.placement_target = Some(PlacementTarget::ViewportTop(40.0));
        layer.scrim_color = initial;
        layer.initial_focus = Some(editor);
        layer.dismiss_on_backdrop = true;
        layer.managed_dismissal = true;
    });
    assert!(tree.set_focus_in(root, trigger));
    tree.open_layer(root, layer).unwrap();
    let layout =
        |tree: &mut UiTree| tree.layout(LayoutPass::new(ViewportMetrics::new([240.0, 180.0])));
    layout(&mut tree);
    assert_eq!(
        tree.visual_bounds(modal),
        Some(Rect::new(60.0, 40.0, 120.0, 70.0))
    );
    assert_eq!(tree.focused(), Some(editor));
    assert!(
        tree.dispatch(
            root,
            InputEvent::TextCommit(" draft".into()),
            Default::default()
        )
        .consumed
    );
    let draft = tree.text_edit(editor).unwrap().draft().to_owned();
    assert_eq!(draft, "Saved draft");
    assert!(
        tree.dispatch(
            root,
            PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, [5.0, 10.0]),
            Default::default()
        )
        .consumed
    );
    assert!(tree.drain_dismiss_attempts().next().is_none());
    assert!(
        tree.dispatch(
            root,
            PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, [5.0, 10.0]),
            Default::default()
        )
        .consumed
    );
    let attempt = tree.drain_dismiss_attempts().next().unwrap();
    assert_eq!(
        (attempt.root, attempt.reason),
        (modal, DismissReason::Backdrop)
    );

    layer.scrim_color = edited;
    layer.placement_target = Some(PlacementTarget::ViewportTop(66.0));
    assert!(tree.update_open_layer(root, layer).unwrap());
    mount.flush(&mut tree, &mut store).unwrap();
    layout(&mut tree);
    assert_eq!(tree.focused(), Some(editor));
    assert!(tree.is_text_editing(editor));
    assert_eq!(tree.text_edit(editor).unwrap().draft(), draft);
    assert!(tree.pending_actions().is_empty());
    assert_eq!(store.get(name).and_then(UiValue::as_str), Some("Saved"));
    assert_eq!(
        tree.visual_bounds(modal),
        Some(Rect::new(60.0, 66.0, 120.0, 70.0))
    );

    let mut draw = DrawList::new();
    extract_draw_list(
        &tree,
        root,
        &mut TextLayoutCache::new(),
        &mut PaintCache::new(),
        1.0,
        &mut draw,
    );
    assert!(draw.commands().iter().any(|op| matches!(op,
        DrawCmd::SdfQuad { bounds, fill, .. }
        if *fill == edited && *bounds == Rect::new(0.0, 0.0, 240.0, 180.0)
    )));
    assert!(tree.resolve_dismiss_attempt(attempt, true));
    assert_eq!(tree.focused(), Some(trigger));
    assert!(!tree.layers().contains(modal));
    assert_eq!(store.get(name).and_then(UiValue::as_str), Some("Saved"));
}
