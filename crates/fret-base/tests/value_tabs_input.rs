use fret_base::BaseRuntime;
use fret_core::{
    InputEvent, InputRoutePolicy, InputRoutingVerdict, KeyCode, KeyStroke, NavDirection,
    PointerButton, PointerId, UiAction, UiTree,
    input::{DispatchOptions, PointerPhase, ShortcutPlatform},
    layout::{LayoutPass, ViewportMetrics},
};
use fret_data::{DataStore, parse_blueprint};

const TABS: &str = r#"
@fret(1)

action close(RowKey) = "close"
template Main {
    tabs &tabs {
        default-value: "first"
        on close(request) => emit close(request.key)
        box @part(strip) {
            box &first @part(tab) {
                id: "first"
                item-key: "first"
                closable: true
                width: 80px
                height: 30px
            }
            box &second @part(tab) {
                id: "second"
                item-key: "second"
                closable: true
                width: 80px
                height: 30px
                tab-index: -1
            }
        }
    }
}
"#;

#[test]
fn tabs_navigation_does_not_retry_with_programmatic_focus() {
    let mut base = BaseRuntime::default();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = base
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(TABS).unwrap(),
            "Main",
            Default::default(),
        )
        .unwrap();
    let surface = mount.root();
    let first = tree.find_by_key(surface, "first").unwrap();
    assert!(tree.set_focus_in(surface, first));
    assert!(
        base.dispatch(
            &mut tree,
            &mut store,
            surface,
            InputEvent::KeyDown {
                stroke: KeyStroke::logical(KeyCode::Arrow(NavDirection::Right), Default::default()),
                repeat: false,
            },
            Default::default(),
        )
        .consumed
    );
    assert_eq!(tree.focused(), Some(first));
}

#[test]
fn tabs_middle_close_requires_accepted_hits_and_stays_within_slop() {
    let mut base = BaseRuntime::default();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = base
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(TABS).unwrap(),
            "Main",
            Default::default(),
        )
        .unwrap();
    let surface = mount.root();
    tree.layout(LayoutPass::new(ViewportMetrics::new([320.0, 120.0])));
    let header = tree.find_by_key(surface, "first").unwrap();
    let rect = tree.visual_bounds(header).unwrap();
    let point = [rect.x + rect.width / 2.0, rect.y + rect.height / 2.0];
    let pointer = PointerId::Mouse;
    let slop = tree.gesture_slop(pointer) + 1.0;
    let moved = [point[0] + slop, point[1]];
    let down = PointerPhase::Down(PointerButton::Middle).at(pointer, point);
    let up = PointerPhase::Up(PointerButton::Middle).at(pointer, point);
    let filter = |node, _| node != header;
    for (down_filtered, up_filtered) in [(true, false), (false, true)] {
        for (event, filtered) in [(down.clone(), down_filtered), (up.clone(), up_filtered)] {
            base.dispatch(
                &mut tree,
                &mut store,
                surface,
                event,
                DispatchOptions {
                    hit_filter: filtered.then_some(&filter),
                    ..Default::default()
                },
            );
        }
        assert!(store.drain_actions(&mut tree).is_empty());
    }
    for event in [
        down.clone(),
        PointerPhase::Move([slop, 0.0]).at(pointer, moved),
        PointerPhase::Move([-slop, 0.0]).at(pointer, point),
        up.clone(),
        down.clone(),
        PointerPhase::Up(PointerButton::Middle).at(pointer, moved),
    ] {
        base.dispatch(&mut tree, &mut store, surface, event, Default::default());
    }
    assert!(store.drain_actions(&mut tree).is_empty());

    assert!(tree.set_focus_in(surface, header));
    let primary_w = InputEvent::KeyDown {
        stroke: KeyStroke::logical(
            KeyCode::Character("w".into()),
            ShortcutPlatform::Control.primary_modifiers(),
        ),
        repeat: false,
    };
    tree.set_shortcut_platform(ShortcutPlatform::Control);
    let press = base.dispatch(
        &mut tree,
        &mut store,
        surface,
        down.clone(),
        Default::default(),
    );
    assert_eq!(press.verdict, InputRoutingVerdict::ControlDefault);
    assert!(
        tree.set_active_stack_scope(header, Some(InputRoutePolicy::EngineOnly))
            .is_some()
    );
    for event in [up.clone(), primary_w.clone()] {
        let pass = base.dispatch(&mut tree, &mut store, surface, event, Default::default());
        assert_eq!(pass.verdict, InputRoutingVerdict::PassToEngine);
        assert!(!pass.consumed);
    }
    tree.set_active_stack_scope(header, None);
    let release = base.dispatch(
        &mut tree,
        &mut store,
        surface,
        up.clone(),
        Default::default(),
    );
    assert!(!release.consumed);
    assert!(store.drain_actions(&mut tree).is_empty());

    assert!(
        base.dispatch(
            &mut tree,
            &mut store,
            surface,
            primary_w,
            Default::default()
        )
        .consumed
    );
    assert!(matches!(
        store.drain_actions(&mut tree).as_slice(),
        [UiAction::Trigger { payload: Some(value), .. }] if value.as_str() == Some("first")
    ));
    for event in [down, up] {
        base.dispatch(&mut tree, &mut store, surface, event, Default::default());
    }
    assert!(matches!(
        store.drain_actions(&mut tree).as_slice(),
        [UiAction::Trigger { payload: Some(value), .. }] if value.as_str() == Some("first")
    ));
}
