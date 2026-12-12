#![cfg(feature = "source")]

use fret_compiler::{CompileOptions, MemoryPackageFs};
use fret_core::{
    ChangeSource, CursorIcon, EventKind, NodeId, SeatId, TransactionId, UiAction, UiTree,
    input::AuthoredEventInput, semantics::SemanticsFlags,
};
use fret_data::{
    DataStore, PathPrivacy, UiValue,
    patch::EventRoute,
    runtime::{BundleMountOptions, FretBundle, ModArchive},
};
use fret_loader::MountProfile;

fn compile_app(source: &str) -> FretBundle {
    FretBundle::compile_single_module(source)
        .unwrap_or_else(|error| panic!("compile failed: {error:?}"))
}

fn node_text(tree: &UiTree, node: NodeId) -> &str {
    tree.text_content(node)
        .map(|value| value.as_str())
        .unwrap_or("")
}

fn dispatch_click(
    tree: &mut UiTree,
    store: &mut DataStore,
    mount: &fret_data::runtime::MountedBundle,
    node: NodeId,
) -> Vec<UiAction> {
    let event = EventKind::Click;
    let route = EventRoute::Authored(
        tree.authored_handler(node, &event)
            .expect("expected click route on node"),
    );
    let surface = tree.surface_origin(mount.root());
    assert!(route.dispatch(
        tree,
        node,
        node,
        &event,
        AuthoredEventInput {
            source_kind: ChangeSource::Programmatic,
            seat: SeatId::PRIMARY,
            surface,
            tx: TransactionId::allocate(),
            point: None,
            command_context: None,
            payload: None,
        },
    ));
    store
        .publish_frame(tree, [])
        .unwrap()
        .actions
        .into_iter()
        .map(|published| published.action)
        .collect()
}

fn build_cur_bytes(width: u8, height: u8) -> Vec<u8> {
    let payload = [0u8; 8];
    let mut bytes = Vec::with_capacity(6 + 16 + payload.len());
    // ICONDIR: reserved(0), type(2 = CUR), count(1)
    bytes.extend_from_slice(&[0x00, 0x00, 0x02, 0x00, 0x01, 0x00]);
    // ICONDIRENTRY (16 bytes): w, h, color_count, reserved, hotspot_x(2), hotspot_y(2), size(4), offset(4)
    bytes.push(width);
    bytes.push(height);
    bytes.push(0);
    bytes.push(0);
    bytes.extend_from_slice(&4u16.to_le_bytes());
    bytes.extend_from_slice(&4u16.to_le_bytes());
    bytes.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&22u32.to_le_bytes());
    bytes.extend_from_slice(&payload);
    bytes
}

fn build_vp8_lossy_bytes(width: u16, height: u16) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(30);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&22u32.to_le_bytes());
    bytes.extend_from_slice(b"WEBPVP8 ");
    bytes.extend_from_slice(&10u32.to_le_bytes());
    bytes.extend_from_slice(&[0x00, 0x00, 0x00, 0x9d, 0x01, 0x2a]);
    bytes.extend_from_slice(&width.to_le_bytes());
    bytes.extend_from_slice(&height.to_le_bytes());
    bytes
}

fn build_vp8l_lossless_bytes(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(25);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&17u32.to_le_bytes());
    bytes.extend_from_slice(b"WEBPVP8L");
    bytes.extend_from_slice(&5u32.to_le_bytes());
    bytes.push(0x2f);
    let packed = (width - 1) | ((height - 1) << 14);
    bytes.extend_from_slice(&packed.to_le_bytes());
    bytes
}

fn build_vp8x_extended_bytes(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(30);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&22u32.to_le_bytes());
    bytes.extend_from_slice(b"WEBPVP8X");
    bytes.extend_from_slice(&10u32.to_le_bytes());
    bytes.extend_from_slice(&0u32.to_le_bytes());
    let w = width - 1;
    let h = height - 1;
    bytes.extend_from_slice(&[
        (w & 0xff) as u8,
        ((w >> 8) & 0xff) as u8,
        ((w >> 16) & 0xff) as u8,
        (h & 0xff) as u8,
        ((h >> 8) & 0xff) as u8,
        ((h >> 16) & 0xff) as u8,
    ]);
    bytes
}

#[test]
fn secret_input_and_textarea_two_way_writebacks_and_masking_do_not_leak() {
    let bundle = compile_app(
        r#"@fret(1)
extern secret password: String = "auth.password"
extern secret note: String = "auth.note"

export component Vault() {
    col {
        text_input &pw(value <=> password, w: 180dp, h: 32dp)
        text_area &notes(value <=> note, w: 180dp, h: 72dp)
        text &body_secret(w: 180dp, h: 20dp) {
            when true {
                text: password
            }
        }
    }
}
"#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let pw_path = store.path("auth.password");
    let note_path = store.path("auth.note");
    assert!(store.set(pw_path, UiValue::from("hunter2-top-secret")));
    assert!(store.set(note_path, UiValue::from("recovery-seed-phrase")));
    assert!(store.set_privacy(pw_path, PathPrivacy::Secret));
    assert!(store.set_privacy(note_path, PathPrivacy::Secret));

    let mounted = bundle
        .mount(
            "Vault",
            &mut tree,
            &mut store,
            BundleMountOptions {
                extern_paths: &[pw_path, note_path],
                capture_properties: true,
                ..Default::default()
            },
        )
        .unwrap();

    let pw = mounted.named_node("pw").unwrap();
    let notes = mounted.named_node("notes").unwrap();
    let body_secret = mounted.named_node("body_secret").unwrap();

    // Both editors and the body-property text sink carry SECRET flags.
    assert!(tree.semantic_flags(pw).contains(SemanticsFlags::SECRET));
    assert!(tree.semantic_flags(notes).contains(SemanticsFlags::SECRET));
    assert!(
        tree.semantic_flags(body_secret)
            .contains(SemanticsFlags::SECRET)
    );
    assert_eq!(node_text(&tree, body_secret), "••••");

    // Two-way `<->` writebacks connect to the secret host paths.
    let pw_write = mounted
        .node_write_binding(pw, "value")
        .expect("secret text_input must connect <-> writeback");
    assert_eq!(pw_write.path, pw_path);
    let note_write = mounted
        .node_write_binding(notes, "value")
        .expect("secret text_area must connect <-> writeback");
    assert_eq!(note_write.path, note_path);

    // Zero plaintext leakage to public store, captured property inspection, or debug formatting.
    assert!(store.public_value(pw_path).is_none());
    assert!(store.public_value(note_path).is_none());
    let debug_dump = format!("{mounted:?}");
    assert!(!debug_dump.contains("hunter2-top-secret"));
    assert!(!debug_dump.contains("recovery-seed-phrase"));
    for node in [pw, notes, body_secret] {
        let trace: Vec<_> = mounted
            .style_trace(&tree, &store, node)
            .into_iter()
            .flatten()
            .collect();
        let serialized = format!("{trace:?}");
        assert!(!serialized.contains("hunter2-top-secret"));
        assert!(!serialized.contains("recovery-seed-phrase"));
    }
}

#[test]
fn secret_event_emit_set_and_secret_struct_public_field_mutation() {
    let bundle = compile_app(
        r#"@fret(1)
struct Creds {
    username: String
    passcode: Secret<String>
}
extern secret token: String = "auth.token"
action submit_secret(Secret<String>) = "submit_secret"
action submit_creds(Creds) = "submit_creds"

export component Login() {
    state creds: Creds = { username: "alice", passcode: token }
    col {
        text &user(creds.username, w: 160dp, h: 20dp)
        text &masked(creds.passcode, w: 160dp, h: 20dp)
        frame &rename_btn(w: 100dp, h: 32dp) {
            on click => {
                set creds.username = "bob"
            }
        }
        frame &submit_token_btn(w: 100dp, h: 32dp) {
            on click => {
                emit submit_secret(token)
            }
        }
        frame &submit_creds_btn(w: 100dp, h: 32dp) {
            on click => {
                emit submit_creds(creds)
            }
        }
    }
}
"#,
    );

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let token_path = store.path("auth.token");
    assert!(store.set(token_path, UiValue::from("s3cr3t-tok-99")));
    assert!(store.set_privacy(token_path, PathPrivacy::Secret));

    let mut mounted = bundle
        .mount(
            "Login",
            &mut tree,
            &mut store,
            BundleMountOptions {
                extern_paths: &[token_path],
                actions: &["submit_secret", "submit_creds"],
                capture_properties: true,
                ..Default::default()
            },
        )
        .unwrap();

    let user = mounted.named_node("user").unwrap();
    let masked = mounted.named_node("masked").unwrap();
    assert_eq!(node_text(&tree, user), "alice");
    assert_eq!(node_text(&tree, masked), "••••");
    assert!(tree.semantic_flags(masked).contains(SemanticsFlags::SECRET));

    // Mutate the public field `creds.username` on a TAINT_CONTAINS_SECRET struct state.
    let rename_btn = mounted.named_node("rename_btn").unwrap();
    let actions = dispatch_click(&mut tree, &mut store, &mounted, rename_btn);
    assert!(actions.is_empty());
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(node_text(&tree, user), "bob");
    assert_eq!(node_text(&tree, masked), "••••");

    // Emit an action carrying ACTION_FLAG_HAS_SECRET_FIELD (`Secret<String>`).
    let submit_token_btn = mounted.named_node("submit_token_btn").unwrap();
    let token_actions = dispatch_click(&mut tree, &mut store, &mounted, submit_token_btn);
    assert_eq!(token_actions.len(), 1);
    match &token_actions[0] {
        UiAction::Trigger {
            action, payload, ..
        } => {
            assert_eq!(
                store.action_interner().resolve(*action),
                Some("submit_secret")
            );
            assert_eq!(payload.as_ref(), Some(&UiValue::from("s3cr3t-tok-99")));
        }
        other => panic!("expected Trigger action, got {other:?}"),
    }

    // Emit the updated secret-containing struct (`bob` + intact secret passcode).
    let submit_creds_btn = mounted.named_node("submit_creds_btn").unwrap();
    let creds_actions = dispatch_click(&mut tree, &mut store, &mounted, submit_creds_btn);
    assert_eq!(creds_actions.len(), 1);
    match &creds_actions[0] {
        UiAction::Trigger {
            action, payload, ..
        } => {
            assert_eq!(
                store.action_interner().resolve(*action),
                Some("submit_creds")
            );
            assert_eq!(
                payload.as_ref(),
                Some(&UiValue::List(
                    vec![UiValue::from("bob"), UiValue::from("s3cr3t-tok-99")].into()
                ))
            );
        }
        other => panic!("expected Trigger action, got {other:?}"),
    }

    // Secret must never appear in debug output or captured property samples.
    assert!(!format!("{mounted:?}").contains("s3cr3t-tok-99"));
    for node in [user, masked, rename_btn, submit_token_btn, submit_creds_btn] {
        let trace: Vec<_> = mounted
            .style_trace(&tree, &store, node)
            .into_iter()
            .flatten()
            .collect();
        assert!(!format!("{trace:?}").contains("s3cr3t-tok-99"));
    }
}

#[test]
fn secret_wraps_component_event_forwards_secret_without_leaking() {
    let bundle = compile_app(
        r#"@fret(1)
extern secret pin: String = "auth.pin"
action submit_pin(Secret<String>) = "submit_pin"

component SecretButton(code: Secret<String>) {
    event confirmed(Secret<String>)
    frame &trigger(w: 80dp, h: 32dp) {
        on click => {
            emit confirmed(code)
        }
    }
}

export component PinPad() {
    col {
        SecretButton(code: pin) {
            on confirmed(secret_code) => {
                emit submit_pin(secret_code)
            }
        }
    }
}
"#,
    );

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let pin_path = store.path("auth.pin");
    assert!(store.set(pin_path, UiValue::from("8421")));
    assert!(store.set_privacy(pin_path, PathPrivacy::Secret));

    let mounted = bundle
        .mount(
            "PinPad",
            &mut tree,
            &mut store,
            BundleMountOptions {
                extern_paths: &[pin_path],
                actions: &["submit_pin"],
                ..Default::default()
            },
        )
        .unwrap();

    let trigger = tree
        .node_ids()
        .find(|&id| tree.authored_handler(id, &EventKind::Click).is_some())
        .expect("SecretButton click route");
    let actions = dispatch_click(&mut tree, &mut store, &mounted, trigger);
    assert_eq!(actions.len(), 1);
    match &actions[0] {
        UiAction::Trigger {
            action, payload, ..
        } => {
            assert_eq!(store.action_interner().resolve(*action), Some("submit_pin"));
            assert_eq!(payload.as_ref(), Some(&UiValue::from("8421")));
        }
        other => panic!("expected Trigger action, got {other:?}"),
    }
    assert!(store.public_value(pin_path).is_none());
}

#[test]
fn cur_cursor_asset_and_webp_vp8_vp8l_vp8x_compile_pack_and_mount_e2e() {
    let cur = build_cur_bytes(32, 32);
    let vp8 = build_vp8_lossy_bytes(64, 48);
    let vp8l = build_vp8l_lossless_bytes(32, 16);
    let vp8x = build_vp8x_extended_bytes(48, 24);
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path d="M0 0h16v16H0z"/></svg>"#;

    let mut fs = MemoryPackageFs::new();
    fs.insert_text("fret.toml", "[workspace]\nmembers = ['app', 'mod_pack']\n");
    fs.insert_text(
        "app/fret.toml",
        r#"[package]
name = "cursor_app"
version = "1.0.0"
role = "app"
entry = "src/main.fret"
[exports]
"." = "src/main.fret"
[assets]
include = [
    "assets/aim.cur",
    "assets/lossy.webp",
    "assets/lossless.webp",
    "assets/extended.webp",
    "assets/glyph.svg",
]
"#,
    );
    fs.insert_bytes("app/assets/aim.cur", cur.clone());
    fs.insert_bytes("app/assets/lossy.webp", vp8.clone());
    fs.insert_bytes("app/assets/lossless.webp", vp8l.clone());
    fs.insert_bytes("app/assets/extended.webp", vp8x.clone());
    fs.insert_bytes("app/assets/glyph.svg", svg.to_vec());
    fs.insert_text(
        "app/src/main.fret",
        r#"@fret(1)
extern use_custom: Bool = "ui.use_custom"
const aim_cursor: AssetRef<Cursor> = "assets/aim.cur"
const img_lossy: AssetRef<Image> = "assets/lossy.webp"
const img_lossless: AssetRef<Image> = "assets/lossless.webp"
const img_extended: AssetRef<Image> = "assets/extended.webp"
const glyph_icon: AssetRef<Icon> = "assets/glyph.svg"

export component Canvas() {
    col {
        frame &target(w: 120dp, h: 80dp, cursor: .pointer) as export part canvas: Skin<Paint> {
            when use_custom {
                cursor: aim_cursor
            }
        }
        image &img_vp8(src: img_lossy, w: 64dp, h: 48dp)
        image &img_vp8l(src: img_lossless, w: 32dp, h: 16dp)
        image &img_vp8x(src: img_extended, w: 48dp, h: 24dp)
        icon &glyph_node(icon: glyph_icon, w: 16dp, h: 16dp)
    }
}
"#,
    );

    // Also build a Mod `.fretpak` packing `.cur`, `VP8 `, `VP8L`, `VP8X`, and `.svg` assets!
    fs.insert_text(
        "mod_pack/fret.toml",
        r#"[package]
name = "cursor_mod"
version = "1.0.0"
role = "mod"
entry = "src/main.fret"
[mod]
target = "cursor_app"
target_version = ">=1.0, <2.0"
[assets]
include = [
    "assets/aim.cur",
    "assets/lossy.webp",
    "assets/lossless.webp",
    "assets/extended.webp",
    "assets/glyph.svg",
]
"#,
    );
    fs.insert_bytes("mod_pack/assets/aim.cur", cur.clone());
    fs.insert_bytes("mod_pack/assets/lossy.webp", vp8.clone());
    fs.insert_bytes("mod_pack/assets/lossless.webp", vp8l.clone());
    fs.insert_bytes("mod_pack/assets/extended.webp", vp8x.clone());
    fs.insert_bytes("mod_pack/assets/glyph.svg", svg.to_vec());
    fs.insert_text(
        "mod_pack/src/main.fret",
        r#"@fret(1)
const aim_cursor: AssetRef<Cursor> = "assets/aim.cur"
const img_lossy: AssetRef<Image> = "assets/lossy.webp"
const img_lossless: AssetRef<Image> = "assets/lossless.webp"
const img_extended: AssetRef<Image> = "assets/extended.webp"
const glyph_icon: AssetRef<Icon> = "assets/glyph.svg"

@mod override Canvas {
    part canvas {
        cursor: aim_cursor
        bg_image: img_lossy
    }
}
"#,
    );

    let app_output = fret_compiler::compile_package(&fs, "app", None, &CompileOptions::default());
    let app_bytes = app_output
        .fretb
        .unwrap_or_else(|| panic!("app compile failed: {:?}", app_output.diagnostics));
    let app_bundle = FretBundle::from_fretb(&app_bytes, &MountProfile::default()).unwrap();

    let mod_output = fret_compiler::compile_package(
        &fs,
        "mod_pack",
        None,
        &CompileOptions {
            pack_mod: true,
            ..CompileOptions::default()
        },
    );
    let pak_bytes = mod_output
        .fretpak
        .unwrap_or_else(|| panic!("mod pack failed: {:?}", mod_output.diagnostics));
    let archive = ModArchive::from_fretpak(&pak_bytes, &MountProfile::default()).unwrap();

    // Verify `ModArchive::cursors()` and `ModArchive::icons()` expose the verified payloads.
    let cursors: Vec<_> = archive.cursors().collect();
    assert_eq!(cursors.len(), 1);
    assert_eq!(cursors[0].1, cur.as_slice());
    let cur_digest = cursors[0].0;

    let icons: Vec<_> = archive.icons().collect();
    assert_eq!(icons.len(), 1);
    assert_eq!(icons[0].1, svg.as_slice());

    // Mount App with `BundleMountOptions::cursors` fallback mapping.
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let use_custom = store.path("ui.use_custom");
    assert!(store.set(use_custom, UiValue::Bool(true)));
    let options = BundleMountOptions {
        extern_paths: &[use_custom],
        cursors: &[(cur_digest, CursorIcon::Crosshair)],
        ..Default::default()
    };
    let mut mounted = app_bundle
        .mount("Canvas", &mut tree, &mut store, options)
        .unwrap();
    let target = mounted.named_node("target").unwrap();
    assert_eq!(mounted.node_cursor_asset(target), Some(cur_digest));
    assert_eq!(
        tree.style(target).unwrap().cursor,
        Some(CursorIcon::Crosshair)
    );

    // Toggle to keyword `.pointer`: clears cursor asset digest and projects `CursorIcon::Pointer`.
    assert!(store.set(use_custom, UiValue::Bool(false)));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(mounted.node_cursor_asset(target), None);
    assert_eq!(
        tree.style(target).unwrap().cursor,
        Some(CursorIcon::Pointer)
    );

    // Toggle back to `AssetRef<Cursor>` and verify reload preserves cursor mapping.
    assert!(store.set(use_custom, UiValue::Bool(true)));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(mounted.node_cursor_asset(target), Some(cur_digest));
    assert_eq!(
        tree.style(target).unwrap().cursor,
        Some(CursorIcon::Crosshair)
    );

    mounted
        .reload(&app_bundle, "Canvas", &mut tree, &mut store, options)
        .unwrap();
    let target_after = mounted.named_node("target").unwrap();
    assert_eq!(mounted.node_cursor_asset(target_after), Some(cur_digest));
    assert_eq!(
        tree.style(target_after).unwrap().cursor,
        Some(CursorIcon::Crosshair)
    );
}

#[test]
fn default_slot_let_provide_and_consume_project_into_slotted_children() {
    let bundle = compile_app(
        r#"@fret(1)
context accent: String

component Reader() {
    consume accent as label: String = "default"
    text &fallback(label, w: 160dp, h: 20dp)
}

component Frame() {
    col {
        slot
    }
}

export component App() {
    Frame() {
        let local_tag = "from-default-slot"
        provide accent: local_tag
        Reader()
    }
}
"#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = bundle
        .mount("App", &mut tree, &mut store, BundleMountOptions::default())
        .unwrap();
    let text_node = tree
        .node_ids()
        .find(|&id| node_text(&tree, id) == "from-default-slot");
    assert!(
        text_node.is_some(),
        "default slot `let` + `provide` + `consume` must evaluate in runtime projection"
    );
    let _ = mounted;
}
