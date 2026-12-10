use std::{collections::BTreeMap, fmt::Write};

use fret_base::CONTROL_TAGS;
use fret_core::{
    EditPhase, FrameClockSample, InputEvent, KeyCode, KeyStroke, NodeId, PointerButton, PointerId,
    TransactionId,
    input::PointerPhase,
    layout::{Direction, ViewportMetrics},
};
use fret_data::{ActionInterner, ActionWireEnvelope, SurfaceEnvironment, UiValue, parse_blueprint};
use fret_devtools::{
    ActionKind, EventFilter, EventTrace,
    workbench::mock::{AutoMock, ChaosBench, ChaosGlyphs, ChaosSeed, MockInput, MockNumber},
};

const SOURCE: &str = include_str!("../fixtures/workbench_mock.fret");
const RATIO: &str = "preview.ratio";
const PRIMARY: PointerButton = PointerButton::Primary;

fn environment() -> SurfaceEnvironment {
    SurfaceEnvironment::new(ViewportMetrics::new([240.0, 180.0]), 1.0, 1.0)
}

fn mock(source: &str) -> AutoMock {
    AutoMock::new(parse_blueprint(source).unwrap(), "Main", environment()).unwrap()
}

fn frame(mock: &mut AutoMock, epoch: u64) {
    mock.frame(
        environment(),
        FrameClockSample {
            frame_epoch: epoch,
            dt_seconds: 0.016,
            monotonic_ns: epoch * 16_000_000,
        },
    )
    .unwrap();
}

fn node(mock: &AutoMock, key: &str) -> NodeId {
    mock.named_node(key).expect(key)
}

fn text<'a>(mock: &'a AutoMock, key: &str) -> &'a str {
    mock.tree().text_content(node(mock, key)).unwrap().as_str()
}

fn enum_case(ordinal: u64, value: UiValue) -> UiValue {
    UiValue::List([UiValue::U64(ordinal), value].into())
}

fn center(mock: &AutoMock, node: NodeId) -> [f32; 2] {
    let bounds = mock.tree().visual_bounds(node).unwrap();
    [
        bounds.x + bounds.width / 2.0,
        bounds.y + bounds.height / 2.0,
    ]
}

fn pointer(mock: &mut AutoMock, phase: PointerPhase, point: [f32; 2], epoch: u64) {
    let event = phase.at(PointerId::Mouse, point);
    assert!(
        mock.dispatch(event, epoch * 16_000_000, Default::default())
            .consumed
    );
}

fn drag(mock: &mut AutoMock, epoch: u64) -> [f32; 2] {
    let thumb = node(mock, "thumb");
    let [x, y] = center(mock, thumb);
    pointer(mock, PointerPhase::Down(PRIMARY), [x, y], epoch);
    assert_eq!(
        mock.tree()
            .pointer_capture(PointerId::Mouse)
            .unwrap()
            .target,
        thumb
    );
    let end = [x + 40.0, y];
    pointer(mock, PointerPhase::Move([40.0, 0.0]), end, epoch);
    end
}

fn thumb_value(mock: &AutoMock) -> f64 {
    mock.tree()
        .semantic_node(node(mock, "thumb"))
        .unwrap()
        .numeric
        .unwrap()
        .value
}

fn edit_trace(mock: &AutoMock) -> Vec<(EditPhase, TransactionId)> {
    mock.events()
        .records(EventFilter::Edit)
        .map(|record| {
            let EventTrace::Action {
                kind:
                    ActionKind::Edit {
                        path: Some(_),
                        phase,
                    },
                transaction: Some(tx),
                ..
            } = record.trace
            else {
                panic!("expected a public edit transaction, got {:?}", record.trace);
            };
            (phase, tx)
        })
        .collect()
}

#[test]
fn linked_externs_and_action_payloads_supply_typed_editors() {
    let mut preview = mock(SOURCE);
    let declaration = |path| {
        preview
            .externs()
            .iter()
            .find(|item| item.path == path)
            .unwrap()
    };
    assert_eq!(
        declaration(RATIO).input,
        MockInput::Slider(MockNumber::Number)
    );
    assert_eq!(declaration("preview.enabled").input, MockInput::Toggle);
    let modes = &declaration("preview.mode").input;
    let MockInput::Enum(variants) = modes else {
        panic!("expected mode choices")
    };
    assert_eq!(
        variants
            .iter()
            .map(|variant| variant.name.as_str())
            .collect::<Vec<_>>(),
        ["Compact", "Expanded"]
    );
    let selection = MockInput::MultiSelect(Box::new(modes.clone()));
    assert_eq!(declaration("preview.selection").input, selection);
    assert_eq!(
        declaration("preview.reading").input,
        MockInput::Consensus(Box::new(MockInput::Slider(MockNumber::Number)))
    );
    assert!(declaration("preview.caption").read_only);
    let [action] = preview.actions() else {
        panic!("expected one declared action")
    };
    assert_eq!(action.name, "preview.report");
    let Some(MockInput::Fields(fields)) = &action.payload else {
        panic!("expected a typed action payload")
    };
    assert!(
        fields
            .iter()
            .any(|field| field.name == "selection" && field.input == selection)
    );
    assert!(
        fields
            .iter()
            .any(|field| field.name == "mode" && &field.input == modes)
    );

    for private in ["preview.password", "preview.options", "local_only"] {
        assert!(preview.externs().iter().all(|item| item.path != private));
        assert!(preview.value(private).is_none());
        assert!(!preview.set_value(private, "preview must not write this".into()));
    }
    assert!(!preview.set_value("preview.mode", UiValue::U64(2)));
    assert!(!preview.set_value("preview.selection", UiValue::List([UiValue::U64(2)].into())));
    assert!(preview.set_value("preview.mode", UiValue::U64(1)));
    let selected = UiValue::List([UiValue::U64(0), UiValue::U64(1)].into());
    assert!(preview.set_value("preview.selection", selected.clone()));
    assert_eq!(preview.value("preview.selection"), Some(&selected));
    assert!(preview.set_value("preview.caption", "Injected by the mock".into()));

    assert!(!preview.set_value("preview.reading", enum_case(0, "wrong type".into())));
    for (epoch, value, display) in [
        (1, UiValue::U64(2), "mixed"),
        (2, UiValue::U64(1), "null"),
        (3, enum_case(0, 2.5.into()), "same"),
        (4, enum_case(3, "no target".into()), "no target"),
    ] {
        assert!(preview.set_value("preview.reading", value));
        frame(&mut preview, epoch);
        assert_eq!(text(&preview, "reading"), display);
    }
    assert_eq!(text(&preview, "caption"), "Injected by the mock");
}

#[test]
fn nominal_enum_samples_mount_and_validate_as_action_payloads() {
    let source = r#"@fret(1)
        struct Reading<T> { value: T; }
        enum Result<T> { Pair(reading: Reading<T>, enabled: Bool), Single(Reading<T>), Empty }
        extern result: Result<Number>
        extern readonly filter: String
        action report(Result<Number>)
        export component Main() {
            col {
                text &display(match result {
                    .Pair(reading: reading, enabled: _) => f"pair {reading.value:.1}",
                    .Single(reading) => f"single {reading.value:.1}",
                    .Empty => "empty",
                })
                text &filter_text(filter)
            }
        }
    "#;
    let module = parse_blueprint(source)
        .unwrap()
        .compile(CONTROL_TAGS)
        .unwrap();
    let mut preview = AutoMock::mount(&module, "Main", environment()).unwrap();
    frame(&mut preview, 1);
    assert_eq!(text(&preview, "display"), "pair 1.0");
    assert_eq!(text(&preview, "filter_text"), "Preview text");
    assert!(!preview.set_value("filter", true.into()));

    let object = |fields: &[(&str, UiValue)]| {
        UiValue::Object(
            fields
                .iter()
                .map(|(name, value)| ((*name).into(), value.clone()))
                .collect::<BTreeMap<_, _>>()
                .into(),
        )
    };
    let pair = object(&[
        ("reading", object(&[("value", 1.0.into())])),
        ("enabled", false.into()),
    ]);
    assert_eq!(preview.value("result"), Some(&enum_case(0, pair.clone())));
    let action_sample = preview.actions()[0].payload.as_ref().unwrap().sample();
    assert_eq!(
        action_sample,
        Some(object(&[("Pair", object(&[("fields", pair)]))]))
    );
    let mut actions = ActionInterner::default();
    let report = actions.intern("report");
    ActionWireEnvelope::from_action_with_schema(&actions, report, action_sample, &module).unwrap();

    assert!(preview.set_value("result", enum_case(1, object(&[("value", 2.0.into())]))));
    frame(&mut preview, 2);
    assert_eq!(text(&preview, "display"), "single 2.0");
}

#[test]
fn schema_handles_shared_nominals_and_rejects_recursive_declarations_at_linking() {
    let cyclic = r#"@fret(1)
        struct Branch<T> { child: Branch<List<T>>; }
        extern branch: Branch<Number>
        export component Main() { frame }
    "#;
    let error = parse_blueprint(cyclic).unwrap_err();
    assert!(error.message.starts_with("E216"), "{error}");

    let mut source = String::from("@fret(1)\nstruct Leaf { value: Number; }\n");
    let mut child = "Leaf".to_owned();
    for index in 0..16 {
        let name = format!("Branch{index}");
        writeln!(source, "struct {name} {{ left: {child}; right: {child}; }}").unwrap();
        child = name;
    }
    writeln!(
        source,
        "extern tree: {child}\nextern leaf: Leaf\nexport component Main() {{ frame }}"
    )
    .unwrap();
    let module = parse_blueprint(&source)
        .unwrap()
        .compile(CONTROL_TAGS)
        .unwrap();
    let preview = AutoMock::mount(&module, "Main", environment()).unwrap();
    let [leaf, tree] = preview.externs() else {
        panic!("expected both extern declarations")
    };
    assert!(
        matches!(&leaf.input, MockInput::Fields(fields) if fields[0].input == MockInput::Slider(MockNumber::Number))
    );
    assert_eq!(tree.input, MockInput::Other);
    assert!(tree.input.sample().is_none());
}

#[test]
fn mounted_slider_records_live_leases_and_only_writes_on_commit() {
    let mut preview = mock(SOURCE);
    frame(&mut preview, 1);
    assert_eq!(thumb_value(&preview), 1.0);

    let start_x = center(&preview, node(&preview, "thumb"))[0];
    let end = drag(&mut preview, 2);
    frame(&mut preview, 2);
    assert_eq!(preview.value(RATIO), Some(&1.0.into()));
    assert!(center(&preview, node(&preview, "thumb"))[0] > start_x);
    assert_eq!(thumb_value(&preview), 1.0);
    pointer(&mut preview, PointerPhase::Up(PRIMARY), end, 3);
    frame(&mut preview, 3);
    assert_eq!(preview.value(RATIO), Some(&41.0.into()));
    assert_eq!(thumb_value(&preview), 41.0);

    drag(&mut preview, 4);
    frame(&mut preview, 4);
    let escape = InputEvent::KeyDown {
        stroke: KeyStroke::logical(KeyCode::Escape, Default::default()),
        repeat: false,
    };
    assert!(
        preview
            .dispatch(escape, 80_000_000, Default::default())
            .consumed
    );
    frame(&mut preview, 5);
    assert_eq!(preview.value(RATIO), Some(&41.0.into()));
    assert_eq!(thumb_value(&preview), 41.0);
    assert!(preview.tree().pointer_capture(PointerId::Mouse).is_none());

    let trace = edit_trace(&preview);
    let [
        (EditPhase::Begin, first),
        (EditPhase::Live, live),
        (EditPhase::Commit, commit),
        (EditPhase::Begin, second),
        (EditPhase::Live, again),
        (EditPhase::Cancel, cancel),
    ] = trace.as_slice()
    else {
        panic!("unexpected edit trace {trace:?}");
    };
    assert_eq!(
        (first, first, second, second),
        (live, commit, again, cancel)
    );
    assert_ne!(first, second);
}

#[test]
fn authored_write_intents_publish_canonical_readback_and_record_actions() {
    let source = SOURCE.replace(
        "value <=> ratio) {",
        "value: ratio) {\n        on change(_) => emit write_intent(ratio, 3.0)",
    );
    let mut preview = mock(&source);
    frame(&mut preview, 1);
    let end = drag(&mut preview, 2);
    pointer(&mut preview, PointerPhase::Up(PRIMARY), end, 2);
    frame(&mut preview, 2);
    assert_eq!(preview.value(RATIO), Some(&3.0.into()));
    assert_eq!(thumb_value(&preview), 3.0);

    let button = center(&preview, node(&preview, "report"));
    pointer(&mut preview, PointerPhase::Down(PRIMARY), button, 3);
    pointer(&mut preview, PointerPhase::Up(PRIMARY), button, 3);
    frame(&mut preview, 3);
    assert_eq!(preview.value("preview.enabled"), Some(&true.into()));
    assert!(preview.events().records(EventFilter::Action).any(|record| {
        matches!(record.trace, EventTrace::Action { kind: ActionKind::Trigger(action), source: Some(source), .. }
            if preview.action_name(action) == Some("preview.report") && source == node(&preview, "report"))
    }));
}

#[test]
fn chaos_outputs_reach_the_mounted_tree_and_restore_the_original_inputs() {
    let mut preview = mock(SOURCE);
    frame(&mut preview, 1);
    let caption = text(&preview, "caption").to_owned();
    let style = |preview: &AutoMock, key| preview.tree().style(node(preview, key)).unwrap();
    let glyphs = |preview: &AutoMock| {
        preview
            .tree()
            .semantic_node(node(preview, "glyphs"))
            .unwrap()
            .label
    };
    assert_eq!(style(&preview, "division").opacity, 1.0);
    assert_eq!(style(&preview, "hdr").background.r, 1.0);
    assert_eq!(glyphs(&preview).as_deref(), Some("kbm"));
    for (epoch, profile, expected) in [
        (2, ChaosGlyphs::Ps5, "playstation"),
        (3, ChaosGlyphs::Xbox, "xbox"),
        (4, ChaosGlyphs::Keyboard, "kbm"),
    ] {
        preview.set_chaos(ChaosBench {
            zero_numbers: true,
            arabic_rtl: true,
            glyphs: Some(profile),
            elevated_hdr: true,
            ..Default::default()
        });
        frame(&mut preview, epoch);
        assert_eq!(preview.value(RATIO), Some(&0.0.into()));
        assert_eq!(style(&preview, "division").opacity, 0.25);
        assert_eq!(preview.tree().root_direction(), Direction::Rtl);
        assert_eq!(preview.tree().root_locale(), Some("ar"));
        let translated = text(&preview, "caption");
        assert!(translated.starts_with("هذا") && translated.len() > 200);
        assert_eq!(style(&preview, "hdr").background.r, 4.0);
        assert_eq!(glyphs(&preview).as_deref(), Some(expected));
    }
    assert_eq!(preview.events().records(EventFilter::Action).count(), 0);
    preview.set_chaos(ChaosBench::default());
    frame(&mut preview, 5);
    assert_eq!(preview.value(RATIO), Some(&1.0.into()));
    assert_eq!(text(&preview, "caption"), caption);
    assert_eq!(preview.tree().root_direction(), Direction::Ltr);
    assert_eq!(style(&preview, "hdr").background.r, 1.0);
    assert_eq!(style(&preview, "division").opacity, 1.0);
    assert_eq!(glyphs(&preview).as_deref(), Some("kbm"));
}

#[test]
fn replayed_seed_settles_after_the_same_number_of_injected_frames() {
    for reject_writes in [false, true] {
        let faults = ChaosBench {
            reject_writes,
            latency_frames: 2,
            ..Default::default()
        };
        let seed: ChaosSeed = faults.seed().to_string().parse().unwrap();
        let replay = ChaosBench::from_seed(seed);
        assert_eq!(replay, faults);

        for chaos in [faults, replay] {
            let mut preview = mock(SOURCE);
            preview.set_chaos(chaos);
            frame(&mut preview, 1);
            let end = drag(&mut preview, 2);
            pointer(&mut preview, PointerPhase::Up(PRIMARY), end, 2);
            for epoch in [2, 2, 7] {
                frame(&mut preview, epoch);
                assert!(preview.has_pending_writes());
                assert_eq!(preview.value(RATIO), Some(&1.0.into()));
            }
            frame(&mut preview, 9);
            assert!(!preview.has_pending_writes());
            let accepted = if reject_writes { 1.0 } else { 41.0 };
            assert_eq!(preview.value(RATIO), Some(&accepted.into()));
            assert_eq!(
                preview
                    .tree()
                    .state_attr(node(&preview, "slider"), "data-invalid"),
                reject_writes.then_some("true")
            );
            assert_eq!(edit_trace(&preview).last().unwrap().0, EditPhase::Commit);
        }
    }
}
