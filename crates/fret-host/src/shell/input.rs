use std::collections::HashMap;
use std::iter::successors;
use std::time::{Duration, Instant};

use fret_core::input::{InputDeviceId, PointerPhase as Mouse, ScrollPhase};
use fret_core::layout::LayoutPass;
use fret_core::{
    CursorIcon, InputEvent, InputOrigin, InputResponse, InputSample, PointerButton, PointerId,
};
use fret_data::frame::SurfaceFrameInput;
use winit::cursor::CursorIcon as WinitCursor;
use winit::dpi::PhysicalPosition;
#[cfg(test)]
use winit::event::ElementState;
use winit::event::Ime;
use winit::keyboard::{Key, NamedKey};

#[cfg(test)]
use super::SurfaceCoordinates;
use super::window::{ContactPhase, MouseSample, PlatformDevice, TouchSample};
use super::{HostApp, HostError, HostedSurface};
use crate::{SurfaceId, accessors};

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
    pub(super) fn ime_input(ime: Ime) -> Option<InputEvent> = Some(match ime {
        Ime::Preedit(text, range) => {
            let units = |byte| text.get(..byte).map(|text| text.encode_utf16().count());
            let selection_utf16 = range.and_then(|(a, b)| Some(fret_core::Utf16Range::new(units(a)?, units(b)?)));
            InputEvent::ImePreedit { text: text.into(), selection_utf16 }
        }
        Ime::Commit(text) => InputEvent::TextCommit(text.into()),
        _ => return None,
    });
}

pub(super) fn native_ime_consumes_terminating_key(os: &str, change: &Ime) -> bool {
    os == "macos" && matches!(change, Ime::Commit(_) | Ime::Disabled)
}

pub(super) fn native_ime_process_key(key: &Key) -> bool {
    matches!(key, Key::Named(NamedKey::Process))
}

#[cfg(target_os = "windows")]
pub(super) use crate::driver_core::FractionalWheelTail;
pub(super) use crate::driver_core::{
    MOMENTUM_HANDOFF_WINDOW, NativeScroll, PhysicalPress, ScrollMotion, TrackpadHandoff,
};
pub(super) type NativeInput = crate::driver_core::PointerSequences<PhysicalPosition<f64>>;
pub(super) type NativePress = crate::driver_core::NativePress<PhysicalPosition<f64>>;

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

#[derive(Debug, Default)]
pub(super) struct TouchPositions {
    positions: HashMap<(InputDeviceId, u64), NativeTouch>,
    mouse_echo: HashMap<PlatformDevice, TouchMouseEcho>,
}

#[derive(Debug, Clone, Copy)]
struct NativeTouch {
    press: PhysicalPress,
    position: PhysicalPosition<f64>,
}

#[derive(Debug, Default)]
struct TouchMouseEcho {
    contact: Option<(TouchSample, Instant)>,
    promoted_touch: Option<u64>,
    primary: Option<InputOrigin>,
}

impl TouchMouseEcho {
    fn note_touch(&mut self, touch: TouchSample, now: Instant) {
        if touch.phase == ContactPhase::Started && self.promoted_touch == Some(touch.id) {
            self.promoted_touch = None;
        }
        if self.promoted_touch == Some(touch.id) {
            return;
        }
        if touch.phase == ContactPhase::Cancelled {
            self.contact.take_if(|(contact, _)| contact.id == touch.id);
        } else {
            self.contact = Some((touch, now));
        }
    }

    fn origin(&mut self, event: MouseSample, now: Instant) -> InputOrigin {
        let matching_contact = |point: PhysicalPosition<f64>| {
            self.contact.filter(|(contact, at)| {
                now.saturating_duration_since(*at) <= Duration::from_millis(80)
                    && (point.x - contact.location.x).abs() <= 2.0
                    && (point.y - contact.location.y).abs() <= 2.0
            })
        };
        match event {
            MouseSample::Moved { position, .. } => {
                if matching_contact(position).is_some()
                    || self.primary == Some(InputOrigin::TouchEmulated)
                {
                    return InputOrigin::TouchEmulated;
                }
            }
            MouseSample::Button {
                position,
                button: PointerButton::Primary,
                pressed,
            } => {
                let previous = if pressed { None } else { self.primary.take() };
                let origin = previous.unwrap_or_else(|| {
                    if let Some((contact, _)) = matching_contact(position) {
                        self.promoted_touch = Some(contact.id);
                        InputOrigin::TouchEmulated
                    } else {
                        InputOrigin::Real
                    }
                });
                if pressed {
                    self.primary = Some(origin);
                }
                if pressed || origin == InputOrigin::TouchEmulated {
                    self.contact = None;
                }
                return origin;
            }
            MouseSample::Left if self.primary == Some(InputOrigin::TouchEmulated) => {
                return InputOrigin::TouchEmulated;
            }
            _ => {}
        }
        InputOrigin::Real
    }
}

#[test]
fn touch_mouse_echo_cannot_start_or_end_a_host_mouse_press() {
    let at = Instant::now();
    let touch = PhysicalPosition::new(30.0, 50.0);
    let real = PhysicalPosition::new(10.0, 10.0);
    let mut echo = TouchMouseEcho::default();
    let contact = |id, phase| TouchSample {
        device_id: None,
        id,
        phase,
        location: touch,
    };
    let button = |position, pressed| MouseSample::Button {
        position,
        pressed,
        button: PointerButton::Primary,
    };
    let movement = |position| MouseSample::Moved { position };
    echo.note_touch(contact(1, ContactPhase::Started), at);
    assert_eq!(echo.origin(movement(touch), at), InputOrigin::TouchEmulated);
    assert_eq!(
        echo.origin(button(touch, true), at),
        InputOrigin::TouchEmulated
    );
    let later = at + Duration::from_secs(1);
    assert_eq!(
        echo.origin(movement(touch), later),
        InputOrigin::TouchEmulated
    );
    assert_eq!(
        echo.origin(button(touch, false), later),
        InputOrigin::TouchEmulated
    );

    echo.note_touch(contact(1, ContactPhase::Ended), later);
    assert_eq!(echo.origin(button(touch, true), later), InputOrigin::Real);
    echo.note_touch(contact(2, ContactPhase::Started), later);
    assert_eq!(echo.origin(button(touch, false), later), InputOrigin::Real);
    assert_eq!(echo.origin(movement(real), later), InputOrigin::Real);
    assert_eq!(echo.origin(button(real, true), later), InputOrigin::Real);
    assert_eq!(echo.origin(button(real, false), later), InputOrigin::Real);
}

impl TouchPositions {
    pub(super) fn native_mouse_origin(
        &mut self,
        device: PlatformDevice,
        event: MouseSample,
        now: Instant,
    ) -> InputOrigin {
        if cfg!(target_os = "windows") {
            return self
                .mouse_echo
                .entry(device)
                .or_default()
                .origin(event, now);
        }
        InputOrigin::Real
    }

    pub(super) fn route(
        &mut self,
        input: &mut NativeInput,
        device: InputDeviceId,
        mapping: fret_render::SurfaceMapping,
        touch: TouchSample,
        now: Instant,
    ) -> Option<(InputEvent, PhysicalPress)> {
        let key = (device, touch.id);
        let point = mapping.logical_point([touch.location.x as f32, touch.location.y as f32]);
        let button = PointerButton::Primary;
        let (event, press) = match touch.phase {
            ContactPhase::Started => {
                let std::collections::hash_map::Entry::Vacant(contact) = self.positions.entry(key)
                else {
                    return None;
                };
                let sequence = input.sequence();
                let pointer = PointerId::Touch(sequence.0);
                let press = PhysicalPress {
                    device,
                    pointer,
                    button,
                    sequence,
                };
                contact.insert(NativeTouch {
                    press,
                    position: touch.location,
                });
                (Mouse::Down(button).at(pointer, point), press)
            }
            ContactPhase::Moved => {
                let contact = self.positions.get_mut(&key)?;
                let previous = contact.position;
                let delta = [touch.location.x - previous.x, touch.location.y - previous.y]
                    .map(|delta| (delta / f64::from(mapping.scale())) as f32);
                contact.position = touch.location;
                (
                    Mouse::Move(delta).at(contact.press.pointer, point),
                    contact.press,
                )
            }
            ContactPhase::Ended | ContactPhase::Cancelled => {
                let press = self.positions.remove(&key)?.press;
                let event = if touch.phase == ContactPhase::Ended {
                    Mouse::Up(button).at(press.pointer, point)
                } else {
                    InputEvent::PointerCancel { id: press.pointer }
                };
                (event, press)
            }
        };
        if cfg!(target_os = "windows") {
            self.mouse_echo
                .entry(touch.device_id)
                .or_default()
                .note_touch(touch, now);
        }
        Some((event, press))
    }

    pub(super) fn clear(&mut self) {
        self.positions.clear();
        self.mouse_echo.clear();
    }

    pub(super) fn drain_presses(&mut self) -> impl Iterator<Item = PhysicalPress> + '_ {
        self.positions.drain().map(|(_, contact)| contact.press)
    }

    pub(super) fn forget(&mut self, pointer: PointerId) {
        if matches!(pointer, PointerId::Touch(_)) {
            self.positions
                .retain(|_, contact| contact.press.pointer != pointer);
        }
    }
}

impl HostedSurface {
    pub(super) fn apply_primary_paste(&mut self, editor: fret_core::NodeId, text: &str) {
        if let Some(revision) = self
            .tree
            .text_edit(editor)
            .map(|edit| edit.content_revision())
            && self.tree.paste_primary_selection(self.root, editor, text)
        {
            self.notify_text_change(editor, Some(revision), fret_core::ChangeSource::Mouse);
        }
    }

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
                | ImePreedit { .. }
                | TextCommit(_)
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
            }
            self.sync_scrolled_tree_views();
            self.controls.sync_layout(&mut self.tree);
            if self.input_layout_pending(input, text) {
                self.solve_layout_with_app(surface, input, text, app);
            }
            self.tree.reconcile_active_pointer_hover();
        }
        Ok(())
    }

    fn sync_scrolled_tree_views(&mut self) {
        // Scroll invalidates the viewport's hit geometry without requiring a layout pass.
        let mut controls: Vec<_> = self
            .tree
            .dirty_nodes()
            .iter()
            .copied()
            .filter(|&node| self.tree.scroll_axes(node)[1])
            .filter_map(|viewport| {
                successors(Some(viewport), |&node| self.tree.parent(node))
                    .filter_map(|node| self.controls.control(node))
                    .find(|&control| self.controls.tree_view(control).is_some())
            })
            .collect();
        controls.sort_unstable();
        controls.dedup();
        for control in controls {
            let _ = self
                .controls
                .refresh_tree_view(&mut self.tree, &mut self.store, control);
        }
    }

    pub(super) fn input_layout_pending(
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

#[cfg(test)]
pub(super) fn surface_input(
    ui: &mut HostedSurface,
    event: &InputEvent,
    clipboard: impl FnOnce(Option<&str>) -> Option<String>,
) -> InputResponse {
    surface_input_with_origin(ui, event, InputOrigin::Real, clipboard)
}

#[cfg(test)]
pub(super) fn surface_input_with_origin(
    ui: &mut HostedSurface,
    event: &InputEvent,
    origin: InputOrigin,
    clipboard: impl FnOnce(Option<&str>) -> Option<String>,
) -> InputResponse {
    dispatch_surface_input(ui, event, origin, None, (None, None), clipboard)
}

pub(super) fn dispatch_surface_input(
    ui: &mut HostedSurface,
    event: &InputEvent,
    origin: InputOrigin,
    scroll: Option<NativeScroll>,
    pointer: (Option<InputDeviceId>, Option<PhysicalPress>),
    clipboard: impl FnOnce(Option<&str>) -> Option<String>,
) -> InputResponse {
    ui.sample_control_clock(Instant::now());
    crate::driver_core::dispatch_input(
        crate::driver_core::InputTarget {
            tree: &mut ui.tree,
            store: &mut ui.store,
            controls: &mut ui.controls,
            root: ui.root,
            active_touches: &mut ui.active_touches,
        },
        crate::driver_core::DriverInput {
            event,
            origin,
            scroll,
            pointer,
        },
        clipboard,
    )
}

pub(super) fn intercept_skips_input(
    ui: &mut HostedSurface,
    event: &InputEvent,
    intercepted: bool,
) -> bool {
    if intercepted
        && !matches!(
            event,
            InputEvent::WindowFocus(_)
                | InputEvent::PointerCancel { .. }
                | InputEvent::TrackpadScroll {
                    phase: ScrollPhase::Cancelled,
                    ..
                }
        )
    {
        if let InputEvent::KeyUp { stroke } = event {
            ui.controls
                .cancel_intercepted_key_release(&mut ui.tree, ui.root, stroke);
        }
        return true;
    }
    false
}

pub(super) fn prepare_native_input<A: HostApp>(
    ui: &mut HostedSurface,
    (surface, input): (SurfaceId, Option<SurfaceFrameInput>),
    sample: &InputSample,
    text: &mut fret_core::text::TextLayoutCache,
    app: &mut A,
    mut validate: impl FnMut(&mut HostedSurface) -> bool,
    intercept: impl FnOnce(&mut A, &mut HostedSurface) -> bool,
) -> Result<Option<bool>, HostError> {
    if let Some(input) = input {
        ui.prepare_input_layout(surface, &sample.event, input, text, app)?;
    }
    if !validate(ui) {
        return Ok(None);
    }
    if sample.origin == InputOrigin::TouchEmulated || ui.tree.ime_owns_input(ui.root, &sample.event)
    {
        return Ok(Some(false));
    }
    let intercepted = intercept(app, ui);
    Ok(validate(ui).then_some(intercepted))
}

#[cfg(test)]
pub(super) fn surface_input_after_intercept(
    ui: &mut HostedSurface,
    event: &InputEvent,
    origin: InputOrigin,
    intercepted: bool,
    clipboard: impl FnOnce(Option<&str>) -> Option<String>,
) -> Option<InputResponse> {
    if intercept_skips_input(ui, event, intercepted) {
        return None;
    }
    let mut response = surface_input_with_origin(ui, event, origin, clipboard);
    response.consumed |= intercepted;
    Some(response)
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
    use fret_base::UiSurfaceRuntime;
    use fret_core::layout::Length;
    use fret_core::{DirtyFlags, NodeKind, NodeStyle, UiTree};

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
fn wheel_input_synchronizes_virtual_rows_before_the_next_hit_test() {
    use fret_base::{BaseRuntime, TreeRow, TreeViewSkin};
    use fret_core::{NodeKind, NodeStyle, UiTree};
    use fret_data::{DataStore, parse_blueprint, patch::MountedBlueprint};

    struct App(MountedBlueprint);
    impl HostApp for App {
        fn frame_mounts(&mut self, _: SurfaceId) -> impl Iterator<Item = &mut MountedBlueprint> {
            std::iter::once(&mut self.0)
        }
    }

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut controls = BaseRuntime::default();
    let mount = controls
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(
                r#"
        @fret(1)

        template Outline {
            tree_view &outline {
                key: "outline"
                row-height: 20
                width: 120px
                height: 100px
                scroll_view &viewport {
                    key: "viewport"
                    scroll-axis: "vertical"
                    width: 120px
                    height: 100px
                    flex-direction: "column"
                    host_slot &rows @part(content) {
                        key: "rows"
                        width: 120px
                        flex-shrink: 0
                    }
                }
            }
        }
    "#,
            )
            .unwrap(),
            "Outline",
            Default::default(),
        )
        .unwrap();
    let row_skin = parse_blueprint(
        r#"
        @fret(1)

        template Row {
            state row_key: String = ""
            state label: String = ""
            box @part(item) {
                width: 120px
                height: 20px
                text {
                    value: label
                }
            }
        }
    "#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let outline = tree.find_by_key(mount.root(), "outline").unwrap();
    tree.append_child(root, mount.root()).unwrap();
    let id = controls.control(outline).unwrap();
    controls
        .set_tree_view_skin(
            &mut tree,
            &mut store,
            &mount,
            id,
            TreeViewSkin::new(row_skin, "Row", 16),
        )
        .unwrap();
    controls
        .set_tree_view_rows(
            &mut tree,
            &mut store,
            id,
            (0..100).map(|index| {
                let key = format!("row-{index}");
                TreeRow::new(key.as_str(), key.as_str())
            }),
        )
        .unwrap();
    let mut ui = HostedSurface::new(tree, store, controls, root);
    let mut app = App(mount);
    let mut text = fret_core::text::TextLayoutCache::new();
    let input = super::frame_input(
        root,
        SurfaceCoordinates::new([320, 180], 1.0, 1.0).surface(),
        0.0,
    );
    for _ in 0..2 {
        ui.step_with_app(SurfaceId::ROOT, input, &mut text, &mut app)
            .unwrap();
    }
    assert!(
        ui.controls
            .tree_view(id)
            .unwrap()
            .row_node("row-0")
            .is_some()
    );
    assert_eq!(ui.controls.tree_view(id).unwrap().row_node("row-99"), None);

    let wheel = InputEvent::Wheel {
        id: PointerId::Mouse,
        point: [10.0, 10.0],
        delta: [0.0, 2500.0],
        modifiers: Default::default(),
    };
    let viewport = ui.tree.find_by_key(outline, "viewport").unwrap();
    let response = surface_input(&mut ui, &wheel, |_| None);
    assert!(
        response.consumed,
        "{response:?}, viewport {:?}, limit {:?}",
        ui.tree.bounds(viewport),
        ui.tree.scroll_limit(viewport)
    );
    assert_eq!(
        ui.tree.scroll_offset(viewport),
        ui.tree.scroll_limit(viewport)
    );
    let motion = Mouse::Move([0.0, 1.0]).at(PointerId::Mouse, [10.0, 10.0]);
    let frame = ui.controls.frame_counter();
    ui.prepare_input_layout(SurfaceId::ROOT, &motion, input, &mut text, &mut app)
        .unwrap();
    assert_eq!(ui.controls.frame_counter(), frame);
    let view = ui.controls.tree_view(id).unwrap();
    assert_eq!(view.row_node("row-0"), None);
    let last = view.row_node("row-99").unwrap();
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
fn native_ime_commit_uses_the_platform_confirm_forwarding_policy_across_redraw() {
    use fret_core::{FocusMode, NodeKind, NodeStyle, UiTree};
    use winit::keyboard::{Key, NamedKey};

    for named in [NamedKey::Enter, NamedKey::Escape] {
        for (os, forwards_confirm) in [("macos", false), ("windows", true)] {
            let mut tree = UiTree::new();
            let root = tree.spawn(
                NodeKind::Text("".into()),
                NodeStyle::default().with(|style| style.focus_mode = FocusMode::All),
            );
            tree.set_text_input(root, Some(Default::default()));
            assert!(tree.set_focus_in(root, root));
            let mut ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
            for ime in [
                Ime::Preedit("に".into(), Some((3, 3))),
                Ime::Preedit(String::new(), None),
                Ime::Commit("日本".into()),
            ] {
                let consumes_key = native_ime_consumes_terminating_key(os, &ime);
                assert!(surface_input(&mut ui, &ime_input(ime).unwrap(), |_| None).consumed);
                if consumes_key {
                    ui.tree.finish_ime_key_sequence(root);
                }
            }
            assert_eq!(ui.tree.text_edit(root).unwrap().draft(), "日本");
            if named == NamedKey::Enter {
                let _ = ui.tree.tick_animations(0.016);
            }
            let dispatch_key = |ui: &mut HostedSurface, state| {
                let mut owned = None;
                super::NativeKey {
                    key: &Key::Named(named),
                    key_without_modifiers: None,
                    physical_key: None,
                    state,
                    repeat: false,
                    text: None,
                    modifiers: Default::default(),
                    right_alt: false,
                    is_synthetic: false,
                }
                .dispatch(|event| {
                    let response = surface_input(ui, &event, |_| None);
                    owned = Some(response.ime_owned);
                    response
                });
                owned.unwrap()
            };
            let pressed_owned = dispatch_key(&mut ui, ElementState::Pressed);
            let released_owned = dispatch_key(&mut ui, ElementState::Released);
            assert_eq!(pressed_owned, forwards_confirm);
            assert_eq!(released_owned, forwards_confirm);
            assert!(!dispatch_key(&mut ui, ElementState::Pressed));
        }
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
    let start = ui.clock.instant_at(Duration::from_secs(5)).unwrap();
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
    let start = ui.clock.instant_at(Duration::from_secs(10)).unwrap();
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
