use core::{cell::Cell, fmt::Write};

use fret_compiler::{CompileOptions, MemoryPackageFs, Severity};

use super::*;

const PRIVATE: &str = r#"@fret(1)
struct Account { label: String, code: Secret<String> }
export component App(account: Account, amount: Secret<Number>, detail: Secret<List<String?>?>?) {
    col {
        text(account.label)
        text(account.code, w: 120dp, truncate: true)
        text(f"{amount:.0}", w: 120dp, truncate: true)
        if detail != null { row }
    }
}
"#;

fn dag_id(bundle: &FretBundle, opcode: u8, filter: impl Fn(Dag<'_>) -> bool) -> u32 {
    let count = bundle
        .section_entry(SectionKind::FlatExprDag)
        .expect("DAG section")
        .elem_count;
    (0..count)
        .find(|&id| {
            bundle.dag(id).is_some_and(|dag| {
                filter(dag)
                    && dag
                        .ops
                        .as_chunks::<OP_BYTES>()
                        .0
                        .iter()
                        .any(|op| op.first() == Some(&opcode))
            })
        })
        .expect("matching DAG")
}

fn scope<'a>(bundle: &'a FretBundle, inputs: &'a impl VmInputs) -> Scope<'a> {
    Scope {
        bundle,
        inputs,
        is_mod: false,
        mod_hdr: false,
    }
}

#[derive(Default)]
struct Inputs<'a> {
    account: Option<&'a UiValue>,
    flag: bool,
    left: Option<u16>,
    inline_repetitions: Option<usize>,
    localization_calls: Cell<usize>,
}

impl VmInputs for Inputs<'_> {
    fn load(&self, source: Source) -> Option<InputValue<'_>> {
        let ty = source.ty;
        let value = match ty {
            TY_BOOL_ID => Input::Bits(u64::from(self.flag)),
            TY_NUMBER_ID => Input::Bits(1.5f64.to_bits()),
            TY_RATIO_ID => Input::Bits(0.125f64.to_bits()),
            TY_U64_ID => Input::Bits(u64::MAX),
            TY_STRING_ID if self.left == Some(source.a) => Input::Text("chosen"),
            TY_STRING_ID => return None,
            _ => Input::Ui(self.account?),
        };
        Some(InputValue { ty, value })
    }

    fn localize(
        &self,
        request: LocaleRequest<'_>,
        writer: &mut TextScratch<'_, '_>,
    ) -> Option<Localized> {
        self.localization_calls
            .set(self.localization_calls.get() + 1);
        let who = request.args?.field(0)?.as_text()?;
        write!(writer, "Welcome ").ok()?;
        writer.push_text(who).ok()?;
        if request.inline.is_some() {
            writer.write_str(": ").ok()?;
            for _ in 0..self.inline_repetitions.unwrap_or(1) {
                writer.push_inline(0).ok()?;
            }
            writer.write_str("!").ok()?;
            return Some(Localized::Rich);
        }
        Some(Localized::Text)
    }
}

#[test]
fn public_record_projection_preserves_the_secret_field_boundary() {
    let bundle = FretBundle::compile_single_module(PRIVATE).expect("verified app");
    let label = dag_id(&bundle, OP_FIELD_OR_TUPLE_GET, |dag| {
        dag.result_ty == TY_STRING_ID
    });
    let code = dag_id(&bundle, OP_FIELD_OR_TUPLE_GET, |dag| {
        dag.taint == TAINT_OUTER_SECRET
    });
    let input = UiValue::List([UiValue::from("Luna"), UiValue::from("private")].into());
    let inputs = Inputs {
        account: Some(&input),
        ..Inputs::default()
    };
    let mut tree = UiTree::new();

    let public = evaluate(&bundle, label, &inputs, &mut tree).expect("public projection");
    assert_eq!(public.value().taint(), TAINT_PUBLIC);
    assert_eq!(
        public
            .value()
            .as_text()
            .and_then(|text| text.resolve(&tree, bundle.text_bytes())),
        Some("Luna")
    );
    let secret = evaluate(&bundle, code, &inputs, &mut tree).expect("secret projection");
    assert_eq!(secret.value().taint(), TAINT_OUTER_SECRET);
    assert!(secret.value().as_text().is_none());
    assert_eq!(secret.value().is_null(), Err(VmFault::Type));
    assert_eq!(
        secret.value().to_owned_value(&tree, false),
        Err(VmFault::Type)
    );
    assert_eq!(
        secret.value().to_owned_value(&tree, true),
        Ok(UiValue::from("private"))
    );

    let program = bundle.dag(label).expect("label program");
    let scope = scope(&bundle, &inputs);
    let read = Read {
        scope,
        slots: &public.slots,
        pieces: &[],
    };
    let ty = scope
        .ty(*program.reg_types.first().expect("record type"))
        .expect("known record");
    let record = ValueRef::new(
        read,
        ValSlot::new(ty, scope.ui(ty, &input).expect("record")),
    );
    assert_eq!(record.taint(), TAINT_CONTAINS_SECRET);
    assert_eq!(record.len(), Some(2));
    assert!(record.field(0).and_then(ValueRef::as_text).is_some());
    assert!(record.field(1).and_then(ValueRef::as_text).is_none());
}

#[test]
fn list_shape_is_public_and_deep_equality_stays_secret() {
    let bundle = FretBundle::compile_single_module(
        r#"@fret(1)
struct Account { label: String, code: Secret<String> }
export component App(accounts: List<Account>, sealed: Secret<List<Account>>) {
    col {
        text(accounts[0].label)
        text(f"{len(accounts)}")
        text(f"{len(sealed)}", w: 120dp, truncate: true)
        text(f"{accounts[0] == accounts[1]}", w: 120dp, truncate: true)
    }
}
"#,
    )
    .expect("verified app");
    let account = |code: &str| UiValue::List([UiValue::from("Luna"), UiValue::from(code)].into());
    let entries = UiValue::List([account("first"), account("second")].into());
    let inputs = Inputs {
        account: Some(&entries),
        ..Inputs::default()
    };
    let mut tree = UiTree::new();
    for (opcode, taint, expected) in [
        (OP_INDEX_LIST, TAINT_PUBLIC, "Luna"),
        (OP_LIST_LEN, TAINT_PUBLIC, "2"),
        (OP_LIST_LEN, TAINT_OUTER_SECRET, "2"),
        (OP_EQ_NE_CMP, TAINT_OUTER_SECRET, "false"),
    ] {
        let id = dag_id(&bundle, opcode, |dag| dag.taint == taint);
        let result = evaluate(&bundle, id, &inputs, &mut tree).expect("evaluate list DAG");
        let value = result.value();
        assert_eq!(value.taint(), taint);
        assert_eq!(value.as_text().is_some(), taint == TAINT_PUBLIC);
        assert_eq!(
            value.to_owned_value(&tree, true),
            Ok(UiValue::from(expected))
        );
    }
}

#[test]
fn stored_secret_optionals_preserve_both_null_layers_and_present_lists() {
    let bundle = FretBundle::compile_single_module(PRIVATE).expect("verified app");
    let id = dag_id(&bundle, OP_IS_NULL, |dag| dag.result_ty == TY_BOOL_ID);
    let dag = bundle.dag(id).expect("null test DAG");
    let inputs = Inputs::default();
    let scope = scope(&bundle, &inputs);
    let ty = scope
        .ty(*dag.reg_types.first().expect("optional type"))
        .expect("optional secret list");
    assert_eq!(ty.taint, TAINT_CONTAINS_SECRET);
    assert!(is_nullable(ty.id) && is_nullable(ty.inner));
    let read = Read {
        scope,
        slots: &[],
        pieces: &[],
    };
    let tree = UiTree::new();
    let host_list = UiValue::List([UiValue::Null].into());
    let present = scope.ui(ty, &host_list).expect("present list");
    for (payload, outer_null, inner_null) in [
        (Payload::Null, true, false),
        (Payload::SecretNull, false, true),
        (present, false, false),
    ] {
        let value = ValueRef::new(read, ValSlot::new(ty, payload));
        assert_eq!(value.is_null(), Ok(outer_null));
        assert_eq!(value.len(), None);
        assert!(value.field(0).is_none());
        let stored = value
            .to_owned_value(&tree, true)
            .expect("private representation");
        let decoded = scope
            .input(ty, Input::Stored(&stored), &tree)
            .expect("reload private value");
        assert_eq!(matches!(decoded, Payload::Null), outer_null);
        assert_eq!(matches!(decoded, Payload::SecretNull), inner_null);
        if !outer_null && !inner_null {
            let list = ValSlot::new(ty, decoded);
            assert_eq!(read.collection_len(list), Ok(1));
            assert!(matches!(
                read.field(list, 0).and_then(ValSlot::get),
                Ok(Payload::Null)
            ));
        }
    }
}

#[test]
fn coalescing_an_outer_optional_wraps_the_public_fallback() {
    let bundle = FretBundle::compile_single_module(
        r#"@fret(1)
export component App(value: Secret<String>?) {
    text(value ?? "fallback", w: 120dp, truncate: true)
}
"#,
    )
    .expect("verified app");
    let id = dag_id(&bundle, OP_WRAP_SECRET, |dag| {
        dag.taint == TAINT_OUTER_SECRET
    });
    let mut tree = UiTree::new();
    for (input, expected) in [
        (UiValue::Null, "fallback"),
        (UiValue::from("chosen"), "chosen"),
    ] {
        let inputs = Inputs {
            account: Some(&input),
            ..Inputs::default()
        };
        let result = evaluate(&bundle, id, &inputs, &mut tree).expect("coalesced secret");
        let value = result.value();
        assert_eq!(value.taint(), TAINT_OUTER_SECRET);
        assert!(value.as_text().is_none());
        assert_eq!(
            value.to_owned_value(&tree, true),
            Ok(UiValue::from(expected))
        );
    }
}

#[test]
fn runtime_rejects_secret_control_flow_and_a_public_format_result() {
    let bundle = FretBundle::compile_single_module(PRIVATE).expect("verified app");
    let format = dag_id(&bundle, OP_FORMAT, |dag| dag.taint == TAINT_OUTER_SECRET);
    let dag = bundle.dag(format).expect("format DAG");
    let inputs = Inputs::default();
    let scope = scope(&bundle, &inputs);
    let secret = scope
        .ty(*dag.reg_types.first().expect("formatted number"))
        .expect("secret type");
    let public = scope.ty(TY_STRING_ID).expect("string type");
    let value = ValSlot::new(secret, Payload::Float(1.5));
    let read = Read {
        scope,
        slots: &[value],
        pieces: &[],
    };
    let op = |code, flags, operands| Op {
        code,
        flags,
        operands,
    };
    let mut operands = Operands {
        op: op(OP_FORMAT, 2, [0, 0, FMT_PRECISION_FLAG]),
        registers: [None, Some((0, value)), None],
        out: public,
        read,
    };
    let mut tree = UiTree::new();
    let mut scratch = Scratch::Live(&mut tree);
    assert!(matches!(
        format_part(operands, &mut scratch),
        Err(VmFault::Type)
    ));
    operands.out = scope.ty(dag.result_ty).expect("secret string type");
    assert!(matches!(
        format_part(operands, &mut scratch),
        Ok(Payload::Text(_))
    ));
    for spec in [1, FMT_PRECISION_FLAG | 19, FMT_PRECISION_FLAG | 0x200] {
        operands.op.operands[2] = spec;
        assert!(matches!(
            format_part(operands, &mut scratch),
            Err(VmFault::Type)
        ));
    }

    assert_eq!(
        ValSlot::new(secret, Payload::Bool(true)).public_bool(),
        Err(VmFault::Type)
    );
    operands.op = op(OP_IS_NULL, 1, [0, 0, 0]);
    operands.registers = [Some((0, value)), None, None];
    operands.out = scope.ty(TY_BOOL_ID).expect("bool type");
    let mut source = Source {
        dag_id: format,
        owner: dag.owner,
        kind: dag.kind,
        opcode: OP_IS_NULL,
        a: 0,
        b: 0,
        ty: TY_BOOL_ID,
    };
    assert!(matches!(
        execute(operands, source, 0, &mut scratch),
        Err(VmFault::Type)
    ));

    operands.op = op(OP_LOAD_I18N, 2, [0, 0, 0]);
    operands.registers = [None, Some((0, value)), None];
    operands.out = public;
    source.opcode = OP_LOAD_I18N;
    source.ty = TY_STRING_ID;
    assert!(matches!(
        localize(operands, source, &mut scratch, &mut [], &mut 0),
        Err(VmFault::Type)
    ));
    assert_eq!(inputs.localization_calls.get(), 0);
}

#[test]
fn phi_reads_only_the_executed_arm() {
    let bundle = FretBundle::compile_single_module(
        r#"@fret(1)
export component App(flag: Bool, selected: String, unavailable: String) {
    text(flag ? selected : unavailable)
}
"#,
    )
    .expect("verified app");
    let id = dag_id(&bundle, OP_PHI_MERGE, |dag| dag.result_ty == TY_STRING_ID);
    let program = bundle.dag(id).expect("branch program");
    let branch = program
        .ops
        .as_chunks::<OP_BYTES>()
        .0
        .iter()
        .position(|op| op.first() == Some(&OP_BRANCH_FALSE))
        .expect("branch");
    let left = Op::at(program.ops, branch + 1)
        .expect("then-arm load")
        .operands[0];
    let mut inputs = Inputs {
        flag: true,
        left: Some(left),
        ..Inputs::default()
    };
    let mut tree = UiTree::new();
    let result = evaluate(&bundle, id, &inputs, &mut tree).expect("evaluate chosen arm");
    assert_eq!(
        result
            .value()
            .as_text()
            .and_then(|text| text.resolve(&tree, bundle.text_bytes())),
        Some("chosen")
    );
    inputs.flag = false;
    assert!(matches!(
        evaluate(&bundle, id, &inputs, &mut tree),
        Err(VmFault::MissingInput)
    ));
}

#[test]
fn select_preserves_the_exact_nullable_join() {
    let bundle = FretBundle::compile_single_module(PRIVATE).expect("verified app");
    let inputs = Inputs::default();
    let scope = scope(&bundle, &inputs);
    let out = scope
        .ty(TY_STRING_ID | NULLABLE_TYPE_BIT)
        .expect("optional string");
    let text = ValSlot::new(
        scope.ty(TY_STRING_ID).expect("string"),
        Payload::Text(Text::Borrowed("present")),
    );
    let absent = ValSlot::new(scope.ty(TY_NULL_LITERAL).expect("null"), Payload::Null);
    let bool_ty = scope.ty(TY_BOOL_ID).expect("bool");
    let read = Read {
        scope,
        slots: &[],
        pieces: &[],
    };
    let source = Source {
        dag_id: 0,
        kind: DagOwnerKind::AppComponent,
        owner: 0,
        opcode: OP_SELECT,
        a: 0,
        b: 1,
        ty: out.id,
    };
    let mut tree = UiTree::new();
    for present in [true, false] {
        let operands = Operands {
            op: Op {
                code: OP_SELECT,
                flags: 7,
                operands: [0, 1, 2],
            },
            out,
            read,
            registers: [
                Some((0, text)),
                Some((1, absent)),
                Some((2, ValSlot::new(bool_ty, Payload::Bool(present)))),
            ],
        };
        let payload =
            execute(operands, source, 0, &mut Scratch::Live(&mut tree)).expect("select result");
        let value = ValueRef::new(read, ValSlot::new(out, payload));
        assert_eq!(value.ty(), out.id);
        assert_eq!(value.is_null(), Ok(!present));
        assert_eq!(value.as_text().is_some(), present);
    }
}

#[test]
fn grid_projects_fractional_track_sizes() {
    let bundle = FretBundle::compile_single_module(
        "@fret(1)\nexport component App() { grid(cols: [1fr, 2fr]) { row } }\n",
    )
    .expect("verified grid");
    let id = dag_id(&bundle, OP_MAKE_COMPOSITE, |dag| {
        bundle.nominal_kind(dag.result_ty) == Some(NominalTypeKind::List)
    });
    let mut tree = UiTree::new();
    let inputs = Inputs::default();
    let result = evaluate(&bundle, id, &inputs, &mut tree).expect("grid track list");
    let tracks = result.value();
    assert_eq!(tracks.len(), Some(2));
    for (index, weight) in [1.0, 2.0].into_iter().enumerate() {
        let value = tracks.field(index).expect("grid literal");
        assert_eq!(value.ty(), TY_TRACK_SIZE_ID);
        let track = value.as_track().expect("grid fractional track");
        assert_eq!(
            track.min,
            TrackBreadth::Length(LengthValue::Unit(LengthUnit::Px, 0.0))
        );
        assert_eq!(track.max, TrackBreadth::Fraction(weight));
        assert_eq!(track.repeat, 1);
    }
}

#[test]
fn mod_sdr_limits_straight_color_channels_with_partial_alpha() {
    let bundle = FretBundle::compile_single_module(PRIVATE).expect("verified app");
    let inputs = Inputs::default();
    let base = scope(&bundle, &inputs);
    let lanes = [0.75, 0.25, 0.0, 0.5];
    for (mod_hdr, expected) in [(false, [0.5, 0.25, 0.0, 0.5]), (true, lanes)] {
        let scope = Scope {
            is_mod: true,
            mod_hdr,
            ..base
        };
        let Payload::Color(result) = scope.rgba(lanes).expect("finite color") else {
            panic!("expected RGBA");
        };
        assert_eq!(result.premultiplied(), expected);
    }
}

#[test]
fn formatted_and_localized_text_reuse_frame_scratch() {
    let mut fs = MemoryPackageFs::new();
    fs.insert_text("fret.toml", "[package]\nname = 'app'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/main.fret'\n[i18n]\ncanonical = 'locales/en-US.ftl'\n");
    fs.insert_text(
        "locales/en-US.ftl",
        "known = Welcome {$who}\nemphasized = Welcome {$who}: <strong data-l10n-name=\"mark\"/>!\n",
    );
    fs.insert_text(
        "src/main.fret",
        r#"@fret(1)
export component App(value: Number, gain: Ratio, counter: u64) {
    col {
        text(f"{value:.0}|{value:.18}|{gain:.18}|{counter}")
        text(t("known", args: { who: f"λ{value:.0}" }))
        rich_text(t("emphasized", args: { who: f"λ{value:.0}" },
            inline: { mark: rich([span("Ada"), span(" 🚀", color: #fff)]) }))
    }
}
"#,
    );
    let compiled = fret_compiler::compile_package(&fs, "", None, &CompileOptions::default());
    assert!(
        compiled
            .diagnostics
            .iter()
            .all(|diagnostic| diagnostic.severity != Severity::Error),
        "{:?}",
        compiled.diagnostics
    );
    let bytes = compiled.fretb.expect("compiled app");
    let bundle = FretBundle::from_fretb(&bytes, &MountProfile::default()).expect("verified app");
    let format = dag_id(&bundle, OP_FORMAT, |dag| {
        dag.ops
            .as_chunks::<OP_BYTES>()
            .0
            .iter()
            .last()
            .is_some_and(|op| op.first() == Some(&OP_FORMAT))
    });
    let localized = dag_id(&bundle, OP_LOAD_I18N, |dag| dag.result_ty == TY_STRING_ID);
    let rich = dag_id(&bundle, OP_LOAD_I18N, |dag| {
        dag.result_ty == TY_RICH_TEXT_ID
    });
    let inputs = Inputs::default();
    let mut tree = UiTree::new();
    let frame = |tree: &mut UiTree| {
        tree.begin_frame();
        for (id, expected) in [
            (
                format,
                "2|1.500000000000000000|0.125000000000000000|18446744073709551615",
            ),
            (localized, "Welcome λ2"),
        ] {
            let result = evaluate(&bundle, id, &inputs, tree).expect("evaluate string DAG");
            let Some(Text::Ref(text)) = result.value().as_text() else {
                panic!("expected scratch text");
            };
            assert!(text.is_scratch());
            assert_eq!(tree.resolve_str(bundle.text_bytes(), text), Some(expected));
        }
        let result = evaluate(&bundle, rich, &inputs, tree).expect("evaluate rich locale DAG");
        let value = result.value();
        let expected = ["Welcome λ2: ", "Ada", " 🚀", "!"];
        assert_eq!(value.span_count(), Some(expected.len()));
        for (index, expected) in expected.into_iter().enumerate() {
            let span = value.span(index).expect("localized span");
            assert_eq!(span.text.resolve(tree, bundle.text_bytes()), Some(expected));
        }
        assert!(
            value.span(2).expect("styled span").style[0]
                .and_then(ValueRef::as_color)
                .is_some()
        );
    };
    frame(&mut tree);
    let allocations = allocation_counter::measure(|| frame(&mut tree));
    assert_eq!(allocations.count_total, 0, "{allocations:?}");
    assert_eq!(allocations.bytes_total, 0, "{allocations:?}");
    assert_eq!(inputs.localization_calls.get(), 4);

    let inputs = Inputs {
        inline_repetitions: Some(MAX_LOCALIZED_PIECES),
        ..Inputs::default()
    };
    assert!(matches!(
        evaluate(&bundle, rich, &inputs, &mut tree),
        Err(VmFault::Scratch)
    ));
}
