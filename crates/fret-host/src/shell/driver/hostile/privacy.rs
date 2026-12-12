use std::{cell::Cell, collections::BTreeSet, sync::Mutex};

use accesskit::{Action, ActionData, ActionRequest, Role, TreeId, TreeUpdate};
use accesskit_consumer::Tree;
use fret_a11y::{Accessibility, GraftTarget};
use fret_core::input::{CueSpec, HapticKind, RoutingTrace};
use fret_core::observe::SnapshotMode;
use fret_core::paint::{PaintCache, extract_public_draw_list};
use fret_core::{
    CueId, CueTrigger, FrameDiagnosticRecord, FrameDiagnosticSink, FrameStage, ImePurpose,
    InputResponse, UiCue, Utf16Range,
};
use fret_cpu::{CpuFrameStats, CpuPixelFormat, CpuTarget, CpuUiRenderer};
use fret_render::{DamageRegion, DrawCmd, DrawList, FontResolver, FontSource, GlyphRunSource};
use winit::{
    event::{ElementState, Ime},
    keyboard::{Key, NamedKey},
};

use super::*;
use crate::session::{
    ClipboardService, HostApp, NativeKey, frame_input,
    input::{ime_input, surface_input},
};

const SIZE: [u32; 2] = [320, 128];
const SURFACE: UiSurface = UiSurface::ScreenOverlay {
    width: SIZE[0] as f32,
    height: SIZE[1] as f32,
    scale_factor: 1.0,
};
const TARGET: GraftTarget = GraftTarget {
    tree_id: TreeId::ROOT,
    scale: 1.0,
};
const WIDTHS: [&str; 2] = ["1fr", "148dp"];
const SECRETS: [&str; 4] = [
    "",
    "x",
    "a-very-long-secret-password-0123456789",
    "e\u{301}👩‍🚀",
];

#[derive(Default)]
struct App {
    cues: Vec<UiCue>,
}

impl HostApp for App {
    fn on_cues(&mut self, _: SurfaceId, cues: &[UiCue]) {
        self.cues.extend_from_slice(cues);
    }

    fn accept_dismiss_attempt(
        &mut self,
        _: SurfaceId,
        _: &HostedSurface,
        _: fret_core::behaviors::DismissAttempt,
    ) -> bool {
        panic!("editing requested modal dismissal");
    }
}

impl App {
    fn dispatch(
        &mut self,
        ui: &mut HostedSurface,
        text: &mut TextLayoutCache,
        event: &InputEvent,
    ) -> InputResponse {
        let mut response = surface_input(ui, event, |_| panic!("unexpected clipboard request"));
        let commands = ui.settle_input_with_app(
            self,
            &mut ClipboardService::default(),
            (HostWindowId::PRIMARY, SurfaceId::ROOT),
            Some(event),
            &mut response,
            text,
        );
        assert!(commands.is_empty());
        assert!(!response.suppressed);
        response
    }
}

#[derive(Default)]
struct Diagnostics(Mutex<Vec<FrameDiagnosticRecord>>);

impl FrameDiagnosticSink for Diagnostics {
    fn on_stage_boundary(
        &self,
        _: fret_core::TreeId,
        _: u64,
        _: FrameStage,
        records: &[FrameDiagnosticRecord],
    ) {
        self.0.lock().unwrap().extend_from_slice(records);
    }
}

struct ModalNodes {
    panel: NodeId,
    field: NodeId,
    password: NodeId,
    sibling: NodeId,
    public: NodeId,
    error: NodeId,
}

fn modal_fixture(width: &str) -> (HostedSurface, TextLayoutCache, ModalNodes) {
    let source = r##"
@fret(1)
export component Main() {
    state public_text: String = "PUBLIC"
    state password: Secret<String> = ""

    col &panel(key: "panel", w: .fill, h: .fill, bg: #172438) {
        text_input(key: "public", value <=> public_text, w: 140dp, h: 32dp, color: #ffffff)
        form(w: .fill) {
            field(key: "field", required: true, w: .fill, gap: 6dp) {
                row(w: .fill, gap: 6dp) {
                    text_input(
                        key: "password",
                        value <=> password,
                        placeholder: "Password",
                        clear_on_escape: true,
                        w: WIDTH,
                        h: 32dp,
                        pad_x: 6dp,
                        overflow: .clip,
                        color: #ffffff,
                        bg: #334862,
                    ) as part input
                    text("", key: "error") as part error
                    button(key: "sibling", w: 40dp, h: 32dp, bg: #40ad98)
                }
            }
        }
    }
}
"##
    .replace("WIDTH", width);
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut base = BaseRuntime::default();
    let mount = base
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(&source).unwrap(),
            "Main",
            Default::default(),
        )
        .unwrap();
    let mut ui = HostedSurface::new(tree, store, base, mount.root());
    let mut text = TextLayoutCache::new();
    assert_eq!(text.register_font_bytes(ttf_noto_sans::REGULAR), 1);
    let [panel, field, password, sibling, public, error] =
        ["panel", "field", "password", "sibling", "public", "error"]
            .map(|key| ui.tree.find_by_key(ui.root, key).unwrap());
    ui.tree
        .open_layer(
            ui.root,
            Layer::new(panel, LayerKind::Modal).with(|layer| layer.dismiss_on_escape = true),
        )
        .unwrap();
    ui.layout(SURFACE, &mut text);
    assert!(ui.tree.set_focus_in(ui.root, password));
    (
        ui,
        text,
        ModalNodes {
            panel,
            field,
            password,
            sibling,
            public,
            error,
        },
    )
}

fn settle(ui: &mut HostedSurface, text: &mut TextLayoutCache) {
    ui.flush_with_mount_deltas(text, [], |_, _, _, _| {})
        .unwrap();
    ui.layout(SURFACE, text);
}

fn rasterize(
    renderer: &mut CpuUiRenderer,
    draw: &DrawList,
    fonts: &dyn FontResolver,
) -> (Vec<u8>, CpuFrameStats) {
    let [width, height] = SIZE;
    let mut pixels = vec![0; (width * height * 4) as usize];
    let stats = renderer
        .render(
            draw,
            CpuTarget {
                pixels: &mut pixels,
                width,
                height,
                stride: width as usize * 4,
                format: CpuPixelFormat::Rgba8Srgb,
                scale_factor: 1.0,
            },
            DamageRegion::FULL,
            fonts,
        )
        .unwrap();
    assert_eq!(stats.pixels_touched, (width * height) as usize);
    assert_eq!(stats.unsupported_commands, 0);
    (pixels, stats)
}

fn render(renderer: &mut CpuUiRenderer, draw: &DrawList, fonts: &dyn FontResolver) -> Vec<u8> {
    let (pixels, stats) = rasterize(renderer, draw, fonts);
    assert_eq!(stats.missing_glyphs, 0);
    pixels
}

fn native_edit(target: accesskit::NodeId, action: Action, data: ActionData) -> ActionRequest {
    ActionRequest {
        action,
        target_tree: TreeId::ROOT,
        target_node: target,
        data: Some(data),
    }
}

#[test]
fn password_projections_are_invariant_under_native_accessibility_edits() {
    for width in WIDTHS {
        let (mut ui, mut text, nodes) = modal_fixture(width);
        let ModalNodes {
            field,
            password,
            sibling,
            public,
            error,
            ..
        } = nodes;
        let mut app = App::default();
        let mut public_draw = DrawList::new();
        let mut public_paint = PaintCache::new();
        let mut public_renderer = CpuUiRenderer::new();
        let mut bridge = Accessibility::default();
        bridge.set_active(true);
        let mut projection = None::<(TreeUpdate, Tree)>;
        let mut baseline = None;
        for secret in SECRETS {
            ui.tree.set_text_authoritative(password, secret).unwrap();
            settle(&mut ui, &mut text);
            assert!(
                ui.tree
                    .set_text_selection_utf16(password, [0, secret.encode_utf16().count()])
            );
            assert!(ui.tree.copy_selection(ui.root).is_none());
            for node in [field, password, error] {
                for attr in [
                    "data-filled",
                    "data-dirty",
                    "data-valid",
                    "data-invalid",
                    "data-error",
                ] {
                    assert!(
                        ui.tree.state_attr(node, attr).is_none(),
                        "{attr} on {node:?}"
                    );
                }
            }
            let bounds = ui.tree.visual_bounds(sibling).unwrap();
            let point = [
                bounds.x + bounds.width / 2.0,
                bounds.y + bounds.height / 2.0,
            ];
            assert_eq!(ui.tree.hit_test(ui.root, point), Some(sibling));
            let updates = bridge.update(&ui.tree, ui.root, &mut text, TARGET);
            // On the same publication, any delta must preserve the baseline projection.
            if let Some((initial, _)) = &projection {
                for update in updates {
                    assert_eq!(update.focus, initial.focus);
                    assert_eq!(update.tree_id, initial.tree_id);
                    assert!(update.tree.is_none());
                    assert!(
                        update.nodes.iter().all(|node| initial.nodes.contains(node)),
                        "accessibility projection changed"
                    );
                }
            } else {
                let [initial]: [_; 1] = updates.try_into().unwrap();
                let consumer = Tree::new(initial.clone(), true);
                projection = Some((initial, consumer));
            }
            let (_, consumer) = projection.as_ref().unwrap();
            let password_access = bridge.published_id(password).unwrap();
            let node = consumer
                .state()
                .node_by_tree_local_id(password_access, TreeId::ROOT)
                .unwrap();
            assert_eq!(node.role(), Role::PasswordInput);
            assert!(node.raw_value().is_none());
            assert!(node.data().numeric_value().is_none());
            assert!(!node.supports_text_ranges());
            for (action, data) in [
                (Action::SetValue, ActionData::Value("attempt".into())),
                (Action::SetValue, ActionData::NumericValue(0.0)),
                (
                    Action::ReplaceSelectedText,
                    ActionData::Value("attempt".into()),
                ),
            ] {
                assert!(!ui.accessibility_action(
                    SurfaceId::ROOT,
                    &mut app,
                    &bridge,
                    native_edit(password_access, action, data)
                ));
            }
            assert!(ui.tree.text_edit(password).unwrap().draft() == secret);
            extract_public_draw_list(
                &ui.tree,
                ui.root,
                &mut text,
                &mut public_paint,
                1.0,
                &mut public_draw,
            );
            assert!(
                !public_draw.glyphs().is_empty(),
                "public editor must render text"
            );
            let pixels = render(&mut public_renderer, &public_draw, &text);
            let snapshot = ui.tree.snapshot(SnapshotMode::Public);
            assert!(
                snapshot
                    .nodes
                    .iter()
                    .find(|node| node.id == password)
                    .unwrap()
                    .semantics
                    .value
                    .is_none()
            );
            if let Some((expected_bounds, expected_snapshot, expected_pixels)) = &baseline {
                assert_eq!(bounds, *expected_bounds);
                assert!(snapshot == *expected_snapshot, "public snapshot changed");
                assert!(pixels == *expected_pixels, "public pixels changed");
            } else {
                baseline = Some((bounds, snapshot, pixels));
            }
        }
        assert!(ui.tree.set_focus_in(ui.root, public));
        ui.layout(SURFACE, &mut text);
        let _ = bridge.update(&ui.tree, ui.root, &mut text, TARGET);
        let public_access = bridge.published_id(public).unwrap();
        assert!(ui.accessibility_action(
            SurfaceId::ROOT,
            &mut app,
            &bridge,
            native_edit(
                public_access,
                Action::SetValue,
                ActionData::Value("new public".into())
            )
        ));
        assert_eq!(ui.tree.text_edit(public).unwrap().draft(), "new public");
        ui.layout(SURFACE, &mut text);
        bridge.reset();
        let [update]: [_; 1] = bridge
            .update(&ui.tree, ui.root, &mut text, TARGET)
            .try_into()
            .unwrap();
        let refreshed_access = bridge.published_id(public).unwrap();
        assert_ne!(refreshed_access, public_access);
        assert!(!ui.accessibility_action(
            SurfaceId::ROOT,
            &mut app,
            &bridge,
            native_edit(
                public_access,
                Action::SetValue,
                ActionData::Value("stale".into())
            )
        ));
        let consumer = Tree::new(update, true);
        let node = consumer
            .state()
            .node_by_tree_local_id(refreshed_access, TreeId::ROOT)
            .unwrap();
        assert!(node.supports_text_ranges());
        assert!(ui.accessibility_action(
            SurfaceId::ROOT,
            &mut app,
            &bridge,
            native_edit(
                refreshed_access,
                Action::SetTextSelection,
                ActionData::SetTextSelection(node.document_range().to_text_selection())
            )
        ));
        assert_eq!(ui.tree.copy_selection(ui.root), Some("new public"));
        let replace = |target| {
            native_edit(
                target,
                Action::ReplaceSelectedText,
                ActionData::Value("replaced".into()),
            )
        };
        assert!(!ui.accessibility_action(
            SurfaceId::ROOT,
            &mut app,
            &bridge,
            replace(refreshed_access)
        ));
        ui.layout(SURFACE, &mut text);
        let _ = bridge.update(&ui.tree, ui.root, &mut text, TARGET);
        let selection_access = bridge.published_id(public).unwrap();
        assert_ne!(selection_access, refreshed_access);
        assert!(ui.accessibility_action(
            SurfaceId::ROOT,
            &mut app,
            &bridge,
            replace(selection_access)
        ));
        assert_eq!(ui.tree.text_edit(public).unwrap().draft(), "replaced");
    }
}

struct CountingFonts<'a> {
    fonts: &'a TextLayoutCache,
    misses: Cell<usize>,
}

impl FontResolver for CountingFonts<'_> {
    fn resolve_font(&self, id: u32) -> Option<FontSource<'_>> {
        self.misses.set(self.misses.get() + 1);
        self.fonts.resolve_font(id)
    }
}

fn public_misses(renderer: &mut CpuUiRenderer, draw: &DrawList, fonts: &TextLayoutCache) -> usize {
    let fonts = CountingFonts {
        fonts,
        misses: Cell::new(0),
    };
    let _ = render(renderer, draw, &fonts);
    fonts.misses.get()
}

fn public_glyph_probes(draw: &DrawList) -> Vec<DrawList> {
    let [(index, start, count)]: [_; 1] = draw
        .commands()
        .iter()
        .enumerate()
        .filter_map(|(index, command)| match command {
            DrawCmd::GlyphRun {
                source: GlyphRunSource::Text { start, count },
                ..
            } => Some((index, *start, *count)),
            _ => None,
        })
        .collect::<Vec<_>>()
        .try_into()
        .unwrap();
    assert_eq!(count, 6, "the public editor must draw one run for PUBLIC");
    assert_eq!(
        draw.glyphs()
            .iter()
            .map(|glyph| glyph.key.glyph_id)
            .collect::<BTreeSet<_>>()
            .len(),
        count as usize
    );
    (start..start + count)
        .map(|start| {
            let mut probe = draw.clone();
            let DrawCmd::GlyphRun { source, .. } = &mut probe.commands_mut()[index] else {
                unreachable!()
            };
            *source = GlyphRunSource::Text { start, count: 1 };
            probe
        })
        .collect()
}

fn public_residency_without_refill(renderer: &mut CpuUiRenderer, probes: &[DrawList]) -> Vec<bool> {
    let no_fonts = fret_render::font_resolver(|_| None);
    probes
        .iter()
        .map(|draw| {
            let (_, stats) = rasterize(renderer, draw, &no_fonts);
            assert!(stats.missing_glyphs <= 1);
            stats.missing_glyphs == 0
        })
        .collect()
}

#[derive(Debug, PartialEq, Eq)]
struct PublicCacheObservation {
    resident: Vec<bool>,
    evictions: usize,
    redraw_misses: usize,
}

#[test]
fn password_length_does_not_change_public_glyph_residency() {
    for width in WIDTHS {
        assert_public_cache_isolation(width);
    }
}

fn assert_public_cache_isolation(width: &str) {
    let (mut ui, mut text, ModalNodes { password, .. }) = modal_fixture(width);
    let mut public_draw = DrawList::new();
    settle(&mut ui, &mut text);
    extract_public_draw_list(
        &ui.tree,
        ui.root,
        &mut text,
        &mut PaintCache::new(),
        1.0,
        &mut public_draw,
    );
    let probes = public_glyph_probes(&public_draw);
    let budget = {
        let mut calibration = CpuUiRenderer::new();
        assert_eq!(
            public_misses(&mut calibration, &public_draw, &text),
            probes.len()
        );
        calibration.glyph_cache_mut().resident_bytes()
    };
    let mut renderer = CpuUiRenderer::new();
    renderer.glyph_cache_mut().set_max_bytes(budget);
    assert_eq!(renderer.glyph_cache_mut().resident_bytes(), 0);
    assert_eq!(
        public_residency_without_refill(&mut renderer, &probes),
        vec![false; probes.len()]
    );
    let mut mask_glyph = None;
    for secret in SECRETS.into_iter().chain(SECRETS.into_iter().rev()) {
        ui.tree.set_text_authoritative(password, secret).unwrap();
        ui.step(frame_input(ui.root, SURFACE, 0.0), &mut text, [])
            .unwrap();
        let live_draw = ui.draw_list();
        assert_eq!(live_draw.font_scope(), public_draw.font_scope());
        let password_glyphs = live_draw
            .glyphs()
            .strip_prefix(public_draw.glyphs())
            .expect("the live frame must draw the same public text before the password");
        if !secret.is_empty() {
            assert!(
                !password_glyphs.is_empty(),
                "the live password must draw a mask"
            );
            let key = password_glyphs[0].key;
            assert!(
                password_glyphs.iter().all(|glyph| glyph.key == key),
                "password must draw only its mask"
            );
            assert!(key == *mask_glyph.get_or_insert(key), "mask glyph changed");
        }
        let draws_private_text = live_draw.commands().iter().any(|command| matches!(command,
            DrawCmd::GlyphRun { source: GlyphRunSource::PrivateText { count, .. }, .. } if *count > 0));
        assert_eq!(draws_private_text, !password_glyphs.is_empty());
        let live_pixels = render(&mut renderer, live_draw, &text);
        let resident = public_residency_without_refill(&mut renderer, &probes);
        let evictions = resident.iter().filter(|&&hit| !hit).count();
        let redraw_misses = public_misses(&mut renderer, &public_draw, &text);
        assert_eq!(renderer.glyph_cache_mut().resident_bytes(), budget);
        assert_eq!(
            PublicCacheObservation {
                resident,
                evictions,
                redraw_misses
            },
            PublicCacheObservation {
                resident: vec![true; probes.len()],
                evictions: 0,
                redraw_misses: 0
            },
            "{width}, mask length {}",
            password_glyphs.len(),
        );
        let mut hidden_text = live_draw.clone();
        for command in hidden_text.commands_mut() {
            if let DrawCmd::GlyphRun {
                source: GlyphRunSource::PrivateText { .. },
                color,
                ..
            } = command
            {
                color.a = 0.0;
            }
        }
        let hidden_pixels = render(&mut renderer, &hidden_text, &text);
        assert_eq!(live_pixels == hidden_pixels, !draws_private_text);
    }
    renderer.glyph_cache_mut().set_max_bytes(budget - 1);
    assert!(public_residency_without_refill(&mut renderer, &probes).contains(&false));
    renderer.glyph_cache_mut().set_max_bytes(budget);
    assert!(public_misses(&mut renderer, &public_draw, &text) > 0);
}

fn native_key<'a>(
    key: &'a Key,
    state: ElementState,
    repeat: bool,
    text: Option<&'a str>,
) -> NativeKey<'a> {
    NativeKey {
        key,
        key_without_modifiers: None,
        physical_key: None,
        state,
        repeat,
        text,
        modifiers: Default::default(),
        right_alt: false,
        is_synthetic: false,
    }
}

#[derive(Debug, PartialEq)]
struct KeyObservation {
    response: InputResponse,
    trace: RoutingTrace,
    records: Vec<FrameDiagnosticRecord>,
    cues: Vec<UiCue>,
}

#[test]
fn password_editing_keys_have_equivalent_trace_cues_and_modal_routing() {
    for width in WIDTHS {
        let (
            mut ui,
            mut text,
            ModalNodes {
                panel, password, ..
            },
        ) = modal_fixture(width);
        let diagnostics = Arc::new(Diagnostics::default());
        ui.tree.set_diagnostic_sink(Some(diagnostics.clone()));
        ui.tree.enable_routing_trace(true);
        ui.tree.set_cue_capacity(16);
        for (trigger, id) in [
            (CueTrigger::ValueChange, "password-edit"),
            (CueTrigger::Cancel, "password-cancel"),
        ] {
            ui.tree.set_cue(
                password,
                trigger,
                Some(CueSpec {
                    cue: CueId(id.into()),
                    haptic: HapticKind::Light,
                    param: None,
                }),
            );
        }
        let mut app = App::default();
        let mut last_batch = 0;
        let mut press = |ui: &mut HostedSurface, text: &mut TextLayoutCache, key: Key, typed| {
            let mut observations = Vec::new();
            for state in [ElementState::Pressed, ElementState::Released] {
                native_key(&key, state, false, typed).dispatch(|event| {
                    let response = app.dispatch(ui, text, &event);
                    assert!(!response.ime_owned);
                    assert_eq!(ui.tree.layer_surface(panel), Some(ui.root));
                    ui.tree.flush_diagnostics(1, FrameStage::InputArbitration);
                    let mut records = std::mem::take(&mut *diagnostics.0.lock().unwrap());
                    for record in &mut records {
                        if let FrameDiagnosticRecord::PublicationBatch { batch_id, .. } = record {
                            assert!(*batch_id > last_batch);
                            last_batch = std::mem::replace(batch_id, 0);
                        }
                    }
                    observations.push(KeyObservation {
                        response,
                        trace: ui.tree.take_routing_trace().unwrap(),
                        records,
                        cues: std::mem::take(&mut app.cues),
                    });
                    response
                });
            }
            observations
        };
        let mut baseline = None;
        let after_backspace = ["", "", "a-very-long-secret-password-012345678", "e\u{301}"];
        for (case, (secret, shortened)) in SECRETS.into_iter().zip(after_backspace).enumerate() {
            ui.tree.set_text_authoritative(password, secret).unwrap();
            settle(&mut ui, &mut text);
            let end = secret.encode_utf16().count();
            assert!(ui.tree.set_text_selection_utf16(password, [end; 2]));
            let backspace = press(&mut ui, &mut text, Key::Named(NamedKey::Backspace), None);
            assert!(
                ui.tree.text_edit(password).unwrap().draft() == shortened,
                "Backspace case {case}"
            );
            let typed = press(&mut ui, &mut text, Key::Character("q".into()), Some("q"));
            assert!(
                ui.tree.text_edit(password).unwrap().draft() == format!("{shortened}q"),
                "typing case {case}"
            );

            ui.tree.set_text_authoritative(password, secret).unwrap();
            settle(&mut ui, &mut text);
            let escape = press(&mut ui, &mut text, Key::Named(NamedKey::Escape), None);
            assert!(
                ui.tree.text_edit(password).unwrap().draft().is_empty(),
                "Escape case {case}"
            );
            assert!(ui.tree.is_text_editing(password));
            assert_eq!(ui.tree.focused(), Some(password));
            let [down, up] = &backspace[..] else {
                panic!("expected Backspace down/up")
            };
            assert!(down.response.consumed);
            assert!(matches!(&down.cues[..], [cue] if cue.trigger == CueTrigger::ValueChange));
            assert!(up.cues.is_empty());
            let [down, commit, up] = &typed[..] else {
                panic!("expected native key and text commit")
            };
            assert!(down.response.accepts_text && commit.response.consumed);
            assert!(down.cues.is_empty() && up.cues.is_empty());
            assert!(matches!(&commit.cues[..], [cue] if cue.trigger == CueTrigger::ValueChange));
            let [down, up] = &escape[..] else {
                panic!("expected Escape down/up")
            };
            assert!(down.response.consumed);
            assert!(
                matches!(&down.cues[..], [edit, cancel] if edit.trigger == CueTrigger::ValueChange && cancel.trigger == CueTrigger::Cancel)
            );
            assert!(up.cues.is_empty());
            let observed = [backspace, typed, escape];
            assert!(observed.iter().all(|events| {
                events
                    .iter()
                    .any(|event| !event.trace.entries().is_empty() && !event.records.is_empty())
            }));
            if let Some(expected) = &baseline {
                assert!(
                    observed == *expected,
                    "{width}, password case {case}: routing, diagnostics or delivered cues changed"
                );
            } else {
                baseline = Some(observed);
            }
        }
    }
}

#[test]
fn supported_editor_retires_identical_preedit_and_owns_escape_sequence() {
    let (mut ui, mut text, ModalNodes { panel, public, .. }) = modal_fixture(WIDTHS[0]);
    let mut app = App::default();
    let original = "identical";
    let end = original.encode_utf16().count();
    let selection = [(0, Default::default()), (end, Default::default())];
    assert!(ui.tree.set_focus_in(ui.root, public));
    ui.tree.set_text_authoritative(public, original).unwrap();
    assert!(ui.tree.set_text_selection_utf16(public, [0, end]));
    settle(&mut ui, &mut text);
    assert_eq!(
        ui.tree.ime_query(ui.root, &mut text).unwrap().purpose,
        ImePurpose::Normal
    );
    let mut send_ime = |ui: &mut HostedSurface, text: &mut TextLayoutCache, ime| {
        app.dispatch(ui, text, &ime_input(ime).unwrap())
    };
    assert!(
        send_ime(
            &mut ui,
            &mut text,
            Ime::Preedit(original.into(), Some((0, original.len())))
        )
        .consumed
    );
    assert_eq!(
        ui.tree.marked_range_utf16(public),
        Some(Utf16Range::new(0, end))
    );
    let epoch = ui.tree.text_ime_epoch(public).unwrap();
    let edit = ui.tree.text_edit(public).unwrap();
    let (bytes, revision) = (edit.content_revision(), edit.doc_revision());
    ui.tree.set_text_authoritative(public, original).unwrap();
    let edit = ui.tree.text_edit(public).unwrap();
    assert_eq!(edit.content_revision(), bytes);
    assert!(edit.doc_revision() > revision);
    let current = edit.doc_revision();
    let [start, end] = selection;
    assert!(
        !ui.tree
            .validate_and_apply_text_selection(public, revision, start, end)
    );
    assert!(
        ui.tree
            .validate_and_apply_text_selection(public, current, start, end)
    );
    assert_ne!(ui.tree.text_ime_epoch(public), Some(epoch));
    assert!(ui.tree.marked_range_utf16(public).is_none());
    assert!(send_ime(&mut ui, &mut text, Ime::Commit("stale".into())).consumed);
    assert_eq!(ui.tree.text_edit(public).unwrap().draft(), original);

    let preedit = "é";
    assert!(
        send_ime(
            &mut ui,
            &mut text,
            Ime::Preedit(preedit.into(), Some((0, preedit.len())))
        )
        .consumed
    );
    assert_eq!(ui.tree.text_edit(public).unwrap().draft(), preedit);
    assert_eq!(
        ui.tree.marked_range_utf16(public),
        Some(Utf16Range::new(0, 1))
    );
    for (state, repeat) in [
        (ElementState::Pressed, false),
        (ElementState::Pressed, true),
        (ElementState::Released, false),
    ] {
        let mut response = None;
        native_key(&Key::Named(NamedKey::Escape), state, repeat, None).dispatch(|event| {
            let observed = app.dispatch(&mut ui, &mut text, &event);
            response = Some(observed);
            observed
        });
        let response = response.unwrap();
        assert!(response.consumed && response.ime_owned);
        assert_eq!(ui.tree.layer_surface(panel), Some(ui.root));
        assert_eq!(ui.tree.text_edit(public).unwrap().draft(), original);
        assert!(ui.tree.marked_range_utf16(public).is_none());
        assert!(app.cues.is_empty());
    }
}
