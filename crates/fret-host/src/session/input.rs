use std::collections::HashMap;
use std::time::{Duration, Instant};

use fret_core::input::{PointerPhase as Mouse, ScrollPhase};
use fret_core::layout::LayoutPass;
use fret_core::{ClipboardIntent, CursorIcon, InputEvent, InputResponse, PointerButton, PointerId};
use fret_data::frame::SurfaceFrameInput;
use winit::dpi::PhysicalPosition;
use winit::event::{ElementState, Ime, MouseButton, Touch, TouchPhase};
use winit::window::CursorIcon as WinitCursor;

use super::{HostApp, HostError, HostedSurface, SurfaceCoordinates};
use crate::dock::{SurfaceId, accessors};

accessors! {
    pub(super) fn cursor_icon(icon: CursorIcon) -> Option<WinitCursor> = Some(match icon {
        CursorIcon::None => return None,
        CursorIcon::Default => WinitCursor::Default, CursorIcon::Pointer => WinitCursor::Pointer,
        CursorIcon::Text => WinitCursor::Text, CursorIcon::Crosshair => WinitCursor::Crosshair,
        CursorIcon::Grab => WinitCursor::Grab, CursorIcon::Grabbing => WinitCursor::Grabbing,
        CursorIcon::EwResize => WinitCursor::EwResize, CursorIcon::NsResize => WinitCursor::NsResize,
        CursorIcon::NeswResize => WinitCursor::NeswResize, CursorIcon::NwseResize => WinitCursor::NwseResize,
        CursorIcon::ColResize => WinitCursor::ColResize, CursorIcon::RowResize => WinitCursor::RowResize,
        CursorIcon::Move => WinitCursor::Move, CursorIcon::NotAllowed => WinitCursor::NotAllowed,
        CursorIcon::Wait => WinitCursor::Wait, CursorIcon::Progress => WinitCursor::Progress,
        CursorIcon::Help => WinitCursor::Help, CursorIcon::Copy => WinitCursor::Copy,
        CursorIcon::ZoomIn => WinitCursor::ZoomIn, CursorIcon::ZoomOut => WinitCursor::ZoomOut,
        CursorIcon::Cell => WinitCursor::Cell, CursorIcon::Alias => WinitCursor::Alias,
        CursorIcon::NoDrop => WinitCursor::NoDrop, CursorIcon::ContextMenu => WinitCursor::ContextMenu,
        CursorIcon::AllScroll => WinitCursor::AllScroll,
        CursorIcon::NwResize => WinitCursor::NwResize, CursorIcon::NeResize => WinitCursor::NeResize,
        CursorIcon::SwResize => WinitCursor::SwResize, CursorIcon::SeResize => WinitCursor::SeResize,
        CursorIcon::NResize => WinitCursor::NResize, CursorIcon::SResize => WinitCursor::SResize,
        CursorIcon::EResize => WinitCursor::EResize, CursorIcon::WResize => WinitCursor::WResize,
    });
    pub(super) fn mouse_button(button: MouseButton, state: ElementState) -> Mouse = {
        let button = match button {
            MouseButton::Left => PointerButton::Primary, MouseButton::Right => PointerButton::Secondary,
            MouseButton::Middle => PointerButton::Middle, MouseButton::Back => PointerButton::Other(4),
            MouseButton::Forward => PointerButton::Other(5), MouseButton::Other(key) => PointerButton::Other(key),
        };
        if state == ElementState::Pressed { Mouse::Down(button) } else { Mouse::Up(button) }
    };
    pub(super) fn ime_input(ime: Ime) -> Option<InputEvent> = Some(match ime {
        Ime::Preedit(text, range) => {
            let units = |byte| text.get(..byte).map(|text| text.encode_utf16().count());
            let selection_utf16 = range.and_then(|(a, b)| Some(fret_core::Utf16Range::new(units(a)?, units(b)?)));
            InputEvent::ImePreedit { text: text.into(), selection_utf16 }
        }
        Ime::Commit(text) => InputEvent::TextCommit(text.into()),
        Ime::Disabled => InputEvent::ImePreedit { text: Default::default(), selection_utf16: None },
        Ime::Enabled => return None,
    });
}

const MOMENTUM_HANDOFF_WINDOW: Duration = Duration::from_millis(120);

#[cfg(test)]
#[test]
fn native_cursor_mapping_covers_directional_and_feedback_icons() {
    assert_eq!(cursor_icon(CursorIcon::None), None);
    macro_rules! check {
        ($($variant:ident),+ $(,)?) => {
            $(assert_eq!(cursor_icon(CursorIcon::$variant), Some(WinitCursor::$variant));)+
        };
    }
    check!(
        Default,
        Pointer,
        Text,
        Crosshair,
        Grab,
        Grabbing,
        EwResize,
        NsResize,
        NeswResize,
        NwseResize,
        ColResize,
        RowResize,
        Move,
        NotAllowed,
        Wait,
        Progress,
        Help,
        Copy,
        ZoomIn,
        ZoomOut,
        Cell,
        Alias,
        NoDrop,
        ContextMenu,
        AllScroll,
        NwResize,
        NeResize,
        SwResize,
        SeResize,
        NResize,
        SResize,
        EResize,
        WResize
    );
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WheelDirection {
    axis: usize,
    positive: bool,
}

impl WheelDirection {
    fn from_delta(delta: [f32; 2]) -> Option<Self> {
        let delta = delta.map(|step| if step.is_finite() { step } else { 0.0 });
        let axis = usize::from(delta[1].abs() > delta[0].abs());
        (delta[axis] != 0.0).then_some(Self {
            axis,
            positive: delta[axis] > 0.0,
        })
    }
}

#[derive(Debug, Clone, Copy)]
struct EndedWheel {
    at: Instant,
    point: [f32; 2],
    direction: WheelDirection,
}

impl EndedWheel {
    fn near(self, point: [f32; 2]) -> bool {
        let [dx, dy] = [point[0] - self.point[0], point[1] - self.point[1]];
        dx * dx + dy * dy <= 1e-6
    }
}

#[derive(Debug, Default, Clone, Copy)]
enum TrackpadState {
    #[default]
    Idle,
    Fingers(Option<WheelDirection>),
    Ended(EndedWheel),
    AwaitingDirection(EndedWheel),
    Momentum,
    Restart,
}

#[derive(Debug, Default)]
pub(super) struct TrackpadHandoff(TrackpadState);

impl TrackpadHandoff {
    pub(super) fn reset(&mut self) {
        self.0 = match self.0 {
            TrackpadState::Ended(_)
            | TrackpadState::AwaitingDirection(_)
            | TrackpadState::Restart => TrackpadState::Restart,
            _ => TrackpadState::Idle,
        };
    }

    pub(super) fn cursor_moved(
        &mut self,
        position: PhysicalPosition<f64>,
        coordinates: SurfaceCoordinates,
    ) {
        if let TrackpadState::Ended(ended) | TrackpadState::AwaitingDirection(ended) = self.0
            && !ended.near(coordinates.logical([position.x, position.y]))
        {
            self.reset();
        }
    }

    pub(super) fn phase(
        &mut self,
        phase: ScrollPhase,
        delta: [f32; 2],
        point: [f32; 2],
        now: Instant,
    ) -> ScrollPhase {
        use TrackpadState::*;
        let direction = WheelDirection::from_delta(delta);
        match (phase, self.0) {
            (
                ScrollPhase::Started | ScrollPhase::Moved,
                Ended(ended) | AwaitingDirection(ended),
            ) if now.saturating_duration_since(ended.at) < MOMENTUM_HANDOFF_WINDOW
                && ended.near(point)
                && direction.is_none_or(|direction| direction == ended.direction) =>
            {
                self.0 = if direction.is_some() {
                    Momentum
                } else {
                    AwaitingDirection(ended)
                };
                ScrollPhase::Moved
            }
            (ScrollPhase::Started, _)
            | (ScrollPhase::Moved, Ended(_) | AwaitingDirection(_) | Restart) => {
                self.0 = Fingers(direction);
                ScrollPhase::Started
            }
            (ScrollPhase::Moved, Idle | Fingers(_)) => {
                if direction.is_some() {
                    self.0 = Fingers(direction);
                }
                phase
            }
            (ScrollPhase::Moved, Momentum) => phase,
            (ScrollPhase::Ended, Fingers(last)) => {
                self.0 = direction.or(last).map_or(Restart, |direction| {
                    Ended(EndedWheel {
                        at: now,
                        point,
                        direction,
                    })
                });
                phase
            }
            (ScrollPhase::Ended, _) => {
                self.0 = Restart;
                phase
            }
            (ScrollPhase::Cancelled, _) => {
                self.0 = Idle;
                phase
            }
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct TouchPositions(HashMap<u64, PhysicalPosition<f64>>);

impl TouchPositions {
    pub(super) fn route(
        &mut self,
        coordinates: SurfaceCoordinates,
        touch: Touch,
    ) -> Option<InputEvent> {
        let pointer = PointerId::Touch(touch.id);
        let point = coordinates.logical([touch.location.x, touch.location.y]);
        let button = PointerButton::Primary;
        Some(match touch.phase {
            TouchPhase::Started => {
                self.0.insert(touch.id, touch.location);
                Mouse::Down(button).at(pointer, point)
            }
            TouchPhase::Moved => {
                let previous = self.0.get_mut(&touch.id)?;
                let delta = coordinates
                    .logical_delta([touch.location.x - previous.x, touch.location.y - previous.y]);
                *previous = touch.location;
                Mouse::Move(delta).at(pointer, point)
            }
            TouchPhase::Ended => {
                self.0.remove(&touch.id)?;
                Mouse::Up(button).at(pointer, point)
            }
            TouchPhase::Cancelled => {
                self.0.remove(&touch.id)?;
                InputEvent::PointerCancel { id: pointer }
            }
        })
    }

    pub(super) fn clear(&mut self) {
        self.0.clear();
    }
}

impl HostedSurface {
    /// Flushes mounts and updates hit-test geometry for input that uses the current layout.
    pub fn prepare_input_layout(
        &mut self,
        surface: SurfaceId,
        event: &InputEvent,
        input: SurfaceFrameInput,
        text: &mut fret_core::text::TextLayoutCache,
        app: &mut impl HostApp,
    ) -> Result<(), HostError> {
        use InputEvent::*;
        if matches!(
            event,
            PointerDown { .. }
                | PointerUp { .. }
                | PointerMove { .. }
                | Wheel { .. }
                | ExternalFileHover { .. }
                | ExternalFileDrop { .. }
                | KeyDown { .. }
                | Navigate { .. }
        ) || matches!(event, TrackpadScroll {
                phase: ScrollPhase::Started | ScrollPhase::Moved | ScrollPhase::Ended,
                delta, ..
            } if *delta != [0.0; 2])
        {
            self.flush_mounts_with_app(surface, text, app)?;
            let focused_editor = self
                .tree
                .focused()
                .is_some_and(|id| self.tree.text_edit(id).is_some());
            if focused_editor || self.input_layout_pending(input, text) {
                self.solve_layout_with_app(surface, input, text, app);
            } else {
                self.tree.reconcile_active_pointer_hover();
            }
            if self.widgets.sync_layout(&mut self.tree) || self.input_layout_pending(input, text) {
                self.solve_layout_with_app(surface, input, text, app);
            }
        }
        Ok(())
    }

    fn input_layout_pending(
        &self,
        input: SurfaceFrameInput,
        text: &mut fret_core::text::TextLayoutCache,
    ) -> bool {
        let mut pass = LayoutPass::new(input.viewport)
            .for_surface(input.render_surface())
            .for_root(self.root, input.root_sizing)
            .with_text(text, input.scale_factor());
        if let Some(mapping) = input.mapping() {
            pass = pass.with_mapping(mapping);
        }
        self.tree.needs_layout(&pass)
    }
}

pub(super) fn surface_input(
    ui: &mut HostedSurface,
    event: &InputEvent,
    clipboard: impl FnOnce(Option<&str>) -> Option<String>,
) -> InputResponse {
    let mut response =
        ui.widgets
            .dispatch(&mut ui.tree, ui.root, event.clone(), Default::default());
    let Some(request) = response.clipboard.take() else {
        return response;
    };
    let id = request.target();
    let changed = match request.intent() {
        ClipboardIntent::Paste => clipboard(None).is_some_and(|text| {
            let before = ui.tree.kind(id).cloned();
            ui.tree.apply_clipboard_paste(request, &text) && ui.tree.kind(id) != before.as_ref()
        }),
        intent => {
            ui.tree
                .clipboard_text(request)
                .is_some_and(|text| clipboard(Some(text)).is_some())
                && intent == ClipboardIntent::Cut
                && ui.tree.confirm_clipboard_cut(request)
        }
    };
    if changed {
        ui.widgets
            .sync_number_draft(&mut ui.tree, id, fret_core::ChangeSource::Keyboard);
    }
    response
}

pub(super) fn cancel_intercepted_key_chord(ui: &mut HostedSurface, event: &InputEvent) {
    let cancels = match event {
        InputEvent::KeyDown { stroke, .. } => !stroke.key.is_modifier(),
        InputEvent::ImePreedit { text, .. } => !text.is_empty(),
        InputEvent::TextCommit(_) => true,
        _ => false,
    };
    if cancels {
        ui.tree.cancel_key_chord(ui.root);
    }
}

#[cfg(test)]
use super::NativeKey;

#[cfg(test)]
#[test]
fn input_layout_tracks_pending_geometry_independent_of_paint_invalidation() {
    use fret_core::layout::Length;
    use fret_core::{DirtyFlags, NodeKind, NodeStyle, UiTree};
    use fret_widgets::UiSurfaceRuntime;

    #[derive(Default)]
    struct App {
        flushes: usize,
    }
    impl HostApp for App {
        fn flush_surface_mounts(
            &mut self,
            _: SurfaceId,
            runtime: &mut UiSurfaceRuntime<'_>,
        ) -> Result<(), fret_data::BlueprintError> {
            self.flushes += 1;
            runtime.flush(std::iter::empty())
        }
    }

    let mut app = App::default();
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Vw(100.0);
        }),
    );
    let child = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(24.0);
            style.height = Length::Px(24.0);
        }),
    );
    tree.append_child(root, child).unwrap();
    let mut ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
    let mut text = fret_core::text::TextLayoutCache::new();
    let movement = Mouse::Move([1.0, 0.0]).at(PointerId::Mouse, [10.0, 10.0]);
    let frame = |coordinates: SurfaceCoordinates| {
        super::frame_input(root, coordinates.surface(), 0.0).with_mapping(coordinates.mapping())
    };
    let normal = frame(SurfaceCoordinates::new([320, 180], 1.0, 1.0));

    assert!(ui.input_layout_pending(normal, &mut text));
    ui.prepare_input_layout(SurfaceId::ROOT, &movement, normal, &mut text, &mut app)
        .unwrap();
    assert_eq!(ui.tree.bounds(root).unwrap().width, 320.0);
    assert_eq!(ui.tree.bounds(child).unwrap().width, 24.0);
    assert!(!ui.input_layout_pending(normal, &mut text));

    ui.tree.mark_dirty(child, DirtyFlags::PAINT);
    assert!(!ui.input_layout_pending(normal, &mut text));
    ui.prepare_input_layout(SurfaceId::ROOT, &movement, normal, &mut text, &mut app)
        .unwrap();
    assert_eq!(app.flushes, 2);

    ui.tree
        .node_mut(child)
        .unwrap()
        .edit_style(|style| style.width = Length::Px(48.0))
        .unwrap();
    ui.tree.clear_dirty();
    assert!(ui.input_layout_pending(normal, &mut text));
    ui.prepare_input_layout(SurfaceId::ROOT, &movement, normal, &mut text, &mut app)
        .unwrap();
    assert_eq!(ui.tree.bounds(child).unwrap().width, 48.0);
    assert!(!ui.input_layout_pending(normal, &mut text));

    let resized = frame(SurfaceCoordinates::new([400, 180], 1.0, 1.0));
    assert!(ui.input_layout_pending(resized, &mut text));
    ui.prepare_input_layout(SurfaceId::ROOT, &movement, resized, &mut text, &mut app)
        .unwrap();
    assert_eq!(ui.tree.bounds(root).unwrap().width, 400.0);

    let retina = frame(SurfaceCoordinates::new([800, 360], 2.0, 1.0));
    assert_eq!(retina.viewport, resized.viewport);
    assert!(ui.input_layout_pending(retina, &mut text));
    ui.prepare_input_layout(SurfaceId::ROOT, &movement, retina, &mut text, &mut app)
        .unwrap();
    assert_eq!(ui.tree.surface_mapping(root), retina.mapping());
    assert!(!ui.input_layout_pending(retina, &mut text));
}

#[cfg(test)]
#[test]
fn input_layout_synchronizes_virtual_rows_after_scroll_without_a_dirty_solve() {
    use fret_core::behaviors::SelectionMode;
    use fret_core::layout::Length;
    use fret_core::{NodeKind, NodeStyle, UiTree};
    use fret_widgets::primitives::{Primitive, TreeModel, TreeRow, TreeView, Widgets};

    struct App;
    impl HostApp for App {}

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let mut widgets = Widgets::default();
    let rows = (0..100).map(|index| {
        let key = format!("row-{index}");
        TreeRow::new(key.as_str(), key.as_str())
    });
    let outline = widgets
        .spawn(
            &mut tree,
            Some(root),
            Primitive::TreeView(TreeView::virtualized(
                TreeModel::new(rows).unwrap(),
                SelectionMode::Multiple,
            )),
            NodeStyle::default().with(|style| {
                style.height = Length::Px(100.0);
            }),
        )
        .unwrap();
    let mut ui = HostedSurface::new(tree, Default::default(), widgets, root);
    let mut text = fret_core::text::TextLayoutCache::new();
    let input = super::frame_input(
        root,
        SurfaceCoordinates::new([320, 180], 1.0, 1.0).surface(),
        0.0,
    );
    let motion = Mouse::Move([0.0, 1.0]).at(PointerId::Mouse, [10.0, 10.0]);
    ui.prepare_input_layout(SurfaceId::ROOT, &motion, input, &mut text, &mut App)
        .unwrap();
    assert!(ui.widgets.tree_row(outline, "row-0").is_some());
    assert_eq!(ui.widgets.tree_row(outline, "row-80"), None);

    let offset = ui.tree.scroll_limit(outline);
    assert!(ui.tree.set_scroll_offset(outline, offset));
    assert!(!ui.input_layout_pending(input, &mut text));
    ui.prepare_input_layout(SurfaceId::ROOT, &motion, input, &mut text, &mut App)
        .unwrap();
    assert_eq!(ui.widgets.tree_row(outline, "row-0"), None);
    let last = ui.widgets.tree_row(outline, "row-99").unwrap();
    assert!(ui.tree.bounds(last).unwrap().height > 0.0);
}

#[cfg(test)]
#[test]
fn clipboard_uses_the_surface_primary_modifier_for_read_only_text() {
    use fret_core::{
        FocusMode, KeyCode, KeyStroke, NodeKind, NodeStyle, PseudoState, ShortcutPlatform, UiTree,
    };

    struct App;
    impl HostApp for App {}

    for platform in [ShortcutPlatform::MacOs, ShortcutPlatform::Control] {
        let mut tree = UiTree::new();
        tree.set_shortcut_platform(platform);
        let root = tree.spawn(
            NodeKind::Text("copy me".into()),
            NodeStyle::default().with(|style| style.focus_mode = FocusMode::All),
        );
        tree.set_text_input(root, Some(Default::default()));
        tree.set_pseudo_state(root, PseudoState::READ_ONLY, true);
        assert!(tree.set_focus_in(root, root));
        assert!(tree.set_text_selection_utf16(root, [0, 4]));
        let mut ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
        let key = |letter: &str, platform: ShortcutPlatform, repeat| InputEvent::KeyDown {
            stroke: KeyStroke::logical(
                KeyCode::Character(letter.into()),
                platform.primary_modifiers(),
            ),
            repeat,
        };
        let other = match platform {
            ShortcutPlatform::MacOs => ShortcutPlatform::Control,
            ShortcutPlatform::Control => ShortcutPlatform::MacOs,
        };
        let input = SurfaceFrameInput::new(
            root,
            fret_core::layout::ViewportMetrics::new([100.0, 30.0]),
            1.0,
            0.0,
        );
        ui.prepare_input_layout(
            SurfaceId::ROOT,
            &key("c", platform, false),
            input,
            &mut fret_core::text::TextLayoutCache::new(),
            &mut App,
        )
        .unwrap();
        assert_eq!(ui.tree.shortcut_platform(), platform);
        let reject = |_: Option<&str>| panic!("unexpected clipboard access");
        assert!(!surface_input(&mut ui, &key("c", other, false), reject).consumed);
        assert!(
            surface_input(&mut ui, &key("c", platform, false), |write| {
                assert_eq!(write, Some("copy"));
                Some(String::new())
            })
            .consumed
        );
        assert!(surface_input(&mut ui, &key("c", platform, true), reject).consumed);
        for letter in ["x", "v"] {
            assert!(!surface_input(&mut ui, &key(letter, platform, false), reject).consumed);
        }
        assert_eq!(ui.tree.text_edit(root).unwrap().draft(), "copy me");
        assert!(ui.tree.pending_actions().is_empty());
    }
}

#[cfg(test)]
#[test]
fn native_clipboard_and_ime_commit_cancel_the_shortcut_prefix() {
    use std::time::Duration;

    use fret_core::{
        ActionId, FocusMode, KeyBinding, KeyChord, KeyCode, KeyStroke, NodeKind, NodeStyle, UiTree,
    };

    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Text("copy me".into()),
        NodeStyle::default().with(|style| style.focus_mode = FocusMode::All),
    );
    tree.set_text_input(root, Some(Default::default()));
    assert!(tree.set_focus_in(root, root));
    assert!(tree.set_text_selection_utf16(root, [0, 4]));
    let mut ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
    let primary = ui.tree.shortcut_platform().primary_modifiers();
    let letter = |letter: &str| KeyStroke::logical(KeyCode::Character(letter.into()), primary);
    let prefix = letter("k");
    for mut binding in [
        KeyBinding::new(KeyChord::single(prefix.clone()), ActionId(1)),
        KeyBinding::new(
            KeyChord::new([prefix.clone().into(), letter("r").into()]).unwrap(),
            ActionId(2),
        ),
    ] {
        binding.allow_in_text_input = true;
        ui.tree.keymap_mut().bind(binding);
    }
    let key = |stroke| InputEvent::KeyDown {
        stroke,
        repeat: false,
    };
    let reject = |_: Option<&str>| panic!("unexpected clipboard access");
    let start = ui.shortcut_epoch + Duration::from_secs(5);
    assert!(!ui.advance_shortcut_clock(start));
    assert!(surface_input(&mut ui, &key(prefix.clone()), reject).consumed);
    assert!(ui.shortcut_deadline().is_some());
    assert!(
        surface_input(&mut ui, &key(letter("c")), |write| {
            assert_eq!(write, Some("copy"));
            Some(String::new())
        })
        .consumed
    );
    assert!(ui.shortcut_deadline().is_none());
    assert!(!ui.advance_shortcut_clock(start + Duration::from_secs(2)));
    assert!(ui.tree.pending_actions().is_empty());

    assert!(surface_input(&mut ui, &key(prefix), reject).consumed);
    assert!(ui.shortcut_deadline().is_some());
    assert!(ui.tree.marked_range_utf16(root).is_none());
    let commit = ime_input(Ime::Commit("あ".into())).unwrap();
    assert!(surface_input(&mut ui, &commit, reject).consumed);
    assert!(ui.shortcut_deadline().is_none());
    assert!(!ui.advance_shortcut_clock(start + Duration::from_secs(4)));
    assert_eq!(ui.tree.text_edit(root).unwrap().draft(), "あ me");
    assert!(ui.tree.pending_actions().is_empty());
}

#[cfg(test)]
#[test]
fn shortcut_timeout_uses_monotonic_clock_without_animation_frames() {
    use std::time::Duration;

    use fret_core::{
        ActionId, KeyBinding, KeyChord, KeyCode, KeyStroke, NodeKind, NodeStyle, UiAction, UiTree,
    };

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let stroke = |key| KeyStroke::logical(KeyCode::Function(key), Default::default());
    let prefix = stroke(2);
    let mut binding = KeyBinding::new(KeyChord::single(prefix.clone()), ActionId(1));
    binding.args = Some("short".into());
    tree.keymap_mut().bind(binding);
    tree.keymap_mut().bind(KeyBinding::new(
        KeyChord::new([prefix.clone().into(), stroke(3).into()]).unwrap(),
        ActionId(2),
    ));
    let mut ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
    let start = ui.shortcut_epoch + Duration::from_secs(10);
    assert!(!ui.advance_shortcut_clock(start));
    assert!(
        surface_input(
            &mut ui,
            &InputEvent::KeyDown {
                stroke: prefix,
                repeat: false
            },
            |_| None
        )
        .consumed
    );
    let deadline = start + Duration::from_secs(1);
    assert_eq!(ui.shortcut_deadline(), Some(deadline));
    assert!(!ui.tree.tick_animations(5.0));
    assert!(ui.tree.pending_actions().is_empty());
    assert!(!ui.advance_shortcut_clock(deadline - Duration::from_millis(1)));
    assert!(!ui.advance_shortcut_clock(start));
    assert_eq!(
        ui.tree.pending_key_chord().unwrap().remaining_seconds,
        0.001
    );
    assert!(ui.advance_shortcut_clock(deadline + Duration::from_secs(2)));
    assert!(ui.shortcut_deadline().is_none());
    assert!(matches!(ui.tree.pending_actions(), [UiAction::Trigger {
        action: ActionId(1), payload: Some(payload), ..
    }] if payload.as_str() == Some("short")));
}

#[cfg(test)]
#[path = "../../tests/support/native_clipboard.rs"]
mod native_clipboard;

#[cfg(test)]
#[path = "../../tests/support/native_pointer.rs"]
mod native_pointer;
