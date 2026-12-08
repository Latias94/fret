use std::collections::BTreeMap;

use fret_tooling::{
    EditError, Position, Source, TextEdit,
    {
        catalog::{TagScope, load_descriptor_catalog_json},
        diagnostics::{SourceDiagnosticCode, projection_diagnostics, source_diagnostics},
        semantic::{
            CompletionKind, DocumentIndex, Projection, ReferenceKind, RenameError, SymbolKind,
            complete, hover, hover_projection, plan_rename, plan_rename_with_catalog,
        },
    },
};

fn scrubber() -> fret_data::schema::DescriptorCatalog {
    load_descriptor_catalog_json(include_str!("fixtures/scrubber.json")).unwrap()
}

fn at(index: &DocumentIndex, text: &str) -> Position {
    index.position(index.source().find(text).unwrap()).unwrap()
}

fn projection(index: &DocumentIndex) -> Projection<'_> {
    Projection {
        index,
        imports: BTreeMap::new(),
    }
}

#[test]
fn indexes_cst_symbols_and_utf16_ranges() {
    let source = "@fret(1)\r\nimport \"library.fret\" as library\r\nextern active: Bool\r\naction changed(Bool)\r\n@tokens {\r\n  space.md: 8px\r\n}\r\nexport template Card @anchor(\"card\") {\r\n  param title: String = \"标题🦊\"\r\n  state count: Number = 0\r\n  computed total: Number = count + 1\r\n  box &root {\r\n    text: f\"中文🦊 {title}\"\r\n    padding: $(space.md)\r\n    slot content\r\n    on change(value) => emit changed(active)\r\n    style(&root) { opacity: 1 }\r\n  }\r\n}\r\n";
    let index = DocumentIndex::new("card.fret", source);
    assert!(index.parse().is_ok(), "{:?}", index.parse().diagnostics());
    for (kind, name) in [
        (SymbolKind::Template, "Card"),
        (SymbolKind::ImportAlias, "library"),
        (SymbolKind::Extern, "active"),
        (SymbolKind::Action, "changed"),
        (SymbolKind::Param, "title"),
        (SymbolKind::State, "count"),
        (SymbolKind::Computed, "total"),
        (SymbolKind::Handle, "root"),
        (SymbolKind::Anchor, "card"),
        (SymbolKind::Token, "space.md"),
        (SymbolKind::Slot, "content"),
        (SymbolKind::Local, "value"),
    ] {
        assert!(
            index
                .symbols()
                .iter()
                .any(|symbol| symbol.kind == kind && symbol.name == name),
            "{kind:?} {name}"
        );
    }
    assert_eq!(index.imports()[0].path, "library.fret");
    let reference = index
        .references()
        .iter()
        .find(|reference| reference.name == "title")
        .unwrap();
    assert_eq!(
        reference.span.start.character,
        "    text: f\"中文🦊 {".encode_utf16().count()
    );
    assert_eq!(
        index.byte_offset(reference.span.start),
        Some(reference.span.bytes.start)
    );
    assert_eq!(
        index.byte_offset(Position {
            line: reference.span.start.line,
            character: reference.span.start.character - 3
        }),
        None
    );
    assert!(
        index
            .references()
            .iter()
            .any(|reference| reference.kind == ReferenceKind::Token
                && reference.name == "space.md")
    );
}

#[test]
fn incremental_index_matches_cold_parse_and_recovers_original_bytes() {
    let index = DocumentIndex::new(
        "a.fret",
        "@fret(1)\ntemplate Card {\n  state count: Number = 10\n  box { opacity: count }\n}\n",
    );
    let offset = index.source().find("10").unwrap();
    let edit = TextEdit {
        start: offset,
        end: offset + 2,
        replacement: "".into(),
    };
    assert_eq!(
        index.reparse("wrong-revision", &edit).unwrap_err(),
        EditError::Stale
    );
    let incremental = index.reparse(index.revision(), &edit).unwrap();
    let cold = DocumentIndex::new("a.fret", incremental.source());
    assert!(!incremental.parse().is_ok());
    assert_eq!(
        incremental.parse().root().green(),
        cold.parse().root().green()
    );
    assert_eq!(
        incremental.parse().diagnostics(),
        cold.parse().diagnostics()
    );
    assert_eq!(incremental.symbols(), cold.symbols());
    assert_eq!(incremental.references(), cold.references());
    assert_eq!(incremental.parse().lossless_print(), incremental.source());
    assert!(
        incremental
            .references()
            .iter()
            .any(|reference| reference.name == "count")
    );
}

#[test]
fn external_descriptor_drives_completion_hover_and_diagnostics() {
    let catalog = scrubber();
    let scope = TagScope {
        package: "timeline".into(),
        ..Default::default()
    };
    let text = "@fret(1)\ntemplate Demo {\n  Scrubber &scrubber {\n    visible: true\n    box @part(track)\n    box @visual-from(&scrubber, scrubbing)\n    on visibility-change(value) => emit changed(value)\n  }\n}\n";
    let index = DocumentIndex::new("demo.fret", text);
    assert!(index.parse().is_ok(), "{:?}", index.parse().diagnostics());
    let completion = complete(&index, &catalog, &scope, at(&index, "visible:"));
    for (kind, label) in [
        (CompletionKind::Property, "visible"),
        (CompletionKind::Port, "visibility"),
        (CompletionKind::Part, "track"),
        (CompletionKind::Event, "visibility-change"),
        (CompletionKind::Output, "scrubbing"),
        (CompletionKind::Directive, "visual-from"),
    ] {
        assert!(
            completion
                .iter()
                .any(|item| item.kind == kind && item.label == label),
            "{kind:?} {label}"
        );
    }
    let property = hover(&index, &catalog, &scope, at(&index, "visible:")).unwrap();
    assert!(property.contents.contains("Presence port visibility"));
    let part = hover(&index, &catalog, &scope, at(&index, "track)")).unwrap();
    assert!(part.contents.contains("Part track"));
    let output = hover(&index, &catalog, &scope, at(&index, "scrubbing)")).unwrap();
    assert!(output.contents.contains("Output scrubbing"));
    assert!(source_diagnostics(&index, &catalog, &scope).is_empty());

    let invalid = DocumentIndex::new(
        "demo.fret",
        &text
            .replace("visible:", "visibl:")
            .replace("@part(track)", "@part(trak)")
            .replace(", scrubbing)", ", scrubbng)"),
    );
    let diagnostics = source_diagnostics(&invalid, &catalog, &scope);
    for code in [
        SourceDiagnosticCode::UnknownProperty,
        SourceDiagnosticCode::UnknownPart,
        SourceDiagnosticCode::UnknownOutput,
    ] {
        let diagnostic = diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == code)
            .unwrap();
        assert_eq!(diagnostic.revision, invalid.revision());
        assert!(diagnostic.code.as_str().starts_with("descriptor."));
        assert_eq!(diagnostic.fixes.len(), 1);
        let source = Source::new(invalid.uri(), invalid.source());
        let fix = &diagnostic.fixes[0];
        let fixed = source.apply(&fix.revision, &fix.edits).unwrap();
        assert!(fret_syntax::parse(fixed.text()).is_ok());
    }
}

#[test]
fn completion_and_hover_work_on_damaged_documents_but_rename_does_not() {
    let catalog = scrubber();
    let scope = TagScope {
        package: "timeline".into(),
        ..Default::default()
    };
    let source = "@fret(1)\ntemplate Demo {\n  state amount: Number = 1\n  Scrubber {\n    visible: true\n    opacity: $(\n";
    let index = DocumentIndex::new("demo.fret", source);
    assert!(!index.parse().is_ok());
    assert!(hover(&index, &catalog, &scope, at(&index, "visible:")).is_some());
    let position = index.position(source.len()).unwrap();
    let completion = complete(&index, &catalog, &scope, position);
    assert!(completion.iter().any(|item| item.label == "amount"));
    assert!(completion.iter().any(|item| item.label == "Scrubber"));
    assert!(
        source_diagnostics(&index, &catalog, &scope)
            .iter()
            .all(
                |diagnostic| matches!(diagnostic.code, SourceDiagnosticCode::Syntax(_))
                    && diagnostic.fixes.is_empty()
            )
    );
    assert!(matches!(
        plan_rename(
            &[projection(&index)],
            index.uri(),
            index.revision(),
            at(&index, "amount"),
            "value"
        ),
        Err(RenameError::Damaged(_))
    ));
}

#[test]
fn rename_only_cst_identifiers_and_respects_scope() {
    let text = "@fret(1)\ntemplate A {\n  state count: Number = 1\n  box &root {\n    text: f\"count {count}\"\n    on change => set count = count + 1\n    // count\n  }\n}\ntemplate B {\n  state count: Number = 2\n  box { opacity: count }\n}\n";
    let index = DocumentIndex::new("a.fret", text);
    assert!(index.parse().is_ok(), "{:?}", index.parse().diagnostics());
    let edits = plan_rename(
        &[projection(&index)],
        index.uri(),
        index.revision(),
        at(&index, "count:"),
        "quantity",
    )
    .unwrap();
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0].edits.len(), 4);
    let source = Source::new(index.uri(), text);
    let changed = source.apply(index.revision(), &edits[0].edits).unwrap();
    assert!(changed.text().contains("f\"count {quantity}\""));
    assert!(changed.text().contains("// count"));
    assert!(changed.text().contains("state count: Number = 2"));
    assert!(changed.text().contains("set quantity = quantity + 1"));
    assert!(matches!(
        plan_rename(
            &[projection(&index)],
            index.uri(),
            index.revision(),
            at(&index, "count:"),
            "match"
        ),
        Err(RenameError::InvalidName(_))
    ));
}

#[test]
fn rename_export_across_alias_projections_and_reject_disagreement() {
    let definition = DocumentIndex::new("card.fret", "@fret(1)\nexport template Card { box }\n");
    let other = DocumentIndex::new("other.fret", "@fret(1)\nexport template Card { box }\n");
    let consumer = DocumentIndex::new(
        "app.fret",
        "@fret(1)\nimport \"cards.fret\" as cards\ntemplate App { cards::Card }\nstyle(cards::Card) { opacity: 1 }\n",
    );
    let mapped = Projection {
        index: &consumer,
        imports: BTreeMap::from([("cards.fret".into(), "card.fret".into())]),
    };
    let edits = plan_rename(
        &[projection(&definition), mapped.clone()],
        definition.uri(),
        definition.revision(),
        at(&definition, "Card"),
        "Panel",
    )
    .unwrap();
    assert_eq!(edits.len(), 2);
    assert_eq!(
        edits
            .iter()
            .find(|file| file.document == "app.fret")
            .unwrap()
            .edits
            .len(),
        2
    );
    let different = Projection {
        index: &consumer,
        imports: BTreeMap::from([("cards.fret".into(), "other.fret".into())]),
    };
    assert_eq!(
        plan_rename(
            &[
                projection(&definition),
                projection(&other),
                mapped,
                different
            ],
            definition.uri(),
            definition.revision(),
            at(&definition, "Card"),
            "Panel"
        ),
        Err(RenameError::Conflict)
    );
}

#[test]
fn package_only_symbols_follow_same_package_edges_and_selective_imports() {
    let library = DocumentIndex::new(
        "@example/ui/library.fret",
        "@fret(1)\nexport(package) type Restricted = String\nexport type Public = String\nexport type Omitted = String\n",
    );
    let barrel = DocumentIndex::new(
        "@example/ui/barrel.fret",
        "@fret(1)\nexport(package) import { Restricted as Internal } from \"library.fret\"\nexport import { Public } from \"library.fret\"\n",
    );
    let inside = DocumentIndex::new(
        "@example/ui/main.fret",
        "@fret(1)\nimport \"barrel.fret\" as ui\n",
    );
    let outside = DocumentIndex::new(
        "@example/other/main.fret",
        "@fret(1)\nimport \"@example/ui/barrel.fret\" as ui\n",
    );
    let resolve = |_: &DocumentIndex, path: &str| match path {
        "barrel.fret" | "@example/ui/barrel.fret" => Some(&barrel),
        "library.fret" => Some(&library),
        _ => None,
    };
    for (document, expected) in [
        (&inside, vec!["ui::Internal", "ui::Public"]),
        (&outside, vec!["ui::Public"]),
    ] {
        let visible = document.imported_symbols(document.source().len(), resolve);
        assert_eq!(
            visible
                .iter()
                .map(|symbol| symbol.spelling.as_str())
                .collect::<Vec<_>>(),
            expected
        );
    }
}

#[test]
fn selective_reexports_check_uniqueness_after_admitting_package_symbols() {
    let library = DocumentIndex::new(
        "@example/ui/library.fret",
        "@fret(1)\nexport(package) const restricted: Int = 1\n",
    );
    let aliases = DocumentIndex::new(
        "@example/ui/aliases.fret",
        "@fret(1)\nexport(package) import { restricted as shared } from \"library.fret\"\nexport theme shared {}\n",
    );
    let barrel = DocumentIndex::new(
        "@example/ui/barrel.fret",
        "@fret(1)\nexport import { shared as leaked } from \"aliases.fret\"\n",
    );
    let outside = DocumentIndex::new(
        "@example/other/main.fret",
        "@fret(1)\nimport \"@example/ui/barrel.fret\"\nimport { shared } from \"@example/ui/aliases.fret\"\n",
    );
    let resolve = |_: &DocumentIndex, path: &str| match path {
        "library.fret" => Some(&library),
        "aliases.fret" | "@example/ui/aliases.fret" => Some(&aliases),
        "@example/ui/barrel.fret" => Some(&barrel),
        _ => None,
    };

    let edge = &barrel.imports()[0];
    assert!(
        barrel
            .import_candidates(edge.span.bytes, resolve)
            .is_empty()
    );
    assert!(
        barrel
            .imported_item(edge.selection.as_ref().unwrap()[0].span.bytes, resolve)
            .is_none()
    );

    let visible = outside.imported_symbols(outside.source().len(), resolve);
    assert_eq!(visible.len(), 1, "{visible:?}");
    assert_eq!(visible[0].spelling, "shared");
    assert_eq!(visible[0].declaration.symbol().kind, SymbolKind::Theme);
}

#[test]
fn rename_public_part_preserves_private_mapping_and_forwarding_alias() {
    let library = DocumentIndex::new(
        "card.fret",
        "@fret(1)\nexport template Card { box export @part(button = inner) }\n",
    );
    let consumer = DocumentIndex::new(
        "app.fret",
        "@fret(1)\nimport \"card.fret\" as lib\ntemplate App { lib::Card export @part(confirm = button) }\nstyle(lib::Card::part(button)) { opacity: 1 }\n",
    );
    let consumer_projection = |index| Projection {
        index,
        imports: BTreeMap::from([("card.fret".into(), "card.fret".into())]),
    };
    let edits = plan_rename(
        &[projection(&library), consumer_projection(&consumer)],
        library.uri(),
        library.revision(),
        at(&library, "button"),
        "primary-action",
    )
    .unwrap();
    for (index, fragments) in [
        (&library, &["primary-action = inner"][..]),
        (
            &consumer,
            &["confirm = primary-action", "::part(primary-action)"][..],
        ),
    ] {
        let plan = edits
            .iter()
            .find(|edit| edit.document == index.uri())
            .unwrap();
        assert_eq!(plan.edits.len(), fragments.len());
        let result = Source::new(index.uri(), index.source())
            .apply(&plan.revision, &plan.edits)
            .unwrap();
        for fragment in fragments {
            assert!(result.text().contains(fragment));
        }
    }
    let shorthand = DocumentIndex::new(
        consumer.uri(),
        &consumer.source().replace("confirm = button", "button"),
    );
    let shorthand_edits = plan_rename(
        &[projection(&library), consumer_projection(&shorthand)],
        library.uri(),
        library.revision(),
        at(&library, "button"),
        "primary-action",
    )
    .unwrap();
    let plan = shorthand_edits
        .iter()
        .find(|plan| plan.document == shorthand.uri())
        .unwrap();
    let changed = Source::new(shorthand.uri(), shorthand.source())
        .apply(&plan.revision, &plan.edits)
        .unwrap();
    assert!(
        changed
            .text()
            .contains("export @part(button = primary-action)")
    );
}

#[test]
fn rename_linked_motion_and_themes_keeps_quotes_and_unrelated_strings() {
    let definition = DocumentIndex::new(
        "motion.fret",
        "@fret(1)\nexport keyframes pulse { to { opacity: 1 } }\nexport theme dark {}\n",
    );
    let barrel = DocumentIndex::new(
        "barrel.fret",
        "@fret(1)\nexport import \"motion.fret\" as skin\n",
    );
    let text = r##"@fret(1)
import "barrel.fret" as ui
enum State { Start, End }
template Main {
    state phase: State = Start
    choreography flow(phase) {
        from Start -> End { &panel { play "ui::skin::p\u{75}lse" duration: 100ms curve: "linear" } }
    }
    box &panel @animation(track: "pulse", frames: r#"ui::skin::pulse"#, duration: 100ms, curve: "linear") @theme(apply: ["ui::skin::dark"]) { text("ui::skin::dark") }
}
"##;
    let consumer = DocumentIndex::new("app.fret", text);
    let projections = [
        projection(&definition),
        Projection {
            index: &barrel,
            imports: BTreeMap::from([("motion.fret".into(), "motion.fret".into())]),
        },
        Projection {
            index: &consumer,
            imports: BTreeMap::from([("barrel.fret".into(), "barrel.fret".into())]),
        },
    ];
    for (old, new, expected) in [
        (
            "p\\u{75}lse",
            "appear",
            text.replace("p\\u{75}lse", "appear")
                .replace("ui::skin::pulse", "ui::skin::appear"),
        ),
        (
            "dark",
            "dim",
            text.replacen("ui::skin::dark", "ui::skin::dim", 1),
        ),
        (
            "skin",
            "motion",
            text.replace("ui::skin::p", "ui::motion::p").replacen(
                "ui::skin::dark",
                "ui::motion::dark",
                1,
            ),
        ),
    ] {
        let edits = plan_rename(
            &projections,
            consumer.uri(),
            consumer.revision(),
            at(&consumer, old),
            new,
        )
        .unwrap();
        assert_eq!(edits.len(), 2);
        let plan = edits
            .iter()
            .find(|plan| plan.document == consumer.uri())
            .unwrap();
        let changed = Source::new(consumer.uri(), text)
            .apply(&plan.revision, &plan.edits)
            .unwrap();
        assert_eq!(changed.text(), expected);
    }
}

#[test]
fn rename_updates_static_counts_and_nested_theme_applications() {
    use fret_data::{
        asset::{AssetBytes, AssetUri, LoadOutcome, MemoryAssetProvider, load_blueprint},
        patch::CustomTagSpec,
        schema::{AdapterDescriptor, AdapterTopology, TagDescriptor},
    };

    fn grid_descriptor() -> TagDescriptor {
        let mut descriptor =
            CustomTagSpec::new("audit_grid", &[]).descriptor("audit", 1, "audit.grid");
        descriptor.adapters.push(AdapterDescriptor {
            id: "audit-cells".into(),
            viewport: "root".into(),
            topology: AdapterTopology::Fixed,
            capacity: 16,
            dimensions: 2,
            row_type: None,
            cell_type: Some("Int".into()),
            writable_fields: Default::default(),
            reset: "audit.reset".into(),
            lease: "audit.lease".into(),
        });
        descriptor
    }

    let definitions = "@fret(1)\nexport const maximum: u64 = 4u64\nexport theme base {}\n";
    let source = r#"@fret(1)
import "definitions.fret" as lib
import { maximum, base } from "definitions.fret"
template Main {
    param maximum: Int = 1
    box @theme(apply: [base, ...[...[lib::base, "base"]]]) {
        for row in ([1, 2]) key (row) @bounded(max: maximum) { text(f"{row}") }
        for _ @virtual(adapter: "data-table", capacity: lib::maximum) { text("Row") }
        for _ @virtual(adapter: "audit-cells", rows: maximum, cols: lib::maximum) { text("Cell") }
        text(f"{maximum}")
    }
}
"#;
    let library = DocumentIndex::new("definitions.fret", definitions);
    let main = DocumentIndex::new("main.fret", source);
    let projections = [
        projection(&library),
        Projection {
            index: &main,
            imports: BTreeMap::from([("definitions.fret".into(), "definitions.fret".into())]),
        },
    ];
    let tags = [
        fret_table::DATA_TABLE_TAG,
        CustomTagSpec::new("audit_grid", &[]).with_authoring_descriptor(grid_descriptor),
    ];
    for (old, new, expected) in [
        (
            "maximum",
            "limit",
            source
                .replace("import { maximum", "import { limit")
                .replace("max: maximum", "max: limit")
                .replace("rows: maximum", "rows: limit")
                .replace("lib::maximum", "lib::limit"),
        ),
        ("base", "foundation", source.replace("base", "foundation")),
    ] {
        let plans = plan_rename(
            &projections,
            library.uri(),
            library.revision(),
            at(&library, old),
            new,
        )
        .unwrap();
        assert_eq!(plans.len(), 2, "{plans:?}");
        let mut provider = MemoryAssetProvider::default();
        for (index, expected) in [(&main, expected), (&library, definitions.replace(old, new))] {
            let plan = plans
                .iter()
                .find(|plan| plan.document == index.uri())
                .unwrap();
            let renamed = Source::new(index.uri(), index.source())
                .apply(&plan.revision, &plan.edits)
                .unwrap();
            assert_eq!(renamed.text(), expected);
            provider
                .insert(
                    index.uri(),
                    AssetBytes::Shared(renamed.text().as_bytes().into()),
                )
                .unwrap();
        }
        let LoadOutcome::Ready(blueprint) =
            load_blueprint(&mut provider, &AssetUri::new(main.uri()).unwrap()).unwrap()
        else {
            panic!("renamed workspace did not load");
        };
        let compiled = blueprint.compile(&tags).unwrap();
        compiled.manifest("Main").unwrap();
    }
}

#[test]
fn rename_private_part_expands_the_public_shorthand() {
    let index = DocumentIndex::new(
        "card.fret",
        "@fret(1)\ntemplate Card { box @part(button) export @part(button) }\nstyle(Card::part(button)) {}\n",
    );
    let plans = plan_rename(
        &[projection(&index)],
        index.uri(),
        index.revision(),
        at(&index, "button)"),
        "inner",
    )
    .unwrap();
    let changed = Source::new(index.uri(), index.source())
        .apply(index.revision(), &plans[0].edits)
        .unwrap();
    assert!(
        changed
            .text()
            .contains("@part(inner) export @part(button = inner)")
    );
    assert!(changed.text().contains("::part(button)"));
}

#[test]
fn scoped_slot_imports_shadow_outer_values_and_refuse_rename_targets() {
    let source = "@fret(1)\ntemplate Grid { slot cell(row: 0) }\ntemplate Demo {\n  state row: Int = 1\n  Grid { slot cell(row) { box { opacity: row } } }\n  Grid { slot cell(row: using) { box { opacity: using } } }\n  Grid { slot cell(row: row) { box { opacity: row } } }\n  box { opacity: row }\n}\n";
    let index = DocumentIndex::new("slots.fret", source);
    assert!(index.parse().is_ok(), "{:?}", index.parse().diagnostics());
    let slots: Vec<_> = index
        .symbols()
        .iter()
        .filter(|symbol| symbol.kind == SymbolKind::SlotBinding)
        .map(|symbol| symbol.name.as_str())
        .collect();
    assert_eq!(slots, ["row", "using", "row"]);
    let plans = plan_rename(
        &[projection(&index)],
        index.uri(),
        index.revision(),
        at(&index, "row: Int"),
        "key",
    )
    .unwrap();
    assert_eq!(plans[0].edits.len(), 2);
    let changed = Source::new(index.uri(), source)
        .apply(index.revision(), &plans[0].edits)
        .unwrap();
    assert_eq!(
        changed.text(),
        source
            .replace("state row:", "state key:")
            .replace("  box { opacity: row }\n}", "  box { opacity: key }\n}")
    );
    let alias = index
        .symbols()
        .iter()
        .find(|symbol| symbol.kind == SymbolKind::SlotBinding && symbol.name == "using")
        .unwrap();
    assert!(matches!(
        plan_rename(
            &[projection(&index)],
            index.uri(),
            index.revision(),
            alias.span.start,
            "local"
        ),
        Err(RenameError::Unsupported(SymbolKind::SlotBinding))
    ));

    let unresolved = DocumentIndex::new(
        index.uri(),
        "@fret(1)\ntemplate Demo { Missing { slot cell(row, other: row) { box { opacity: row } } } }\n",
    );
    let offset = unresolved.source().rfind("row").unwrap();
    assert_eq!(
        plan_rename(
            &[projection(&unresolved)],
            unresolved.uri(),
            unresolved.revision(),
            unresolved.position(offset).unwrap(),
            "local"
        ),
        Err(RenameError::Ambiguous)
    );
}

#[test]
fn contextual_value_names_are_valid_rename_targets() {
    let index = DocumentIndex::new(
        "value.fret",
        "@fret(1)\ntemplate Card { state count: Int = 1; box { opacity: count } }\n",
    );
    for name in ["key", "using"] {
        let edits = plan_rename(
            &[projection(&index)],
            index.uri(),
            index.revision(),
            at(&index, "count:"),
            name,
        )
        .unwrap();
        assert_eq!(edits[0].edits.len(), 2);
    }
}

#[test]
fn template_and_descriptor_collisions_are_reported_without_a_call_site() {
    let catalog = scrubber();
    let scope = TagScope {
        package: "timeline".into(),
        ..Default::default()
    };
    let index = DocumentIndex::new("controls.fret", "@fret(1)\ntemplate Scrubber {}\n");
    let diagnostic = source_diagnostics(&index, &catalog, &scope).pop().unwrap();
    assert_eq!(diagnostic.code, SourceDiagnosticCode::AmbiguousTag);
    assert!(diagnostic.message.contains("timeline::Scrubber"));
    assert_eq!(
        hover(&index, &catalog, &scope, at(&index, "Scrubber"))
            .unwrap()
            .contents,
        diagnostic.message
    );
    let index = DocumentIndex::new("controls.fret", "@fret(1)\ntemplate Card {}\n");
    assert_eq!(
        plan_rename_with_catalog(
            &[projection(&index)],
            &catalog,
            &[scope],
            index.uri(),
            index.revision(),
            at(&index, "Card"),
            "Scrubber"
        ),
        Err(RenameError::Conflict)
    );
}

#[test]
fn projected_collisions_point_to_imports_and_foreign_candidate_revisions() {
    let catalog = scrubber();
    let lib = DocumentIndex::new(
        "library/card.fret",
        "@fret(1)\nexport template Scrubber {}\n",
    );
    let app = DocumentIndex::new(
        "app.fret",
        "@fret(1)\nimport \"library/card.fret\"\nimport \"timeline/ui.fret\"\ntemplate Demo { Scrubber }\n",
    );
    let app_projection = Projection {
        index: &app,
        imports: [(lib.uri().into(), lib.uri().into())].into(),
    };
    let scope = TagScope {
        imports: vec!["timeline".into()],
        ..Default::default()
    };
    let diagnostics =
        projection_diagnostics(&app_projection, &[projection(&lib)], &catalog, &scope);
    let diagnostic = diagnostics
        .iter()
        .find(|item| item.code == SourceDiagnosticCode::AmbiguousTag)
        .unwrap();
    let location_text = |location: &fret_tooling::semantic::Location| {
        let index = if location.uri == app.uri() {
            &app
        } else {
            &lib
        };
        assert_eq!(location.revision, index.revision());
        &index.source()[location.span.bytes.start..location.span.bytes.end]
    };
    let related: Vec<_> = diagnostic.related.iter().map(location_text).collect();
    assert_eq!(
        related,
        ["\"library/card.fret\"", "\"timeline/ui.fret\"", "Scrubber"]
    );
    assert_eq!(
        hover_projection(
            &app_projection,
            &[projection(&lib)],
            &catalog,
            &scope,
            at(&app, "Scrubber")
        )
        .unwrap()
        .contents,
        diagnostic.message
    );

    let lib = DocumentIndex::new("library/card.fret", "@fret(1)\nexport template Card {}\n");
    let timeline = DocumentIndex::new("timeline/ui.fret", "@fret(1)\n");
    let mut app_projection = app_projection;
    app_projection
        .imports
        .insert(timeline.uri().into(), timeline.uri().into());
    assert_eq!(
        plan_rename_with_catalog(
            &[app_projection, projection(&lib), projection(&timeline)],
            &catalog,
            &[scope, TagScope::default(), TagScope::default()],
            lib.uri(),
            lib.revision(),
            at(&lib, "Card"),
            "Scrubber"
        ),
        Err(RenameError::Conflict)
    );
}

#[test]
fn ambiguous_descriptor_imports_point_to_the_host_resolved_paths() {
    let catalog = scrubber();
    let mut alternate = catalog.get("timeline", "Scrubber").unwrap().clone();
    alternate.package = "second".into();
    let mut other = fret_data::schema::DescriptorCatalog::default();
    other.register(alternate).unwrap();
    let catalog = fret_tooling::merge_descriptor_catalogs([&catalog, &other]).unwrap();
    let scope = TagScope {
        imports: vec!["timeline".into(), "second".into()],
        import_packages: [
            ("ui/card.fret".into(), "timeline".into()),
            ("components/detail.fret".into(), "second".into()),
        ]
        .into(),
        ..Default::default()
    };
    let index = DocumentIndex::new(
        "app.fret",
        "@fret(1)\nimport \"ui/card.fret\"\nimport \"components/detail.fret\"\ntemplate Demo { Scrubber }\n",
    );
    let diagnostic = source_diagnostics(&index, &catalog, &scope).pop().unwrap();
    assert_eq!(diagnostic.code, SourceDiagnosticCode::AmbiguousTag);
    assert_eq!(diagnostic.related.len(), 2);
    for (location, import) in diagnostic.related.iter().zip(index.imports()) {
        assert_eq!(location.uri, index.uri());
        assert_eq!(location.revision, index.revision());
        assert_eq!(location.span, import.span);
    }
}

#[test]
fn part_typo_fixes_respect_control_cardinality_placement_and_duplicates() {
    let catalog = scrubber();
    let scope = TagScope {
        package: "timeline".into(),
        ..Default::default()
    };
    for body in [
        "Scrubber { box @part(track); box @part(trak) }",
        "Scrubber { Scrubber @part(trak) {} }",
        "Scrubber { box @part(trak) @part(marker) }",
        "Scrubber { box @part(track); Scrubber { box @part(trak) } }",
    ] {
        let index = DocumentIndex::new(
            "parts.fret",
            &format!("@fret(1)\ntemplate Demo {{ {body} }}\n"),
        );
        let diagnostic = source_diagnostics(&index, &catalog, &scope)
            .into_iter()
            .find(|item| item.code == SourceDiagnosticCode::UnknownPart)
            .unwrap();
        assert_eq!(
            diagnostic.fixes.len(),
            usize::from(body.contains("; Scrubber")),
            "{body}"
        );
    }
}

#[test]
fn incremental_rejection_and_parity_cover_utf16_recovery_and_import_edges() {
    let source = "@fret(1)\r\nimport \"library.fret\" as lib\r\nexport template Card {\r\n  box { text: \"🦊\"; opacity: 1 }\r\n}\r\n";
    let mut index = DocumentIndex::new("incremental.fret", source);
    let emoji = source.find('🦊').unwrap();
    assert_eq!(
        index.position(emoji + 4).unwrap().character - index.position(emoji).unwrap().character,
        2
    );
    assert_eq!(
        index
            .reparse(
                index.revision(),
                &TextEdit {
                    start: emoji + 1,
                    end: emoji + 2,
                    replacement: String::new()
                }
            )
            .unwrap_err(),
        EditError::InvalidSpan {
            start: emoji + 1,
            end: emoji + 2
        }
    );
    let limited = DocumentIndex::from_parse(
        index.uri(),
        fret_syntax::parse_with_limits(
            source,
            fret_syntax::ParseLimits {
                max_bytes: source.len() as u32,
                ..Default::default()
            },
        ),
    );
    assert_eq!(
        limited
            .reparse(
                limited.revision(),
                &TextEdit {
                    start: 0,
                    end: 0,
                    replacement: "x".into()
                }
            )
            .unwrap_err(),
        EditError::ByteLimitExceeded
    );
    for (old, new) in [
        ("🦊", "😺🐾"),
        ("opacity: 1", "opacity:"),
        ("opacity: }", "opacity: 0.5 }"),
        ("library.fret\" as lib", "other.fret\" as other"),
        ("export template", "template"),
    ] {
        let start = index.source().find(old).unwrap();
        let expected = index.source().replacen(old, new, 1);
        index = index
            .reparse(
                index.revision(),
                &TextEdit {
                    start,
                    end: start + old.len(),
                    replacement: new.into(),
                },
            )
            .unwrap();
        let fresh = DocumentIndex::new(index.uri(), &expected);
        assert_eq!(index.source(), expected);
        assert_eq!(index.revision(), fresh.revision());
        assert_eq!(index.parse().diagnostics(), fresh.parse().diagnostics());
        assert_eq!(index.imports(), fresh.imports());
        assert_eq!(index.symbols(), fresh.symbols());
        assert_eq!(index.references(), fresh.references());
        assert_eq!(index.constructs(), fresh.constructs());
    }
}

#[test]
fn checks_directive_owners_and_rejects_semantically_invalid_typo_fixes() {
    let catalog = scrubber();
    let mut tag = catalog.get("timeline", "Scrubber").unwrap().clone();
    tag.directives.push(fret_data::schema::DirectiveDescriptor {
        key: "dial-mode".into(),
        payload: "Bool".into(),
        owners: ["node".into()].into_iter().collect(),
        capabilities: Default::default(),
        dependencies: Default::default(),
    });
    let mut catalog = fret_data::schema::DescriptorCatalog::default();
    catalog.register(tag).unwrap();
    let scope = TagScope {
        package: "timeline".into(),
        ..Default::default()
    };
    let index = DocumentIndex::new(
        "demo.fret",
        "@fret(1)\ntemplate Demo {\n  state shown: Bool = true\n  Scrubber @dial-mode(true) {\n    visible: true\n    visibl: false\n    defaul-visible <=> shown\n    style @dial-mode(true) {}\n  }\n}\n",
    );
    assert!(index.parse().is_ok(), "{:?}", index.parse().diagnostics());
    let diagnostics = source_diagnostics(&index, &catalog, &scope);
    assert_eq!(
        diagnostics
            .iter()
            .filter(|item| item.code == SourceDiagnosticCode::InvalidDirectiveOwner)
            .count(),
        1
    );
    let typos: Vec<_> = diagnostics
        .iter()
        .filter(|item| item.code == SourceDiagnosticCode::UnknownProperty)
        .collect();
    assert_eq!(typos.len(), 2);
    assert!(typos.iter().all(|item| item.fixes.is_empty()));
}
