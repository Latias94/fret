//! Shared entry points for libFuzzer and deterministic corpus tests.

mod a11y_actions;
mod cpu_raster;
mod data_patch;
mod lsp_incremental;

use std::{collections::BTreeMap, sync::OnceLock};

pub use a11y_actions::{A11yActionsReport, a11y_actions};
pub use cpu_raster::{CpuRasterReport, cpu_raster};
pub use data_patch::{DataPatchReport, data_patch};
pub use lsp_incremental::{LspIncrementalReport, lsp_incremental};

use fret_compiler::{CompileOptions, MemoryPackageFs, compile_package};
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
    BlueprintDraft, BlueprintError, DataStore, MountId, SandboxLimit, SandboxPolicy, SourceSpan,
    UiBlueprint, ValidationIssue, ValidationKind,
    asset::{AssetUri, InvalidAssetUri},
    parse_blueprint,
    patch::patch_blueprint,
    runtime::{BundleError, FretBundle, ModArchive},
};
use fret_loader::{
    DOMAIN_CONTENT, FRETB_HEADER_LEN, FRETPAK_MAGIC, LoadError, MountProfile, SectionKind,
    blake3_128, blake3_128_domain, verify_fretb_envelope, verify_fretpak_envelope,
};
use fret_test::stateful::{Observations, UiOp, decode_ops, run_ops};
use fret_tooling::{
    Source,
    catalog::TagScope,
    patch::{PatchBatch, PatchOp as ToolingPatchOp, PatchSnapshot, plan_patch},
    standard_descriptor_catalog,
};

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

pub fn expression(
    input: &[u8],
) -> Option<Result<fret_syntax::Parse, Vec<fret_syntax::Diagnostic>>> {
    let source = bounded_text(input)?;
    let parsed = fret_syntax::parse_expr(source);
    assert_eq!(parsed.lossless_print(), source);
    if parsed.is_ok() {
        Some(Ok(parsed))
    } else {
        Some(Err(parsed.diagnostics().to_vec()))
    }
}

pub fn asset_uri(input: &[u8]) -> Option<Result<AssetUri, InvalidAssetUri>> {
    let parsed = AssetUri::new(bounded_text(input)?);
    if let Ok(uri) = &parsed {
        assert_eq!(AssetUri::new(uri.as_str()).as_ref(), Ok(uri));
    }
    Some(parsed)
}

const PATCH_FIXTURE: &str = r#"@fret(1)

export component Main() {
    state count: Int = 1
    computed total: Int = count
    col &root {
        text &status(f"{total}")
    }
}
"#;

pub fn patch_batch(input: &[u8]) -> Option<Result<(), Vec<ValidationIssue>>> {
    let ops: Vec<ToolingPatchOp> = serde_json::from_str(bounded_text(input)?).ok()?;
    let document = parse_blueprint(PATCH_FIXTURE).expect("the sandbox fixture must parse");
    let draft = BlueprintDraft::new(document);
    let namespace = MountId("mod.sample".into());
    let mut policy = SandboxPolicy::for_mount(namespace.clone());
    policy.limits.max_patch_ops_per_batch = 2;

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = draft
        .mount(
            &mut tree,
            &mut store,
            "Main",
            Some(namespace.clone()),
            &policy,
        )
        .expect("the sandbox fixture must mount");

    let tree_before = tree.snapshot(SnapshotMode::Public);
    let store_before = store.snapshot();

    let result: Result<(), Vec<ValidationIssue>> = (|| {
        if ops.len() > policy.limits.max_patch_ops_per_batch {
            return Err(vec![ValidationIssue {
                kind: ValidationKind::Limit(SandboxLimit::PatchOpsPerBatch),
                span: SourceSpan::default(),
                message: format!(
                    "PatchOpsPerBatch limit of {} exceeded",
                    policy.limits.max_patch_ops_per_batch
                ),
            }]);
        }
        let mut sources = BTreeMap::new();
        sources.insert(
            "entry.fret".into(),
            Source::new("entry.fret", PATCH_FIXTURE),
        );
        let mut tag_scopes = BTreeMap::new();
        tag_scopes.insert("entry.fret".into(), TagScope::default());
        let snapshot = PatchSnapshot {
            entry: "entry.fret".into(),
            sources,
            context: Default::default(),
            catalog: standard_descriptor_catalog(),
            tag_scopes,
        };
        let batch = PatchBatch {
            protocol: 2,
            baseline: snapshot.baseline(),
            ops,
        };
        let plan = plan_patch(&snapshot, &batch, None).map_err(|error| {
            vec![ValidationIssue {
                kind: ValidationKind::Blueprint,
                span: SourceSpan::default(),
                message: error.to_string(),
            }]
        })?;
        let patched_text = plan
            .drafts
            .get("entry.fret")
            .map(Source::text)
            .unwrap_or(PATCH_FIXTURE);
        let candidate = parse_blueprint(patched_text).map_err(|error| vec![error.into()])?;
        // Preflight sandbox admission on a throwaway draft so typed `ValidationIssue`
        // kinds (such as `ValidationKind::Tag`) are preserved before live reload.
        let _ = BlueprintDraft::new(candidate.clone()).mount(
            &mut UiTree::new(),
            &mut DataStore::new(),
            "Main",
            Some(namespace),
            &policy,
        )?;
        patch_blueprint(&mut tree, &mut store, &mut mounted, candidate)
            .map_err(|error| vec![error.into()])
    })();

    if result.is_err() {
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
    fretb: Vec<u8>,
    fretpak: Vec<u8>,
    binding_hash: [u8; 16],
}

fn reference_fretb() -> &'static ReferenceFretb {
    static REFERENCE: OnceLock<ReferenceFretb> = OnceLock::new();
    REFERENCE.get_or_init(|| {
        let host_source = r##"@fret(1)
extern readonly count: Int = "count"
action apply(Int) = "apply"
tokens Palette {
    accent: Color = #3b82f6
}
export component Screen() {
    frame &card(w: 100%, bg: $Palette.accent) as export part card: Skin<Paint> {
        button(key: "apply", w: 120px) {
            on click => emit apply(count + 1)
            text(f"Step {count}")
        }
    }
}
"##;
        let mod_source = r#"@fret(1)
@mod override Screen {
    part card {
        when .hover { opacity: 0.5 }
    }
}
"#;
        let mut fs = MemoryPackageFs::new();
        fs.insert_text("fret.toml", "[workspace]\nmembers = ['host', 'patch']\n");
        fs.insert_text(
            "host/fret.toml",
            "[package]\nname = 'app'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/main.fret'\n[exports]\n'.' = 'src/main.fret'\n",
        );
        fs.insert_text("host/src/main.fret", host_source);
        fs.insert_text(
            "patch/fret.toml",
            "[package]\nname = 'patch'\nversion = '1.0.0'\nrole = 'mod'\nentry = 'src/main.fret'\n[mod]\ntarget = 'app'\ntarget_version = '>=1.0, <2.0'\n",
        );
        fs.insert_text("patch/src/main.fret", mod_source);

        let app_out = compile_package(&fs, "host", None, &CompileOptions::default());
        let fretb = app_out
            .fretb
            .unwrap_or_else(|| panic!("reference ABI v1 .fretb compiles: {:?}", app_out.diagnostics));
        let binding_hash: [u8; 16] = fretb[16..32]
            .try_into()
            .expect("64-byte ABI v1 .fretb header carries 16-byte binding hash");

        let mod_out = compile_package(
            &fs,
            "patch",
            None,
            &CompileOptions {
                pack_mod: true,
                ..Default::default()
            },
        );
        let fretpak = mod_out
            .fretpak
            .unwrap_or_else(|| panic!("reference ABI v1 .fretpak compiles: {:?}", mod_out.diagnostics));

        ReferenceFretb {
            fretb,
            fretpak,
            binding_hash,
        }
    })
}

/// Returns a deterministic valid ABI v1 `.fretb` bundle matching the fuzz verifier profile.
#[must_use]
pub fn sample_fretb() -> &'static [u8] {
    &reference_fretb().fretb
}

/// Returns a deterministic valid ABI v1 `.fretpak` mod archive matching the fuzz verifier profile.
#[must_use]
pub fn sample_fretpak() -> &'static [u8] {
    &reference_fretb().fretpak
}

fn repair_fretb_digest(bytes: &mut [u8]) {
    if bytes.len() >= FRETB_HEADER_LEN {
        let digest = blake3_128_domain(DOMAIN_CONTENT, &bytes[..48], &bytes[FRETB_HEADER_LEN..]);
        bytes[48..FRETB_HEADER_LEN].copy_from_slice(&digest);
    }
}

/// Builds deterministic layer-specific ABI v1 `.fretb` and `.fretpak` mutations whose outer
/// `BLAKE3_128` content digest is recomputed (except for the digest corruption cases), allowing
/// corpus tests and fuzzers to penetrate past framing into binding hash, reserved padding,
/// section directory, static admission, type table, expression DAG, and `.fretpak` checks.
#[must_use]
pub fn sample_fretb_layer_mutations() -> Vec<(&'static str, Vec<u8>)> {
    let base = sample_fretb();
    let profile = MountProfile::default();
    let parsed = FretBundle::from_fretb(base, &profile).expect("reference .fretb verifies");

    // 1. Corrupt magic byte -> LoadError::InvalidHeaderOrDigest.
    let mut bad_magic = base.to_vec();
    bad_magic[0] ^= 0xff;

    // 2. Corrupt outer BLAKE3_128 content digest -> LoadError::InvalidHeaderOrDigest.
    let mut bad_digest = base.to_vec();
    bad_digest[48] ^= 0x55;

    // 3. Corrupt 16-byte host_schema_hash + repair digest -> LoadError::BindingOrVersionMismatch.
    let mut bad_binding_hash = base.to_vec();
    bad_binding_hash[16] ^= 0x01;
    repair_fretb_digest(&mut bad_binding_hash);

    // 4. Dirty zero-padded reserved header byte + repair digest -> LoadError::InvalidHeaderOrDigest.
    let mut bad_header_padding = base.to_vec();
    bad_header_padding[11] = 1;
    repair_fretb_digest(&mut bad_header_padding);

    // 5. Corrupt section directory entry offset/length + repair digest -> LoadError::InvalidHeaderOrDigest.
    let mut bad_section_dir = base.to_vec();
    bad_section_dir[FRETB_HEADER_LEN + 8] ^= 0x01;
    repair_fretb_digest(&mut bad_section_dir);

    // 6. Corrupt 0x01 StaticAdmission summary + repair digest.
    let mut bad_admission = base.to_vec();
    if let Some(entry) = parsed.section_entry(SectionKind::StaticAdmission) {
        let off = entry.byte_offset as usize;
        if off + 47 < bad_admission.len() {
            // Corrupt reserved trailing bytes in the 48-byte StaticAdmission record.
            bad_admission[off + 47] = 0x7f;
        }
    }
    repair_fretb_digest(&mut bad_admission);

    // 7. Corrupt 0x0D FlatExprDag bytecode + repair digest -> penetrates into DAG verifier.
    let mut bad_expr_dag = base.to_vec();
    if let Some(entry) = parsed.section_entry(SectionKind::FlatExprDag) {
        let off = entry.byte_offset as usize;
        let len = entry.byte_len as usize;
        if len > 0 && off + len <= bad_expr_dag.len() {
            bad_expr_dag[off + len - 1] ^= 0xff;
        }
    }
    repair_fretb_digest(&mut bad_expr_dag);

    // 8. Corrupt .fretpak outer payload digest -> LoadError::InvalidHeaderOrDigest.
    let mut bad_fretpak_digest = sample_fretpak().to_vec();
    if let Some(last) = bad_fretpak_digest.last_mut() {
        *last ^= 0x33;
    }

    vec![
        ("bad_magic", bad_magic),
        ("bad_digest", bad_digest),
        ("bad_binding_hash", bad_binding_hash),
        ("bad_header_padding", bad_header_padding),
        ("bad_section_dir", bad_section_dir),
        ("bad_admission", bad_admission),
        ("bad_expr_dag", bad_expr_dag),
        ("bad_fretpak_digest", bad_fretpak_digest),
    ]
}

fn bundle_load_error(error: BundleError) -> LoadError {
    match error {
        BundleError::Load(load) => load,
        _ => LoadError::InvalidHeaderOrDigest,
    }
}

/// Exercises ABI v1 `.fretb` and `.fretpak` framing, `BLAKE3_128` digests, pinned binding hashes,
/// section directory zero-padding, type tables, flat expression DAG verification, and strict
/// signature/profile rejection against arbitrary untrusted bytes.
pub fn decode_fretb(input: &[u8]) -> Option<Result<(), LoadError>> {
    if input.len() > MAX_FRETB_BYTES {
        return None;
    }
    let reference = reference_fretb();
    let profile = MountProfile::default();
    let strict_signed = MountProfile {
        require_ed25519_signature: true,
        ..MountProfile::default()
    };

    let _ = verify_fretb_envelope(input, None, &profile, blake3_128_domain, |_, _| false);
    let _ = verify_fretpak_envelope(
        input,
        profile.max_mod_pak_bytes,
        blake3_128_domain,
        blake3_128,
    );
    let _ = FretBundle::from_fretb(input, &strict_signed);

    if input.starts_with(&FRETPAK_MAGIC) {
        let _ = FretBundle::from_fretb(input, &profile);
        let outcome = ModArchive::from_fretpak(input, &profile)
            .map(|_| ())
            .map_err(bundle_load_error);
        return Some(outcome);
    }

    let _ = ModArchive::from_fretpak(input, &profile);
    let outcome = FretBundle::from_fretb_with_binding_hash(input, &profile, reference.binding_hash)
        .map(|_| ())
        .map_err(bundle_load_error);
    Some(outcome)
}

/// Summary of one extreme layout and BiDi/IME torture pass.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct LayoutBidiReport {
    pub nodes: usize,
    pub editors: usize,
    pub layout_passes: usize,
    pub ime_preedits: usize,
    pub ime_commits: usize,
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

    let mut ime_preedits = 0usize;
    let mut ime_commits = 0usize;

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
                if editors
                    .iter()
                    .any(|&editor| tree.marked_range_utf16(editor).is_some())
                {
                    ime_preedits += 1;
                }
            }
            1 => {
                let before: Vec<String> = editors
                    .iter()
                    .map(|&editor| {
                        tree.text_edit(editor)
                            .map(|edit| edit.draft().to_owned())
                            .unwrap_or_else(|| match tree.kind(editor) {
                                Some(NodeKind::Text(text)) => text.to_string(),
                                _ => String::new(),
                            })
                    })
                    .collect();
                let _ = tree.dispatch(
                    root,
                    InputEvent::TextCommit(sample_bidi_text(arg).into()),
                    Default::default(),
                );
                let changed = editors.iter().zip(&before).any(|(&editor, prev)| {
                    let after = tree
                        .text_edit(editor)
                        .map(|edit| edit.draft())
                        .or_else(|| match tree.kind(editor) {
                            Some(NodeKind::Text(text)) => Some(text.as_str()),
                            _ => None,
                        })
                        .unwrap_or("");
                    after != prev.as_str()
                });
                if changed {
                    ime_commits += 1;
                }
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
        ime_preedits,
        ime_commits,
    })
}
