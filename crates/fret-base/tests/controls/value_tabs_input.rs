use crate::fixture::find_by_key;

use fret_base::BaseRuntime;
use fret_core::{
    InputDeviceId, InputEvent, InputRoutePolicy, InputRoutingVerdict, KeyCode, KeyStroke,
    NavDirection, PointerButton, PointerId, UiAction, UiTree,
    input::{DispatchOptions, InputOrigin, PointerDispatchOptions, PointerPhase, ShortcutPlatform},
    layout::{LayoutPass, ViewportMetrics},
};
use fret_data::{DataStore, parse_blueprint};

const TABS: &str = r#"
@fret(1)
action close(String) = "close"
component ClosableTabs() wraps headless::Tabs {
    event close(key: String)
    tabs &tabs(default_value: "first") {
        row as export part strip {
            row &first(key: "first", item_key: "first", closable: true, w: 80px, h: 30px) as export part tab
            row &second(
                key: "second",
                item_key: "second",
                closable: true,
                w: 80px,
                h: 30px,
                tab_index: -1,
            ) as export part tab
        }
    }
}
export component Main() {
    ClosableTabs &tabs {
        on close(key: closed) => emit close(closed)
    }
}
"#;

#[test]
fn split_dispatch_keeps_middle_tab_presses_for_each_physical_mouse() {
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
    let [first, second] = ["first", "second"].map(|key| {
        let node = find_by_key(&tree, &store, &mount, surface, key).unwrap();
        let rect = tree.visual_bounds(node).unwrap();
        [rect.x + rect.width / 2.0, rect.y + rect.height / 2.0]
    });
    let pointer = PointerId::Mouse;
    let press = PointerPhase::Down(PointerButton::Middle);
    let release = PointerPhase::Up(PointerButton::Middle);
    let first_device = InputDeviceId(17);
    let second_device = InputDeviceId(23);
    for (device, event) in [
        (first_device, press.at(pointer, first)),
        (second_device, press.at(pointer, second)),
        (first_device, release.at(pointer, first)),
        (second_device, release.at(pointer, second)),
        (first_device, press.at(pointer, first)),
        (second_device, press.at(pointer, second)),
        (second_device, InputEvent::PointerCancel { id: pointer }),
        (first_device, release.at(pointer, first)),
    ] {
        let before = base.capture_input_for_device(&tree, &event, InputOrigin::Real, device);
        let mut response = tree.dispatch_with_pointer_options(
            surface,
            event.clone(),
            Default::default(),
            PointerDispatchOptions {
                device: Some(device),
                ..Default::default()
            },
        );
        base.route_host_input(
            &mut tree,
            &mut store,
            surface,
            &event,
            before,
            &mut response,
        );
    }
    let closed: Vec<_> = store
        .publish_frame(&mut tree, [])
        .unwrap()
        .into_actions()
        .filter_map(|action| match action {
            UiAction::Trigger { payload, .. } => payload,
            _ => None,
        })
        .collect();
    assert_eq!(
        closed
            .iter()
            .map(|value| value.as_str())
            .collect::<Vec<_>>(),
        [Some("first"), Some("second"), Some("first")]
    );
}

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
    let first = find_by_key(&tree, &store, &mount, surface, "first").unwrap();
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
    let header = find_by_key(&tree, &store, &mount, surface, "first").unwrap();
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
        assert!(
            store
                .publish_frame(&mut tree, [])
                .unwrap()
                .actions
                .is_empty()
        );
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
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );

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
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );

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
        store.publish_frame(&mut tree, []).unwrap().into_actions().collect::<Vec<_>>().as_slice(),
        [UiAction::Trigger { payload: Some(value), .. }] if value.as_str() == Some("first")
    ));
    for event in [down, up] {
        base.dispatch(&mut tree, &mut store, surface, event, Default::default());
    }
    assert!(matches!(
        store.publish_frame(&mut tree, []).unwrap().into_actions().collect::<Vec<_>>().as_slice(),
        [UiAction::Trigger { payload: Some(value), .. }] if value.as_str() == Some("first")
    ));
}
