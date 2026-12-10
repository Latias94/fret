use fret_core::{
    NodeKind, NodeStyle, UiTree, UiValue,
    layout::{CalcLengths, LayoutPass, Length, ViewportMetrics},
};
#[cfg(feature = "source")]
use fret_data::{
    BlueprintDraft, DataStore, MountId, SandboxPolicy,
    expr::{CompiledExpr, EvalError, EvalFault, EvalOutcome, EvalScratch},
    parse_blueprint,
};

#[cfg(feature = "source")]
#[test]
fn bounded_mount_resolves_nested_calcs_against_live_metrics() {
    let source = r#"@fret(1)
extern readonly inset: Length
template Main {
    col {
        width: 200px
        height: 100px
        box { width: 50% - inset; height: 10px }
        box {
            width: clamp(40px, max((50% - inset) * 3 / 2, min(90px, 10vw + 1rem)) - 4px, 120px)
            height: 10px
        }
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let inset = store.path("inset");
    assert!(store.set(inset, Length::Px(20.0).into()));
    let namespace = MountId("mod.lengths".into());
    let mut policy = SandboxPolicy::for_mount(namespace.clone());
    policy.allow_read("inset");
    // Source admission also budgets the authored expression text.
    policy.limits.max_string_bytes = 80;
    let mut mount = BlueprintDraft::new(parse_blueprint(source).unwrap())
        .mount(&mut tree, &mut store, "Main", Some(namespace), &policy)
        .unwrap();
    let &[frame] = tree.children(mount.root()) else {
        panic!("expected the mounted column");
    };
    let &[simple, nested] = tree.children(frame) else {
        panic!("expected two measured boxes");
    };
    for node in [simple, nested] {
        assert!(matches!(tree.style(node).unwrap().width, Length::Calc(_)));
    }
    let mut metrics = ViewportMetrics::new([400.0, 200.0]);
    tree.layout(LayoutPass::new(metrics));
    assert_eq!(tree.bounds(simple).unwrap().width, 80.0);
    assert_eq!(tree.bounds(nested).unwrap().width, 116.0);

    assert!(store.set(inset, Length::Px(76.0).into()));
    mount.flush(&mut tree, &mut store).unwrap();
    tree.layout(LayoutPass::new(metrics));
    assert_eq!(tree.bounds(simple).unwrap().width, 24.0);
    assert_eq!(tree.bounds(nested).unwrap().width, 52.0);

    metrics.size = [500.0, 160.0];
    tree.layout(LayoutPass::new(metrics));
    assert_eq!(tree.bounds(nested).unwrap().width, 62.0);

    metrics.root_font_size = 30.0;
    tree.layout(LayoutPass::new(metrics));
    assert_eq!(tree.bounds(simple).unwrap().width, 24.0);
    assert_eq!(tree.bounds(nested).unwrap().width, 76.0);
}

#[cfg(feature = "source")]
#[test]
fn computed_length_keeps_its_type_and_structural_equality() {
    let source = r#"@fret(1)
extern readonly adjustment: Length
state initial: Length = responsive
state base: Length = 50% + 8px
computed responsive: Length = base - adjustment
computed fixed: Length = 25% + min(adjustment, 12px)
template Main {
    let outer: Length = clamp(40px, (responsive + 1rem) * 3 / 2, 150px)
    col {
        width: 200px
        height: 100px
        box {
            width: outer
            height: 10px
            padding-x: 5% + adjustment / 8
            box { width: 5px; height: 5px }
        }
        box { width: fixed; height: 10px }
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let adjustment = store.path("adjustment");
    assert!(store.set(adjustment, Length::Px(16.0).into()));
    let namespace = MountId("mod.locals".into());
    let mut mount = parse_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(
            &mut tree,
            &mut store,
            "Main",
            fret_data::patch::MountOptions {
                namespace: Some(namespace),
                ..Default::default()
            },
        )
        .unwrap();
    let frame = tree.children(mount.root())[0];
    let &[outer, fixed] = tree.children(frame) else {
        panic!("expected two measured boxes");
    };
    let content = tree.children(outer)[0];
    let metrics = ViewportMetrics::new([400.0, 200.0]);
    tree.layout(LayoutPass::new(metrics));
    assert_eq!(tree.bounds(outer).unwrap().width, 150.0);
    assert_eq!(tree.bounds(fixed).unwrap().width, 62.0);
    assert_eq!(tree.bounds(content).unwrap().x, 12.0);

    let base = store.find_path("mod.locals.base").unwrap();
    let fixed_path = store.find_path("mod.locals.fixed").unwrap();
    let initial_path = store.find_path("mod.locals.initial").unwrap();
    let responsive_path = store.find_path("mod.locals.responsive").unwrap();
    let initial_responsive = store.get(responsive_path).unwrap().clone();
    assert_eq!(store.get(initial_path), Some(&initial_responsive));
    let initial = store.get(base).unwrap().clone();
    assert!(CalcLengths::is_expression(&initial));
    assert!(CalcLengths::is_expression(store.get(fixed_path).unwrap()));
    let tag = initial.as_list().unwrap()[0].clone();
    assert!(!store.set(base, UiValue::from(vec![tag])));
    assert!(!store.set(base, UiValue::from(vec![Length::Px(12.0).into()])));
    assert_eq!(store.get(base), Some(&initial));
    let revision = store.revision(fixed_path);
    assert!(store.set(adjustment, Length::Px(32.0).into()));
    mount.flush(&mut tree, &mut store).unwrap();
    tree.layout(LayoutPass::new(metrics));
    assert_eq!(tree.bounds(outer).unwrap().width, 138.0);
    assert_eq!(tree.bounds(fixed).unwrap().width, 62.0);
    assert_eq!(tree.bounds(content).unwrap().x, 14.0);
    assert_eq!(store.revision(fixed_path), revision);
    assert_eq!(store.get(initial_path), Some(&initial_responsive));

    let replacement = CalcLengths::compose(
        "+",
        &[Length::Percent(50.0).into(), Length::Px(16.0).into()],
    )
    .unwrap();
    assert!(store.set(base, replacement.clone()));
    assert!(!store.set(base, replacement));
    mount.flush(&mut tree, &mut store).unwrap();
    tree.layout(LayoutPass::new(metrics));
    assert_eq!(tree.bounds(outer).unwrap().width, 150.0);
}

#[test]
fn typed_program_and_legacy_text_resolve_to_the_same_geometry() {
    let compose =
        |operator, operands: &[UiValue]| CalcLengths::compose(operator, operands).unwrap();
    let relative = compose(
        "-",
        &[Length::Percent(25.0).into(), Length::Px(15.0).into()],
    );
    let font_or_viewport = compose("min", &[Length::Vw(10.0).into(), Length::Rem(3.0).into()]);
    let preferred = compose("max", &[relative, font_or_viewport]);
    let program = compose(
        "clamp",
        &[Length::Px(30.0).into(), preferred, Length::Px(60.0).into()],
    );
    let text = CalcLengths::expression_text(&program).unwrap();
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(200.0);
            style.height = Length::Px(100.0);
        }),
    );
    let [typed, legacy] = [program, text.into()].map(|value| {
        let mut style = NodeStyle::default();
        assert!(style.apply_property("width", &value));
        tree.spawn_child(root, NodeKind::Box, style).unwrap()
    });
    for (viewport_width, root_font_size, expected) in [
        (400.0, 16.0, 40.0),
        (600.0, 16.0, 48.0),
        (600.0, 10.0, 35.0),
    ] {
        let mut metrics = ViewportMetrics::new([viewport_width, 200.0]);
        metrics.root_font_size = root_font_size;
        tree.layout(LayoutPass::new(metrics));
        assert_eq!(tree.bounds(typed).unwrap().width, expected);
        assert_eq!(tree.bounds(legacy).unwrap().width, expected);
    }
}

#[test]
fn malformed_calc_programs_do_not_apply_to_styles() {
    let px: UiValue = Length::Px(12.0).into();
    let percent: UiValue = Length::Percent(25.0).into();
    let program = CalcLengths::compose("+", &[percent.clone(), px.clone()]).unwrap();
    let cells = program.as_list().unwrap();
    let tag = cells[0].clone();
    let add = cells[3].clone();
    let mut style = NodeStyle::default();
    for bad in [
        tag.clone(),
        UiValue::from(cells[1..].to_vec()),
        UiValue::from(vec![tag.clone()]),
        UiValue::from(vec![tag.clone(), px.clone()]),
        UiValue::from(vec![tag.clone(), add.clone()]),
        UiValue::from(vec![tag.clone(), px.clone(), percent]),
        UiValue::from(vec![
            tag.clone(),
            px.clone(),
            UiValue::F64(1.0),
            add.clone(),
        ]),
        UiValue::from(vec![tag.clone(), px.clone(), Length::Auto.into(), add]),
        UiValue::from(vec![tag.clone(), px.clone(), px.clone(), UiValue::I64(-1)]),
        UiValue::from(vec![tag.clone(), program.clone()]),
        UiValue::from(vec![tag, Length::Px(f32::INFINITY).into()]),
    ] {
        assert!(!CalcLengths::is_expression(&bad), "{bad:?}");
        assert!(!style.apply_property("width", &bad), "{bad:?}");
        assert!(CalcLengths::compose("+", &[bad, px.clone()]).is_none());
    }
    assert!(style.apply_property("width", &program));
    assert_eq!(style.calc_length("calc(25% + 12px)"), Some(style.width));
    assert_eq!(
        CalcLengths::compose("-", &[program.clone(), px.clone()]),
        CalcLengths::compose("-", &["calc(25% + 12px)".into(), px.clone()]),
    );
    let local = UiValue::Length(style.width);
    let foreign = UiValue::from(vec![
        local.clone(),
        px.clone(),
        px.clone(),
        cells[3].clone(),
    ]);
    assert!(!NodeStyle::default().apply_property("width", &local));
    assert!(!style.apply_property("width", &foreign));
    assert!(CalcLengths::compose("+", &[local, px.clone()]).is_none());

    let mut longest = program;
    for _ in 0..62 {
        longest = CalcLengths::compose("+", &[longest, px.clone()]).unwrap();
    }
    let longest = CalcLengths::compose("negate", &[longest]).unwrap();
    assert!(CalcLengths::is_expression(&longest));
    assert!(CalcLengths::compose("negate", &[longest]).is_none());
}

#[cfg(feature = "source")]
#[test]
fn expression_arithmetic_keeps_equality_and_fault_recovery() {
    let eval = |source| {
        CompiledExpr::compile_expr(source, |_| unreachable!())
            .unwrap()
            .evaluate_outcome(&[], None, &mut EvalScratch::default())
    };
    for (source, equal) in [
        ("50% + 8px == 50% + 8px", true),
        ("50% + 8px == 50% + 9px", false),
        ("-(50% + 8px) == -(50% + 8px)", true),
    ] {
        assert_eq!(eval(source), Ok(EvalOutcome::Value(UiValue::Bool(equal))));
    }
    assert_eq!(
        eval("(50% + 8px) / 0"),
        Ok(EvalOutcome::Fault(EvalFault::ZeroDivisor))
    );
    assert_eq!(
        eval("(50% + 8px) / 0 recover 100% - 2px"),
        eval("100% - 2px")
    );
    assert_eq!(eval("len(50% + 8px)"), Err(EvalError::InvalidOperand));
}

#[cfg(feature = "source")]
#[test]
fn a_nested_calc_grid_bound_preserves_track_text_compatibility() {
    let source = r#"@fret(1)
template Main {
    grid {
        width: 200px
        height: 100px
        columns: [minmax(min(50% - 5px, 60px), 60px), 1fr]
        rows: [max(25% + 1rem, 40px)]
        box { grid-column: 2; grid-row: 1; width: 10px }
    }
}
"#;
    let mut tree = UiTree::new();
    let mount = parse_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(&mut tree, &mut DataStore::new(), "Main", Default::default())
        .unwrap();
    let grid = tree.children(mount.root())[0];
    let cell = tree.children(grid)[0];
    tree.layout(LayoutPass::new(ViewportMetrics::new([400.0, 200.0])));
    let bounds = tree.bounds(cell).unwrap();
    assert_eq!(bounds.x, 60.0);
    assert_eq!(bounds.height, 41.0);
}
