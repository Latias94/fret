use fret_base::{BaseRuntime, CONTROL_TAGS, ControlEvent, ControlInput, PartId};
use fret_core::{
    ChangeSource, InputEvent, PointerButton, PointerId, SeatId, UiTree,
    input::PointerPhase,
    layout::{LayoutPass, ViewportMetrics},
};
use fret_data::{
    DataStore, UiValue,
    runtime::{BundleMountOptions, FretBundle},
};

fn mount_bundle(
    source: &str,
    entry: &str,
    actions: &[&str],
) -> (
    UiTree,
    DataStore,
    BaseRuntime,
    fret_data::runtime::MountedBundle,
) {
    let bundle = FretBundle::compile_single_module(source).expect("compile @fret(1) bundle");
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut runtime = BaseRuntime::default();
    let mount = bundle
        .mount(
            entry,
            &mut tree,
            &mut store,
            BundleMountOptions {
                actions,
                tags: CONTROL_TAGS,
                ..Default::default()
            },
        )
        .expect("mount verified bundle");
    runtime
        .attach_bundle(&mut tree, &mut store, &mount)
        .expect("attach bundle controls");
    tree.layout(LayoutPass::new(ViewportMetrics::new([320.0, 240.0])));
    (tree, store, runtime, mount)
}

#[test]
fn verified_bundle_configures_collection_parts_and_selects_options() {
    let (mut tree, mut store, mut runtime, mount) = mount_bundle(
        r#"@fret(1)
export component Page() {
    listbox(key: "list", w: 200px, h: 120px) {
        col(w: 200px, h: 120px) {
            row(key: "alpha", item_key: "alpha", w: 200px, h: 30px) as part option {
                text("Alpha")
            }
            row(key: "beta", item_key: "beta", w: 200px, h: 30px) as part option {
                text("Beta")
            }
            row(key: "gamma", item_key: "gamma", w: 200px, h: 30px) as part option {
                text("Gamma")
            }
        }
    }
}
"#,
        "Page",
        &[],
    );
    let surface = mount.root();
    let list = tree.find_by_key(surface, "list").unwrap();
    let beta = tree.find_by_key(surface, "beta").unwrap();
    let list_id = runtime.control(list).unwrap();

    let [down, up] = crate::common::click_events(crate::common::center(&tree, beta));
    runtime.dispatch(&mut tree, &mut store, surface, down, Default::default());
    runtime.dispatch(&mut tree, &mut store, surface, up, Default::default());
    assert_eq!(
        runtime.state(list_id).unwrap().accepted_value(),
        &UiValue::from("beta"),
        "bundle listbox must discover options via configure_collection_parts and select on click"
    );
}

#[test]
fn verified_bundle_configures_layer_spring_load_and_modal_exit() {
    let (mut tree, mut store, mut runtime, mount) = mount_bundle(
        r#"@fret(1)
export component Page() {
    col(w: 300px, h: 200px) {
        popover(key: "pop", spring_load_delay: 120, delay: 250ms, scrim_blur: 10px, scrim_color: #112233) {
            row(key: "pop-trigger", w: 100px, h: 30px) as part trigger {
                text("Pop")
            }
            col(key: "pop-content", w: 120px, h: 60px) as part content {
                text("Body")
            }
        }
        dialog(key: "dlg", delay: 200ms, scrim_blur: 8px, scrim_color: #223344) {
            row(key: "dlg-trigger", w: 100px, h: 30px) as part trigger {
                text("Open")
            }
            col(key: "dlg-content", w: 160px, h: 80px) as part content {
                row(key: "dlg-close", w: 80px, h: 28px) as part close {
                    text("Close")
                }
            }
        }
    }
}
"#,
        "Page",
        &[],
    );
    let surface = mount.root();
    let dlg = tree.find_by_key(surface, "dlg").unwrap();
    let dlg_id = runtime.control(dlg).unwrap();
    let dlg_trigger = tree.find_by_key(surface, "dlg-trigger").unwrap();
    assert!(
        !runtime.overlay_state(&tree, dlg_id).unwrap().presented,
        "dialog starts closed"
    );
    runtime.handle(
        &mut tree,
        &mut store,
        surface,
        ControlInput {
            target: dlg_trigger,
            source: ChangeSource::Keyboard,
            seat: SeatId::PRIMARY,
            event: ControlEvent::Activate,
        },
    );
    assert!(
        runtime.overlay_state(&tree, dlg_id).unwrap().presented,
        "activating dialog trigger in bundle opens dialog"
    );
    let dlg_close = tree.find_by_key(surface, "dlg-close").unwrap();
    runtime.handle(
        &mut tree,
        &mut store,
        surface,
        ControlInput {
            target: dlg_close,
            source: ChangeSource::Keyboard,
            seat: SeatId::PRIMARY,
            event: ControlEvent::Activate,
        },
    );
    assert!(
        !runtime.overlay_state(&tree, dlg_id).unwrap().presented,
        "activating dialog close part in bundle closes dialog"
    );

    let pop = tree.find_by_key(surface, "pop").unwrap();
    let pop_id = runtime.control(pop).unwrap();
    let pop_trigger = tree.find_by_key(surface, "pop-trigger").unwrap();
    runtime.handle(
        &mut tree,
        &mut store,
        surface,
        ControlInput {
            target: pop_trigger,
            source: ChangeSource::Keyboard,
            seat: SeatId::PRIMARY,
            event: ControlEvent::Activate,
        },
    );
    assert!(
        runtime.overlay_state(&tree, pop_id).unwrap().presented,
        "activating popover trigger in bundle opens popover"
    );
}

#[test]
fn verified_bundle_configures_field_text_port_and_pin_input() {
    let (tree, _store, runtime, mount) = mount_bundle(
        r#"@fret(1)
export component Page() {
    col(w: 300px, h: 200px) {
        field(key: "fld", default_value: "hello") {
            text_input(key: "fld-input", w: 200px, h: 32px) as part input
        }
        pin_input(key: "pin", length: 4, default_value: "1234") {
            text_input(key: "pin-input", w: 120px, h: 32px) as part input
        }
    }
}
"#,
        "Page",
        &[],
    );
    let surface = mount.root();
    let fld = tree.find_by_key(surface, "fld").unwrap();
    let fld_input = tree.find_by_key(surface, "fld-input").unwrap();
    let fld_id = runtime.control(fld).unwrap();
    assert_eq!(
        runtime.state(fld_id).unwrap().accepted_value(),
        &UiValue::from("hello")
    );
    assert_eq!(
        tree.text_edit(fld_input).map(|e| e.draft()),
        Some("hello"),
        "bundle field must project its default_value into the unbound input editor"
    );

    let pin = tree.find_by_key(surface, "pin").unwrap();
    let pin_input = tree.find_by_key(surface, "pin-input").unwrap();
    let pin_id = runtime.control(pin).unwrap();
    assert_eq!(
        runtime.state(pin_id).unwrap().part(PartId("input")),
        Some(pin_input)
    );
    assert_eq!(
        tree.text_edit(pin_input).map(|e| e.draft()),
        Some("1234"),
        "bundle pin_input must configure its editor and sync its default value"
    );
}

#[test]
fn controller_numeric_and_length_coercions_accept_int_float_and_px() {
    let (mut tree, mut store, mut runtime, mount) = mount_bundle(
        r#"@fret(1)
export component Page() {
    col(w: 320px, h: 240px) {
        carousel(key: "car", w: 200px, h: 80px, slides_per_page: 2.0, swipe_threshold: 48) {
            row(key: "next", w: 32px, h: 20px) as part next { text(">") }
            row(key: "s1", w: 100px, h: 80px) as part slide { text("1") }
            row(key: "s2", w: 100px, h: 80px) as part slide { text("2") }
            row(key: "s3", w: 100px, h: 80px) as part slide { text("3") }
            row(key: "s4", w: 100px, h: 80px) as part slide { text("4") }
        }
        radial_menu(key: "rad", w: 120px, h: 120px, deadzone: 20px, drag_through: true, confirm_radius: 64px) {
            row(key: "r0", item_key: "north", w: 40px, h: 40px) as part item { text("N") }
            row(key: "r1", item_key: "south", w: 40px, h: 40px) as part item { text("S") }
        }
        select(key: "sel", w: 160px, h: 32px, placement_gap: 14) {
            row(key: "sel-trig", w: 160px, h: 32px) as part trigger { text("Choose") }
            col(key: "sel-body", w: 160px, h: 64px) as part content {
                row(key: "opt-a", item_key: "a", w: 160px, h: 28px) as part option { text("A") }
            }
        }
    }
}
"#,
        "Page",
        &[],
    );
    let surface = mount.root();
    let car = tree.find_by_key(surface, "car").unwrap();
    let next = tree.find_by_key(surface, "next").unwrap();
    let car_id = runtime.control(car).unwrap();
    // 4 slides with slides_per_page = 2.0 -> 2 pages total (page 1 -> next -> page 2 -> stays 2).
    assert_eq!(
        runtime.state(car_id).unwrap().accepted_value(),
        &UiValue::I64(1)
    );
    let step_next = |tree: &mut UiTree, store: &mut DataStore, runtime: &mut BaseRuntime| {
        runtime.handle(
            tree,
            store,
            surface,
            ControlInput {
                target: next,
                source: ChangeSource::Keyboard,
                seat: SeatId::PRIMARY,
                event: ControlEvent::Activate,
            },
        );
    };
    step_next(&mut tree, &mut store, &mut runtime);
    assert_eq!(
        runtime.state(car_id).unwrap().accepted_value(),
        &UiValue::I64(2)
    );
    step_next(&mut tree, &mut store, &mut runtime);
    assert_eq!(
        runtime.state(car_id).unwrap().accepted_value(),
        &UiValue::I64(2),
        "slides_per_page: 2.0 must yield 2 pages (not 4 from float-to-int fallback)"
    );

    // Swipe 40px (< 48px integer threshold, > 36px default) on active page-2 slide `s3` must NOT flip back.
    tree.layout(LayoutPass::new(ViewportMetrics::new([320.0, 240.0])));
    let s3 = tree.find_by_key(surface, "s3").unwrap();
    let center = crate::common::center(&tree, s3);
    let swipe = |dx: f32| {
        [
            PointerPhase::Down(PointerButton::Primary).at(PointerId::Touch(1), center),
            InputEvent::PointerMove {
                id: PointerId::Touch(1),
                point: [center[0] + dx, center[1]],
                delta: [dx, 0.0],
            },
            PointerPhase::Up(PointerButton::Primary)
                .at(PointerId::Touch(1), [center[0] + dx, center[1]]),
        ]
    };
    for ev in swipe(40.0) {
        runtime.dispatch(&mut tree, &mut store, surface, ev, Default::default());
    }
    assert_eq!(
        runtime.state(car_id).unwrap().accepted_value(),
        &UiValue::I64(2),
        "integer swipe_threshold: 48 must reject a 40px drag"
    );
    for ev in swipe(54.0) {
        runtime.dispatch(&mut tree, &mut store, surface, ev, Default::default());
    }
    assert_eq!(
        runtime.state(car_id).unwrap().accepted_value(),
        &UiValue::I64(1),
        "a 54px drag exceeds swipe_threshold: 48 and moves back to page 1"
    );

    // Verify descriptor catalog carries the newly closed parity props/ports/coercions.
    let tag = |name: &str| {
        CONTROL_TAGS
            .iter()
            .find(|spec| spec.tag == name)
            .unwrap_or_else(|| panic!("missing tag {name}"))
    };
    for overlay in [
        "dialog",
        "alert_dialog",
        "sheet",
        "drawer",
        "popover",
        "tooltip",
        "hover_card",
    ] {
        let spec = tag(overlay);
        assert!(
            spec.properties().any(|p| p.name == "scrim-color"),
            "{overlay} missing scrim-color property"
        );
        assert!(
            spec.ports().iter().any(|p| p.name == "dismiss"),
            "{overlay} missing dismiss port"
        );
        let desc = spec.descriptor("headless", 1, overlay);
        assert!(
            desc.effective_property("delay").is_some(),
            "{overlay} missing delay -> delay-ms coercion in descriptor"
        );
    }
    for menu in ["menu", "context_menu"] {
        let spec = tag(menu);
        assert!(
            spec.properties().any(|p| p.name == "close-on-select"),
            "{menu} missing close-on-select property"
        );
        assert!(
            spec.ports().iter().any(|p| p.name == "dismiss"),
            "{menu} missing dismiss port"
        );
    }
    assert!(
        tag("context_menu")
            .properties()
            .any(|p| p.name == "placement-point")
    );
    for name in ["base_button", "hold_button", "menu", "menu_item"] {
        assert!(
            tag(name).properties().any(|p| p.name == "arg"),
            "{name} missing arg property"
        );
    }
    let palette = tag("command_palette");
    assert!(palette.ports().iter().any(|p| p.name == "select"));
    assert!(palette.ports().iter().any(|p| p.name == "dismiss"));
}
