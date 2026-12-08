use std::sync::Arc;

use fret_core::behaviors::ControllerGlyphFamily;
use fret_core::{
    ActiveInputDevice, DirtyFlags, InputEvent, NodeKind, NodeStyle, SeatId, UiTree,
    layout::Direction,
};
use fret_data::i18n::{InputPrompt, L10nRequest, LocalizedPart, Localizer};
use fret_data::patch::{EnvironmentScope, MountOptions};
use fret_data::{DataStore, parse_blueprint};
use smol_str::SmolStr;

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

    fn format_inline(
        &self,
        _: &L10nRequest<'_>,
        _: &[SmolStr],
        parts: &mut Vec<LocalizedPart>,
    ) -> bool {
        parts.extend([
            LocalizedPart::Text("按 ".into()),
            LocalizedPart::Inline("modifier".into()),
            LocalizedPart::Text(" + ".into()),
            LocalizedPart::Inline("cast".into()),
            LocalizedPart::Text(" 施放".into()),
        ]);
        true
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
    let blueprint = parse_blueprint(r##"@fret(1)
action modifier() = "hud.modifier"
action cast() = "hud.cast"
template Main {
    rich_text(t("hud.combo", inline: { cast: input_prompt(cast), modifier: input_prompt(modifier) })) {
        key: "combo"
    }
    rich_text(rich_spans([span("施放", link: "glossary.cast", underline: true)])) {
        key: "glossary"
    }
}
"##).unwrap().compile(&[]).unwrap();
    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
    let seat = SeatId::PRIMARY;
    let _ = tree.dispatch(
        surface,
        InputEvent::Confirm {
            seat,
            device: ActiveInputDevice::Gamepad,
        },
        Default::default(),
    );
    tree.set_controller_glyph_family_for_seat(seat, ControllerGlyphFamily::Xbox);
    let mut store = DataStore::new();
    store.set_localizer(Some(Box::new(Prompts)));
    let mut mount = blueprint
        .mount(
            &mut tree,
            &mut store,
            "Main",
            MountOptions {
                environment: EnvironmentScope::Shared(surface),
                ..Default::default()
            },
        )
        .unwrap();
    let node = tree.find_by_key(mount.root(), "combo").unwrap();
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
    let glossary = tree.find_by_key(mount.root(), "glossary").unwrap();
    let Some(NodeKind::RichText(rich)) = tree.kind(glossary) else {
        panic!("missing glossary")
    };
    assert_eq!(rich.spans[0].link_id.as_deref(), Some("glossary.cast"));
}
