use std::collections::HashMap;

use fret_core::behaviors::Interaction;
use fret_core::input::{PointerPhase as Mouse, ScrollPhase};
use fret_core::{CursorIcon, InputEvent, InputResponse, KeyCode, PointerButton, PointerId};
use fret_data::frame::SurfaceFrameInput;
use winit::dpi::PhysicalPosition;
use winit::event::{ElementState, Ime, MouseButton, Touch, TouchPhase};
use winit::window::CursorIcon as WinitCursor;

use super::{HostApp, HostError, HostedSurface, SurfaceCoordinates};
use crate::dock::{SurfaceId, accessors, records};

accessors! {
    pub(super) fn cursor_icon(icon: CursorIcon) -> WinitCursor = match icon {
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
    };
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
            self.flush_mounts_with_app(surface, app)?;
            self.layout_with_app(surface, input, app);
        }
        Ok(())
    }
}

records! {
    pub(super) fn surface_input(ui: &mut HostedSurface, event: &InputEvent, clipboard: impl FnOnce(Option<&str>) -> Option<String>) -> InputResponse {
        if clipboard_key(ui, event, clipboard) {
            cancel_intercepted_key_chord(ui, event);
            InputResponse { consumed: true, ..Default::default() }
        } else {
            ui.widgets.dispatch(&mut ui.tree, ui.root, event.clone(), Default::default())
        }
    }
    fn clipboard_key(ui: &mut HostedSurface, event: &InputEvent, clipboard: impl FnOnce(Option<&str>) -> Option<String>) -> bool {
        use fret_core::ChangeSource::Keyboard;
        let InputEvent::KeyDown { stroke, repeat } = event else { return false; };
        if !ui.tree.window_has_focus(ui.root) { return false; }
        let platform = ui.tree.shortcut_platform();
        let cut = stroke.primary_letter_for(platform, b'x');
        let paste = stroke.primary_letter_for(platform, b'v');
        if !cut && !paste && !stroke.primary_letter_for(platform, b'c') { return false; }
        let Some(id) = ui.tree.focused().filter(|&id| ui.tree.is_text_editing(id)
            || ui.tree.is_text_selectable(id)
            || ui.tree.text_edit(id).is_some() && ui.tree.semantic_flags(id).contains(fret_core::semantics::SemanticsFlags::READ_ONLY))
        else { return false; };
        let intent = if paste || cut { Interaction::Edit } else { Interaction::Read };
        if !ui.tree.can_interact_in(ui.root, id, intent) { return false; }
        if *repeat || ui.tree.marked_range_utf16(id).is_some() { return true; }
        let changed = if paste {
            clipboard(None).is_some_and(|text| {
                let before = ui.tree.kind(id).cloned();
                ui.tree.paste_text(ui.root, &text, Keyboard) && ui.tree.kind(id) != before.as_ref()
            })
        } else if let Some(text) = ui.tree.copy_selection(ui.root)
            && clipboard(Some(text)).is_some() && cut {
            ui.tree.cut_selection(ui.root, Keyboard).is_some()
        } else {
            false
        };
        if changed {
            ui.widgets.sync_number_draft(&mut ui.tree, id, Keyboard);
        }
        true
    }
}

pub(super) fn cancel_intercepted_key_chord(ui: &mut HostedSurface, event: &InputEvent) {
    let cancels = match event {
        InputEvent::KeyDown { stroke, .. } => stroke.key != KeyCode::Modifier,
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
fn clipboard_uses_the_surface_primary_modifier_for_read_only_text() {
    use fret_core::{KeyStroke, NodeKind, NodeStyle, PseudoState, ShortcutPlatform, UiTree};

    struct App;
    impl HostApp for App {}

    for platform in [ShortcutPlatform::MacOs, ShortcutPlatform::Control] {
        let mut tree = UiTree::new();
        tree.set_shortcut_platform(platform);
        let root = tree.spawn(NodeKind::Text("copy me".into()), NodeStyle::default());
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
        ui.prepare_input_layout(SurfaceId::ROOT, &key("c", platform, false), input, &mut App)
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

    use fret_core::{ActionId, KeyBinding, KeyChord, KeyStroke, NodeKind, NodeStyle, UiTree};

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Text("copy me".into()), NodeStyle::default());
    tree.set_text_input(root, Some(Default::default()));
    assert!(tree.set_focus_in(root, root));
    assert!(tree.set_text_selection_utf16(root, [0, 4]));
    let mut ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
    let primary = ui.tree.shortcut_platform().primary_modifiers();
    let letter = |letter: &str| KeyStroke::logical(KeyCode::Character(letter.into()), primary);
    let prefix = letter("k");
    ui.tree.keymap_mut().bind(KeyBinding::new(
        KeyChord::single(prefix.clone()),
        ActionId(1),
    ));
    ui.tree.keymap_mut().bind(KeyBinding::new(
        KeyChord::new([prefix.clone().into(), letter("r").into()]).unwrap(),
        ActionId(2),
    ));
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
        ActionId, KeyBinding, KeyChord, KeyStroke, NodeKind, NodeStyle, UiAction, UiTree,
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
