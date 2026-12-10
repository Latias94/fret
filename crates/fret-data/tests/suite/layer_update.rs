use fret_core::behaviors::DismissReason;
use fret_core::input::PointerPhase;
use fret_core::layout::{LayoutPass, ViewportMetrics};
use fret_core::paint::{PaintCache, extract_draw_list};
use fret_core::text::TextLayoutCache;
use fret_core::{InputEvent, PointerButton, PointerId, UiTree};
use fret_data::{DataStore, UiValue, parse_blueprint, patch::mount_blueprint};
use fret_render::{Color, DrawCmd, DrawList, Rect};

#[test]
fn changing_an_open_layers_scrim_and_placement_retains_the_session_and_dismissal() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let open = store.path("settings_open");
    let name = store.path("project_name");
    let color = store.path("scrim");
    let top = store.path("modal_top");
    let initial = Color::from_srgb8(0, 0, 0, 96);
    let edited = Color::from_srgb8(0, 20, 30, 160);
    assert!(store.set(open, UiValue::Bool(false)));
    assert!(store.set(name, UiValue::Str("Saved".into())));
    assert!(store.set(color, UiValue::Color(initial)));
    assert!(store.set(top, UiValue::I64(40)));
    let source = parse_blueprint(
        r#"
        @fret(1)

        template Main {
            button &trigger {
                value: "Open"
                width: 70px
                height: 24px
            }
            box &settings {
                layer: "modal"
                placement: "viewport-top"
                placement-inset: modal_top
                scrim-color: scrim
                open <=> settings_open
                width: 120px
                height: 70px
                text_input &project {
                    value <=> project_name using enter
                    width: 90px
                    height: 24px
                    autofocus: true
                }
            }
        }
    "#,
    )
    .unwrap();
    let mut mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let root = mount.root();
    let [trigger, modal]: [_; 2] = tree.children(root).try_into().unwrap();
    let editor = tree.children(modal)[0];
    assert!(tree.set_focus_in(root, trigger));
    assert!(store.set(open, UiValue::Bool(true)));
    mount.flush(&mut tree, &mut store).unwrap();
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

    assert!(store.set(color, UiValue::Color(edited)));
    assert!(store.set(top, UiValue::I64(66)));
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
    assert!(
        draw.commands()
            .iter()
            .any(|op| matches!(op, DrawCmd::SdfQuad { fill, .. } if *fill == edited))
    );
    assert!(tree.resolve_dismiss_attempt(attempt, true));
    assert_eq!(tree.focused(), Some(trigger));
    assert!(!tree.layers().contains(modal));
    assert_eq!(store.get(name).and_then(UiValue::as_str), Some("Saved"));
}
