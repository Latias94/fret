//! Whole-surface probes that use live geometry, input routes, and software pixels.

use std::{iter::successors, time::Duration};

use fret_core::{
    ChangeSource, InputEvent, KeyCode, KeyStroke, Modifiers, NavDirection, NodeId, PointerButton,
    PointerId, UiTree, Utf16Range,
    input::{PointerPhase, RoutingEvent, ScrollDecision, ScrollPhase},
    layout::{Display, Overflow, ViewportMetrics},
    semantics::{HasPopup, SemanticsActions, SemanticsFlags},
    text::TextDirection,
};
use fret_render::DamageRegion;

use super::{StepError, accesskit::LiveAccessKit};
use crate::{FretTester, check_a11y_invariants, ddmin, golden::CpuGoldenRenderer};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageOracle {
    WheelPassthrough,
    TrackpadOwnership,
    WindowBlur,
    ImeIsolation,
    TextGeometry,
    OverflowBoundary,
    PaintDamage,
    ModalAndHover,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageCoverage {
    pub oracle: PageOracle,
    /// Number of applicable probes. Zero means the story had no matching specimen.
    pub probes: usize,
}

/// Mounts an independent story for each invariant and visits its exposed targets in tree order.
/// The factory supplies the story's host data, registered tags, and fonts.
pub fn run_page_oracles(
    mut mount: impl FnMut() -> Result<FretTester, StepError>,
) -> Result<Vec<PageCoverage>, StepError> {
    use PageOracle::*;
    [
        WheelPassthrough,
        TrackpadOwnership,
        WindowBlur,
        ImeIsolation,
        TextGeometry,
        OverflowBoundary,
        PaintDamage,
        ModalAndHover,
    ]
    .into_iter()
    .map(|oracle| {
        let mut ui = mount()?;
        ui.pump(Duration::ZERO)?;
        let probes = match oracle {
            WheelPassthrough => wheel_passthrough(&mut ui),
            TrackpadOwnership => trackpad_ownership(&mut ui),
            WindowBlur => window_blur(&mut ui),
            ImeIsolation => ime_isolation(&mut ui),
            TextGeometry => text_geometry(&mut ui),
            OverflowBoundary => overflow_boundary(&mut ui),
            PaintDamage => paint_damage(&mut ui),
            ModalAndHover => modal_and_hover(&mut ui),
        }
        .map_err(|error| StepError::oracle(oracle.name(), error.to_string()))?;
        Ok(PageCoverage { oracle, probes })
    })
    .collect()
}

impl PageOracle {
    fn name(self) -> &'static str {
        match self {
            Self::WheelPassthrough => "wheel-passthrough",
            Self::TrackpadOwnership => "trackpad-ownership",
            Self::WindowBlur => "window-blur",
            Self::ImeIsolation => "ime-isolation",
            Self::TextGeometry => "text-geometry",
            Self::OverflowBoundary => "overflow-boundary",
            Self::PaintDamage => "paint-damage",
            Self::ModalAndHover => "modal-and-hover",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum PageOp {
    Input(InputEvent),
    Frame(Duration),
    Resize(ViewportMetrics),
}

/// Checks a mixed whole-page sequence after every committed step and shrinks the first failing
/// invariant. The factory must construct independent fixtures for each replay.
pub fn shrink_page_failure(
    mut mount: impl FnMut() -> Result<FretTester, StepError>,
    operations: &[PageOp],
) -> Result<Option<(StepError, Vec<PageOp>)>, StepError> {
    // Keep fixture setup errors separate from replay failures so they cannot shrink to input.
    let mut initial = mount()?;
    let failure = replay_page(&mut initial, operations).err();
    let Some(failure) = failure else {
        return Ok(None);
    };
    let signature = page_failure_kind(&failure);
    let minimized = ddmin(operations, |ops| {
        mount()
            .ok()
            .and_then(|mut ui| replay_page(&mut ui, ops).err())
            .is_some_and(|error| page_failure_kind(&error) == signature)
    })
    .unwrap_or_else(|| operations.to_vec());
    Ok(Some((failure, minimized)))
}

fn page_failure_kind(error: &StepError) -> &str {
    match error {
        StepError::Oracle { name, .. } => name,
        _ => "page-fixture",
    }
}

fn replay_page(ui: &mut FretTester, operations: &[PageOp]) -> Result<(), StepError> {
    let mut access = LiveAccessKit::new();
    for op in std::iter::once(&PageOp::Frame(Duration::ZERO)).chain(operations) {
        let dt = match op {
            PageOp::Input(event) => {
                ui.dispatch(event.clone());
                Duration::ZERO
            }
            PageOp::Frame(dt) => *dt,
            PageOp::Resize(size) => {
                ui.set_viewport(*size);
                Duration::ZERO
            }
        };
        ui.pump(dt)
            .map_err(|e| StepError::oracle("page-pump", e.to_string()))?;
        ui.check_retained_paint()
            .map_err(|e| StepError::oracle("page-paint", e.to_string()))?;
        access.publish(ui, true)?;
        check_a11y_invariants(&ui.snapshot())
            .map_err(|errors| StepError::oracle("page-semantics", errors.join("\n")))?;
    }
    Ok(())
}

fn require(ok: bool, detail: impl FnOnce() -> String) -> Result<(), StepError> {
    if ok {
        Ok(())
    } else {
        Err(StepError::contract(detail()))
    }
}

fn visible_hits(ui: &FretTester) -> Vec<(NodeId, [f32; 2])> {
    ui.snapshot()
        .nodes
        .into_iter()
        .filter_map(|node| {
            ui.gesture_point_for_node(node.id, PointerId::Mouse, true)
                .ok()
                .map(|point| (node.id, point))
        })
        .collect()
}

fn ancestors(tree: &UiTree, node: NodeId) -> impl Iterator<Item = NodeId> + '_ {
    successors(Some(node), |&node| tree.parent(node))
}

fn wheel_passthrough(ui: &mut FretTester) -> Result<usize, StepError> {
    ui.tree.enable_routing_trace(true);
    let mut probes = 0;
    for (node, point) in visible_hits(ui) {
        let route: Vec<_> = ancestors(&ui.tree, node).collect();
        if route.iter().any(|&id| ui.tree.layers().is_layer_root(id)) {
            continue;
        }
        let scrollers: Vec<_> = route
            .iter()
            .copied()
            .filter(|&id| ui.tree.scroll_axes(id).contains(&true))
            .map(|id| (id, ui.tree.scroll_offset(id)))
            .collect();
        if !scrollers.iter().any(|&(id, _)| {
            let range = ui.tree.scroll_limit(id);
            range
                .into_iter()
                .zip(ui.tree.scroll_axes(id))
                .any(|(limit, enabled)| enabled && limit == 0.0)
        }) {
            continue;
        }
        for delta in [[9.0, 0.0], [0.0, 9.0]] {
            ui.dispatch(
                PointerPhase::Wheel(delta, Modifiers::default()).at(PointerId::Mouse, point),
            );
            let trace = ui
                .tree
                .take_routing_trace()
                .ok_or_else(|| StepError::contract("wheel trace missing"))?;
            for entry in trace
                .entries()
                .iter()
                .filter(|entry| entry.event == RoutingEvent::Wheel)
            {
                for probe in &entry.scroll_candidates {
                    for (limit, decision) in probe.scroll_limit.into_iter().zip(probe.axes) {
                        if limit == 0.0 && decision.is_some() {
                            probes += 1;
                            require(
                                !matches!(
                                    decision,
                                    Some(
                                        ScrollDecision::Contained | ScrollDecision::LockedBoundary
                                    )
                                ),
                                || {
                                    format!(
                                        "zero-range scroller {:?} blocked the chain ({entry:?})",
                                        probe.scroll_target
                                    )
                                },
                            )?;
                        }
                    }
                }
            }
            for &(id, offset) in &scrollers {
                let _ = ui.tree.set_scroll_offset(id, offset);
            }
            ui.pump(Duration::ZERO)?;
        }
    }
    Ok(probes)
}

fn trackpad_ownership(ui: &mut FretTester) -> Result<usize, StepError> {
    let mut probes = 0;
    for (child, point) in visible_hits(ui) {
        let inner = ui.tree.scroll_limit(child)[1];
        if inner.abs() < 8.0 {
            continue;
        }
        let Some(parent) = ancestors(&ui.tree, child)
            .skip(1)
            .find(|&p| ui.tree.scroll_limit(p)[1].abs() >= 8.0)
        else {
            continue;
        };
        let child_box = ui.tree.visual_bounds(child).unwrap_or_default();
        let parent_box = ui.tree.visual_bounds(parent).unwrap_or_default();
        let cross = [
            [parent_box.x + 1.0, parent_box.y + 1.0],
            [parent_box.x + 1.0, parent_box.y + parent_box.height - 1.0],
        ]
        .into_iter()
        .find(|&[x, y]| !child_box.contains(x, y));
        let Some(cross) = cross else { continue };
        let offsets = [ui.tree.scroll_offset(child), ui.tree.scroll_offset(parent)];
        let _ = ui
            .tree
            .set_scroll_offset(child, [offsets[0][0], inner * 0.5]);
        let before = ui.tree.scroll_offset(child);
        let delta = [0.0, inner.signum() * 2.0];
        let sample = |point, phase, delta, ui: &mut FretTester| {
            ui.dispatch(
                PointerPhase::TrackpadScroll(delta, Modifiers::default(), phase)
                    .at(PointerId::Mouse, point),
            );
        };
        sample(point, ScrollPhase::Started, delta, ui);
        sample(point, ScrollPhase::Moved, delta, ui);
        let captured = ui.tree.scroll_offset(child);
        sample(cross, ScrollPhase::Moved, delta, ui);
        if captured != before {
            probes += 1;
            require(ui.tree.scroll_offset(parent) == offsets[1], || {
                format!("trackpad left {child:?} for {parent:?} mid-gesture")
            })?;
        }
        sample(cross, ScrollPhase::Cancelled, [0.0; 2], ui);
        let _ = ui.tree.set_scroll_offset(child, offsets[0]);
        let _ = ui.tree.set_scroll_offset(parent, offsets[1]);
        ui.pump(Duration::ZERO)?;
    }
    Ok(probes)
}

fn editors(ui: &FretTester) -> Vec<NodeId> {
    visible_hits(ui)
        .into_iter()
        .filter_map(|(id, _)| {
            let sem = ui.tree.semantic_node(id)?;
            (!sem
                .flags
                .intersects(SemanticsFlags::READ_ONLY | SemanticsFlags::SECRET)
                && sem.actions.contains(SemanticsActions::EDIT_TEXT)
                && ui.tree.text_edit(id).is_some())
            .then_some(id)
        })
        .collect()
}

fn key(key: KeyCode, modifiers: Modifiers) -> InputEvent {
    InputEvent::KeyDown {
        stroke: KeyStroke::logical(key, modifiers),
        repeat: false,
    }
}

fn preedit(ui: &mut FretTester) {
    ui.dispatch(InputEvent::ImePreedit {
        text: "仮".into(),
        selection_utf16: None,
    });
}

fn window_blur(ui: &mut FretTester) -> Result<usize, StepError> {
    let targets = visible_hits(ui);
    let mut probes = 0;
    for (id, point) in targets {
        if ui.tree.semantic_node(id).is_none_or(|sem| {
            !sem.actions
                .intersects(SemanticsActions::EDIT_TEXT | SemanticsActions::ACTIVATE)
        }) {
            continue;
        }
        ui.dispatch(PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, point));
        ui.dispatch(
            PointerPhase::Move([6.0, 0.0]).at(PointerId::Mouse, [point[0] + 6.0, point[1]]),
        );
        ui.tree.set_input_modifiers(Modifiers {
            alt: true,
            ..Modifiers::default()
        });
        if ui.tree.text_edit(id).is_some() {
            preedit(ui);
        }
        ui.dispatch(InputEvent::WindowFocus(false));
        let reset = !ui.tree.window_has_focus(ui.root())
            && ui.tree.pointer_capture(PointerId::Mouse).is_none()
            && ui.tree.drag_session().is_none()
            && ui.tree.input_modifiers() == Modifiers::default()
            && ui.tree.marked_range_utf16(id).is_none();
        require(reset, || {
            format!("window blur retained live input state after interacting with {id:?}")
        })?;
        ui.dispatch(InputEvent::WindowFocus(true));
        ui.pump(Duration::ZERO)?;
        probes += 1;
    }
    Ok(probes)
}

fn ime_isolation(ui: &mut FretTester) -> Result<usize, StepError> {
    let candidates = editors(ui);
    let mut probes = 0;
    for (i, &editor) in candidates.iter().enumerate() {
        if !ui.tree.set_focus_in(ui.root(), editor) {
            continue;
        }
        preedit(ui);
        if ui.tree.marked_range_utf16(editor).is_none() {
            continue;
        }
        let enter = key(KeyCode::Enter, Modifiers::default());
        let _ = ui.take_output();
        require(ui.tree.ime_owns_input(ui.root(), &enter), || {
            format!("preedit on {editor:?} lost Enter ownership")
        })?;
        ui.dispatch(enter);
        require(ui.take_output().actions.is_empty(), || {
            format!("Enter escaped the IME on {editor:?}")
        })?;
        if candidates.len() > 1 {
            preedit(ui);
            let commit = ui
                .tree
                .capture_ime_commit(editor)
                .ok_or_else(|| StepError::contract("missing pending composition commit"))?;
            let next = candidates[(i + 1) % candidates.len()];
            let root = ui.root();
            if ui.tree.set_focus_in(root, next) {
                let before = ui.tree.text_edit(next).map(|edit| edit.doc_revision());
                let applied = ui
                    .tree
                    .commit_ime_text(root, commit, "遅", ChangeSource::Keyboard);
                require(
                    !applied
                        && ui.tree.marked_range_utf16(editor).is_none()
                        && ui.tree.text_edit(next).map(|edit| edit.doc_revision()) == before,
                    || format!("a late IME commit escaped from {editor:?} to {next:?}"),
                )?;
            }
        }
        probes += 1;
    }
    Ok(probes)
}

fn text_geometry(ui: &mut FretTester) -> Result<usize, StepError> {
    const SAMPLE: &str = "a\u{301}b אבג z";
    let mut probes = 0;
    for id in editors(ui) {
        if ui
            .tree
            .visual_bounds(id)
            .is_none_or(|rect| rect.width < 96.0)
            || !ui.tree.set_focus_in(ui.root(), id)
            || !ui.tree.set_semantic_text_value(ui.root(), id, SAMPLE)
        {
            continue;
        }
        ui.pump(Duration::ZERO)?;
        let Some(runs) = ui.text.semantic_runs(&ui.tree, id) else {
            continue;
        };
        if ui
            .tree
            .text_edit(id)
            .is_none_or(|editor| editor.draft() != SAMPLE)
        {
            continue;
        }
        let ranges: String = runs.iter().map(|run| &SAMPLE[run.bytes.clone()]).collect();
        require(
            ranges == SAMPLE
                && runs.iter().any(|run| run.direction == TextDirection::Rtl)
                && runs.iter().any(|run| run.direction == TextDirection::Ltr),
            || format!("mixed script runs lost logical coverage on {id:?}"),
        )?;
        let left = ui
            .tree
            .bounds_for_range_utf16(id, Utf16Range::new(0, 2), &mut ui.text);
        let next = ui
            .tree
            .bounds_for_range_utf16(id, Utf16Range::new(2, 3), &mut ui.text);
        let fallback = ui
            .tree
            .bounds_for_range_utf16(id, Utf16Range::new(4, 5), &mut ui.text);
        require(
            left.zip(next)
                .is_some_and(|(a, b)| a.width > 0.0 && b.width > 0.0 && (a.y - b.y).abs() <= 0.5),
            || format!("neighboring graphemes drifted off their line on {id:?}"),
        )?;
        require(
            left.zip(fallback)
                .is_some_and(|(a, b)| b.width > 0.0 && (a.y - b.y).abs() <= 0.5),
            || format!("fallback glyphs drifted off their line on {id:?}"),
        )?;
        let _ = ui.tree.set_text_selection_utf16(id, [0, 0]);
        ui.dispatch(key(
            KeyCode::Arrow(NavDirection::Right),
            Modifiers::default(),
        ));
        require(
            ui.tree.text_edit(id).map(|edit| edit.caret_utf16()) == Some(2),
            || format!("visual caret split a combining grapheme on {id:?}"),
        )?;
        for (start, end) in [(2, 6), (6, 2)] {
            let _ = ui.tree.set_text_selection_utf16(id, [start, end]);
            require(ui.tree.copy_selection(ui.root()) == Some("b אב"), || {
                format!("BiDi selection changed logical text on {id:?}")
            })?;
        }
        probes += 1;
    }
    Ok(probes)
}

fn overflow_boundary(ui: &mut FretTester) -> Result<usize, StepError> {
    let ids: Vec<_> = visible_hits(ui)
        .into_iter()
        .map(|(id, _)| id)
        .filter(|&id| {
            ui.tree
                .style(id)
                .is_some_and(|style| [style.overflow_x, style.overflow_y].contains(&Overflow::Auto))
        })
        .collect();
    if ids.is_empty() {
        return Ok(0);
    }
    let original = ui.viewport;
    for delta in [-1.0, 0.0, 1.0] {
        let mut viewport = original;
        viewport.size = viewport.size.map(|size| (size + delta).max(1.0));
        ui.set_viewport(viewport);
        ui.pump(Duration::ZERO)?;
        ui.pump(Duration::ZERO)?;
        let geometry = |ui: &FretTester| {
            ids.iter()
                .map(|&id| (ui.tree.scroll_limit(id), ui.tree.scroll_viewport_rect(id)))
                .collect::<Vec<_>>()
        };
        let before = geometry(ui);
        for _ in 0..3 {
            ui.pump(Duration::ZERO)?;
            require(before == geometry(ui), || {
                format!("scroll geometry oscillated at a {delta}px viewport change")
            })?;
        }
    }
    Ok(ids.len() * 3)
}

fn paint_damage(ui: &mut FretTester) -> Result<usize, StepError> {
    use crate::TestError;

    ui.paint_cache.enable_damage_tracking();
    ui.force_extract = true;
    ui.pump(Duration::ZERO)?;
    let mut incremental = CpuGoldenRenderer::default();
    incremental
        .renderer_mut()
        .glyph_cache_mut()
        .set_max_bytes(1024);
    let mut full = CpuGoldenRenderer::default();
    let mut image = incremental.capture(ui).map_err(TestError::from)?.image;
    let mut points = visible_hits(ui);
    // Include a final stationary sample so transition damage still runs after the last hover.
    points.push((ui.root(), [0.0, 0.0]));
    for &(id, point) in &points {
        ui.dispatch(PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, point));
        let frame = ui.pump(Duration::from_millis(16))?;
        let damage = if frame.repainted {
            ui.paint_cache.damage_region()
        } else {
            DamageRegion::EMPTY
        };
        incremental
            .redraw(ui, &mut image, damage)
            .map_err(TestError::from)?;
        let expected = full.capture(ui).map_err(TestError::from)?.image;
        require(image == expected, || {
            format!("CPU damage or glyph cache replay diverged after hover on {id:?}")
        })?;
    }
    Ok(points.len())
}

fn modal_and_hover(ui: &mut FretTester) -> Result<usize, StepError> {
    let mut probes = 0;
    let modal_opener = ui
        .snapshot()
        .nodes
        .into_iter()
        .find(|node| node.semantics.has_popup == Some(HasPopup::Dialog));
    if let Some(opener) = modal_opener {
        let _ = ui.tree.set_focus_in(ui.root(), opener.id);
        ui.run_semantic_action(fret_core::semantics::SemanticActionRequest::new(
            &ui.tree,
            opener.id,
            SemanticsActions::ACTIVATE,
            None,
        ));
        ui.pump(Duration::ZERO)?;
    }
    if let Some(modal) = ui.tree.active_modal_for(ui.root(), ui.root()) {
        for shift in [false, false, true, true] {
            ui.dispatch(key(
                KeyCode::Tab,
                Modifiers {
                    shift,
                    ..Modifiers::default()
                },
            ));
            let focus = ui.tree.focused();
            require(
                focus.is_some_and(|id| ui.tree.modal_allows(ui.root(), id)),
                || format!("focus escaped modal {:?}: {focus:?}", modal.root),
            )?;
        }
        let _ = ui.tree.close_layer(modal.root);
        ui.pump(Duration::ZERO)?;
        require(
            modal
                .anchor
                .is_none_or(|anchor| ui.tree.focused() == Some(anchor)),
            || format!("modal {:?} did not restore its opener", modal.root),
        )?;
        probes += 1;
    }
    for (id, point) in visible_hits(ui) {
        let limit = ui.tree.scroll_limit(id);
        if limit == [0.0; 2] {
            continue;
        }
        let _ = ui.tree.set_scroll_offset(id, [0.0; 2]);
        ui.pump(Duration::ZERO)?;
        ui.dispatch(PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, point));
        let _ = ui.tree.set_scroll_offset(id, limit);
        ui.pump(Duration::ZERO)?;
        let hit = ui.tree.hit_test(ui.root(), point);
        require(
            ui.tree.pointer_hit_in(ui.root(), PointerId::Mouse) == hit,
            || format!("stationary hover did not follow scroll on {id:?}"),
        )?;
        probes += 1;
    }
    if let Some((id, point)) = visible_hits(ui)
        .into_iter()
        .rev()
        .find(|&(id, point)| id != ui.root() && ui.tree.hit_test(ui.root(), point) == Some(id))
    {
        ui.dispatch(PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, point));
        ui.tree
            .node_mut(id)
            .and_then(|mut node| node.edit_style(|style| style.display = Display::None))
            .map_err(|error| StepError::contract(error.to_string()))?;
        ui.pump(Duration::ZERO)?;
        let hit = ui.tree.hit_test(ui.root(), point);
        require(
            hit != Some(id) && ui.tree.pointer_hit_in(ui.root(), PointerId::Mouse) == hit,
            || format!("stationary hover retained hidden target {id:?}"),
        )?;
        probes += 1;
    }
    Ok(probes)
}
