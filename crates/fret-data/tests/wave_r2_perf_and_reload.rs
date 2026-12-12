#![cfg(feature = "source")]
#![forbid(unsafe_code)]

use std::{
    fmt::Write,
    time::{Duration, Instant},
};

use allocation_counter::measure;
use fret_compiler::{CompileOptions, MemoryPackageFs, compile_package};
use fret_core::{
    InputEvent, NodeId, NodeKind, PseudoState, UiTree,
    layout::{AxisSizing, EdgeInsets, LayoutPass, Length, ViewportMetrics},
};
use fret_data::{
    DataStore, MountId, SandboxPolicy, SurfaceEnvironment, UiValue, ValueKey, parse_blueprint,
    patch::{
        MountOptions, VirtualAdapterSnapshot, VirtualAdapters, VirtualRowSize, patch_blueprint,
    },
    runtime::{BundleError, BundleMaterialBinding, BundleMountOptions, FretBundle, ModArchive},
};
use fret_loader::{
    DOMAIN_CONTENT, LoadError, MountProfile, SafeBytes, SectionKind, blake3_128_domain,
};
use fret_render::{Color, MaterialId};

fn text(tree: &UiTree, node: NodeId) -> &str {
    tree.text_content(node).unwrap().as_str()
}

fn hud(filler_count: usize, content: &str) -> String {
    let mut source = format!("@fret(1)\n{content}\n");
    for chunk in (0..filler_count).step_by(100) {
        let cells = (filler_count - chunk).min(100);
        writeln!(source, "row {{").unwrap();
        for _ in 1..cells {
            source.push_str("frame(w: 8px, h: 8px, bg: #23324b)\n");
        }
        source.push_str("}\n");
    }
    source.push_str("}}\n");
    source
}

fn compile_bytes(source: &str) -> Vec<u8> {
    let mut fs = MemoryPackageFs::new();
    fs.insert_text(
        "fret.toml",
        "[package]\nname = 'app'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/main.fret'\n",
    );
    fs.insert_text("src/main.fret", source);
    let output = compile_package(&fs, "", None, &CompileOptions::default());
    output
        .fretb
        .unwrap_or_else(|| panic!("{:?}", output.diagnostics))
}

fn seal_content(bytes: &mut [u8]) {
    let digest = blake3_128_domain(DOMAIN_CONTENT, &bytes[..48], &bytes[64..]);
    bytes[48..64].copy_from_slice(&digest);
}

#[test]
fn two_readers_on_a_ten_thousand_node_hud() {
    let source = hud(
        9_996,
        r##"
extern readonly hot: Bool = "hot"
export component Main() { col {
    frame &signal(bg: hot ? #ffffff : #000000)
    text &status(hot ? "hot" : "idle")
"##,
    );
    let bundle = FretBundle::compile_single_module(&source).unwrap();
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let hot = store.path("hot");
    assert!(store.set(hot, false.into()));
    let mut mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            BundleMountOptions {
                extern_paths: &[hot],
                ..Default::default()
            },
        )
        .unwrap();
    let signal = mount.named_node("signal").unwrap();
    let status = mount.named_node("status").unwrap();
    assert_eq!(tree.len(), 10_000);
    for toggle in [true, false] {
        assert!(store.set(hot, toggle.into()));
        mount.flush(&mut tree, &mut store).unwrap();
        tree.clear_dirty();
    }
    let mut elapsed = Duration::ZERO;
    for toggle in (0..64).map(|index| index % 2 == 0) {
        assert!(store.set(hot, toggle.into()));
        let info = measure(|| {
            let start = Instant::now();
            mount.flush(&mut tree, &mut store).unwrap();
            elapsed += start.elapsed();
        });
        assert_eq!(info.bytes_total, 0, "{info:?}");
        assert_eq!(mount.last_flush_node_count(), 2);
        assert_eq!(
            tree.style(signal).unwrap().background,
            if toggle { Color::WHITE } else { Color::BLACK }
        );
        assert_eq!(text(&tree, status), if toggle { "hot" } else { "idle" });
        tree.clear_dirty();
    }
    println!(
        "10,000-node flush mean {:?}, 2 evaluations, 0 B",
        elapsed / 64
    );
}

#[test]
fn flush_follows_component_values_local_state_pseudo_and_surface_inputs() {
    let source = r##"@fret(1)
export enum Mode { Quiet, Loud }
extern readonly level: Int = "level"
computed doubled: Int = level * 2
computed mode: Mode = level > 2 ? .Loud : .Quiet
tokens Palette { ink: Color = #000000 }
theme contrast for Palette { ink = #ffffff }
skin Indicator {
    opacity: 0.1
    when .hover { opacity: 0.2 }
    when .pressed { opacity: 0.3 }
    when .focus_visible { opacity: 0.4 }
    when .disabled { opacity: 0.5 }
    when .checked { opacity: 0.6 }
    when .invalid { opacity: 0.7 }
}
component Gauge(amount: Int) { text(f"{amount}") }
export component Main() {
    state count: Int = 1
    col &panel @theme(apply: $env.prefers_high_contrast ? contrast : Palette) {
        Gauge &gauge(amount: doubled)
        text &local(f"{count}")
        frame &indicator(skin: Indicator, bg: $Palette.ink, w: $view.w, h: 4dp, pad: 10px * $view.text_a11y_scale)
        frame &mirror(opacity: 0.1) @visual_from(&indicator, .hover) {
            when .hover { opacity: 0.8 }
        }
        text &direction($view.is_rtl ? "rtl" : "ltr")
        if doubled > 2 { text &large("large") }
        match mode {
            .Loud => { text &loud("loud") }
            .Quiet => { text &quiet("quiet") }
        }
    }
}
"##;
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let level = store.path("level");
    assert!(store.set(level, 1_i64.into()));
    let module = parse_blueprint(source).unwrap().compile(&[]).unwrap();
    let mut mount = module
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let root = mount.root();
    let indicator = mount.named_node("indicator").unwrap();
    let mirror = mount.named_node("mirror").unwrap();
    let gauge = mount.named_node("gauge").unwrap();
    let local = mount.named_node("local").unwrap();
    assert_eq!(text(&tree, gauge), "2");
    assert!(mount.set_local(&mut store, mount.root_instance(), "count", UiValue::I64(9)));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(text(&tree, local), "9");
    for (pseudo, opacity) in [
        (PseudoState::HOVERED, 0.2),
        (PseudoState::ACTIVE, 0.3),
        (PseudoState::FOCUS_VISIBLE, 0.4),
        (PseudoState::DISABLED, 0.5),
        (PseudoState::CHECKED, 0.6),
        (PseudoState::INVALID, 0.7),
    ] {
        tree.set_pseudo_state(indicator, pseudo, true);
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(
            tree.style(indicator).unwrap().opacity,
            opacity,
            "{pseudo:?}"
        );
        assert_eq!(
            tree.style(mirror).unwrap().opacity,
            if pseudo == PseudoState::HOVERED {
                0.8
            } else {
                0.1
            }
        );
        tree.set_pseudo_state(indicator, pseudo, false);
    }
    let environment = SurfaceEnvironment {
        high_contrast: true,
        font_scale: 1.5,
        ..SurfaceEnvironment::new(ViewportMetrics::new([900.0, 600.0]), 1.5, 2.0)
    };
    store.set_surface_environment(&tree, root, environment);
    store.set_system_locale(Some("ar"), fret_core::Direction::Rtl);
    mount.flush(&mut tree, &mut store).unwrap();
    let style = tree.style(indicator).unwrap();
    assert_eq!(style.background, Color::WHITE);
    assert_eq!(style.w, Some(AxisSizing::Fixed(Length::Px(900.0))));
    assert_eq!(style.h, Some(AxisSizing::Fixed(Length::Px(8.0))));
    assert_eq!(style.padding, EdgeInsets::all(Length::Px(15.0)));
    assert_eq!(text(&tree, mount.named_node("direction").unwrap()), "rtl");
    assert!(store.set(level, 3_i64.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(text(&tree, gauge), "6");
    assert!(mount.named_node("large").is_some());
    assert!(mount.named_node("loud").is_some());
    assert!(mount.named_node("quiet").is_none());
}

#[test]
fn a_switched_theme_is_rechecked_by_a_structural_reader() {
    let source = r##"@fret(1)
extern readonly bright: Bool = "bright"
tokens Palette { show_label: Bool = false }
theme light for Palette { show_label = true }
export component Main() {
    col &panel @theme(apply: bright ? light : Palette) {
        text &status($Palette.show_label ? "Light" : "Dark")
        if $Palette.show_label { text &label("Light") }
    }
}
"##;
    let bundle = FretBundle::compile_single_module(source).unwrap();
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let bright = store.path("bright");
    assert!(store.set(bright, false.into()));
    let mut mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            BundleMountOptions {
                extern_paths: &[bright],
                ..Default::default()
            },
        )
        .unwrap();
    assert!(mount.named_node("label").is_none());
    assert!(store.set(bright, true.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(text(&tree, mount.named_node("status").unwrap()), "Light");
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(text(&tree, mount.named_node("label").unwrap()), "Light");
}

#[test]
fn settled_layout_on_another_surface_leaves_local_readers_idle() {
    use fret_core::{Direction, layout::RootSizing};

    let mut fs = MemoryPackageFs::new();
    fs.insert_text("fret.toml", "[package]\nname = 'app'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/main.fret'\n[i18n]\ncanonical = 'locales/en.ftl'\nlocales = ['fr']\n");
    fs.insert_text("locales/en.ftl", "label = Label\n");
    fs.insert_text("locales/fr.ftl", "label = Libellé\n");
    fs.insert_text(
        "src/main.fret",
        r#"@fret(1)
extern readonly height: Int
export component Left() { frame &panel(w: 120px, h: height * 1px) }
export component Right() {
    col &host(w: 120px, h: 100px) @portal_host(space: .local, clip: .panel, modal: .local) {
        text &orientation($view.is_rtl ? "rtl" : "ltr")
        if $view.is_rtl { text &right("rtl") } else { text &left("ltr") }
        text &translation(t("label"))
        button &focus(focusable: true) @focus(request: 0)
        frame &popup(w: 12px, h: 12px) @portal(to: &host) @anchor_to(&focus)
    }
}
"#,
    );
    let bundle = FretBundle::compile_package(&fs, "", None, &CompileOptions::default()).unwrap();
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let height = store.path("height");
    assert!(store.set(height, 20_i64.into()));
    store.set_system_locale(Some("en"), Direction::Ltr);
    let options = BundleMountOptions {
        extern_paths: &[height],
        ..Default::default()
    };
    let mut left = bundle
        .mount("Left", &mut tree, &mut store, options)
        .unwrap();
    let mut right = bundle
        .mount("Right", &mut tree, &mut store, options)
        .unwrap();
    let viewport = ViewportMetrics::new([200.0, 160.0]);
    let (left_root, right_root) = (left.root(), right.root());
    let popup = right.named_node("popup").unwrap();
    let label = right.named_node("translation").unwrap();
    tree.layout(LayoutPass::new(viewport).for_root(left_root, RootSizing::Surface));
    tree.layout(LayoutPass::new(viewport).for_root(right_root, RootSizing::Surface));
    right.flush(&mut tree, &mut store).unwrap();
    let opening = tree.opening_id(popup).unwrap();
    assert_eq!(text(&tree, label), "Label");
    tree.clear_dirty();
    assert!(store.set(height, 40_i64.into()));
    left.flush(&mut tree, &mut store).unwrap();
    tree.layout(LayoutPass::new(viewport).for_root(left_root, RootSizing::Surface));
    let measured = measure(|| right.flush(&mut tree, &mut store).unwrap());
    assert_eq!(measured.bytes_total, 0, "{measured:?}");
    assert_eq!(right.last_flush_node_count(), 0);
    assert_eq!(tree.opening_id(popup), Some(opening));
    assert_eq!(tree.focused(), None);
    assert!(right.named_node("left").is_some());
    store.set_system_locale(Some("fr"), Direction::Ltr);
    right.flush(&mut tree, &mut store).unwrap();
    assert_eq!(right.last_flush_node_count(), 1);
    assert_eq!(text(&tree, label), "Libellé");
    assert_eq!(tree.opening_id(popup), Some(opening));
    tree.layout(
        LayoutPass::new(viewport)
            .for_root(right_root, RootSizing::Surface)
            .with_direction(Direction::Rtl),
    );
    right.flush(&mut tree, &mut store).unwrap();
    assert_eq!(text(&tree, right.named_node("orientation").unwrap()), "rtl");
    assert!(right.named_node("right").is_some());
}

#[test]
fn five_thousand_node_reload_keeps_occupants_and_drafts() {
    let source = hud(
        4_993,
        r##"
export component Main() {
    state note: String = "saved"
    col &page {
        frame &accent(bg: #123456, pad: 2px)
        text &caption("Original caption")
        text_input &editor(value <=> note using .enter)
        scroll_view &scroll(axis: .y, w: 100px, h: 20px) { frame(w: 10px, h: 120px) }
"##,
    );
    let revised = source
        .replace("#123456", "#ffffff")
        .replace("2px", "3px")
        .replace("Original caption", "Revised caption");
    let [old, new] =
        [&source, &revised].map(|source| FretBundle::compile_single_module(source).unwrap());
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let options = BundleMountOptions::default();
    let mut mount = old.mount("Main", &mut tree, &mut store, options).unwrap();
    let editor = mount.named_node("editor").unwrap();
    let scroll = mount.named_node("scroll").unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([1_000.0, 900.0])));
    assert!(tree.set_scroll_offset(scroll, [0.0, 12.0]));
    let state = mount.node_write_binding(editor, "value").unwrap().path;
    assert!(store.set(state, "retained".into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(tree.set_focus_in(mount.root(), editor));
    assert!(
        tree.dispatch(
            mount.root(),
            InputEvent::TextCommit(" draft".into()),
            Default::default()
        )
        .consumed
    );
    let draft = tree.text_edit(editor).unwrap().draft().to_owned();
    let occupants = mount
        .live_nodes()
        .map(|node| tree.occupant_id(node).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(tree.len(), 5_000);
    mount.take_delta();
    let mut times = Vec::with_capacity(101);
    let mut max_bytes = 0;
    for target in [&new, &old].into_iter().cycle().take(101) {
        let info = measure(|| {
            let start = Instant::now();
            mount
                .reload(target, "Main", &mut tree, &mut store, options)
                .unwrap();
            times.push(start.elapsed());
        });
        max_bytes = max_bytes.max(info.bytes_total);
        assert_eq!(mount.last_flush_node_count(), 2);
    }
    times.sort_unstable();
    println!(
        "5,000-node verified binary reload median {:?}, p99 {:?}, max {:?}, max {} B",
        times[50], times[99], times[100], max_bytes
    );
    if !cfg!(debug_assertions) {
        assert!(times[99] < Duration::from_micros(500), "{times:?}");
    }
    let accent = mount.named_node("accent").unwrap();
    let caption = mount.named_node("caption").unwrap();
    assert_eq!(tree.style(accent).unwrap().background, Color::WHITE);
    assert_eq!(
        tree.style(accent).unwrap().padding,
        EdgeInsets::all(Length::Px(3.0))
    );
    assert_eq!(text(&tree, caption), "Revised caption");
    assert_eq!(tree.focused(), Some(editor));
    assert_eq!(tree.text_edit(editor).unwrap().draft(), draft);
    assert_eq!(tree.scroll_offset(scroll), [0.0, 12.0]);
    assert_eq!(store.get(state), Some(&"retained".into()));
    assert!(occupants.iter().all(|id| id.is_live_in(&tree)));
    let delta = mount.take_delta();
    assert!(
        delta.spawned.is_empty() && delta.removed.is_empty() && delta.sessions_reset.is_empty()
    );

    let structural =
        FretBundle::compile_single_module(&revised.replace("}}\n", "frame &added\n}}\n")).unwrap();
    let start = Instant::now();
    mount
        .reload(&structural, "Main", &mut tree, &mut store, options)
        .unwrap();
    println!("5,000-node structural reload {:?}", start.elapsed());
    assert_eq!(
        mount.take_delta().spawned,
        [mount.named_node("added").unwrap()]
    );
    let namespace = MountId("wave-r2".into());
    let mut policy = SandboxPolicy::for_mount(namespace.clone());
    policy.limits.max_nodes = 2;
    let before = tree.style(accent);
    assert!(
        mount
            .reload(
                &old,
                "Main",
                &mut tree,
                &mut store,
                BundleMountOptions {
                    namespace: Some(&namespace),
                    sandbox: Some(&policy),
                    ..options
                }
            )
            .is_err()
    );
    assert_eq!(tree.len(), 5_001);
    assert_eq!(tree.style(accent), before);
    assert!(occupants.iter().all(|id| id.is_live_in(&tree)));
    assert!(mount.take_delta().removed.is_empty());

    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let mut source_mount = parse_blueprint(&source)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let caption = source_mount.named_node("caption").unwrap();
    let occupant = tree.occupant_id(caption).unwrap();
    let start = Instant::now();
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut source_mount,
        parse_blueprint(&revised).unwrap(),
    )
    .unwrap();
    println!(
        "5,000-node source reload with parsing and compilation {:?}",
        start.elapsed()
    );
    assert!(occupant.is_live_in(&tree));
    assert_eq!(text(&tree, caption), "Revised caption");
    #[cfg(feature = "hot-reload")]
    {
        let impact = source_mount.reload_impact().unwrap();
        assert!(impact.entering.is_empty());
        assert_eq!(impact.survivors.len(), 4_999);
        assert!(impact.survivors.iter().all(|entry| {
            entry.current == Some(entry.previous)
                && entry.decision == fret_data::patch::ReloadDecision::Preserve
        }));
    }
}

#[test]
fn hud_reload_5000_updates_one_keyed_cell() {
    let bundles = ["#23324b", "#e77c95"].map(|fill| {
        let mut source = String::from("@fret(1)\nexport component Main() { col(key: \"page\") {\n");
        for row in 0..49 {
            writeln!(source, "row(key: \"row-{row}\") {{").unwrap();
            for cell in 0..101 {
                let color = if (row, cell) == (0, 0) {
                    fill
                } else {
                    "#23324b"
                };
                writeln!(
                    source,
                    "frame(key: \"cell-{cell}\", w: 8px, h: 8px, bg: {color})"
                )
                .unwrap();
            }
            source.push_str("}\n");
        }
        source.push_str("}}");
        FretBundle::from_fretb(&compile_bytes(&source), &MountProfile::default()).unwrap()
    });
    for (bundle, count) in bundles.iter().zip([1, 2]) {
        let inks = bundle.section(SectionKind::InkAndGradient).unwrap();
        assert_eq!(SafeBytes(inks).u32_le(0), Some(count));
    }
    let colors = [
        Color::from_srgb8(0x23, 0x32, 0x4b, 0xff),
        Color::from_srgb8(0xe7, 0x7c, 0x95, 0xff),
    ];
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let options = BundleMountOptions::default();
    let mut mount = bundles[0]
        .mount("Main", &mut tree, &mut store, options)
        .unwrap();
    let root = mount.root();
    let row = tree.find_by_key(root, "row-0").unwrap();
    let cell = tree.find_by_key(row, "cell-0").unwrap();
    let neighbor = tree.find_by_key(row, "cell-1").unwrap();
    let occupants: Vec<_> = std::iter::once(root)
        .chain(mount.live_nodes())
        .map(|node| (node, tree.occupant_id(node).unwrap()))
        .collect();
    assert_eq!(occupants.len(), 5_000);
    tree.layout(LayoutPass::new(ViewportMetrics::new([1_000.0, 900.0])));
    mount.take_delta();

    let mut times = [Duration::ZERO; 101];
    let mut max_bytes = 0;
    let mut max_allocs = 0;
    for (index, target) in [1, 0].into_iter().cycle().take(103).enumerate() {
        tree.clear_dirty();
        let mut elapsed = Duration::ZERO;
        let info = measure(|| {
            let start = Instant::now();
            mount
                .reload(&bundles[target], "Main", &mut tree, &mut store, options)
                .unwrap();
            elapsed = start.elapsed();
        });
        if let Some(sample) = index.checked_sub(2) {
            times[sample] = elapsed;
            max_bytes = max_bytes.max(info.bytes_total);
            max_allocs = max_allocs.max(info.count_total);
        }
        assert_eq!(mount.last_flush_node_count(), 1);
        assert_eq!(mount.pool_watermark().static_ink_base, target as u32 + 1);
        assert_eq!(mount.root(), root);
        assert_eq!(tree.find_by_key(row, "cell-0"), Some(cell));
        assert_eq!(tree.style(cell).unwrap().background, colors[target]);
        assert_eq!(tree.style(neighbor).unwrap().background, colors[0]);
    }
    assert_eq!(tree.len(), 5_000);
    assert!(
        occupants
            .iter()
            .all(|(node, id)| tree.occupant_id(*node) == Some(*id))
    );
    assert_eq!(mount.take_delta(), Default::default());

    times.sort_unstable();
    println!(
        "HudReload5000 publication median {:?}, p99 {:?}, max {:?}, max {max_bytes} B ({max_allocs} allocations)",
        times[50], times[99], times[100],
    );
    assert!(max_bytes < 4_096, "warmed reload allocated {max_bytes} B");
    if !cfg!(debug_assertions) {
        assert!(times[99] < Duration::from_micros(500), "{times:?}");
    }
}

#[test]
fn reload_relinks_visual_inputs_and_updates_skin_tokens_and_motion() {
    let source = r##"@fret(1)
extern readonly first: Number = "first"
extern readonly second: Number = "second"
fn fade(value: Number) -> Number = value
tokens Palette { ink: Color = #123456 }
theme night for Palette { ink = #000000 }
skin Readout {
    bg: $Palette.ink
    opacity: 0.25
    when .hover { opacity: 0.75 }
}
export component Main() {
    col @theme(apply: night) {
        frame &sample(skin: Readout) @transition(prop: .opacity, duration: 200ms, curve: .linear)
        frame &signal(opacity: fade(first))
        frame(opacity: first + second)
    }
}
"##;
    let revised = source
        .replace("#000000", "#ffffff")
        .replace(".hover", ".checked")
        .replace("200ms", "400ms")
        .replace(" = value", " = value * 0.5 + 0.1")
        .replace("fade(first)", "fade(second)");
    let [old, next] =
        [source, revised.as_str()].map(|source| FretBundle::compile_single_module(source).unwrap());
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let first = store.path("first");
    let second = store.path("second");
    assert!(store.set(first, 0.1.into()));
    assert!(store.set(second, 0.2.into()));
    let options = BundleMountOptions {
        extern_paths: &[first, second],
        ..Default::default()
    };
    let mut mount = old.mount("Main", &mut tree, &mut store, options).unwrap();
    let sample = mount.named_node("sample").unwrap();
    let signal = mount.named_node("signal").unwrap();
    let occupant = tree.occupant_id(sample).unwrap();
    assert_eq!(tree.style(sample).unwrap().background, Color::BLACK);
    mount
        .reload(&next, "Main", &mut tree, &mut store, options)
        .unwrap();
    assert_eq!(mount.last_flush_node_count(), 2);
    assert!(occupant.is_live_in(&tree));
    assert_eq!(tree.style(sample).unwrap().background, Color::WHITE);
    assert_eq!(tree.style(signal).unwrap().opacity, 0.2);

    assert!(store.set(second, 0.3.into()));
    tree.set_pseudo_state(sample, PseudoState::CHECKED, true);
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.style(signal).unwrap().opacity, 0.25);
    assert!(tree.tick_animations(0.2));
    assert!((tree.style(sample).unwrap().opacity - 0.5).abs() < 0.001);
}

#[test]
fn keyframe_value_reload_refreshes_its_live_animation() {
    let source = r#"@fret(1)
keyframes pulse { from { opacity: 0.25 } to { opacity: 1.0 } }
export component Main() {
    col {
        frame &signal @animation(track: "pulse", frames: pulse, duration: 1s, curve: .linear, fill: .both)
        frame &idle
    }
}
"#;
    let revised = source.replace("opacity: 0.25", "opacity: 0.75");
    let [old, next] =
        [source, revised.as_str()].map(|source| FretBundle::compile_single_module(source).unwrap());
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let options = BundleMountOptions::default();
    let mut mount = old.mount("Main", &mut tree, &mut store, options).unwrap();
    let signal = mount.named_node("signal").unwrap();
    let occupant = tree.occupant_id(signal).unwrap();
    assert!(tree.tick_animations(0.25));
    assert_eq!(tree.style(signal).unwrap().opacity, 0.4375);

    mount
        .reload(&next, "Main", &mut tree, &mut store, options)
        .unwrap();
    assert!(occupant.is_live_in(&tree));
    assert_eq!(mount.last_flush_node_count(), 1);
    assert_eq!(tree.style(signal).unwrap().opacity, 0.75);
    assert!(tree.tick_animations(0.25));
    assert_eq!(tree.style(signal).unwrap().opacity, 0.8125);
}

#[test]
fn reload_readmits_a_virtual_snapshot_from_a_different_registry() {
    let source = r#"@fret(1)
extern readonly rows: VirtualAdapter<Int>
export component Main() {
    scroll_view &list(w: 120px, h: 80px) {
        for item in @virtual(rows, extent: 20px, capacity: 2, overscan: 0) { text(f"{item}") }
    }
}
"#;
    let bundle = FretBundle::compile_single_module(source).unwrap();
    let adapters = |value: i64| {
        let mut adapters = VirtualAdapters::default();
        let snapshot = VirtualAdapterSnapshot::new(
            1,
            1,
            vec![(ValueKey::U64(1), value.into())],
            0..1,
            VirtualRowSize::Fixed(20.0),
        )
        .unwrap();
        adapters.insert("rows", snapshot).unwrap();
        adapters
    };
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let original = adapters(10);
    let updated = adapters(20);
    let options = BundleMountOptions {
        virtual_adapters: Some(&original),
        ..Default::default()
    };
    let mut mount = bundle
        .mount("Main", &mut tree, &mut store, options)
        .unwrap();
    let list = mount.named_node("list").unwrap();
    let row = tree.children(list)[0];
    let occupant = tree.occupant_id(row).unwrap();
    assert_eq!(text(&tree, row), "10");
    mount
        .reload(&bundle, "Main", &mut tree, &mut store, options)
        .unwrap();
    assert_eq!(mount.last_flush_node_count(), 0);
    mount
        .reload(
            &bundle,
            "Main",
            &mut tree,
            &mut store,
            BundleMountOptions {
                virtual_adapters: Some(&updated),
                ..options
            },
        )
        .unwrap();
    assert!(occupant.is_live_in(&tree));
    assert_eq!(text(&tree, row), "20");
}

#[test]
fn a_material_source_and_its_registration_dirty_its_reader() {
    let bundle = FretBundle::compile_single_module(
        r#"@fret(1)
export component Main() { frame &surface @material("effect") }
"#,
    )
    .unwrap();
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let effect = store.path("host.effect");
    let material = BundleMaterialBinding::new("effect", effect, &[]).unwrap();
    let layout = material.layout().clone();
    let mut mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            BundleMountOptions {
                materials: &[material],
                ..Default::default()
            },
        )
        .unwrap();
    let surface = mount.named_node("surface").unwrap();
    let id = MaterialId(7);
    let generation = store.material_registry_mut().register(id, layout).unwrap();
    assert!(
        store
            .set_registered_material(effect, id, generation)
            .unwrap()
    );
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.kind(surface), Some(&NodeKind::custom(id)));
    assert_eq!(mount.last_flush_node_count(), 1);
    assert!(store.material_registry_mut().retire(id, generation));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.kind(surface), Some(&NodeKind::Box));
    assert_eq!(mount.last_flush_node_count(), 1);
}

#[test]
fn rejected_token_schema_keeps_the_current_projection_and_subscriptions() {
    let source = r##"@fret(1)
extern readonly level: Number = "level"
tokens Palette { ink: Color = #123456 }
theme night for Palette { ink = #ffffff }
export component Main() { frame &sample(bg: $Palette.ink, opacity: level) @theme(apply: night) }
"##;
    let mut bytes = compile_bytes(source);
    let profile = MountProfile::default();
    let good = FretBundle::from_fretb(&bytes, &profile).unwrap();
    let tokens = good.section_entry(SectionKind::RawTokenTables).unwrap();
    // The first base slot follows the 16-byte table and 8-byte schema headers.
    bytes[tokens.byte_offset as usize + 16 + 8 + 2] = 3;
    seal_content(&mut bytes);
    let bad = FretBundle::from_fretb(&bytes, &profile).unwrap();
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let level = store.path("level");
    assert!(store.set(level, 0.5.into()));
    let options = BundleMountOptions {
        extern_paths: &[level],
        ..Default::default()
    };
    let mut mount = good.mount("Main", &mut tree, &mut store, options).unwrap();
    let sample = mount.named_node("sample").unwrap();
    let occupant = tree.occupant_id(sample).unwrap();
    let style = tree.style(sample).unwrap();
    let watermark = mount.pool_watermark();
    mount.take_delta();
    tree.clear_dirty();
    let error = mount
        .reload(&bad, "Main", &mut tree, &mut store, options)
        .unwrap_err();
    assert_eq!(error.diagnostic_code(), "E612");
    assert!(occupant.is_live_in(&tree));
    assert_eq!(tree.style(sample).unwrap(), style);
    assert_eq!(mount.pool_watermark(), watermark);
    assert!(tree.dirty_nodes().is_empty());
    assert_eq!(mount.take_delta(), Default::default());
    assert!(store.set(level, 0.7.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.style(sample).unwrap().opacity, 0.7);
}

#[test]
fn malformed_headers_and_hashes_allocate_nothing() {
    let source = "@fret(1)\nexport component Main() { frame(bg: #123456) }";
    let bytes = compile_bytes(source);
    let profile = MountProfile::default();
    let good = FretBundle::from_fretb(&bytes, &profile).unwrap();
    for offset in [0, 6, 48, 16] {
        let mut malformed = bytes.clone();
        malformed[offset] ^= 1;
        let expected = if offset == 16 {
            seal_content(&mut malformed);
            LoadError::BindingOrVersionMismatch
        } else {
            LoadError::InvalidHeaderOrDigest
        };
        let start = Instant::now();
        let info = measure(|| {
            assert!(
                matches!(FretBundle::from_fretb(&malformed, &profile), Err(BundleError::Load(error)) if error == expected)
            );
        });
        println!(
            "rejected header byte {offset}, {:?}, {} B",
            start.elapsed(),
            info.bytes_total
        );
        assert_eq!(info.bytes_total, 0);
    }
    let start = Instant::now();
    let info = measure(|| {
        assert!(matches!(
            FretBundle::from_fretb_with_binding_hash(&bytes, &profile, [0; 16]),
            Err(BundleError::Load(LoadError::BindingOrVersionMismatch))
        ));
    });
    println!(
        "rejected pinned binding hash, {:?}, {} B",
        start.elapsed(),
        info.bytes_total
    );
    assert_eq!(info.bytes_total, 0);
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let mut mount = good
        .mount("Main", &mut tree, &mut store, BundleMountOptions::default())
        .unwrap();
    let before = tree.len();
    let start = Instant::now();
    let info = measure(|| {
        assert!(matches!(
            mount.reload(
                &good,
                "Main",
                &mut tree,
                &mut store,
                BundleMountOptions {
                    host_schema_hash: Some([0; 16]),
                    ..Default::default()
                }
            ),
            Err(BundleError::Load(LoadError::BindingOrVersionMismatch))
        ));
    });
    println!(
        "rejected reload binding hash, {:?}, {} B",
        start.elapsed(),
        info.bytes_total
    );
    assert_eq!(info.bytes_total, 0);
    assert_eq!(tree.len(), before);
}

#[test]
fn mod_overlay_tracks_the_app_and_its_pseudo_state() {
    let source = r##"@fret(1)
extern readonly alpha: Number = "alpha"
export component Main() {
    row &card(opacity: alpha) as export part card: Skin<Paint>
}
"##;
    let mut fs = MemoryPackageFs::new();
    fs.insert_text("fret.toml", "[workspace]\nmembers = ['host', 'patch']\n");
    fs.insert_text("host/fret.toml", "[package]\nname = 'app'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/main.fret'\n[exports]\n'.' = 'src/main.fret'\n");
    fs.insert_text("host/src/main.fret", source);
    fs.insert_text("patch/fret.toml", "[package]\nname = 'patch'\nversion = '1.0.0'\nrole = 'mod'\nentry = 'src/main.fret'\n[mod]\ntarget = 'app'\ntarget_version = '>=1.0, <2.0'\n");
    fs.insert_text(
        "patch/src/main.fret",
        "@fret(1)\n@mod override Main { part card { when .hover { opacity: 0.5 } } }",
    );
    let output = compile_package(
        &fs,
        "patch",
        None,
        &CompileOptions {
            pack_mod: true,
            ..Default::default()
        },
    );
    let archive = ModArchive::from_fretpak(
        &output
            .fretpak
            .unwrap_or_else(|| panic!("{:?}", output.diagnostics)),
        &MountProfile::default(),
    )
    .unwrap();
    let app = FretBundle::compile_package(&fs, "host", None, &CompileOptions::default()).unwrap();
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let alpha = store.path("alpha");
    assert!(store.set(alpha, 0.8.into()));
    let mut mount = app
        .mount(
            "Main",
            &mut tree,
            &mut store,
            BundleMountOptions {
                package: Some("app"),
                extern_paths: &[alpha],
                ..Default::default()
            },
        )
        .unwrap();
    let card = mount.named_node("card").unwrap();
    let layer = mount
        .mount_mod(&archive, &mut tree, &mut store)
        .unwrap()
        .id
        .unwrap();
    tree.set_pseudo_state(card, PseudoState::HOVERED, true);
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.style(card).unwrap().opacity, 0.5);
    assert!(store.set(alpha, 0.3.into()));
    tree.set_pseudo_state(card, PseudoState::HOVERED, false);
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.style(card).unwrap().opacity, 0.3);
    tree.set_pseudo_state(card, PseudoState::HOVERED, true);
    assert!(mount.unmount_mod(layer, &mut tree).unwrap());
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.style(card).unwrap().opacity, 0.3);
}

#[test]
fn resizing_the_app_ink_pool_readmits_the_active_mod() {
    let source = r##"@fret(1)
export component Main() {
    col {
        frame &accent(bg: #23324b)
        frame &base(bg: #23324b)
        frame &card as export part card: Skin<Paint>
    }
}
"##;
    let mut fs = MemoryPackageFs::new();
    fs.insert_text("fret.toml", "[workspace]\nmembers = ['host', 'patch']\n");
    fs.insert_text("host/fret.toml", "[package]\nname = 'app'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/main.fret'\n[exports]\n'.' = 'src/main.fret'\n");
    fs.insert_text("host/src/main.fret", source);
    fs.insert_text("patch/fret.toml", "[package]\nname = 'patch'\nversion = '1.0.0'\nrole = 'mod'\nentry = 'src/main.fret'\n[mod]\ntarget = 'app'\ntarget_version = '>=1.0, <2.0'\n");
    fs.insert_text(
        "patch/src/main.fret",
        "@fret(1)\n@mod override Main { part card { bg: #3a6b8c } }",
    );
    let output = compile_package(
        &fs,
        "patch",
        None,
        &CompileOptions {
            pack_mod: true,
            ..Default::default()
        },
    );
    let archive = ModArchive::from_fretpak(
        &output
            .fretpak
            .unwrap_or_else(|| panic!("{:?}", output.diagnostics)),
        &MountProfile::default(),
    )
    .unwrap();
    let before =
        FretBundle::compile_package(&fs, "host", None, &CompileOptions::default()).unwrap();
    fs.insert_text(
        "host/src/main.fret",
        source.replacen("#23324b", "#e77c95", 1),
    );
    let after = FretBundle::compile_package(&fs, "host", None, &CompileOptions::default()).unwrap();
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let options = BundleMountOptions {
        package: Some("app"),
        ..Default::default()
    };
    let mut mount = before
        .mount("Main", &mut tree, &mut store, options)
        .unwrap();
    let accent = mount.named_node("accent").unwrap();
    let card = mount.named_node("card").unwrap();
    let occupant = tree.occupant_id(card).unwrap();
    mount
        .reload(&after, "Main", &mut tree, &mut store, options)
        .unwrap();
    assert_eq!(mount.last_flush_node_count(), 1);
    let layer = mount
        .mount_mod(&archive, &mut tree, &mut store)
        .unwrap()
        .id
        .unwrap();
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(mount.mod_pool_base(layer).unwrap().static_ink_base, 2);
    let mod_color = Color::from_srgb8(0x3a, 0x6b, 0x8c, 0xff);
    assert_eq!(tree.style(card).unwrap().background, mod_color);

    for (bundle, base, color) in [
        (&before, 1, Color::from_srgb8(0x23, 0x32, 0x4b, 0xff)),
        (&after, 2, Color::from_srgb8(0xe7, 0x7c, 0x95, 0xff)),
    ] {
        mount
            .reload(bundle, "Main", &mut tree, &mut store, options)
            .unwrap();
        assert_eq!(mount.mod_pool_base(layer).unwrap().static_ink_base, base);
        assert_eq!(mount.pool_watermark().static_ink_base, base + 1);
        assert_eq!(tree.occupant_id(card), Some(occupant));
        assert_eq!(tree.style(card).unwrap().background, mod_color);
        assert_eq!(tree.style(accent).unwrap().background, color);
    }
}

#[test]
fn solid_ink_reload_preserves_an_open_portal_and_a_running_exit() {
    let source = r##"@fret(1)
extern readonly show_toast: Bool = "show_toast"
keyframes leave { from { opacity: 1 } to { opacity: 0 } }
export component Main() {
    col &surface(w: 240px, h: 140px) @portal_host(space: .local, clip: .panel, modal: .local) {
        button &accent(w: 60px, h: 20px, bg: #000000)
        frame &anchor(w: 50px, h: 20px)
        frame &popover(w: 80px, h: 30px)
            @portal(to: &surface) @anchor_to(&anchor, placement: .bottom_start)
        frame &banner(w: 120px, h: 20px, bg: linear_gradient(90deg, [(#ff0000, 0%), (#0000ff, 100%)]))
        frame(w: 20px, h: 20px, bg_image: { src: "assets/image.png", tint: #00ffff })
        if show_toast {
            frame &toast(w: 80px, h: 30px)
                @animation(frames: leave, track: "leave", duration: 1s, curve: .linear, phase: .exit)
        }
    }
}
"##;
    let mut fs = MemoryPackageFs::new();
    fs.insert_text(
        "fret.toml",
        "[package]\nname = 'app'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/main.fret'\n[assets]\ninclude = ['assets/*.png']\n",
    );
    fs.insert_bytes(
        "assets/image.png",
        b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x02\0\0\0\x02".to_vec(),
    );
    fs.insert_text("src/main.fret", source);
    let before = FretBundle::compile_package(&fs, "", None, &CompileOptions::default()).unwrap();
    fs.insert_text("src/main.fret", source.replace("#000000", "#ffffff"));
    let after = FretBundle::compile_package(&fs, "", None, &CompileOptions::default()).unwrap();
    fs.insert_text(
        "src/main.fret",
        source.replace(
            "button &accent",
            "frame &added(w: 4px, h: 4px)\n        button &accent",
        ),
    );
    let structural =
        FretBundle::compile_package(&fs, "", None, &CompileOptions::default()).unwrap();
    let ink = before.section(SectionKind::InkAndGradient).unwrap();
    assert_eq!(SafeBytes(ink).u32_le(4), Some(1));
    assert_eq!(SafeBytes(ink).u32_le(8), Some(1));
    assert_ne!(ink, after.section(SectionKind::InkAndGradient).unwrap());

    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let show_toast = store.path("show_toast");
    assert!(store.set(show_toast, true.into()));
    let options = BundleMountOptions {
        extern_paths: &[show_toast],
        ..Default::default()
    };
    let mut mount = before
        .mount("Main", &mut tree, &mut store, options)
        .unwrap();
    let [accent, popover, banner, toast] =
        ["accent", "popover", "banner", "toast"].map(|name| mount.named_node(name).unwrap());
    let layout = || LayoutPass::new(ViewportMetrics::new([240.0, 140.0]));
    tree.layout(layout());
    assert!(store.set(show_toast, false.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    tree.layout(layout());
    mount.flush(&mut tree, &mut store).unwrap();
    let opening = tree.opening_id(popover).unwrap();
    assert!(tree.layer_placement(popover).is_some());
    let gradient = tree.style(banner).unwrap().decoration.unwrap().gradient;
    assert!(gradient.is_some());
    let snapshot = tree.exit_snapshot_bounds(toast).unwrap();
    assert!(tree.tick_animations(0.25));
    assert_eq!(tree.style(toast).unwrap().opacity, 0.75);
    assert_eq!(tree.style(accent).unwrap().background, Color::BLACK);

    mount
        .reload(&after, "Main", &mut tree, &mut store, options)
        .unwrap();

    assert_eq!(
        mount.last_flush_node_count(),
        1,
        "only the edited style was projected"
    );
    assert_eq!(tree.style(accent).unwrap().background, Color::WHITE);
    assert_eq!(tree.opening_id(popover), Some(opening));
    assert_eq!(
        tree.style(banner).unwrap().decoration.unwrap().gradient,
        gradient
    );
    assert_eq!(tree.exit_snapshot_bounds(toast), Some(snapshot));
    assert_eq!(tree.style(toast).unwrap().opacity, 0.75);
    assert!(tree.tick_animations(0.25));
    assert_eq!(tree.style(toast).unwrap().opacity, 0.5);
    mount
        .reload(&structural, "Main", &mut tree, &mut store, options)
        .unwrap();
    assert!(mount.named_node("added").is_some());
    assert_eq!(tree.opening_id(popover), Some(opening));
    assert_eq!(tree.exit_snapshot_bounds(toast), Some(snapshot));
    assert_eq!(tree.style(toast).unwrap().opacity, 0.5);
    assert!(tree.tick_animations(0.5));
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(tree.kind(toast).is_none());
    assert_eq!(tree.opening_id(popover), Some(opening));
}

#[test]
fn presentation_reload_updates_static_gradient_stops_without_stale_paint() {
    let before = FretBundle::compile_single_module(
        r##"@fret(1)
export component Main() {
    frame &hero(w: 120px, h: 40px, bg: linear_gradient(90deg, [(#ff0000, 0%), (#0000ff, 100%)]))
}
"##,
    )
    .unwrap();
    let after = FretBundle::compile_single_module(
        r##"@fret(1)
export component Main() {
    frame &hero(w: 120px, h: 40px, bg: linear_gradient(90deg, [(#00ff00, 0%), (#0000ff, 100%)]))
}
"##,
    )
    .unwrap();
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let mut mount = before
        .mount("Main", &mut tree, &mut store, BundleMountOptions::default())
        .unwrap();
    let hero = mount.named_node("hero").unwrap();
    let initial = tree
        .style(hero)
        .unwrap()
        .decoration
        .and_then(|d| d.gradient);
    assert!(initial.is_some());

    mount
        .reload(
            &after,
            "Main",
            &mut tree,
            &mut store,
            BundleMountOptions::default(),
        )
        .unwrap();
    let updated = tree
        .style(hero)
        .unwrap()
        .decoration
        .and_then(|d| d.gradient);
    assert!(updated.is_some());
    assert_ne!(
        initial, updated,
        "editing a static gradient stop color must never leave stale gradient paint"
    );
}

#[test]
fn presentation_reload_stays_fast_when_solid_ink_pool_grows_shrinks_or_remaps() {
    fn grid_bundle(first: &str, second: &str, rest: &str) -> FretBundle {
        let mut source =
            String::from("@fret(1)\nexport component Main() {\n    col(key: \"root\") {\n");
        for i in 0..64 {
            let color = match i {
                0 => first,
                1 => second,
                _ => rest,
            };
            source.push_str(&format!(
                "        frame(key: \"cell-{i}\", w: 8px, h: 8px, bg: {color})\n"
            ));
        }
        source.push_str("    }\n}\n");
        FretBundle::compile_single_module(&source).unwrap()
    }

    let base_hex = "#23324b";
    let accent_hex = "#e77c95";
    let alt_hex = "#3a6b8c";
    let base_color = fret_render::Color::from_srgb8(0x23, 0x32, 0x4b, 0xff);
    let accent_color = fret_render::Color::from_srgb8(0xe7, 0x7c, 0x95, 0xff);
    let alt_color = fret_render::Color::from_srgb8(0x3a, 0x6b, 0x8c, 0xff);

    let b_uniform = grid_bundle(base_hex, base_hex, base_hex);
    let b_first_accent = grid_bundle(accent_hex, base_hex, base_hex);
    let b_two_accent = grid_bundle(accent_hex, accent_hex, base_hex);
    let b_rest_alt = grid_bundle(accent_hex, accent_hex, alt_hex);

    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let options = BundleMountOptions::default();
    let mut mount = b_uniform
        .mount("Main", &mut tree, &mut store, options)
        .unwrap();
    let root = mount.root();
    let cell0 = tree.find_by_key(root, "cell-0").unwrap();
    let cell1 = tree.find_by_key(root, "cell-1").unwrap();
    let cell2 = tree.find_by_key(root, "cell-2").unwrap();

    // 1. Growing the deduplicated solid ink table (1 -> 2) shifts handles on 63 unchanged cells,
    //    but only the 1 cell whose resolved RGBA actually changed should flush.
    mount
        .reload(&b_first_accent, "Main", &mut tree, &mut store, options)
        .unwrap();
    assert_eq!(mount.last_flush_node_count(), 1);
    assert_eq!(tree.find_by_key(root, "cell-0"), Some(cell0));
    assert_eq!(tree.style(cell0).unwrap().background, accent_color);
    assert_eq!(tree.style(cell1).unwrap().background, base_color);
    assert_eq!(tree.style(cell2).unwrap().background, base_color);

    // 2. Switching a second cell to an already-existing solid ink leaves InkAndGradient identical
    //    while changing one TemplateRom handle — still flushes exactly 1 node.
    mount
        .reload(&b_two_accent, "Main", &mut tree, &mut store, options)
        .unwrap();
    assert_eq!(mount.last_flush_node_count(), 1);
    assert_eq!(tree.style(cell0).unwrap().background, accent_color);
    assert_eq!(tree.style(cell1).unwrap().background, accent_color);
    assert_eq!(tree.style(cell2).unwrap().background, base_color);

    // 3. Editing the shared color in place after prior handle shifts must update all 62 cells.
    mount
        .reload(&b_rest_alt, "Main", &mut tree, &mut store, options)
        .unwrap();
    assert_eq!(mount.last_flush_node_count(), 62);
    assert_eq!(tree.style(cell0).unwrap().background, accent_color);
    assert_eq!(tree.style(cell1).unwrap().background, accent_color);
    assert_eq!(tree.style(cell2).unwrap().background, alt_color);

    // 4. Shrinking the solid ink table back to 1 entry must update all 64 cells cleanly and stay
    //    on the fast path across repeated back-and-forth reloads.
    mount
        .reload(&b_uniform, "Main", &mut tree, &mut store, options)
        .unwrap();
    assert_eq!(mount.last_flush_node_count(), 64);
    assert_eq!(tree.style(cell0).unwrap().background, base_color);
    assert_eq!(tree.style(cell1).unwrap().background, base_color);
    assert_eq!(tree.style(cell2).unwrap().background, base_color);

    mount
        .reload(&b_first_accent, "Main", &mut tree, &mut store, options)
        .unwrap();
    assert_eq!(mount.last_flush_node_count(), 1);
    mount
        .reload(&b_uniform, "Main", &mut tree, &mut store, options)
        .unwrap();
    assert_eq!(mount.last_flush_node_count(), 1);
    assert_eq!(tree.style(cell0).unwrap().background, base_color);
}

#[test]
fn fresh_bundle_sequential_5000_node_reload_and_extern_shared_rom_stay_fast() {
    let build_5k = |c0: &str, c1: &str| {
        let mut source = String::from("@fret(1)\nexport component Main() { col(key: \"page\") {\n");
        for row in 0..49 {
            writeln!(source, "row(key: \"row-{row}\") {{").unwrap();
            for cell in 0..101 {
                let color = if (row, cell) == (0, 0) {
                    c0
                } else if (row, cell) == (0, 1) {
                    c1
                } else {
                    "#23324b"
                };
                writeln!(
                    source,
                    "frame(key: \"cell-{cell}\", w: 8px, h: 8px, bg: {color})"
                )
                .unwrap();
            }
            source.push_str("}\n");
        }
        source.push_str("}}");
        FretBundle::from_fretb(&compile_bytes(&source), &MountProfile::default()).unwrap()
    };

    // Independent bundles A -> B -> C -> D (never toggling the same pair, bypassing reverse_ink_edit).
    let bundles = [
        build_5k("#23324b", "#23324b"),
        build_5k("#e77c95", "#23324b"),
        build_5k("#e77c95", "#3a6b8c"),
        build_5k("#48b89f", "#3a6b8c"),
        build_5k("#23324b", "#23324b"),
    ];
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let options = BundleMountOptions::default();
    let mut mount = bundles[0]
        .mount("Main", &mut tree, &mut store, options)
        .unwrap();
    let root = mount.root();
    let row = tree.find_by_key(root, "row-0").unwrap();
    let cell0 = tree.find_by_key(row, "cell-0").unwrap();
    let cell1 = tree.find_by_key(row, "cell-1").unwrap();

    let expected = [
        (
            1,
            1,
            Color::from_srgb8(0xe7, 0x7c, 0x95, 0xff),
            Color::from_srgb8(0x23, 0x32, 0x4b, 0xff),
        ),
        (
            2,
            1,
            Color::from_srgb8(0xe7, 0x7c, 0x95, 0xff),
            Color::from_srgb8(0x3a, 0x6b, 0x8c, 0xff),
        ),
        (
            3,
            1,
            Color::from_srgb8(0x48, 0xb8, 0x9f, 0xff),
            Color::from_srgb8(0x3a, 0x6b, 0x8c, 0xff),
        ),
        (
            4,
            2,
            Color::from_srgb8(0x23, 0x32, 0x4b, 0xff),
            Color::from_srgb8(0x23, 0x32, 0x4b, 0xff),
        ),
    ];
    for (idx, expected_flushed, want0, want1) in expected {
        tree.clear_dirty();
        let mut elapsed = Duration::ZERO;
        let info = measure(|| {
            let start = Instant::now();
            mount
                .reload(&bundles[idx], "Main", &mut tree, &mut store, options)
                .unwrap();
            elapsed = start.elapsed();
        });
        assert_eq!(mount.last_flush_node_count(), expected_flushed);
        assert_eq!(tree.style(cell0).unwrap().background, want0);
        assert_eq!(tree.style(cell1).unwrap().background, want1);
        assert!(
            info.bytes_total < 8_192,
            "step {idx} fresh 5k reload allocated {} B",
            info.bytes_total
        );
        if !cfg!(debug_assertions) {
            assert!(
                elapsed < Duration::from_millis(2),
                "step {idx} fresh 5k reload took {elapsed:?}"
            );
        }
    }

    // Extern-bound mount holds a second Arc<rom::Templates> for event scopes; editing one
    // static solid ink must stay on local presentation reload rather than full staging rebuild.
    let make_extern_bundle = |accent: &str| {
        let source = format!(
            "@fret(1)\nextern label: String\nexport component Main() {{\n  col {{\n    frame &accent(bg: {accent})\n    frame &base(bg: #23324b)\n    text(label)\n  }}\n}}"
        );
        FretBundle::from_fretb(&compile_bytes(&source), &MountProfile::default()).unwrap()
    };
    let ext_a = make_extern_bundle("#23324b");
    let ext_b = make_extern_bundle("#e77c95");
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let path = store.path("label");
    assert!(store.set(path, "hello".into()));
    let ext_opts = BundleMountOptions {
        extern_paths: &[path],
        ..BundleMountOptions::default()
    };
    let mut ext_mount = ext_a
        .mount("Main", &mut tree, &mut store, ext_opts)
        .unwrap();
    let accent = ext_mount.named_node("accent").unwrap();
    let occupant = tree.occupant_id(accent).unwrap();
    ext_mount
        .reload(&ext_b, "Main", &mut tree, &mut store, ext_opts)
        .unwrap();
    assert_eq!(ext_mount.last_flush_node_count(), 1);
    assert_eq!(tree.occupant_id(accent), Some(occupant));
    assert_eq!(
        tree.style(accent).unwrap().background,
        Color::from_srgb8(0xe7, 0x7c, 0x95, 0xff)
    );
}

#[test]
fn package_blueprint_snapshots_retain_source_uris() {
    let blueprint = fret_data::UiBlueprint::from_package_files(
        "",
        [
            (
                "fret.toml".to_owned(),
                b"[package]\nname = 'uri_app'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/main.fret'\n"
                    .to_vec(),
            ),
            (
                "src/main.fret".to_owned(),
                b"@fret(1)\nimport { Badge } from \"./badge.fret\"\nexport component Main() { Badge() }\n"
                    .to_vec(),
            ),
            (
                "src/badge.fret".to_owned(),
                b"@fret(1)\nexport component Badge() { text(\"ok\") }\n".to_vec(),
            ),
        ],
    )
    .unwrap();
    let uris: Vec<_> = (0..4)
        .filter_map(|id| blueprint.source_snapshot(id))
        .filter_map(|snapshot| snapshot.uri().map(|uri| uri.as_str().to_owned()))
        .collect();
    assert!(
        uris.iter().any(|uri| uri.ends_with("src/main.fret"))
            && uris.iter().any(|uri| uri.ends_with("src/badge.fret")),
        "expected package snapshots to retain URIs, got {uris:?}"
    );
}

#[test]
fn deep_component_mount_fits_within_half_mib_debug_stack() {
    // 10 nested component wrappers with slots + a keyed loop + primitive containers produce
    // >80 `Build::walk` steps (just under MAX_EXPANSION_DEPTH = 96) and must mount cleanly on a
    // 512 KiB debug thread stack with O(1) Rust call stack depth.
    let mut source = String::from("@fret(1)\n");
    for level in 0..9 {
        let next = level + 1;
        source.push_str(&format!(
            "component Layer{level}(label: String) {{\n    col(pad: 1px) {{\n        Layer{next}(label: label) {{\n            slot\n        }}\n    }}\n}}\n"
        ));
    }
    source.push_str(
        "component Layer9(label: String) {\n\
             row(gap: 2px) {\n\
                 text(label, key: \"leaf\")\n\
                 slot\n\
             }\n\
         }\n\
         export component Main() {\n\
             let items: List<String> = [\"deep-ok\"]\n\
             col &root {\n\
                 for item in items key item {\n\
                     Layer0(label: item) {\n\
                         frame(key: \"tail\", w: 4px, h: 4px)\n\
                     }\n\
                 }\n\
             }\n\
         }\n",
    );
    let bundle = FretBundle::compile_single_module(&source).unwrap();
    let handle = std::thread::Builder::new()
        .name("deep-mount-512kib".into())
        .stack_size(512 * 1024)
        .spawn(move || {
            let (mut tree, mut store) = (UiTree::new(), DataStore::new());
            let mut mount = bundle
                .mount("Main", &mut tree, &mut store, BundleMountOptions::default())
                .unwrap();
            mount.flush(&mut tree, &mut store).unwrap();
            let leaf = tree.find_by_key(mount.root(), "leaf").unwrap();
            assert_eq!(text(&tree, leaf), "deep-ok");
            assert!(tree.find_by_key(mount.root(), "tail").is_some());
        })
        .unwrap();
    handle.join().unwrap();
}
