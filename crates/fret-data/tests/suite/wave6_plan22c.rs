use std::sync::Arc;

use fret_compiler::{CompileOptions, MemoryPackageFs};
use fret_core::behaviors::ControllerGlyphFamily;
use fret_core::{
    ActiveInputDevice, DirtyFlags, InputEvent, NodeKind, SeatId, UiTree, layout::Direction,
};
use fret_data::DataStore;
use fret_data::i18n::{InputPrompt, L10nRequest, Localizer};
use fret_data::runtime::{BundleMountOptions, FretBundle};

struct Prompts;

impl Localizer for Prompts {
    fn revision(&self) -> u64 {
        0
    }

    fn locale(&self) -> &str {
        "zh-CN"
    }

    fn direction(&self) -> Direction {
        Direction::Ltr
    }

    fn format(&self, _: &L10nRequest<'_>, _: &mut String) -> bool {
        false
    }

    fn input_prompt(&self, action: &str, family: &str, _: bool) -> Option<InputPrompt> {
        let alt = match (action, family) {
            ("hud.modifier", "xbox") => "LB",
            ("hud.cast", "xbox") => "A",
            ("hud.modifier", "playstation") => "L1",
            ("hud.cast", "playstation") => "叉键",
            _ => return None,
        };
        Some(InputPrompt {
            width: 24.0,
            height: 16.0,
            alt: alt.into(),
        })
    }
}

#[test]
fn translated_combo_keeps_inline_geometry_and_updates_semantic_reading_order() {
    let mut fs = MemoryPackageFs::new();
    fs.insert_text("fret.toml", "[package]\nname = 'hud'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/main.fret'\n[i18n]\ncanonical = 'locales/zh-CN.ftl'\n");
    fs.insert_text(
        "locales/zh-CN.ftl",
        r#"hud-combo = 按 <span data-l10n-name="modifier"/> + <span data-l10n-name="cast"/> 施放
"#,
    );
    fs.insert_text("src/main.fret", r#"@fret(1)
action modifier() = "hud.modifier"
action cast() = "hud.cast"
export component Main() {
    rich_text &combo(t("hud-combo", inline: { cast: input_prompt(cast, seat: .pilot), modifier: input_prompt(modifier, seat: .pilot) }))
    rich_text &glossary(rich([span("施放", font_weight: 700)]))
}
"#);
    let bundle = FretBundle::compile_package(&fs, "", None, &CompileOptions::default()).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    store.set_localizer(Some(Box::new(Prompts)));
    let seat = SeatId(1);
    let mut mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            BundleMountOptions {
                input_roles: &[("pilot".into(), seat)],
                ..Default::default()
            },
        )
        .unwrap();
    let _ = tree.dispatch(
        mount.root(),
        InputEvent::Confirm {
            seat,
            device: ActiveInputDevice::Gamepad,
        },
        Default::default(),
    );
    tree.set_controller_glyph_family_for_seat(seat, ControllerGlyphFamily::Xbox);
    mount.flush(&mut tree, &mut store).unwrap();
    let node = mount.named_node("combo").unwrap();
    let Some(NodeKind::RichText(before)) = tree.kind(node) else {
        panic!("missing prompt")
    };
    let before = Arc::clone(before);
    assert_eq!(
        before.text,
        "按 \u{fffc}\u{2060} \u{2060}+\u{2060} \u{2060}\u{fffc} 施放"
    );
    assert_eq!(before.inline_boxes.len(), 2);
    assert_eq!(
        tree.semantic_node(node).unwrap().label.as_deref(),
        Some("按 LB + A 施放")
    );
    tree.clear_dirty();
    tree.set_controller_glyph_family_for_seat(seat, ControllerGlyphFamily::PlayStation);
    mount.flush(&mut tree, &mut store).unwrap();
    let Some(NodeKind::RichText(after)) = tree.kind(node) else {
        panic!("missing prompt")
    };
    assert!(Arc::ptr_eq(&before, after));
    assert!(!tree.dirty_flags(node).contains(DirtyFlags::LAYOUT));
    assert_eq!(
        tree.semantic_node(node).unwrap().label.as_deref(),
        Some("按 L1 + 叉键 施放")
    );
    let glossary = mount.named_node("glossary").unwrap();
    let Some(NodeKind::RichText(rich)) = tree.kind(glossary) else {
        panic!("missing glossary")
    };
    assert_eq!(
        rich.spans[0].weight,
        Some(fret_core::text::FontWeight::new(700.0))
    );
}
