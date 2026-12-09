//! Shared entry points for libFuzzer and deterministic corpus tests.

use std::sync::OnceLock;

use fret_core::{
    ChangeSource, FocusMode, InputEvent, KeyCode, KeyStroke, Modifiers, NavDirection, NodeKind,
    NodeStyle, PointerButton, PointerId, UiTree, Utf16Range,
    layout::{
        Direction, Display, EdgeInsets, FlexDirection, FlexWrap, LayoutDirection, LayoutPass,
        Length, Overflow, Position, ViewportMetrics,
    },
    observe::SnapshotMode,
    text::{TextEditConfig, TextLayoutCache, TextStyle},
};
use fret_data::{
    BlueprintDraft, BlueprintError, DataStore, MountId, PatchOp, PathInterner, SandboxPolicy,
    UiBlueprint, ValidationIssue,
    asset::{AssetUri, InvalidAssetUri},
    expr::{CompiledExpr, ExprError},
    parse_blueprint,
    patch::{DebugMap, FretbArchive, FretbError, FretbHost},
    schema::{EngineRegistryPins, EngineSchemaManifest},
};
use fret_test::stateful::{Observations, UiOp, decode_ops, run_ops};

pub const MAX_INPUT_BYTES: usize = 4096;
pub const MAX_FRETB_BYTES: usize = 16_384;

fn bounded_text(input: &[u8]) -> Option<&str> {
    if input.len() > MAX_INPUT_BYTES {
        return None;
    }
    std::str::from_utf8(input).ok()
}

pub fn blueprint(input: &[u8]) -> Option<Result<UiBlueprint, BlueprintError>> {
    Some(parse_blueprint(bounded_text(input)?))
}

pub fn expression(input: &[u8]) -> Option<Result<CompiledExpr, ExprError>> {
    let source = bounded_text(input)?;
    let mut paths = PathInterner::default();
    Some(CompiledExpr::compile_expr(source, |path| {
        paths.intern(path)
    }))
}

pub fn asset_uri(input: &[u8]) -> Option<Result<AssetUri, InvalidAssetUri>> {
    let parsed = AssetUri::new(bounded_text(input)?);
    if let Ok(uri) = &parsed {
        assert_eq!(AssetUri::new(uri.as_str()).as_ref(), Ok(uri));
    }
    Some(parsed)
}

pub fn patch_batch(input: &[u8]) -> Option<Result<(), Vec<ValidationIssue>>> {
    let ops: Vec<PatchOp> = serde_json::from_str(bounded_text(input)?).ok()?;
    let document = parse_blueprint(
        r#"@fret(1)

state count: Int = 1
computed total: Value = count
template Main {
    text &status {
        value: total
    }
}
"#,
    )
    .expect("the sandbox fixture must parse");
    let mut draft = BlueprintDraft::new(document);
    let namespace = MountId("mod.sample".into());
    let mut policy = SandboxPolicy::for_mount(namespace.clone());
    policy.limits.max_patch_ops_per_batch = 2;

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = draft
        .mount(&mut tree, &mut store, "Main", Some(namespace), &policy)
        .expect("the sandbox fixture must mount");

    let source_before = draft.clone();
    let tree_before = tree.snapshot(SnapshotMode::Public);
    let store_before = store.snapshot();
    let result = draft.apply(&mut tree, &mut store, &mut mounted, &policy, ops);
    if result.is_err() {
        assert_eq!(draft.source(), source_before.source());
        assert_eq!(
            BlueprintDraft::from_mounted(&mounted).source(),
            source_before.source(),
        );
        assert_eq!(tree.snapshot(SnapshotMode::Public), tree_before);
        assert_eq!(store.snapshot(), store_before);
    }
    Some(result)
}

/// Replays a bounded operation stream, including its edit teardown, and returns the
/// decoded operations and the transitions validated by the stateful oracles.
#[must_use]
pub fn stateful_ui(input: &[u8]) -> (Vec<UiOp>, Observations) {
    let operations = decode_ops(&input[..input.len().min(MAX_INPUT_BYTES)]);
    let observed = if operations.is_empty() {
        Observations::default()
    } else {
        run_ops(&operations)
    };
    (operations, observed)
}

struct ReferenceFretb {
    manifest: EngineSchemaManifest,
    v2: Vec<u8>,
    v1: Vec<u8>,
    fretsym: Vec<u8>,
}

fn reference_fretb() -> &'static ReferenceFretb {
    static REFERENCE: OnceLock<ReferenceFretb> = OnceLock::new();
    REFERENCE.get_or_init(|| {
        let source = r#"@fret(1)
extern count: Int
action apply(Int)
template Screen {
    box {
        width: 100%;
        button {
            key: "apply";
            value: f"Step {count}";
            width: 120px;
            on click => emit apply(count + 1);
        }
    }
}
"#;
        let module = parse_blueprint(source)
            .expect("reference .fretb blueprint parses")
            .compile(&[])
            .expect("reference .fretb blueprint compiles");
        let digest = "0".repeat(64);
        let manifest = module
            .engine_schema_manifest(
                1,
                EngineRegistryPins {
                    intrinsics: digest.clone(),
                    codecs: digest.clone(),
                    directives: digest.clone(),
                    capabilities: digest.clone(),
                    reflection: digest,
                },
            )
            .expect("reference manifest builds");
        let (ir, debug) = module.compiled_ir().expect("reference IR builds");
        let v2 = ir
            .to_fretb(&manifest, &[])
            .expect("reference FRETB2 encodes");
        let v1 = ir
            .to_fretb_v1(&manifest, &[])
            .expect("reference FRETB1 encodes");
        let fretsym = debug.to_fretsym(&v2).expect("reference FRETSYM encodes");
        ReferenceFretb {
            manifest,
            v2,
            v1,
            fretsym,
        }
    })
}

/// Returns a deterministic valid FRETB2 archive matching the fuzz verifier manifest.
#[must_use]
pub fn sample_fretb_v2() -> &'static [u8] {
    &reference_fretb().v2
}

/// Returns a deterministic valid legacy FRETB1 archive matching the fuzz verifier manifest.
#[must_use]
pub fn sample_fretb_v1() -> &'static [u8] {
    &reference_fretb().v1
}

/// Returns a deterministic valid FRETSYM debug map matching [`sample_fretb_v2`].
#[must_use]
pub fn sample_fretsym() -> &'static [u8] {
    &reference_fretb().fretsym
}

/// Exercises `.fretb` archive framing, template decoding, proof/digest admission,
/// sandbox policy checks, and `.fretsym` debug map parsing against arbitrary bytes.
pub fn decode_fretb(input: &[u8]) -> Option<Result<(), FretbError>> {
    if input.len() > MAX_FRETB_BYTES {
        return None;
    }
    let reference = reference_fretb();
    let host = FretbHost::new(&reference.manifest, &[]).expect("reference host builds");

    if let Ok(archive) = FretbArchive::open(input) {
        let names: Vec<String> = archive
            .templates()
            .take(16)
            .map(|entry| entry.name().to_owned())
            .collect();
        for name in names {
            let _ = archive.decode_template(&name);
        }
    }

    let _ = DebugMap::from_fretsym(input, &reference.v2);

    let namespace = MountId("fuzz.mod".into());
    let sandbox = SandboxPolicy::for_mount(namespace.clone());
    let _ = host.load_fretb(input, &sandbox, Some(&namespace));

    let trusted = host.load_fretb(input, &SandboxPolicy::trusted(), None);
    if let Ok(module) = &trusted
        && let Ok((ir, _)) = module.compiled_ir()
        && let Ok(reencoded) = ir.to_fretb(&reference.manifest, &[])
    {
        assert!(
            host.load_fretb(&reencoded, &SandboxPolicy::trusted(), None)
                .is_ok(),
            "accepted .fretb archive must roundtrip cleanly",
        );
    }
    Some(trusted.map(|_| ()))
}

/// Summary of one extreme layout and BiDi/IME torture pass.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct LayoutBidiReport {
    pub nodes: usize,
    pub editors: usize,
    pub layout_passes: usize,
}

fn extreme_length(tag: u8, payload: u8) -> Length {
    match tag % 10 {
        0 => Length::Auto,
        1 => Length::Px(f32::from(payload)),
        2 => Length::Px(0.0),
        3 => Length::Px(-f32::from(payload)),
        4 => Length::Px(1e6),
        5 => Length::Px(f32::NAN),
        6 => Length::Px(f32::INFINITY),
        7 => Length::Px(f32::NEG_INFINITY),
        8 => Length::Percent(f32::from(payload)),
        _ => Length::Percent(-f32::from(payload)),
    }
}

fn extreme_viewport_dim(byte: u8) -> f32 {
    match byte % 8 {
        0 => 0.0,
        1 => 1.0,
        2 => 320.0,
        3 => 1280.0,
        4 => 1e5,
        5 => -40.0,
        6 => f32::NAN,
        _ => f32::INFINITY,
    }
}

fn sample_bidi_text(selector: u8) -> &'static str {
    match selector % 8 {
        0 => "Hello שלום مرحبا 123",
        1 => "👨‍👩‍👧‍👦👩🏽‍💻e\u{0301}한글かな中文",
        2 => "\u{202E}RTL override\u{202C} + LTR (parentheses) [0..9]",
        3 => "الواجهة العربية مع 42.5px و Rust",
        4 => "",
        5 => "a\nb\r\nשלום\n中文排版测试\n\tindent",
        6 => "a\u{0300}\u{0301}\u{0302}\u{0303}\u{0304}combining",
        _ => "SuperLongUnbreakableTokenWithoutSpaces_שלום_مرحبا_日本語_1234567890",
    }
}

/// Builds a bounded adversarial UI tree with extreme numeric constraints (`NaN`/`Inf`/negative/deep
/// nesting) and mixed BiDi/CJK/ZWJ text editing, asserting finite layout bounds and valid UTF-16
/// selection/caret geometry invariants.
pub fn layout_bidi(input: &[u8]) -> Option<LayoutBidiReport> {
    if input.len() > MAX_INPUT_BYTES || input.is_empty() {
        return None;
    }
    let mut tree = UiTree::new();
    let mut text = TextLayoutCache::new();

    let root_dir = if input[0] & 1 == 0 {
        Direction::Ltr
    } else {
        Direction::Rtl
    };
    tree.set_root_language(root_dir, None);

    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.display = Display::Flex;
            style.flex_direction = if input[0] & 2 == 0 {
                FlexDirection::Column
            } else {
                FlexDirection::Row
            };
            style.width = Length::Percent(100.0);
            style.height = Length::Percent(100.0);
            style.overflow_x = Overflow::Scroll;
            style.overflow_y = Overflow::Scroll;
        }),
    );

    let mut nodes = vec![root];
    let mut editors = Vec::new();
    let mut cursor = 1usize;
    let node_budget = (usize::from(input[0] >> 2) % 36).saturating_add(4);

    while nodes.len() < node_budget && cursor + 4 <= input.len() {
        let kind_byte = input[cursor];
        let parent_byte = input[cursor + 1];
        let dim_a = input[cursor + 2];
        let dim_b = input[cursor + 3];
        cursor += 4;

        let parent = nodes[usize::from(parent_byte) % nodes.len()];
        let style = NodeStyle::default().with(|style| {
            style.display = match kind_byte & 0x03 {
                0 => Display::Flex,
                1 => Display::Grid,
                2 => Display::Contents,
                _ => Display::None,
            };
            style.flex_direction = if kind_byte & 0x04 == 0 {
                FlexDirection::Row
            } else {
                FlexDirection::Column
            };
            style.flex_wrap = if kind_byte & 0x08 == 0 {
                FlexWrap::NoWrap
            } else {
                FlexWrap::Wrap
            };
            style.direction = match (kind_byte >> 4) & 0x03 {
                0 => LayoutDirection::Inherit,
                1 => LayoutDirection::Ltr,
                _ => LayoutDirection::Rtl,
            };
            style.position = if kind_byte & 0x40 == 0 {
                Position::Relative
            } else {
                Position::Absolute
            };
            let overflow = match (kind_byte >> 6) & 0x03 {
                0 => Overflow::Visible,
                1 => Overflow::Hidden,
                2 => Overflow::Clip,
                _ => Overflow::Scroll,
            };
            style.overflow_x = overflow;
            style.overflow_y = overflow;
            style.width = extreme_length(dim_a, dim_b);
            style.height = extreme_length(dim_b, dim_a);
            style.min_width = extreme_length(dim_a.wrapping_add(3), dim_a);
            style.min_height = extreme_length(dim_b.wrapping_add(5), dim_b);
            style.max_width = extreme_length(dim_b.wrapping_add(2), dim_b);
            style.max_height = extreme_length(dim_a.wrapping_add(4), dim_a);
            style.padding = EdgeInsets::all(extreme_length(dim_a.wrapping_add(1), dim_b & 0x1f));
            style.margin = EdgeInsets::all(extreme_length(dim_b.wrapping_add(1), dim_a & 0x1f));
            style.gap = extreme_length(dim_a, dim_b & 0x0f);
            style.focus_mode = FocusMode::All;
        });

        let mode = (kind_byte >> 2) % 3;
        let is_editor = mode == 2;
        let kind = match mode {
            0 => NodeKind::Box,
            1 => NodeKind::Text(sample_bidi_text(dim_a).into()),
            _ => NodeKind::Text(sample_bidi_text(dim_b).into()),
        };
        let child = tree.spawn(kind, style);
        if mode != 0 {
            let _ = tree.node_mut(child).and_then(|mut node| {
                node.set_text_style(Some(TextStyle::default().with(|ts| {
                    ts.wrap = dim_a & 1 == 0;
                    ts.font_size = match dim_b % 5 {
                        0 => Length::Px(0.0),
                        1 => Length::Px(14.0),
                        2 => Length::Px(36.0),
                        3 => Length::Px(f32::NAN),
                        _ => Length::Px(-4.0),
                    };
                })))
            });
        }
        if is_editor {
            tree.set_text_input(
                child,
                Some(TextEditConfig::default().with(|config| config.multiline = dim_a & 2 != 0)),
            );
        }
        if tree.append_child(parent, child).is_ok() {
            nodes.push(child);
            if is_editor {
                editors.push(child);
            }
        }
    }

    let mut layout_passes = 0usize;
    let run_layout = |tree: &mut UiTree, text: &mut TextLayoutCache, w: f32, h: f32, scale: f32| {
        tree.layout(LayoutPass::new(ViewportMetrics::new([w, h])).with_text(text, scale));
        for &node in &nodes {
            if let Some(bounds) = tree.bounds(node) {
                assert!(
                    bounds.x.is_finite()
                        && bounds.y.is_finite()
                        && bounds.width.is_finite()
                        && bounds.height.is_finite(),
                    "non-finite layout bounds {bounds:?}",
                );
                assert!(
                    bounds.width >= 0.0 && bounds.height >= 0.0,
                    "negative layout bounds {bounds:?}",
                );
            }
        }
    };

    let scale = match input[0] % 4 {
        0 => 1.0,
        1 => 1.25,
        2 => 1.5,
        _ => 2.0,
    };
    run_layout(
        &mut tree,
        &mut text,
        extreme_viewport_dim(input[0]),
        extreme_viewport_dim(input.get(1).copied().unwrap_or(2)),
        scale,
    );
    layout_passes += 1;

    let _ = tree.dispatch(root, InputEvent::WindowFocus(true), Default::default());
    if let Some(&editor) = editors.first() {
        let _ = tree.set_focus_in(root, editor);
        tree.set_text_editing(editor, true);
    }

    while cursor < input.len() && layout_passes < 12 {
        let op = input[cursor];
        cursor += 1;
        let arg = input.get(cursor).copied().unwrap_or(0);
        match op % 10 {
            0 => {
                let start = usize::from(arg & 0x0f);
                let end = usize::from((arg >> 4) & 0x0f);
                let _ = tree.dispatch(
                    root,
                    InputEvent::ImePreedit {
                        text: sample_bidi_text(arg).into(),
                        selection_utf16: Some(Utf16Range::new(start, end)),
                    },
                    Default::default(),
                );
            }
            1 => {
                let _ = tree.dispatch(
                    root,
                    InputEvent::TextCommit(sample_bidi_text(arg).into()),
                    Default::default(),
                );
            }
            2 => {
                let _ = tree.dispatch(
                    root,
                    InputEvent::ImePreedit {
                        text: "".into(),
                        selection_utf16: None,
                    },
                    Default::default(),
                );
            }
            3 => {
                let key = match arg % 8 {
                    0 => KeyCode::Arrow(NavDirection::Left),
                    1 => KeyCode::Arrow(NavDirection::Right),
                    2 => KeyCode::Arrow(NavDirection::Up),
                    3 => KeyCode::Arrow(NavDirection::Down),
                    4 => KeyCode::Home,
                    5 => KeyCode::End,
                    6 => KeyCode::Backspace,
                    _ => KeyCode::Delete,
                };
                let modifiers = Modifiers {
                    shift: arg & 0x10 != 0,
                    ctrl: arg & 0x20 != 0,
                    ..Modifiers::default()
                };
                let _ = tree.dispatch(
                    root,
                    InputEvent::KeyDown {
                        stroke: KeyStroke::logical(key, modifiers),
                        repeat: false,
                    },
                    Default::default(),
                );
            }
            4 => {
                let _ = tree.dispatch(
                    root,
                    InputEvent::KeyDown {
                        stroke: KeyStroke::logical(KeyCode::Escape, Modifiers::default()),
                        repeat: false,
                    },
                    Default::default(),
                );
            }
            5 => {
                let point = [f32::from(arg), f32::from(arg.wrapping_mul(3))];
                let _ = tree.dispatch(
                    root,
                    InputEvent::PointerDown {
                        id: PointerId::Mouse,
                        point,
                        button: PointerButton::Primary,
                    },
                    Default::default(),
                );
                let _ = tree.dispatch(
                    root,
                    InputEvent::PointerUp {
                        id: PointerId::Mouse,
                        point,
                        button: PointerButton::Primary,
                    },
                    Default::default(),
                );
            }
            6 => {
                let next_dir = if tree.root_direction() == Direction::Ltr {
                    Direction::Rtl
                } else {
                    Direction::Ltr
                };
                tree.set_root_language(next_dir, None);
            }
            7 if !editors.is_empty() => {
                let editor = editors[usize::from(arg) % editors.len()];
                let _ = tree.set_focus_in(root, editor);
                tree.set_text_editing(editor, true);
            }
            8 => {
                run_layout(
                    &mut tree,
                    &mut text,
                    extreme_viewport_dim(arg),
                    extreme_viewport_dim(arg.wrapping_add(2)),
                    scale,
                );
                layout_passes += 1;
            }
            _ => {
                if let Some(&editor) = editors.first() {
                    let _ = tree.paste_text(editor, sample_bidi_text(arg), ChangeSource::Keyboard);
                }
            }
        }
        for &editor in &editors {
            if let Some(edit) = tree.text_edit(editor) {
                let caret = edit.caret_utf16();
                let range = Utf16Range::new(caret, caret);
                if let Some(rect) = tree.bounds_for_range_utf16(editor, range, &mut text) {
                    assert!(
                        rect.x.is_finite()
                            && rect.y.is_finite()
                            && rect.width.is_finite()
                            && rect.height.is_finite(),
                        "non-finite caret bounds {rect:?}",
                    );
                }
            }
        }
    }

    run_layout(&mut tree, &mut text, 360.0, 240.0, scale);
    layout_passes += 1;

    Some(LayoutBidiReport {
        nodes: nodes.len(),
        editors: editors.len(),
        layout_passes,
    })
}
