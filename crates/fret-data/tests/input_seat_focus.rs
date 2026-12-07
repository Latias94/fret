use fret_core::{
    SeatId, UiTree,
    behaviors::{Layer, LayerKind},
};
use fret_data::{
    DataStore, SandboxPolicy, parse_blueprint,
    patch::{CompiledIr, CompiledModule, MountOptions, patch_blueprint},
    schema::EngineRegistryPins,
};

fn portable(program: &CompiledModule) -> std::sync::Arc<CompiledModule> {
    let digest = "0".repeat(64);
    let manifest = program
        .engine_schema_manifest(
            1,
            EngineRegistryPins {
                intrinsics: digest.clone(),
                codecs: digest.clone(),
                directives: digest.clone(),
                capabilities: digest.clone(),
                reflection: digest,
            },
        )
        .unwrap();
    let (ir, _) = program.compiled_ir().unwrap();
    let bytes = ir.to_fretb(&manifest, &[]).unwrap();
    CompiledIr::load_fretb(&bytes, &manifest, &[], &SandboxPolicy::trusted(), None).unwrap()
}

const SEATS: &str = r#"@fret(1)
    template Panel @input-seat(player) {
        box { key: "panel"; slot content; }
    }
    template Main @input-seat(hud) {
        box { key: "inherited"; }
        box @input-seat(player) {
            key: "player"
            button { key: "child"; }
            text @input-seat(hud) { key: "override"; value: "tip"; }
        }
        Panel @input-seat(hud) { slot content { button { key: "projected"; } } }
        if (false) { box @input-seat(inactive) {} }
    }
"#;

fn seats() -> MountOptions {
    MountOptions {
        input_roles: vec![
            ("hud".into(), SeatId(1)),
            ("player".into(), SeatId(2)),
            ("inactive".into(), SeatId(3)),
        ],
        ..MountOptions::default()
    }
}

#[test]
fn authored_seat_roles_inherit_through_templates_and_rebind_live() {
    let source = parse_blueprint(SEATS).unwrap().compile(&[]).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    for program in [source.clone(), portable(&source)] {
        let mut options = seats();
        options.input_roles.pop();
        let error = program
            .mount(&mut tree, &mut store, "Main", options)
            .unwrap_err();
        assert!(
            error.message.contains("unknown input seat role `inactive`"),
            "{error}"
        );
        let mounted = program
            .mount(&mut tree, &mut store, "Main", seats())
            .unwrap();
        let root = mounted.root();
        assert_eq!(mounted.input_seat_role(root), Some("hud"));
        assert_eq!(mounted.input_seat(&tree, &store, root), Some(SeatId(1)));
        for (key, role, seat) in [
            ("inherited", "hud", SeatId(1)),
            ("player", "player", SeatId(2)),
            ("child", "player", SeatId(2)),
            ("override", "hud", SeatId(1)),
            ("panel", "hud", SeatId(1)),
            ("projected", "hud", SeatId(1)),
        ] {
            let id = tree.find_by_key(root, key).unwrap();
            assert_eq!(mounted.input_seat_role(id), Some(role), "{key}");
            assert_eq!(mounted.input_seat(&tree, &store, id), Some(seat), "{key}");
        }
        mounted
            .set_input_role(&tree, &mut store, "player", SeatId(4))
            .unwrap();
        let child = tree.find_by_key(root, "child").unwrap();
        assert_eq!(mounted.input_seat(&tree, &store, child), Some(SeatId(4)));
    }
}

#[test]
fn reloading_seat_metadata_validates_roles_before_publication() {
    let source = parse_blueprint(SEATS).unwrap().compile(&[]).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = source
        .mount(&mut tree, &mut store, "Main", seats())
        .unwrap();
    let child = tree.find_by_key(mounted.root(), "child").unwrap();
    let role = |name| {
        parse_blueprint(&SEATS.replace(
            "box @input-seat(player)",
            &format!("box @input-seat({name})"),
        ))
        .unwrap()
    };
    assert!(patch_blueprint(&mut tree, &mut store, &mut mounted, role("unknown")).is_err());
    assert_eq!(mounted.input_seat(&tree, &store, child), Some(SeatId(2)));
    patch_blueprint(&mut tree, &mut store, &mut mounted, role("hud")).unwrap();
    assert_eq!(tree.find_by_key(mounted.root(), "child"), Some(child));
    assert_eq!(mounted.input_seat(&tree, &store, child), Some(SeatId(1)));
}

const FOCUS: &str = r#"@fret(1)
state extra: Bool = false

template Main {
    button { key: "start"; }
    box {
        key: "memory"
        @focus { scope: "remember"; }
        button { key: "memory-first"; }
        button { key: "memory-last"; }
    }
    box {
        key: "rover"
        @focus { scope: "roving"; }
        button &first { key: "first"; @focus { right: &second; unavailable: block; } }
        button &second { key: "second"; }
        if (extra) { button { key: "inserted"; } }
    }
    button { key: "after"; }
    box {
        @focus { scope: "trap"; }
        button { key: "trapped-first"; }
        button { key: "trapped-last"; }
    }
}
"#;

#[test]
fn source_and_portable_focus_policies_install_real_focus_scopes() {
    let source = parse_blueprint(FOCUS).unwrap().compile(&[]).unwrap();
    assert!(
        parse_blueprint(&FOCUS.replace("\"roving\"", "\"wrap\""))
            .unwrap_err()
            .message
            .contains("unimplemented focus scope policy `wrap`")
    );
    for program in [source.clone(), portable(&source)] {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut mounted = program
            .mount(&mut tree, &mut store, "Main", MountOptions::default())
            .unwrap();
        let root = mounted.root();
        let get = |key| tree.find_by_key(root, key).unwrap();
        let [
            memory,
            memory_last,
            rover,
            first,
            second,
            after,
            trapped_first,
            trapped_last,
        ] = [
            "memory",
            "memory-last",
            "rover",
            "first",
            "second",
            "after",
            "trapped-first",
            "trapped-last",
        ]
        .map(get);
        assert_eq!(tree.navigation_scope(first), rover);
        assert_eq!(tree.navigation_scope(memory_last), memory);
        assert!(tree.set_focus_in(root, memory_last));
        assert!(tree.set_focus_in(root, after));
        tree.open_layer(root, Layer::new(memory, LayerKind::Modal))
            .unwrap();
        assert_eq!(tree.focused(), Some(memory_last));
        assert!(tree.close_layer(memory));
        assert!(tree.set_focus_in(root, second));
        assert!(tree.tab_focus(root, false));
        assert_eq!(tree.focused(), Some(after));
        assert!(tree.tab_focus(root, true));
        assert_eq!(tree.focused(), Some(second));
        let extra = mounted.module_local_path(&store, rover, "extra").unwrap();
        assert!(store.set(extra, true.into()));
        mounted.flush(&mut tree, &mut store).unwrap();
        let inserted = tree.find_by_key(root, "inserted").unwrap();
        assert!(tree.set_focus_in(root, inserted));
        assert!(tree.tab_focus(root, false));
        assert_eq!(tree.focused(), Some(after));
        assert!(tree.tab_focus(root, true));
        assert_eq!(tree.focused(), Some(inserted));
        assert!(tree.set_focus_in(root, trapped_last));
        assert!(tree.tab_focus(root, false));
        assert_eq!(tree.focused(), Some(trapped_first));
    }
}
