use fret_core::behaviors::ControllerGlyphFamily;
use fret_core::layout::{Direction, LayoutPass, Length, ViewportMetrics};
use fret_core::{
    ActiveInputDevice, ChangeSource, EventKind, InputEvent, NodeKind, NodeStyle, SeatId,
    TransactionId, UiTree,
};
use fret_data::expr::{
    CatalogSignature, CompiledExpr, EvalFault, EvalOutcome, EvalScratch, ExprType,
    LocalizationProfile, PathAccessError,
};
use fret_data::i18n::{InputPrompt, L10nRequest, LocalizedPart, Localizer};
use fret_data::patch::{EnvironmentScope, MountOptions, ReloadDecision, SubmitReceiptError};
use fret_data::{DataStore, PathPrivacy, SurfaceEnvironment, UiValue, ValueKind, parse_blueprint};
use fret_render::Color;
use smol_str::SmolStr;

#[test]
fn arithmetic_fault_retains_the_meter_and_publishes_the_modal() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let divisor = store.path("divisor");
    let open = store.path("open");
    assert!(store.set(divisor, UiValue::I64(2)));
    assert!(store.set(open, UiValue::Bool(false)));
    let blueprint = parse_blueprint(
        r#"@fret(1)
extern divisor: Int
extern open: Bool
state dividend: Int = 2
state numerator: Int = 0
template Main {
    box { key: "meter"; opacity: numerator / divisor; }
    box { key: "recover"; opacity: dividend / divisor recover 0.5; }
    box { key: "safe"; opacity: safe_div(dividend, divisor, 0.25); }
    box { key: "modal"; layer: "modal"; open <=> open; }
}
"#,
    )
    .unwrap();
    let mut mount = blueprint
        .compile(&[])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let node = |tree: &UiTree, key| tree.find_by_key(mount.root(), key).unwrap();
    let [meter, recover, safe, modal] =
        ["meter", "recover", "safe", "modal"].map(|key| node(&tree, key));
    let before = tree.style(meter).unwrap().opacity;
    assert!(!tree.layers().contains(modal));
    assert!(store.set(divisor, UiValue::I64(0)));
    assert!(store.set(open, UiValue::Bool(true)));
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(tree.layers().contains(modal));
    assert_eq!(tree.style(meter).unwrap().opacity, before);
    assert_eq!(tree.style(recover).unwrap().opacity, 0.5);
    assert_eq!(tree.style(safe).unwrap().opacity, 0.25);
    assert_eq!(store.evaluation_faults().zero_divisor, 1);
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(store.evaluation_faults().zero_divisor, 1);

    let eval = |expr| {
        CompiledExpr::compile_expr_with_access(expr, |_| Err(PathAccessError::InvalidPath))
            .unwrap()
            .evaluate_outcome(&[], None, &mut EvalScratch::default())
            .unwrap()
    };
    assert_eq!(eval("0 / 0"), EvalOutcome::Fault(EvalFault::ZeroDivisor));
    assert_eq!(
        eval("9223372036854775807 + 1"),
        EvalOutcome::Fault(EvalFault::IntegerOverflow)
    );
    assert_eq!(eval("null"), EvalOutcome::Null);
    assert_eq!(
        eval("clamp(9223372036854775807, 9223372036854775807, 9223372036854775806)"),
        EvalOutcome::Fault(EvalFault::InvertedClamp)
    );
    assert_eq!(
        eval("clamp(120px, 50%, 40px)"),
        EvalOutcome::Fault(EvalFault::InvertedClamp)
    );
}

#[test]
fn secret_cannot_gate_an_action_or_public_write() {
    for effect in ["emit publish()", "set published = true"] {
        let source = format!(
            r#"@fret(1)
extern secret hidden: Bool
state published: Bool = false
action publish()
template Main {{
    button {{ on click => {{ if (hidden) {{ {effect}; }} }} }}
}}
"#
        );
        for hidden in [false, true] {
            let mut tree = UiTree::new();
            let mut store = DataStore::new();
            let path = store.path("hidden");
            assert!(store.set(path, UiValue::Bool(hidden)));
            let result = parse_blueprint(&source)
                .unwrap()
                .compile(&[])
                .and_then(|compiled| {
                    compiled.mount(&mut tree, &mut store, "Main", MountOptions::default())
                });
            let error = result.unwrap_err();
            assert!(error.to_string().contains("secret"), "{error}");
            assert!(tree.pending_actions().is_empty());
        }
    }
}

#[test]
fn secret_cannot_select_an_action_target_or_gate_a_haptic() {
    let cases = [
        (
            "extern secret hidden: String?",
            "button { on click => emit (hidden)(); }",
            UiValue::from("private.route"),
        ),
        (
            "extern secret hidden: Bool",
            r#"button { disabled: hidden; @cue(click, "sound/click.ogg", haptic: "light"); }"#,
            UiValue::Bool(false),
        ),
        (
            "extern secret hidden: Bool",
            r#"box { display: hidden ? "none" : "flex"; button { @cue(click, "sound/click.ogg", haptic: "light"); } }"#,
            UiValue::Bool(false),
        ),
    ];
    for (declaration, body, value) in cases {
        let source = format!("@fret(1)\n{declaration}\ntemplate Main {{ {body} }}");
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let path = store.path("hidden");
        assert!(store.set(path, value));
        let error = parse_blueprint(&source)
            .unwrap()
            .compile(&[])
            .and_then(|program| {
                program.mount(&mut tree, &mut store, "Main", MountOptions::default())
            })
            .unwrap_err();
        assert!(error.message.contains("secret"), "{error}");
        assert!(tree.is_empty());
    }
}

#[test]
fn submit_receipts_are_one_shot_and_expire_with_the_draft_or_grant() {
    let source = r#"@fret(1)
extern secret draft: String
action save()
template Main { button { key: "submit"; on click => emit save(); } }
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let path = store.path("draft");
    assert!(store.set(path, "first".into()));
    let mount = parse_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let submit = tree.find_by_key(mount.root(), "submit").unwrap();
    assert_eq!(store.privacy(path), Some(PathPrivacy::Secret));
    let event = EventKind::Click;
    let dispatch = |tree: &mut UiTree, store: &mut DataStore| {
        assert!(tree.trigger(submit, &event, ChangeSource::Programmatic));
        let actions = store
            .publish_frame(tree, [])
            .unwrap()
            .into_actions()
            .collect::<Vec<_>>();
        let [
            fret_core::UiAction::Trigger {
                tx, payload: None, ..
            },
        ] = actions.as_slice()
        else {
            panic!("unexpected submit effects: {actions:?}");
        };
        *tx
    };
    let before_grant = dispatch(&mut tree, &mut store);
    let mut grant = mount
        .grant_submit(&tree, &mut store, submit, event.clone(), path, "editor")
        .unwrap();
    assert!(matches!(
        grant.issue(&mount, &tree, &mut store, before_grant),
        Err(SubmitReceiptError::Expired)
    ));
    assert!(matches!(
        grant.issue(&mount, &tree, &mut store, TransactionId::allocate()),
        Err(SubmitReceiptError::Expired)
    ));
    let tx = dispatch(&mut tree, &mut store);
    let second_tx = dispatch(&mut tree, &mut store);
    let unrelated = store.path("unrelated");
    assert!(store.set(unrelated, true.into()));
    let mut second = grant.issue(&mount, &tree, &mut store, second_tx).unwrap();
    assert_eq!(
        grant.consume(&mut second, &mount, &tree, &store, "editor", second_tx),
        Ok(&"first".into())
    );
    let mut receipt = grant.issue(&mount, &tree, &mut store, tx).unwrap();
    assert_eq!(
        grant.consume(&mut receipt, &mount, &tree, &store, "editor", tx),
        Ok(&"first".into())
    );
    assert_eq!(
        grant.consume(&mut receipt, &mount, &tree, &store, "editor", tx),
        Err(SubmitReceiptError::Used)
    );
    assert!(matches!(
        grant.issue(&mount, &tree, &mut store, tx),
        Err(SubmitReceiptError::Used)
    ));
    let tx = dispatch(&mut tree, &mut store);
    let mut receipt = grant.issue(&mount, &tree, &mut store, tx).unwrap();
    assert_eq!(
        grant.consume(&mut receipt, &mount, &tree, &store, "other", tx),
        Err(SubmitReceiptError::Mismatch)
    );
    let tx = dispatch(&mut tree, &mut store);
    let mut receipt = grant.issue(&mount, &tree, &mut store, tx).unwrap();
    assert_eq!(
        grant.consume(
            &mut receipt,
            &mount,
            &tree,
            &store,
            "editor",
            TransactionId::allocate()
        ),
        Err(SubmitReceiptError::Mismatch)
    );
    let tx = dispatch(&mut tree, &mut store);
    let mut receipt = grant.issue(&mount, &tree, &mut store, tx).unwrap();
    assert!(store.set(path, "second".into()));
    assert_eq!(
        grant.consume(&mut receipt, &mount, &tree, &store, "editor", tx),
        Err(SubmitReceiptError::Expired)
    );
    let tx = dispatch(&mut tree, &mut store);
    let mut receipt = grant.issue(&mount, &tree, &mut store, tx).unwrap();
    grant.revoke();
    assert_eq!(
        grant.consume(&mut receipt, &mount, &tree, &store, "editor", tx),
        Err(SubmitReceiptError::Expired)
    );
    assert!(tree.trigger(submit, &event, ChangeSource::Programmatic));
    assert_eq!(store.publish_frame(&mut tree, []).unwrap().actions.len(), 1);
}

#[test]
fn mixed_lengths_reach_the_layout_solver_and_reject_dimension_errors() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let source = r#"@fret(1)
template Main { box {
    width: 400px
    flex-direction: "column"
    box { key: "sub"; width: 100% - 24px; height: 10px; }
    box { key: "min"; width: min(100% - 16px, 420px); height: 10px; }
    box { key: "max"; width: max(25%, 120px); height: 10px; }
    box { key: "clamp"; width: clamp(40px, 50%, 180px); height: 10px; }
} }
"#;
    let mount = parse_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([640.0, 480.0])));
    for (key, width) in [
        ("sub", 376.0),
        ("min", 384.0),
        ("max", 120.0),
        ("clamp", 180.0),
    ] {
        let child = tree.find_by_key(mount.root(), key).unwrap();
        assert!(
            matches!(tree.style(child).unwrap().width, Length::Calc(_)),
            "{key}"
        );
        assert_eq!(tree.bounds(child).unwrap().width, width, "{key}");
    }
    for expr in ["100% - 24", "min(100%, 420)", "10px * 8px"] {
        let source = format!("@fret(1)\ntemplate Main {{ box {{ width: {expr}; }} }}");
        assert!(
            parse_blueprint(&source).unwrap().compile(&[]).is_err(),
            "{expr}"
        );
    }
}

struct Prompts;

impl Localizer for Prompts {
    fn revision(&self) -> u64 {
        1
    }
    fn locale(&self) -> &str {
        "en"
    }
    fn direction(&self) -> Direction {
        Direction::Ltr
    }
    fn format(&self, _: &L10nRequest<'_>, _: &mut String) -> bool {
        false
    }
    fn format_inline(
        &self,
        request: &L10nRequest<'_>,
        names: &[SmolStr],
        out: &mut Vec<LocalizedPart>,
    ) -> bool {
        assert_eq!(request.key, "hud.use");
        assert_eq!(names, &["key"]);
        out.extend([
            LocalizedPart::Text("Hold ".into()),
            LocalizedPart::Inline("key".into()),
            LocalizedPart::Text(" to cast".into()),
        ]);
        true
    }
    fn input_prompt(&self, action: &str, family: &str, engaged: bool) -> Option<InputPrompt> {
        assert_eq!(action, "hud.cast");
        let (alt, width) = match (family, engaged) {
            ("xbox", false) => ("A", 20.0),
            ("playstation", false) => ("Cross", 23.0),
            profile => panic!("unexpected input profile {profile:?}"),
        };
        Some(InputPrompt {
            width,
            height: 12.0,
            alt: alt.into(),
        })
    }
}

#[test]
fn rich_text_inline_prompt_updates_geometry_and_accessible_name_with_the_seat() {
    let mut tree = UiTree::new();
    let seat = SeatId::PRIMARY;
    let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
    let _ = tree.dispatch(
        surface,
        InputEvent::Confirm {
            device: ActiveInputDevice::Gamepad,
            seat,
        },
        Default::default(),
    );
    tree.set_controller_glyph_family_for_seat(seat, ControllerGlyphFamily::Xbox);
    let mut store = DataStore::new();
    store.set_localizer(Some(Box::new(Prompts)));
    let source = r#"@fret(1)
action cast() = "hud.cast"
template Main {
    text { key: "family"; value: $(input.glyph-family); }
    rich_text(t("hud.use", inline: { key: input_prompt(cast) })) { key: "prompt"; }
}
"#;
    let mut mount = parse_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap()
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
    let prompt = tree.find_by_key(mount.root(), "prompt").unwrap();
    let family_node = tree.find_by_key(mount.root(), "family").unwrap();
    for (family, name, width) in [
        (ControllerGlyphFamily::Xbox, "Hold A to cast", 20.0),
        (
            ControllerGlyphFamily::PlayStation,
            "Hold Cross to cast",
            23.0,
        ),
    ] {
        tree.set_controller_glyph_family_for_seat(seat, family);
        mount.flush(&mut tree, &mut store).unwrap();
        assert!(
            matches!(tree.kind(family_node), Some(NodeKind::Text(text)) if text == family.as_str())
        );
        let Some(NodeKind::RichText(rich)) = tree.kind(prompt) else {
            panic!("missing rich text")
        };
        assert_eq!(rich.inline_boxes.len(), 1);
        assert_eq!(rich.inline_boxes[0].index, 5);
        assert_eq!(rich.inline_boxes[0].width, width);
        let semantics = tree.semantic_node(prompt).unwrap();
        assert_eq!(semantics.label.as_deref(), Some(name));
        assert!(!format!("{semantics:?}").contains('\u{fffc}'));
    }
}

#[test]
fn inline_localization_checks_the_catalog_and_requires_a_rich_consumer() {
    let catalog = LocalizationProfile {
        strict: true,
        catalogs: Some(
            [CatalogSignature {
                domain: None,
                key: "hud.use".into(),
                attr: None,
                has_base_message: true,
                arguments: [("key".into(), ExprType::new(ValueKind::Object, false))].into(),
            }]
            .into(),
        ),
        ..Default::default()
    };
    let compile = |consumer: &str, field: &str, argument: &str| {
        parse_blueprint(&format!(
            "@fret(1)\naction cast()\ntemplate Main {{ {consumer}(t(\"hud.use\", {field}: {{ key: {argument} }})); }}"
        ))
        .unwrap()
        .with_localization(0, catalog.clone())
        .compile(&[])
    };
    assert!(compile("rich_text", "inline", "input_prompt(cast)").is_ok());
    assert!(compile("rich_text", "args", "input_prompt(cast)").is_ok());
    assert!(compile("rich_text", "args", "42").is_err());
    assert!(compile("rich_text", "inline", "{ bad: 42 }").is_err());
    assert!(compile("text", "inline", "input_prompt(cast)").is_err());
}

#[test]
fn hdr_colors_preserve_linear_channels_and_follow_the_surface() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let source = r#"@fret(1)
template Main {
    box { key: "hdr"; bg: linear_rgba($(env.hdr-headroom), -0.25, 1.75, 1); }
    box { key: "lab"; bg: oklab(0.8, 0, 0); }
    box { key: "lch"; bg: oklch(0.8, 0, 55deg); }
    box { key: "p3"; bg: display_p3(1, 0, 0); }
    box { key: "gradient"; gradient: linear_gradient(45deg, [linear_rgba(2.5, -0.25, 1.75, 1), 0], [display_p3(1, 0, 0), 1]); }
}
"#;
    let program = parse_blueprint(source).unwrap().compile(&[]).unwrap();
    let mount = program
        .mount(
            &mut tree,
            &mut store,
            "Main",
            MountOptions {
                environment: EnvironmentScope::Initial(SurfaceEnvironment {
                    hdr_headroom: 3.0,
                    ..SurfaceEnvironment::new(ViewportMetrics::new([640.0, 480.0]), 1.0, 1.0)
                }),
                ..Default::default()
            },
        )
        .unwrap();
    let bg = |key| {
        tree.style(tree.find_by_key(mount.root(), key).unwrap())
            .unwrap()
            .background
    };
    assert_eq!(bg("hdr"), Color::from_linear(3.0, -0.25, 1.75, 1.0));
    assert_eq!(bg("lab"), bg("lch"));
    assert!((bg("lab").r - 0.512).abs() < 0.0001);
    assert!(bg("p3").r > 1.0 && bg("p3").g < 0.0);
    let gradient = tree
        .style(tree.find_by_key(mount.root(), "gradient").unwrap())
        .unwrap()
        .decoration
        .unwrap()
        .gradient
        .unwrap();
    let fret_render::Gradient::Linear { stops, .. } = gradient else {
        panic!("expected a linear gradient")
    };
    assert_eq!(stops[0].color, Color::from_linear(2.5, -0.25, 1.75, 1.0));
    assert_eq!(stops[1].color, bg("p3"));
}

#[test]
fn unnamed_sibling_insertion_preserves_a_named_descendant() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let source = r#"@fret(1)
template Main { box { box { text_input &editor { key: "editor"; } } } }
"#;
    let replacement = source.replace("box { text_input", "box {}\nbox { text_input");
    let mut mount = parse_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let previous = tree.find_by_key(mount.root(), "editor").unwrap();
    fret_data::patch::patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        parse_blueprint(&replacement).unwrap(),
    )
    .unwrap();
    assert_eq!(tree.find_by_key(mount.root(), "editor"), Some(previous));
    let report = mount.reload_impact().unwrap();
    let survivor = report
        .survivors
        .iter()
        .find(|entry| entry.previous == previous)
        .unwrap();
    assert_eq!(survivor.current, Some(previous));
    assert_eq!(survivor.decision, ReloadDecision::Preserve);
    assert_eq!(survivor.evidence.key.as_deref(), Some("editor"));
    assert_eq!(survivor.evidence.handle.as_deref(), Some("editor"));
    assert_ne!(survivor.current_site, Some(survivor.site));
    assert!(!report.entering.is_empty());
}

#[test]
fn styles_only_reload_preserves_the_editor_and_the_event_generation() {
    let source = r#"@fret(1)
action save()
style (text_input) { opacity: 0.75; }
template Main {
    text_input { key: "editor"; value: "draft"; }
    button { key: "save"; on click => emit save(); }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = parse_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let editor = tree.find_by_key(mount.root(), "editor").unwrap();
    let save = tree.find_by_key(mount.root(), "save").unwrap();
    let route = mount.event_route(&tree, save, &EventKind::Click).unwrap();
    tree.set_focus(Some(editor));
    let _ = tree.dispatch(
        mount.root(),
        InputEvent::ImePreedit {
            text: "草稿".into(),
            selection_utf16: None,
        },
        Default::default(),
    );
    let marked = tree.marked_range_utf16(editor).unwrap();
    fret_data::patch::patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        parse_blueprint(&source.replace("0.75", "0.5")).unwrap(),
    )
    .unwrap();
    assert_eq!(tree.marked_range_utf16(editor), Some(marked));
    assert_eq!(tree.style(editor).unwrap().opacity, 0.5);
    assert_eq!(
        mount.event_route(&tree, save, &EventKind::Click),
        Some(route)
    );
    assert!(
        mount
            .reload_impact()
            .unwrap()
            .survivors
            .iter()
            .all(|entry| entry.decision == ReloadDecision::Preserve)
    );
}

#[test]
fn a_failed_reload_does_not_restore_a_revoked_host_attachment() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = parse_blueprint("@fret(1)\ntemplate Main { host_slot { key: \"tools\"; } }")
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let slot = mount.host_slot("tools").unwrap();
    let attachment = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.append_child(slot, attachment).unwrap();
    assert!(
        mount
            .revoke_host_attachment(&mut tree, &mut store, slot, attachment)
            .unwrap()
    );
    let invalid = parse_blueprint(
        "@fret(1)\ntemplate Main { host_slot { key: \"tools\"; } box { key: \"tools\"; } }",
    )
    .unwrap();
    assert!(fret_data::patch::patch_blueprint(&mut tree, &mut store, &mut mount, invalid).is_err());
    assert_eq!(mount.host_slot("tools"), Some(slot));
    assert!(tree.kind(attachment).is_none());
}

#[test]
fn stable_public_key_preserves_the_editor_on_handle_rename() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let source = "@fret(1)\ntemplate Main { text_input &first { key: \"editor\"; } }";
    let mut mount = parse_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let previous = tree.find_by_key(mount.root(), "editor").unwrap();
    fret_data::patch::patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        parse_blueprint(&source.replace("&first", "&second")).unwrap(),
    )
    .unwrap();
    let current = tree.find_by_key(mount.root(), "editor").unwrap();
    assert_eq!(previous, current);
    let report = mount.reload_impact().unwrap();
    assert!(!report.entering.contains(&current));
    assert!(
        report.survivors.iter().any(|entry| {
            entry.previous == previous && entry.decision == ReloadDecision::Preserve
        })
    );
}
