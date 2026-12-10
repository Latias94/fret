use fret_compiler::{CompileOptions, MemoryPackageFs, compile_package};
use fret_core::{
    SeatId, UiTree,
    behaviors::{Layer, LayerKind},
};
use fret_data::{
    DataStore, UiValue,
    omega::{OmegaBundle, OmegaMountOptions},
    parse_blueprint,
    patch::{MountOptions, patch_blueprint},
};
use fret_loader::MountProfile;

const SEATS: &str = r#"@fret(1)
component Panel() {
    col &panel @input_seat(.hud) {
        slot content { row }
    }
}
export component Main() {
    col &surface @input_seat(.hud) {
        row &inherited
        col &branch @input_seat(.player) {
            row &child
            row &override_seat @input_seat(.hud) { text("tip") }
            Panel() { fill content { row &projected } }
        }
        if false { row @input_seat(.inactive) }
    }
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
fn authored_seat_roles_inherit_through_components_and_rebind_live() {
    let program = parse_blueprint(SEATS).unwrap().compile(&[]).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = program
        .mount(&mut tree, &mut store, "Main", seats())
        .unwrap();
    let surface = mounted.named_node("surface").unwrap();
    let branch = mounted.named_node("branch").unwrap();
    let panel = tree.children(branch)[2];
    for (node, role, seat) in [
        (surface, "hud", SeatId(1)),
        (mounted.named_node("inherited").unwrap(), "hud", SeatId(1)),
        (branch, "player", SeatId(2)),
        (mounted.named_node("child").unwrap(), "player", SeatId(2)),
        (
            mounted.named_node("override_seat").unwrap(),
            "hud",
            SeatId(1),
        ),
        (panel, "hud", SeatId(1)),
        (tree.children(panel)[0], "hud", SeatId(1)),
    ] {
        assert_eq!(mounted.input_seat_role(node), Some(role), "{node:?}");
        assert_eq!(
            mounted.input_seat(&tree, &store, node),
            Some(seat),
            "{node:?}"
        );
    }
    mounted
        .set_input_role(&tree, &mut store, "player", SeatId(4))
        .unwrap();
    let child = mounted.named_node("child").unwrap();
    assert_eq!(mounted.input_seat(&tree, &store, child), Some(SeatId(4)));
}

#[test]
fn inactive_branches_validate_seat_roles_before_mount() {
    let program = parse_blueprint(SEATS).unwrap().compile(&[]).unwrap();
    let mut options = seats();
    options.input_roles.pop();
    let error = program
        .mount(&mut UiTree::new(), &mut DataStore::new(), "Main", options)
        .unwrap_err();
    assert!(
        error.to_string().contains("unknown input seat role"),
        "{error}"
    );
}

#[test]
fn reloading_seat_metadata_validates_roles_before_publication() {
    let program = parse_blueprint(SEATS).unwrap().compile(&[]).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = program
        .mount(&mut tree, &mut store, "Main", seats())
        .unwrap();
    let child = mounted.named_node("child").unwrap();
    let role = |name| {
        parse_blueprint(&SEATS.replace("@input_seat(.player)", &format!("@input_seat(.{name})")))
            .unwrap()
    };
    assert!(patch_blueprint(&mut tree, &mut store, &mut mounted, role("unknown")).is_err());
    assert_eq!(mounted.input_seat(&tree, &store, child), Some(SeatId(2)));
    patch_blueprint(&mut tree, &mut store, &mut mounted, role("hud")).unwrap();
    assert_eq!(mounted.named_node("child"), Some(child));
    assert_eq!(mounted.input_seat(&tree, &store, child), Some(SeatId(1)));
}

const FOCUS: &str = r#"@fret(1)
extern readonly extra: Bool = "extra"
export component Main() {
    col {
        row &memory @focus(remember: true) {
            button &memory_first
            button &memory_last
        }
        row &rover @focus(scope: .roving) {
            button &first @focus(right: &second, unavailable: .block)
            button &second
            if extra { button &inserted }
        }
        button &after
        row @focus(scope: .trap) {
            button &trapped_first
            button &trapped_last
        }
    }
}
"#;

#[test]
fn source_and_abi_v1_focus_policies_install_real_focus_scopes() {
    let source = OmegaBundle::compile_single_module(FOCUS).unwrap();
    let mut fs = MemoryPackageFs::new();
    fs.insert_text(
        "fret.toml",
        "[package]\nname = 'scope_app'\nversion = '1.0.0'\nrole = 'app'\nentry = 'main.fret'\n",
    );
    fs.insert_text("main.fret", FOCUS);
    let output = compile_package(&fs, "", None, &CompileOptions::default());
    let bytes = output
        .fretb
        .unwrap_or_else(|| panic!("{:#?}", output.diagnostics));
    assert!(bytes.starts_with(&fret_loader::FRETB_MAGIC));
    let abi = OmegaBundle::from_fretb(&bytes, &MountProfile::default()).unwrap();

    for program in [source, abi] {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let extra = store.path("extra");
        assert!(store.set(extra, UiValue::Bool(false)));
        let mut mounted = program
            .mount(
                "Main",
                &mut tree,
                &mut store,
                OmegaMountOptions {
                    extern_paths: &[extra],
                    ..Default::default()
                },
            )
            .unwrap();
        let root = mounted.root();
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
            "memory_last",
            "rover",
            "first",
            "second",
            "after",
            "trapped_first",
            "trapped_last",
        ]
        .map(|handle| mounted.named_node(handle).unwrap());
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
        assert!(store.set(extra, UiValue::Bool(true)));
        mounted.flush(&mut tree, &mut store).unwrap();
        let inserted = mounted.named_node("inserted").unwrap();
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
