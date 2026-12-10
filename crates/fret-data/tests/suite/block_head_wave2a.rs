use fret_core::UiTree;
use fret_data::asset::{AssetBytes, AssetUri, LoadOutcome, MemoryAssetProvider, load_blueprint};
use fret_data::patch::mount_blueprint;
use fret_data::{BlueprintNode, DataStore, PropExpr, UiBlueprint, UiValue, parse_blueprint};

fn main_body(blueprint: &UiBlueprint) -> &[BlueprintNode] {
    &blueprint
        .declarations("template")
        .find(|node| node.arg(0).and_then(|entry| entry.as_str()) == Some("Main"))
        .unwrap()
        .children
}

fn text<'a>(node: &'a BlueprintNode, name: &str) -> &'a str {
    node.prop(name).and_then(|entry| entry.as_str()).unwrap()
}

#[test]
fn retained_block_head_lowers_with_suffix_parity() {
    let suffix = r#"@fret(1)
template Main {
    box @key("panel") @fact(open, true) @visual-from(&source, hover) @part(private) export @part(caption, styles: [paint]) @deprecated(note: "Use label", since: "2.0") ...root {
        box &source {}
    }
}
"#;
    let block = r#"@fret(1)
template Main {
    box {
        @key("panel")
        @fact(open, true)
        @visual-from(&source, hover)
        @part(private)
        export @part(caption, styles: [paint]) @deprecated(note: "Use label", since: "2.0")
        ...root
        box &source {}
    }
}
"#;
    let suffix = parse_blueprint(suffix).unwrap();
    let block = parse_blueprint(block).unwrap();
    let [suffix] = main_body(&suffix) else {
        panic!("expected one retained node");
    };
    let [block] = main_body(&block) else {
        panic!("expected one retained node");
    };
    assert_eq!(suffix.entries.len(), block.entries.len());
    for (suffix, block) in suffix.entries.iter().zip(block.entries.iter()) {
        assert_eq!(suffix.name, block.name);
        assert_eq!(suffix.value, block.value);
        assert_eq!(suffix.annotation, block.annotation);
    }
    assert_eq!(block.arg(0).unwrap().as_str(), Some("...rest"));
    assert_eq!(text(block, "@export-part:caption"), "caption");
    assert_eq!(
        block
            .prop("@export-part:caption")
            .unwrap()
            .annotation
            .as_deref(),
        Some("paint")
    );
    assert_eq!(text(block, "@deprecated:note:part:caption"), "Use label");
    assert_eq!(text(block, "@deprecated:since:part:caption"), "2.0");
    assert_eq!(text(&block.children[0], "@handle"), "source");
}

#[test]
fn part_and_slot_deprecation_metadata_survives_source_lowering_and_compiles() {
    let source = r#"@fret(1)
template Main {
    box {
        export @part(caption) @deprecated(note: "Use title")
        slot default @deprecated(note: "Use body") {}
    }
}
"#;
    let blueprint = parse_blueprint(source).unwrap();
    let panel = &main_body(&blueprint)[0];
    assert_eq!(text(panel, "@deprecated:note:part:caption"), "Use title");
    assert_eq!(text(&panel.children[0], "@deprecated:note"), "Use body");
    blueprint.compile(&[]).unwrap();
}

#[test]
fn rejects_duplicate_or_late_block_head_modifiers_at_their_site() {
    for (body, duplicate, message) in [
        (
            "box ...root { ...root }",
            "...root",
            "duplicate root spread",
        ),
        (
            "box export @part(title) { export @part(title) }",
            "export @part(title)",
            "duplicate public endpoint",
        ),
        (
            r#"box @key("first") { @key("second") }"#,
            r#"@key("second")"#,
            "duplicate structural key",
        ),
        (
            "for row in (rows) key (row.id) @bounded(max: 1) { @bounded(max: 2) }",
            "@bounded(max: 2)",
            "duplicate bounded loop maximum",
        ),
        (
            r#"box @virtual(adapter: "rows") { @virtual(adapter: "cells") }"#,
            r#"@virtual(adapter: "cells")"#,
            "duplicate virtual adapter attachment",
        ),
        (
            "box { box {}; export @part(late) }",
            "export",
            "must appear before child nodes",
        ),
    ] {
        let source = format!("@fret(1)\ntemplate Main {{ {body} }}");
        let error = parse_blueprint(&source).unwrap_err();
        assert!(error.message.contains(message), "{error:?}");
        assert_eq!(error.span.start, source.rfind(duplicate).unwrap());
    }
}

#[test]
fn structural_block_heads_keep_their_own_keys_and_token_blocks() {
    let source = r#"@fret(1)
template Main {
    if (true) @anchor("then-source") {
        @key("then")
        text("then")
    } else @anchor("else-source") {
        @key("else")
        if (false) { @key("nested"); text("nested") }
    }
    if (false) {} else if (true) { @key("continuation") }
    match (true) @key("choose") {
        @anchor("match-source")
        @tokens { label: "match" }
        true => @key("chosen") {
            @anchor("arm-source")
            @tokens { label: "arm" }
            slot detail @anchor("slot-source") @deprecated(note: "Use body") {
                @key("detail")
                let _ = 1
                let _quiet = 2
                text($(label))
            }
        }
        _ => {}
    }
}
"#;
    let blueprint = parse_blueprint(source).unwrap();
    let [yes, no, _, continuation, choose] = main_body(&blueprint) else {
        panic!("expected two conditionals and one match");
    };
    assert_eq!(text(yes, "@site-key"), "then");
    assert_eq!(text(yes, "@anchor"), "then-source");
    assert_eq!(no.tag, "else");
    assert_eq!(text(no, "@site-key"), "else");
    assert_eq!(text(no, "@anchor"), "else-source");
    assert_eq!(no.children[0].tag, "if");
    assert_eq!(text(&no.children[0], "@site-key"), "nested");
    assert_eq!(continuation.tag, "else-if");
    assert_eq!(text(continuation, "@site-key"), "continuation");
    assert_eq!(text(choose, "@site-key"), "choose");
    assert_eq!(text(choose, "@anchor"), "match-source");
    assert_eq!(choose.arg(0).unwrap().value, PropExpr::Literal(true.into()));
    assert_eq!(choose.children[0].tag, "tokens");
    let arm = &choose.children[1];
    assert_eq!(text(arm, "@site-key"), "chosen");
    assert_eq!(text(arm, "@anchor"), "arm-source");
    assert_eq!(arm.children[0].tag, "tokens");
    let slot = &arm.children[1];
    assert_eq!(text(slot, "@site-key"), "detail");
    assert_eq!(text(slot, "@anchor"), "slot-source");
    assert_eq!(text(slot, "@deprecated:note"), "Use body");
    assert_eq!(slot.children[0].arg(0).unwrap().as_str(), Some("_"));
    assert_eq!(slot.children[1].arg(0).unwrap().as_str(), Some("_quiet"));
}

#[test]
fn branch_attachment_supplies_a_structural_key_for_a_loop() {
    let blueprint = parse_blueprint(
        "@fret(1)\ntemplate Main { for item in ([1, 2]) key (item) @branch(\"channels\") { box {} } }",
    )
    .unwrap();
    assert_eq!(text(&main_body(&blueprint)[0], "@site-key"), "channels");
    blueprint.compile(&[]).unwrap();
}

#[test]
fn loop_budget_entries_preserve_constant_names_and_numeric_separators() {
    let source = r#"@fret(1)
template Main {
    for row, _ in (rows) key (row.id) {
        @bounded(max: limits::max_rows)
        box {}
    }
    for row in (rows) key (row.id) @bounded(max: 1_024) {}
    for _, _ @virtual(adapter: "rows", capacity: row_capacity, overscan: 1_000) {}
    for _cell, idx {
        @virtual(adapter: "cells", rows: row_limit, cols: limits::col_limit)
        box {}
    }
    box { @virtual(adapter: "cells", frozen-rows: 1_024); box {} }
}
"#;
    let blueprint = fret_data::parse_blueprint_with_file_id(source, 19).unwrap();
    let [eager, literal, rows, cells, viewport] = main_body(&blueprint) else {
        panic!("expected two eager loops, two virtual loops and a viewport");
    };
    for (node, field, symbol) in [
        (eager, "@bounded-max", "limits::max_rows"),
        (rows, "capacity", "row_capacity"),
        (cells, "rows", "row_limit"),
        (cells, "cols", "limits::col_limit"),
    ] {
        let entry = node.prop(field).unwrap();
        assert_eq!(entry.value, PropExpr::Expression(symbol.into()));
        assert_eq!(entry.annotation, None);
        assert_eq!(entry.span.file_id, 19);
        assert_eq!(&source[entry.span.start..][..entry.span.len], symbol);
    }
    assert!(eager.prop("@index").is_none());
    assert_eq!(text(rows, "item"), "_");
    assert!(rows.prop("@index").is_none());
    assert_eq!(text(cells, "item"), "_cell");
    assert_eq!(text(cells, "@index"), "idx");
    for (node, field, count) in [
        (literal, "@bounded-max", 1024),
        (rows, "overscan", 1000),
        (viewport, "@virtual-frozen-rows", 1024),
    ] {
        assert_eq!(
            node.prop(field).unwrap().value,
            PropExpr::Literal(UiValue::U64(count))
        );
    }
    assert_eq!(eager.children.len(), 1);
    assert_eq!(cells.children.len(), 1);
}

#[test]
fn template_body_distinguishes_omitted_and_empty_slots_for_local_and_imported_calls() {
    const CARD: &str = r#"
export template Card {
    box {
        text(has_slot("default") ? "supplied" : "omitted") { key: "supply" }
        slot default { text("fallback") { key: "fallback" } }
        slot body { text("named fallback") { key: "body-fallback" } }
    }
}
"#;
    for (body, supply, fallback, named_fallback) in [
        ("", "omitted", true, true),
        (r#"@key("card")"#, "omitted", true, true),
        (r#"@key("card") {}"#, "omitted", true, true),
        (r#"{ @key("card") }"#, "omitted", true, true),
        ("{ /* empty */ }", "supplied", false, true),
        (
            r#"{ @key("card"); slot default {} }"#,
            "supplied",
            false,
            true,
        ),
        (r#"{ @key("card"); slot body {} }"#, "omitted", true, false),
    ] {
        let local = format!("@fret(1)\n{CARD}\ntemplate Main {{ Card() {body} }}");
        let local = parse_blueprint(&local).unwrap();
        let imported = format!(
            "@fret(1)\nimport \"card.fret\" as library\ntemplate Main {{ library::Card() {body} }}"
        );
        let mut provider = MemoryAssetProvider::default();
        for (uri, source) in [
            ("root.fret", imported),
            ("card.fret", format!("@fret(1)\n{CARD}")),
        ] {
            provider
                .insert(uri, AssetBytes::Shared(source.into_bytes().into()))
                .unwrap();
        }
        let LoadOutcome::Ready(imported) =
            load_blueprint(&mut provider, &AssetUri::new("root.fret").unwrap()).unwrap()
        else {
            panic!("expected the imported template to load");
        };
        for blueprint in [local, imported] {
            let mut tree = UiTree::new();
            let mut store = DataStore::new();
            let mount = mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
            let find = |key| tree.find_by_key(mount.root(), key);
            assert_eq!(
                mount.active_prop(&store, find("supply").unwrap(), "value"),
                Some(supply.into()),
                "{body}"
            );
            assert_eq!(find("fallback").is_some(), fallback, "{body}");
            assert_eq!(find("body-fallback").is_some(), named_fallback, "{body}");
        }
    }
}

#[test]
fn block_head_input_seat_routes_queries_to_the_bound_seat() {
    use fret_core::{ActiveInputDevice, InputEvent, NodeKind, SeatId};
    use fret_data::patch::MountOptions;

    let program = parse_blueprint(
        r#"@fret(1)
template Main {
    row {
        @input-seat(primary)
        text($(input.device)) { key: "block" }
    }
    text($(input.device)) @input-seat(primary) { key: "head" }
    text($(input.device)) { key: "default" }
}
"#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    assert!(
        program
            .mount(&mut tree, &mut store, "Main", MountOptions::default())
            .is_err()
    );
    let player = SeatId(1);
    let mut mount = program
        .mount(
            &mut tree,
            &mut store,
            "Main",
            MountOptions {
                input_roles: vec![("primary".into(), player)],
                ..Default::default()
            },
        )
        .unwrap();
    for (seat, device) in [
        (SeatId::PRIMARY, ActiveInputDevice::Keyboard),
        (player, ActiveInputDevice::Gamepad),
    ] {
        let _ = tree.dispatch(
            mount.root(),
            InputEvent::Confirm { device, seat },
            Default::default(),
        );
    }
    mount.flush(&mut tree, &mut store).unwrap();
    for (key, device) in [
        ("block", "gamepad"),
        ("head", "gamepad"),
        ("default", "keyboard"),
    ] {
        let node = tree.find_by_key(mount.root(), key).unwrap();
        assert_eq!(
            tree.kind(node),
            Some(&NodeKind::Text(device.into())),
            "{key}"
        );
    }
}

#[test]
fn compound_event_lowering_keeps_test_binding_and_actual_order() {
    let source = r#"@fret(1)
action publish(src: Int, dst: Int) = "host.publish"
action ping()
template Main {
    event changed(value: Int) @deprecated(note: "Use updated")
    button {
        on drop(dst, src: _source, auto: _) => {
            let _ = 1 / 0
            let _ = 2
            let _ignored = 3
            match (dst, true) {
                (Ready(Inner(v)), true) | /* keep */
                (Other(Inner(v)), false) => emit publish(dst: dst, src: v)
                _ => { emit ping() }
            }
        }
        on resize(width) => { match (width) { _ => emit (lookup)(width) } }
        on select(_) => emit (lookup)(auto: 1)
    }
    match (true, false) {
        (true, _) |
        (false, true) => { @key("chosen"); text("selected") }
        _ => { text("fallback") }
    }
}
"#;
    let blueprint = parse_blueprint(source).unwrap();
    let [event, button, structural] = main_body(&blueprint) else {
        panic!("expected an event declaration, a button and a match");
    };
    assert_eq!(event.tag, "event");
    assert_eq!(text(event, "@deprecated:note"), "Use updated");
    let [field] = event.children.as_slice() else {
        panic!("expected one named event payload field");
    };
    assert_eq!(field.tag, "@payload-field");
    assert_eq!(field.arg(0).unwrap().as_str(), Some("value"));
    assert_eq!(text(field, "@type"), "Int");
    let [drop, resize, select] = button.children.as_slice() else {
        panic!("expected three handlers");
    };
    assert_eq!(
        drop.entries
            .iter()
            .skip(1)
            .map(|entry| entry.name.as_deref())
            .collect::<Vec<_>>(),
        [Some("@bind:dst"), Some("@bind:src"), Some("@bind:auto")],
    );
    assert_eq!(text(drop, "@bind:dst"), "dst");
    assert_eq!(text(drop, "@bind:src"), "_source");
    assert_eq!(text(drop, "@bind:auto"), "_");
    assert_eq!(text(resize, "@event-binder"), "width");
    assert_eq!(text(select, "@event-binder"), "_");
    let single = &resize.children[0];
    assert_eq!(single.tag, "event-match");
    assert_eq!(single.entries.len(), 1);
    assert_eq!(
        single.arg(0).unwrap().value,
        PropExpr::Expression("width".into())
    );
    let emit = &single.children[0].children[0];
    assert_eq!(
        emit.arg(0).unwrap().value,
        PropExpr::Expression("lookup".into())
    );
    assert_eq!(
        emit.prop("arg").unwrap().value,
        PropExpr::Expression("width".into())
    );
    assert_eq!(
        select.children[0].prop("@arg:auto").unwrap().value,
        PropExpr::Literal(1_i64.into())
    );

    let [first, second, quiet, handler] = drop.children.as_slice() else {
        panic!("expected three lets and a handler match");
    };
    for (binding, name) in [(first, "_"), (second, "_"), (quiet, "_ignored")] {
        assert_eq!(binding.tag, "let");
        assert_eq!(binding.arg(0).unwrap().as_str(), Some(name));
    }
    assert_eq!(
        first.arg(1).unwrap().value,
        PropExpr::Expression("1 / 0".into())
    );
    assert_eq!(handler.tag, "event-match");
    assert_eq!(handler.entries[0].value, PropExpr::Expression("dst".into()));
    assert_eq!(handler.entries[1].value, PropExpr::Literal(true.into()));
    assert!(
        handler
            .entries
            .iter()
            .all(|entry| entry.name.as_deref() == Some("test"))
    );
    let [chosen, fallback] = handler.children.as_slice() else {
        panic!("expected two handler arms");
    };
    assert_eq!(chosen.tag, "event-arm");
    assert_eq!(
        text(chosen, "@pattern"),
        "(Ready(Inner(v)), true) | /* keep */\n                (Other(Inner(v)), false)"
    );
    assert_eq!(text(fallback, "@pattern"), "_");
    let publish = &chosen.children[0];
    assert_eq!(
        publish.arg(0).unwrap().value,
        PropExpr::Expression("publish".into())
    );
    assert_eq!(publish.entries[1].name.as_deref(), Some("@arg:dst"));
    assert_eq!(publish.entries[2].name.as_deref(), Some("@arg:src"));
    assert_eq!(fallback.children[0].entries.len(), 1);

    assert_eq!(structural.tag, "match");
    assert_eq!(structural.entries[0].value, PropExpr::Literal(true.into()));
    assert_eq!(structural.entries[1].value, PropExpr::Literal(false.into()));
    assert_eq!(
        text(&structural.children[0], "@pattern"),
        "(true, _) |\n        (false, true)"
    );
    assert_eq!(text(&structural.children[0], "@site-key"), "chosen");
}

#[test]
fn duplicate_payload_fields_and_bindings_are_rejected() {
    for (handler, message) in [
        (
            "on drop(src, src: _) => emit ping()",
            "duplicate event payload field",
        ),
        (
            "on drop(src, dst: src) => emit ping()",
            "duplicate lexical event binding",
        ),
        (
            "on drop => emit publish(src: 1, src: 2)",
            "duplicate named action payload field",
        ),
        (
            "on drop => emit publish(1, src: 2)",
            "cannot mix positional and named",
        ),
        (
            "on drop => emit publish(src: 1, 2)",
            "cannot mix positional and named",
        ),
    ] {
        let source = format!("@fret(1)\ntemplate Main {{ button {{ {handler} }} }}");
        let error = parse_blueprint(&source).unwrap_err();
        assert!(error.message.contains(message), "{error:?}");
    }
    let source = "@fret(1)\ntemplate Main { button { on drop(src: _, dst: _) => emit ping() } }";
    let blueprint = parse_blueprint(source).unwrap();
    let handler = &main_body(&blueprint)[0].children[0];
    assert_eq!(text(handler, "@bind:src"), "_");
    assert_eq!(text(handler, "@bind:dst"), "_");
}
