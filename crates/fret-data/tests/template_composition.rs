use fret_compiler::Severity;
use fret_core::{
    ChangeSource, CommitPolicy, EditMode, EditPhase, EventKind, UiAction, UiTree, ValueEdit,
    layout::{AxisSizing, DisplayMode, Length},
    semantics::SemanticsRole,
};
use fret_data::{
    DataStore, UiValue,
    omega::{MountedOmegaBundle, OmegaBundle, OmegaLoadError, OmegaMountOptions},
};
use fret_loader::{EntryPortKind, blake3_64};

fn bundle(source: &str) -> OmegaBundle {
    OmegaBundle::compile_single_module(source).unwrap_or_else(|error| panic!("{error:#?}"))
}

fn assert_error(source: &str, code: &str, at: &str) {
    let Err(OmegaLoadError::Compile(diagnostics)) = OmegaBundle::compile_single_module(source)
    else {
        panic!("expected a source diagnostic for {source}");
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

fn actions(tree: &mut UiTree, store: &mut DataStore) -> Vec<UiAction> {
    store
        .publish_frame(tree, [])
        .unwrap()
        .into_actions()
        .collect()
}

#[test]
fn numeric_edit_ports_validate_exact_and_forwarded_write_domains() {
    for (ty, init) in [("Int", "2"), ("Number", "2.0"), ("Number?", "null")] {
        let source = format!(
            r#"@fret(1)
extern amount: {ty}
component Inner(inout! value: {ty}) {{ slider(value <=> value) }}
component Outer(inout! value: {ty}) {{ Inner(value <=> value) }}
export component Main() {{ Outer(value <=> amount) }}
"#
        );
        bundle(&source);
        for other in ["Int", "Number", "Number?"] {
            if other == ty {
                continue;
            }
            let invalid = source.replace(
                &format!("extern amount: {ty}"),
                &format!("extern amount: {other}"),
            );
            assert_error(&invalid, "E407", "amount");
            let invalid = source
                .replace(
                    &format!("component Outer(inout! value: {ty})"),
                    &format!("component Outer(inout! value: {other})"),
                )
                .replace(
                    &format!("extern amount: {ty}"),
                    &format!("extern amount: {other}"),
                );
            assert_error(&invalid, "E407", "value");
        }
        let direct = format!(
            r#"@fret(1)
export component Main() {{
    state amount: {ty} = {init}
    slider(value <=> amount)
}}
"#
        );
        bundle(&direct);
    }
}

#[test]
fn a_forwarded_value_port_preserves_typed_row_keys() {
    let bundle = bundle(
        r#"@fret(1)
extern selection: RowKey?
const initial: RowKey = 1u64
const edited: RowKey = 18446744073709551615u64
component Picker(inout selected: RowKey? = null) {
    row(value <=>? selected) {
        text(selected == initial ? "initial" : selected == edited ? "edited" : "unexpected")
    }
}
export component Main() {
    Picker &picker(selected <=> selection)
}
"#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let selection = store.path("selection");
    assert!(store.set(selection, UiValue::U64(1)));
    let mut mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            OmegaMountOptions {
                extern_paths: &[selection],
                ..Default::default()
            },
        )
        .unwrap();
    let picker = mount.named_node("picker").unwrap();
    let [label]: [_; 1] = tree.children(picker).try_into().unwrap();
    assert_eq!(
        mount.node_write_binding(picker, "value").unwrap().path,
        selection
    );
    assert_eq!(text(&tree, label), "initial");
    assert!(tree.edit_bound_value(
        picker,
        "value",
        ValueEdit {
            mode: EditMode::Absolute(UiValue::U64(u64::MAX)),
            phase: EditPhase::Commit,
            trigger: CommitPolicy::Change,
            source_kind: ChangeSource::Programmatic,
        }
    ));
    let edits = actions(&mut tree, &mut store);
    let [
        UiAction::SetPath {
            path,
            mode: EditMode::Absolute(value),
            ..
        },
    ] = edits.as_slice()
    else {
        panic!("expected one row key edit: {edits:?}");
    };
    assert_eq!((*path, value), (selection, &UiValue::U64(u64::MAX)));
    assert!(store.set(*path, value.clone()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.children(picker), &[label]);
    assert_eq!(text(&tree, label), "edited");
}

#[test]
fn parameter_names_with_underscores_are_distinct_from_subtraction() {
    let bundle = bundle(
        r#"@fret(1)
component NamedRow(row_template: String = "DefaultRow", total: Int = 42, inset: Int = 12) {
    row(w: (total - inset) * 1px) { text(row_template) }
}
component Arithmetic(total: Int = 44, inset: Int = 12) { row(w: (total-inset) * 1px) }
export component Main() {
    NamedRow &spaced(row_template: "CustomRow")
    Arithmetic &unspaced()
}
"#,
    );
    let mut tree = UiTree::new();
    let mount = bundle
        .mount("Main", &mut tree, &mut DataStore::new(), Default::default())
        .unwrap();
    let spaced = mount.named_node("spaced").unwrap();
    let [label]: [_; 1] = tree.children(spaced).try_into().unwrap();
    assert_eq!(text(&tree, label), "CustomRow");
    for (handle, width) in [("spaced", 30.0), ("unspaced", 32.0)] {
        let node = mount.named_node(handle).unwrap();
        assert_eq!(
            tree.style(node).unwrap().w,
            Some(AxisSizing::Fixed(Length::Px(width)))
        );
    }
}

#[test]
fn placement_metrics_are_unavailable_as_handle_ports() {
    let source = r#"@fret(1)
component Panel() { out caption: String = "Panel"; row(w: 50px) }
export component Main() {
    Panel &panel()
    out extent: Length = &panel.width
}
"#;
    bundle(&source.replace("&panel.width", "50px"));
    assert_error(source, "E202", "width");
}

#[test]
fn caller_handlers_link_to_declared_component_events() {
    let source = r#"@fret(1)
action acknowledge(Int)
component Child() {
    event confirm(count: Int)
    button { on click => emit self::confirm(count: 7) }
}
export component Main() { Child() { on confirm(count: n) => emit acknowledge(n) } }
"#;
    bundle(source);
    assert_error(
        &source.replace("on confirm", "on unknown"),
        "E408",
        "unknown",
    );
    assert_error(
        &source.replace(
            "event confirm(count: Int)",
            "event confirm(count: Int); event confirm(count: Int)",
        ),
        "E207",
        "confirm",
    );
    assert_error(
        &source.replace("on confirm(count: n)", "on confirm(typo: n)"),
        "E205",
        "typo",
    );
}

#[test]
fn wrappers_forward_ordered_handlers() {
    let bundle = bundle(
        r#"@fret(1)
action leaf()
action middle()
action outer()
component Leaf() {
    event activate()
    button {
        on click => { emit leaf(); emit self::activate() }
        text("Run")
    }
}
component Wrapper() {
    event activate()
    Leaf() { on activate => { emit middle(); emit self::activate() } }
}
export component Main() { Wrapper &button() { on activate => emit outer() } }
"#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            OmegaMountOptions {
                actions: &["leaf", "middle", "outer"],
                ..Default::default()
            },
        )
        .unwrap();
    let button = mount.named_node("button").unwrap();
    assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Programmatic));
    let emitted = actions(&mut tree, &mut store);
    let names: Vec<_> = emitted
        .iter()
        .map(|action| {
            let UiAction::Trigger { action, .. } = action else {
                panic!("unexpected effect: {action:?}")
            };
            store.action_interner().resolve(*action).unwrap()
        })
        .collect();
    assert_eq!(names, ["leaf", "middle", "outer"]);
}

#[test]
fn forwarded_event_block_commits_effects_in_order_and_isolates_faults() {
    let bundle = bundle(
        r#"@fret(1)
action checked(List<u64>)
action last()
action snapshot(Int)
extern score: Int
extern readonly incoming: List<u64>
component Trigger() {
    event activate()
    button { on click => emit self::activate() }
}
export component Main() {
    state draft: Int = 3
    out current: Int = draft
    Trigger &button() {
        on activate => {
            emit snapshot(draft)
            set draft = draft + 4
            emit write_intent(score, draft)
            emit checked([incoming[0]])
            emit last()
        }
    }
}
"#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let score = store.path("score");
    let incoming = store.path("incoming");
    assert!(store.set(score, UiValue::I64(3)));
    assert!(store.set(incoming, UiValue::List([].into())));
    let mut mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            OmegaMountOptions {
                extern_paths: &[score, incoming],
                actions: &["snapshot", "checked", "last"],
                ..Default::default()
            },
        )
        .unwrap();
    let button = mount.named_node("button").unwrap();
    let valid = UiValue::List([UiValue::U64(8)].into());
    for (before, incoming_value) in [(3, UiValue::List([].into())), (7, valid.clone())] {
        assert_eq!(output(&mount, "current"), &UiValue::I64(before));
        let _ = store.set(incoming, incoming_value.clone());
        mount.flush(&mut tree, &mut store).unwrap();
        assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Programmatic));
        let emitted = actions(&mut tree, &mut store);
        let [
            UiAction::Trigger {
                action: snapshot,
                payload: Some(value),
                tx,
                ..
            },
            UiAction::SetPath {
                path,
                mode: EditMode::Absolute(next),
                tx: write_tx,
                ..
            },
            remaining @ ..,
            UiAction::Trigger {
                action: last,
                tx: last_tx,
                ..
            },
        ] = emitted.as_slice()
        else {
            panic!("unexpected effects: {emitted:?}");
        };
        assert_eq!(store.action_interner().resolve(*snapshot), Some("snapshot"));
        assert_eq!(value, &UiValue::I64(before));
        assert_eq!((*path, next), (score, &UiValue::I64(before + 4)));
        assert_eq!((write_tx, last_tx), (tx, tx));
        assert_eq!(store.action_interner().resolve(*last), Some("last"));
        if incoming_value == valid {
            let [
                UiAction::Trigger {
                    action: checked,
                    payload: Some(value),
                    tx: checked_tx,
                    ..
                },
            ] = remaining
            else {
                panic!("expected the checked payload: {emitted:?}");
            };
            assert_eq!(store.action_interner().resolve(*checked), Some("checked"));
            assert_eq!((value, checked_tx), (&valid, tx));
        } else {
            assert!(remaining.is_empty(), "{emitted:?}");
        }
        assert_eq!(store.get(score), Some(&UiValue::I64(3)));
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(output(&mount, "current"), &UiValue::I64(before + 4));
    }
}

#[test]
fn projected_context_aliases_keep_the_lexical_write_target() {
    let bundle = bundle(
        r#"@fret(1)
context shared: Number = 0.0
extern score: Number
extern unrelated: Number
component Edit() {
    consume inout shared as value
    slider(value <=>? value)
}
component Wrapper() { Edit() }
component Compound(inout! target: Number) {
    provide shared <=> target
    col {
        col { provide shared <=> unrelated; row }
        slot actions
    }
}
export component Main() {
    Compound &compound(target <=> score) { fill actions { Wrapper() } }
}
"#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let score = store.path("score");
    let unrelated = store.path("unrelated");
    assert!(store.set(score, 3.0.into()));
    assert!(store.set(unrelated, 99.0.into()));
    let mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            OmegaMountOptions {
                extern_paths: &[score, unrelated],
                ..Default::default()
            },
        )
        .unwrap();
    let [_, editor]: [_; 2] = tree
        .children(mount.named_node("compound").unwrap())
        .try_into()
        .unwrap();
    assert_eq!(
        mount.node_write_binding(editor, "value").unwrap().path,
        score
    );
}

#[test]
fn compile_checks_context_in_inactive_branches_and_projected_slots() {
    for body in [
        "if false { Reader() }",
        "Card() { fill actions { if false { Reader() } } }",
    ] {
        let source = format!(
            r#"@fret(1)
context flag: Bool
component Reader() {{
    consume inout flag as supplied
    text(f"{{supplied}}")
}}
component Card() {{ col {{ col {{ provide flag: true; row }}; slot actions }} }}
export component Main() {{ {body} }}
"#
        );
        assert_error(&source, "E415", "supplied");
        bundle(&source.replace(
            "text(f\"{supplied}\")",
            "if is_provided(supplied) { text(f\"{supplied}\") }",
        ));
    }
}

#[test]
fn writable_context_aliases_preserve_the_host_record_and_field() {
    let bundle = bundle(
        r#"@fret(1)
struct Point { x: Number; y: Number }
context shared: Point = { x: 0.0, y: 0.0 }
extern position: Point
component Edit() {
    consume inout shared as point
    col {
        text(f"{point.x}")
        button { on click => emit write_intent(point.x, 7.0) }
        slider(value <=>? point.x)
    }
}
export component Main() {
    provide shared <=> position
    Edit &edit()
}
"#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let position = store.path("position");
    let point = |x, y| UiValue::List([UiValue::F64(x), UiValue::F64(y)].into());
    assert!(store.set(position, point(1.0, 2.0)));
    let mut mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            OmegaMountOptions {
                extern_paths: &[position],
                ..Default::default()
            },
        )
        .unwrap();
    let [label, button, slider]: [_; 3] = tree
        .children(mount.named_node("edit").unwrap())
        .try_into()
        .unwrap();
    assert_eq!(text(&tree, label), "1");
    assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Programmatic));
    assert!(tree.edit_bound_value(
        slider,
        "value",
        ValueEdit {
            mode: EditMode::Absolute(UiValue::F64(9.0)),
            phase: EditPhase::Commit,
            trigger: CommitPolicy::Change,
            source_kind: ChangeSource::Keyboard,
        }
    ));
    let edits = actions(&mut tree, &mut store);
    assert_eq!(edits.len(), 2);
    for (edit, expected) in edits.iter().zip([7.0, 9.0]) {
        let UiAction::SetPath {
            path,
            mode: EditMode::Absolute(value),
            ..
        } = edit
        else {
            panic!("expected one record write: {edit:?}");
        };
        assert_eq!((*path, value), (position, &point(expected, 2.0)));
        assert!(store.set(*path, value.clone()));
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(text(&tree, label), expected.to_string());
    }
}

#[test]
fn slot_arguments_drive_projected_layout_and_handlers() {
    let bundle = bundle(
        r#"@fret(1)
action child()
action projected_call()
action slot_inline()
action slot_block()
extern readonly extent: Length
component Trigger() { col { slot control(width: extent) } }
component OpenButton(width: Length) {
    event activate()
    button(w: width, role: .button, a11y_label: "Open dialog") {
        on click => { emit child(); emit self::activate() }
    }
}
export component Main() {
    Trigger &trigger() {
        fill control(width: control_width) {
            OpenButton(width: control_width) {
                on activate => { emit projected_call(); emit slot_inline(); emit slot_block() }
            }
        }
    }
}
"#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let extent = store.path("extent");
    assert!(store.set(extent, UiValue::Length(Length::Px(18.0))));
    let mut mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            OmegaMountOptions {
                extern_paths: &[extent],
                actions: &["child", "projected_call", "slot_inline", "slot_block"],
                ..Default::default()
            },
        )
        .unwrap();
    let parent = mount.named_node("trigger").unwrap();
    let [button]: [_; 1] = tree.children(parent).try_into().unwrap();
    assert_eq!(mount.tag(button), Some("button"));
    assert!(tree.children(button).is_empty());
    assert_eq!(
        tree.style(button).unwrap().w,
        Some(AxisSizing::Fixed(Length::Px(18.0)))
    );
    assert!(store.set(extent, UiValue::Length(Length::Px(26.0))));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.children(parent), &[button]);
    assert_eq!(
        tree.style(button).unwrap().w,
        Some(AxisSizing::Fixed(Length::Px(26.0)))
    );
    assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Programmatic));
    let emitted = actions(&mut tree, &mut store);
    let names: Vec<_> = emitted
        .iter()
        .map(|action| {
            let UiAction::Trigger { action, .. } = action else {
                panic!("unexpected effect: {action:?}")
            };
            store.action_interner().resolve(*action).unwrap()
        })
        .collect();
    assert_eq!(
        names,
        ["child", "projected_call", "slot_inline", "slot_block"]
    );
    let semantics = tree.semantic_node(button).unwrap();
    assert_eq!(semantics.role, SemanticsRole::Button);
    assert_eq!(semantics.label.as_deref(), Some("Open dialog"));
}

#[test]
fn projected_editors_keep_their_supplied_or_default_write_routes() {
    let bundle = bundle(
        r#"@fret(1)
extern backing: String
extern caller: String
component Field() { col { slot trigger { text("Fallback") } } }
component Input(inout value: String = "", height: Length) {
    text_input(value <=>? value, h: height, a11y_label: "Field label")
}
component Editor(inout value: String, height: Length = 20px) {
    Input(value <=>? value ?? backing, height: height)
}
export component Main() {
    Field &supplied() { fill trigger { Editor(value <=> caller, height: 30px) } }
    Field &fallback()
    Field &empty() { fill trigger {} }
    Field &inherited() { fill trigger { Editor() } }
    Field &literal() { fill trigger { Editor(value: "literal") } }
}
"#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let backing = store.path("backing");
    let caller = store.path("caller");
    assert!(store.set(backing, "default".into()));
    assert!(store.set(caller, "provided".into()));
    let mut mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            OmegaMountOptions {
                extern_paths: &[backing, caller],
                ..Default::default()
            },
        )
        .unwrap();
    let child = |name| {
        let [node]: [_; 1] = tree
            .children(mount.named_node(name).unwrap())
            .try_into()
            .unwrap();
        node
    };
    let editor = child("supplied");
    let inherited = child("inherited");
    let literal = child("literal");
    assert!(tree.children(mount.named_node("empty").unwrap()).is_empty());
    assert_eq!(text(&tree, child("fallback")), "Fallback");
    assert_eq!(mount.tag(editor), Some("text_input"));
    assert_eq!(
        tree.style(editor).unwrap().h,
        Some(AxisSizing::Fixed(Length::Px(30.0)))
    );
    assert_eq!(text(&tree, editor), "provided");
    assert_eq!(text(&tree, inherited), "default");
    assert_eq!(text(&tree, literal), "literal");
    assert_eq!(
        mount.node_write_binding(editor, "value").unwrap().path,
        caller
    );
    assert_eq!(
        mount.node_write_binding(inherited, "value").unwrap().path,
        backing
    );
    assert!(mount.node_write_binding(literal, "value").is_none());
    assert!(store.set(backing, "updated".into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(text(&tree, editor), "provided");
    assert_eq!(text(&tree, inherited), "updated");
    assert_eq!(text(&tree, literal), "literal");
}

#[test]
fn nested_compounds_use_the_nearest_slot_context_provider() {
    let bundle = bundle(
        r#"@fret(1)
context dialog_open: Bool = false
component DialogRoot() {
    state opened: Bool = false
    provide dialog_open <=> opened
    col {
        text(opened ? "open" : "closed")
        col { slot }
    }
}
component DialogTrigger() {
    consume inout dialog_open as opened
    button {
        on click => emit write_intent(opened, !opened)
        text("Open")
    }
}
export component Main() {
    DialogRoot &outer() {
        DialogTrigger()
        DialogRoot() { DialogTrigger() }
        DialogTrigger()
    }
}
"#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = bundle
        .mount("Main", &mut tree, &mut store, Default::default())
        .unwrap();
    let outer = mount.named_node("outer").unwrap();
    let [caption, content]: [_; 2] = tree.children(outer).try_into().unwrap();
    let [first, inner, last]: [_; 3] = tree.children(content).try_into().unwrap();
    let [inner_caption, inner_content]: [_; 2] = tree.children(inner).try_into().unwrap();
    let [inner_trigger]: [_; 1] = tree.children(inner_content).try_into().unwrap();
    assert!(tree.trigger(first, &EventKind::Click, ChangeSource::Programmatic));
    assert!(actions(&mut tree, &mut store).is_empty());
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(text(&tree, caption), "open");
    assert_eq!(text(&tree, inner_caption), "closed");
    assert!(tree.trigger(inner_trigger, &EventKind::Click, ChangeSource::Programmatic));
    assert!(tree.trigger(last, &EventKind::Click, ChangeSource::Programmatic));
    assert!(actions(&mut tree, &mut store).is_empty());
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(text(&tree, caption), "closed");
    assert_eq!(text(&tree, inner_caption), "open");
}

#[test]
fn malformed_component_calls_report_the_authored_location() {
    for (body, code, at) in [
        ("Field()", "E408", "Field"),
        (
            r#"Field(label: "ok") { fill missing { row } }"#,
            "E410",
            "missing",
        ),
        (
            r#"Field(label: "ok", label: "duplicate")"#,
            "E207",
            "duplicate",
        ),
        (r#"Field("ok")"#, "E408", "ok"),
    ] {
        let source = format!(
            r#"@fret(1)
component Field(label: String) {{ col {{ text(label); slot }} }}
export component Main() {{ {body} }}
"#
        );
        assert_error(&source, code, at);
    }
}

#[test]
fn read_only_context_cannot_be_reexported_or_bound_for_write() {
    for body in [
        "text_input(value <=> value)",
        "provide relay <=> value; row",
    ] {
        let source = format!(
            r#"@fret(1)
context shared: String = "fallback"
context relay: String
component Reader() {{
    consume shared as value
    {body}
}}
export component Main() {{
    state backing: String = "seed"
    provide shared: backing
    Reader()
}}
"#
        );
        assert_error(&source, "E407", "value");
    }
}

#[test]
fn invalid_loop_keys_and_body_properties_are_rejected_for_empty_lists() {
    let source = |key, args| {
        format!(
            r#"@fret(1)
struct Entry {{ id: Int; flag: Bool }}
state rows: List<Entry> = []
export component Main() {{
    for item in rows key {key} {{ row({args}) }}
}}
"#
        )
    };
    let mut tree = UiTree::new();
    let mount = bundle(&source("item.id + 1", "w: 10px"))
        .mount("Main", &mut tree, &mut DataStore::new(), Default::default())
        .unwrap();
    assert!(
        tree.children(mount.root())
            .iter()
            .all(|&node| tree.style(node).unwrap().display_mode == DisplayMode::None)
    );
    assert_error(&source("item.flag", "w: 10px"), "E205", "item.flag");
    assert_error(
        &source("item.id", "w: 10px, w: 20px"),
        "E_DUPLICATE_PROP",
        "20px",
    );
}
