use fret_compiler::{CompileOptions, MemoryPackageFs, Severity};
use fret_core::input::{KeyCode, KeyStroke, Modifiers};
use fret_core::layout::{AxisSizing, DisplayMode, LayoutPass, Length, ViewportMetrics};
use fret_core::semantics::{SemanticsFlags, SemanticsRole};
use fret_core::{
    ChangeSource, CommitPolicy, EditMode, EditPhase, EventKind, InputEvent, NodeKind, PseudoState,
    UiAction, UiTree, ValueEdit,
};
use fret_data::{
    DataStore, UiValue,
    omega::{MountedOmegaBundle, OmegaBundle, OmegaLoadError, OmegaMountOptions},
};
use fret_loader::{EntryPortKind, NominalTypeKind, blake3_64, blake3_128};
use fret_render::{Color, TextureId};

fn bundle(source: &str) -> OmegaBundle {
    OmegaBundle::compile_single_module(source).unwrap_or_else(|error| panic!("{error:#?}"))
}

fn assert_error(source: &str, code: &str, at: &str) {
    let Err(OmegaLoadError::Compile(diagnostics)) = OmegaBundle::compile_single_module(source)
    else {
        panic!("expected a source diagnostic: {source}");
    };
    assert!(
        diagnostics.iter().any(|diagnostic| {
            diagnostic.severity == Severity::Error
                && diagnostic.code == code
                && diagnostic
                    .span
                    .is_some_and(|(start, end)| source[start as usize..end as usize].contains(at))
        }),
        "{code} at {at}: {diagnostics:#?}"
    );
}

fn text(tree: &UiTree, node: fret_core::NodeId) -> &str {
    tree.text_content(node).unwrap().as_str()
}

fn output<'a>(mount: &'a MountedOmegaBundle, name: &str) -> &'a UiValue {
    let port = mount
        .entry_ports()
        .iter()
        .find(|port| {
            port.port_kind == EntryPortKind::Out
                && port.port_name_hash == blake3_64(name.as_bytes())
        })
        .unwrap();
    mount.output(port.port_id).unwrap()
}

#[test]
fn a_component_retains_its_root_while_paint_and_action_arguments_change() {
    let bundle = bundle(
        r#"@fret(1)
extern readonly outlined: Bool
extern readonly item: Int
action submit(Int)
action rename(Int)
component Control(title: String = "Proceed", outlined: Bool, payload: Int, ...root: Props<Layout>) wraps headless::Button {
    event activate(Int)
    button(w: 52px, ...root, bg: outlined ? #ff0000 : #00000000, role: .button) {
        on click => emit self::activate(payload)
        text(title)
    }
}
export component Main() {
    Control &control(outlined: outlined, payload: item, h: 32px) {
        on activate(payload) => {
            if outlined { emit submit(payload) }
            else { emit rename(payload) }
        }
    }
    button &peer { text("Peer") }
}
"#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let outlined = store.path("outlined");
    let item = store.path("item");
    assert!(store.set(outlined, true.into()));
    assert!(store.set(item, 17_i64.into()));
    let mut mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            OmegaMountOptions {
                extern_paths: &[outlined, item],
                actions: &["submit", "rename"],
                ..Default::default()
            },
        )
        .unwrap();
    let root = mount.root();
    let button = mount.named_node("control").unwrap();
    let peer = mount.named_node("peer").unwrap();
    let [caption]: [_; 1] = tree.children(button).try_into().unwrap();
    assert_eq!(text(&tree, caption), "Proceed");
    assert_eq!(
        tree.style(button).unwrap().h,
        Some(AxisSizing::Fixed(Length::Px(32.0)))
    );
    assert_eq!(
        tree.style(button).unwrap().background,
        Color::from_srgb8(255, 0, 0, 255)
    );

    tree.clear_dirty();
    assert!(store.set(outlined, false.into()));
    assert!(store.set(item, 29_i64.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.children(root), &[button, peer]);
    assert_eq!(tree.children(button), &[caption]);
    assert!(!tree.dirty_nodes().contains(&peer));
    assert_eq!(tree.style(button).unwrap().background, Color::TRANSPARENT);
    assert_eq!(
        tree.style(button).unwrap().w,
        Some(AxisSizing::Fixed(Length::Px(52.0)))
    );

    for (outline, payload, name, origin) in [
        (true, 17, "submit", ChangeSource::Programmatic),
        (false, 29, "rename", ChangeSource::Keyboard),
    ] {
        let _ = store.set(outlined, outline.into());
        let _ = store.set(item, UiValue::I64(payload));
        mount.flush(&mut tree, &mut store).unwrap();
        assert!(tree.trigger(button, &EventKind::Click, origin));
        let actions: Vec<_> = store
            .publish_frame(&mut tree, [])
            .unwrap()
            .into_actions()
            .collect();
        assert!(
            matches!(actions.as_slice(),
                [UiAction::Trigger { action, payload: Some(UiValue::I64(value)), .. }]
                if *value == payload && store.action_interner().resolve(*action) == Some(name)
            ),
            "{actions:?}"
        );
    }
    assert_eq!(
        tree.semantic_node(button).unwrap().role,
        SemanticsRole::Button
    );
}

// Stroke geometry belongs to the SVG resource. The authored icon selects a typed
// asset, and the host supplies its rasterized texture by the verified digest.
const RING: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M4 4H20V20H4Z M8 8H16V16H8Z" fill-rule="evenodd"/></svg>"#;
const LINE: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="5 8 20 10"><path d="M5 8H25 M5 18H25" stroke="black" fill="none" stroke-width="2" stroke-linecap="square" stroke-linejoin="bevel"/></svg>"#;

fn icon_bundle(source: &str) -> OmegaBundle {
    let mut fs = MemoryPackageFs::new();
    fs.insert_text("fret.toml", "[package]\nname = 'icons'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/main.fret'\n[assets]\ninclude = ['assets/*.svg']\n");
    fs.insert_text("src/main.fret", source);
    fs.insert_text("assets/ring.svg", RING);
    fs.insert_text("assets/line.svg", LINE);
    OmegaBundle::compile_package(&fs, "", None, &CompileOptions::default()).unwrap()
}

fn icon_id(bundle: &OmegaBundle, path: &str, svg: &str) -> u32 {
    let id = (0..bundle.asset_count())
        .find(|&id| bundle.string(bundle.asset(id).unwrap().path_id) == Some(path))
        .unwrap();
    let asset = bundle.asset(id).unwrap();
    assert_eq!(asset.kind, 1);
    assert_eq!(asset.digest, blake3_128(svg.as_bytes()));
    assert_eq!(asset.byte_len as usize, svg.len());
    id
}

#[test]
fn icon_assets_and_paint_follow_bindings_and_reload() {
    let source = r#"@fret(1)
extern readonly use_line: Bool
extern readonly alpha: Ratio
const ring: AssetRef<Icon> = "assets/ring.svg"
const line: AssetRef<Icon> = "assets/line.svg"
export component Main() {
    out selected: AssetRef<Icon> = use_line ? line : ring
    icon &glyph(use_line ? line : ring, opacity: alpha, size: 24px)
}
"#;
    let bundle = icon_bundle(source);
    assert_eq!(bundle.asset_count(), 2);
    let ring = icon_id(&bundle, "assets/ring.svg", RING);
    let line = icon_id(&bundle, "assets/line.svg", LINE);
    let textures = [
        (bundle.asset(ring).unwrap().digest, TextureId(1)),
        (bundle.asset(line).unwrap().digest, TextureId(2)),
    ];
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let use_line = store.path("use_line");
    let alpha = store.path("alpha");
    assert!(store.set(use_line, false.into()));
    assert!(store.set(alpha, 0.5.into()));
    let paths = [use_line, alpha];
    let options = OmegaMountOptions {
        extern_paths: &paths,
        textures: &textures,
        ..Default::default()
    };
    let mut mount = bundle
        .mount("Main", &mut tree, &mut store, options)
        .unwrap();
    let glyph = mount.named_node("glyph").unwrap();
    let inspect = |tree: &UiTree, mount: &MountedOmegaBundle, id: u32, texture, opacity| {
        assert_eq!(mount.named_node("glyph"), Some(glyph));
        assert_eq!(output(mount, "selected"), &UiValue::U64(u64::from(id)));
        assert_eq!(tree.style(glyph).unwrap().opacity, opacity);
        assert!(
            matches!(tree.kind(glyph), Some(NodeKind::Sprite { texture: actual, .. }) if *actual == texture)
        );
    };
    inspect(&tree, &mount, ring, TextureId(1), 0.5);
    assert!(store.set(use_line, true.into()));
    assert!(store.set(alpha, 0.75.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    inspect(&tree, &mount, line, TextureId(2), 0.75);
    let restyled = icon_bundle(&source.replace("opacity: alpha", "opacity: 0.25"));
    mount
        .reload(&restyled, "Main", &mut tree, &mut store, options)
        .unwrap();
    inspect(&tree, &mount, line, TextureId(2), 0.25);
    mount
        .reload(&bundle, "Main", &mut tree, &mut store, options)
        .unwrap();
    inspect(&tree, &mount, line, TextureId(2), 0.75);
}

#[test]
fn authored_icons_share_literal_and_bound_asset_identity() {
    let bundle = icon_bundle(
        r#"@fret(1)
extern readonly glyph: AssetRef<Icon>
export component Main() {
    icon &literal("assets/line.svg", size: 24px)
    icon &bound(glyph, size: 24px)
}
"#,
    );
    let line = icon_id(&bundle, "assets/line.svg", LINE);
    let ring = icon_id(&bundle, "assets/ring.svg", RING);
    let textures = [
        (bundle.asset(line).unwrap().digest, TextureId(1)),
        (bundle.asset(ring).unwrap().digest, TextureId(2)),
    ];
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let glyph = store.path("glyph");
    assert!(store.set(glyph, UiValue::U64(u64::from(line))));
    let mut mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            OmegaMountOptions {
                extern_paths: &[glyph],
                textures: &textures,
                ..Default::default()
            },
        )
        .unwrap();
    let literal = mount.named_node("literal").unwrap();
    let bound = mount.named_node("bound").unwrap();
    assert!(matches!(
        tree.kind(literal),
        Some(NodeKind::Sprite {
            texture: TextureId(1),
            ..
        })
    ));
    assert_eq!(tree.kind(bound), tree.kind(literal));
    assert!(store.set(glyph, UiValue::U64(u64::from(ring))));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(mount.named_node("bound"), Some(bound));
    assert!(matches!(
        tree.kind(literal),
        Some(NodeKind::Sprite {
            texture: TextureId(1),
            ..
        })
    ));
    assert!(matches!(
        tree.kind(bound),
        Some(NodeKind::Sprite {
            texture: TextureId(2),
            ..
        })
    ));
}

#[test]
fn icon_rejects_an_incompatible_asset_type() {
    assert_error(
        r#"@fret(1)
extern readonly photo: AssetRef<Image>
export component Main() { icon(photo) }
"#,
        "E205",
        "photo",
    );
}

#[test]
fn mixed_named_and_default_slots_keep_caller_scope_and_bind_scoped_arguments() {
    let bundle = bundle(
        r#"@fret(1)
extern readonly caller: String
component Panel(value: String = "component") {
    col {
        slot
        slot footer(item: value) { text("No footer") }
    }
}
export component Main() {
    Panel &with_footer() {
        fill footer(item: supplied) { text(f"{supplied}: {caller}") }
        text(caller)
    }
    Panel &without_footer(value: "another")
}
"#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let caller = store.path("caller");
    assert!(store.set(caller, "outside".into()));
    let mut mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            OmegaMountOptions {
                extern_paths: &[caller],
                ..Default::default()
            },
        )
        .unwrap();
    let with_footer = mount.named_node("with_footer").unwrap();
    let without_footer = mount.named_node("without_footer").unwrap();
    let [body, footer]: [_; 2] = tree.children(with_footer).try_into().unwrap();
    let [empty]: [_; 1] = tree.children(without_footer).try_into().unwrap();
    assert_eq!(text(&tree, body), "outside");
    assert_eq!(text(&tree, footer), "component: outside");
    assert_eq!(text(&tree, empty), "No footer");
    assert!(store.set(caller, "updated".into()));
    tree.clear_dirty();
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.children(with_footer), &[body, footer]);
    assert_eq!(text(&tree, body), "updated");
    assert_eq!(text(&tree, footer), "component: updated");
    assert!(!tree.dirty_nodes().contains(&empty));
}

#[test]
fn explicit_parameter_contract_rejects_unknown_arguments() {
    let source = r#"@fret(1)
component Panel(title: String = "Summary") { text(title) }
export component Main() { Panel(titel: "Typo") }
"#;
    bundle(&source.replace("titel:", "title:"));
    assert_error(source, "E408", "titel");
}

#[test]
fn forwarded_arguments_check_the_final_receivers_parameter_type() {
    let source = |kind, argument| {
        format!(
            r#"@fret(1)
extern name: String = "document.name"
component Inner(value: Number) {{ text(f"{{value}}") }}
component Wrapper(inout! value: {kind}) {{ Inner(value: value) }}
export component Main() {{ Wrapper({argument}) }}
"#
        )
    };
    assert_error(&source("String", "value <=> name"), "E205", "value");
    bundle(
        &source("Number", "value <=> amount")
            .replace("extern name: String", "extern amount: Number"),
    );
}

#[test]
fn same_name_parameter_forwarding_checks_the_receiving_type() {
    let source = |parameter, inner, argument| {
        format!(
            r#"@fret(1)
extern name: String = "document.name"
extern number: Number = "document.number"
component Inner(value: Number) {{ text(f"{{value}}") }}
component Wrapper({parameter}) {{ Inner(value: {inner}) }}
export component Main() {{ Wrapper({argument}) }}
"#
        )
    };
    for (parameter, inner, argument, code, at) in [
        (
            "inout value: Number = 0.0",
            "value",
            r#"value: "wrong""#,
            "E205",
            "wrong",
        ),
        (
            "inout value: Number = 0.0",
            "value",
            "value <=> name",
            "E407",
            "name",
        ),
        ("value: Int", "value", "value: 2.5", "E205", "2.5"),
    ] {
        assert_error(&source(parameter, inner, argument), code, at);
    }
    for (parameter, inner, argument) in [
        ("inout value: Number = 0.0", "value", "value <=> number"),
        ("value: Int", "value", "value: 2"),
        ("inout! value: String", "1.0", "value <=> name"),
        ("inout! value: String", "number", "value <=> name"),
    ] {
        bundle(&source(parameter, inner, argument));
    }
}

#[test]
fn an_authored_modal_traps_focus_and_dismisses_through_its_binding() {
    let bundle = bundle(
        r#"@fret(1)
extern open: Bool
extern readonly message: String?
computed caption: String = message ?? "default"
export component Main() wraps headless::AlertDialog {
    out opened: Bool = open
    stack &surface(w: 200px, h: 160px) @portal_host(space: .local, clip: .panel, modal: .local) {
        button &trigger(w: 80px, h: 20px) as part trigger { text("Open") }
        if open {
            col &popup(w: 100px, h: 60px) @portal(to: &surface) @anchor_to(&trigger, placement: .bottom_start) @focus(scope: .trap, remember: true) as part content {
                on dismiss => emit write_intent(open, false)
                button &accept(w: 30px, h: 20px) as part safe_action { text("OK") }
                text &label(caption)
            }
        }
    }
}
"#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let open = store.path("open");
    let message = store.path("message");
    assert!(store.set(open, false.into()));
    assert!(store.set(message, "initial".into()));
    let mut mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            OmegaMountOptions {
                extern_paths: &[open, message],
                ..Default::default()
            },
        )
        .unwrap();
    let root = mount.root();
    let surface = mount.named_node("surface").unwrap();
    let trigger = mount.named_node("trigger").unwrap();
    let popup = mount.named_node("popup").unwrap();
    let accept = mount.named_node("accept").unwrap();
    let label = mount.named_node("label").unwrap();
    let layout =
        |tree: &mut UiTree| tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 160.0])));
    layout(&mut tree);
    tree.set_focus(Some(trigger));
    assert_eq!(tree.focused(), Some(trigger));
    assert!(tree.semantic_flags(label).contains(SemanticsFlags::HIDDEN));
    let before = tree.kind(label).cloned();
    assert!(store.set(message, "pending".into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.kind(label), before.as_ref());
    assert!(store.set(open, true.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    layout(&mut tree);
    assert_eq!(tree.portal_host(popup).unwrap().panel(), surface);
    assert_eq!(tree.layer_surface(popup), Some(root));
    assert_eq!(tree.focused(), Some(accept));
    assert_eq!(text(&tree, label), "pending");
    assert!(tree.pseudo_state(popup).contains(PseudoState::OPEN));
    let bounds = tree.visual_bounds(trigger).unwrap();
    assert!(tree.visual_bounds(popup).unwrap().y >= bounds.y + bounds.height);
    assert!(
        tree.dispatch(
            root,
            InputEvent::KeyDown {
                stroke: KeyStroke::logical(KeyCode::Escape, Modifiers::default()),
                repeat: false,
            },
            Default::default()
        )
        .consumed
    );
    let attempt = tree.drain_dismiss_attempts().next().unwrap();
    assert!(tree.resolve_dismiss_attempt(attempt, true));
    let actions: Vec<_> = store
        .publish_frame(&mut tree, [])
        .unwrap()
        .into_actions()
        .collect();
    let [
        UiAction::SetPath {
            path,
            mode: EditMode::Absolute(value),
            ..
        },
    ] = actions.as_slice()
    else {
        panic!("expected one dismissal write: {actions:?}");
    };
    assert_eq!((*path, value), (open, &UiValue::Bool(false)));
    assert!(store.set(*path, value.clone()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.layer_surface(popup), None);
    assert_eq!(tree.focused(), Some(trigger));
    assert!(tree.semantic_flags(label).contains(SemanticsFlags::HIDDEN));
}

#[test]
fn parked_caption_catches_up_when_its_own_display_binding_reveals_it() {
    for shared_reader in [false, true] {
        let source = format!(
            r#"@fret(1)
extern readonly visible: Bool
extern readonly message: String?
computed caption: String = message ?? "empty"
export component Main() {{
    {}
    col &branch(display: visible ? .auto : .none) {{ text &parked(caption) }}
}}
"#,
            if shared_reader {
                "out shared_caption: String = caption"
            } else {
                ""
            }
        );
        let bundle = bundle(&source);
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let visible = store.path("visible");
        let message = store.path("message");
        assert!(store.set(visible, false.into()));
        assert!(store.set(message, "first".into()));
        let mut mount = bundle
            .mount(
                "Main",
                &mut tree,
                &mut store,
                OmegaMountOptions {
                    extern_paths: &[visible, message],
                    ..Default::default()
                },
            )
            .unwrap();
        let branch = mount.named_node("branch").unwrap();
        let parked = mount.named_node("parked").unwrap();
        let before = tree.kind(parked).cloned();
        assert_eq!(tree.style(branch).unwrap().display_mode, DisplayMode::None);
        assert!(store.set(message, "while hidden".into()));
        tree.clear_dirty();
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(tree.kind(parked), before.as_ref());
        assert!(!tree.dirty_nodes().contains(&parked));
        if shared_reader {
            assert_eq!(
                output(&mount, "shared_caption"),
                &UiValue::from("while hidden")
            );
        }
        assert!(store.set(message, "latest".into()));
        assert!(store.set(visible, true.into()));
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(mount.named_node("parked"), Some(parked));
        assert_eq!(tree.style(branch).unwrap().display_mode, DisplayMode::Auto);
        assert_eq!(text(&tree, parked), "latest");
        if shared_reader {
            assert_eq!(output(&mount, "shared_caption"), &UiValue::from("latest"));
        }
    }
}

#[test]
fn an_edit_projects_back_to_one_dotted_key_row_without_reexpanding_siblings() {
    let bundle = bundle(
        r#"@fret(1)
struct Meta { id: Int }
struct Entry { meta: Meta; name: String }
extern rows: List<Entry>
export component Main() {
    for row, index in rows key row.meta.id {
        col {
            text(f"Row {index}")
            text_input(value <=> rows[index].name)
        }
    }
}
"#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let rows = store.path("rows");
    let row = |id, name: &str| {
        UiValue::Object(
            std::collections::BTreeMap::from([
                (
                    "meta".into(),
                    UiValue::Object(
                        std::collections::BTreeMap::from([("id".into(), UiValue::I64(id))]).into(),
                    ),
                ),
                ("name".into(), name.into()),
            ])
            .into(),
        )
    };
    assert!(store.set(rows, UiValue::List([row(5, "old"), row(6, "peer")].into())));
    let entry_type = (32..32768)
        .find(|&ty| {
            bundle.nominal_kind(ty) == Some(NominalTypeKind::Struct)
                && bundle.child_count(ty) == Some(2)
        })
        .unwrap();
    let meta_type = bundle.child_type(entry_type, 0).unwrap();
    let fields: &[(u16, &[&str])] = &[(entry_type, &["meta", "name"]), (meta_type, &["id"])];
    let mut mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            OmegaMountOptions {
                extern_paths: &[rows],
                record_fields: fields,
                ..Default::default()
            },
        )
        .unwrap();
    let [first, second]: [_; 2] = tree.children(mount.root()).try_into().unwrap();
    let [index, target]: [_; 2] = tree.children(first).try_into().unwrap();
    assert_eq!(text(&tree, index), "Row 0");
    assert_eq!(text(&tree, target), "old");
    assert!(tree.edit_bound_value(
        target,
        "value",
        ValueEdit {
            mode: EditMode::Absolute("new".into()),
            phase: EditPhase::Commit,
            trigger: CommitPolicy::Change,
            source_kind: ChangeSource::Keyboard,
        }
    ));
    let edits: Vec<_> = store
        .publish_frame(&mut tree, [])
        .unwrap()
        .into_actions()
        .collect();
    let [
        UiAction::SetPath {
            path,
            mode: EditMode::Absolute(value),
            ..
        },
    ] = edits.as_slice()
    else {
        panic!("expected one projected write: {edits:?}");
    };
    assert_eq!(store.row_source_path(*path), rows);
    assert!(store.set(*path, value.clone()));
    tree.clear_dirty();
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(text(&tree, target), "new");
    assert_eq!(tree.children(mount.root()), &[first, second]);
    assert!(!tree.dirty_nodes().contains(&second));
    assert_eq!(
        store.get(rows),
        Some(&UiValue::List([row(5, "new"), row(6, "peer")].into()))
    );
}
