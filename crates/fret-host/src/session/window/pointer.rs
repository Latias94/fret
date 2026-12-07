use fret_core::PointerButton;
use winit::dpi::PhysicalPosition;
use winit::event::{ButtonSource, DeviceId, MouseButton, PointerKind, PointerSource, WindowEvent};

/// Native identity before the session assigns an `InputDeviceId`. Some backends omit it.
pub(in crate::session) type PlatformDevice = Option<i64>;

pub(in crate::session) fn platform_device(device: Option<DeviceId>) -> PlatformDevice {
    device.map(DeviceId::into_raw)
}

#[derive(Debug, Clone, Copy)]
pub(in crate::session) struct TouchSample {
    pub device_id: PlatformDevice,
    pub id: u64,
    pub phase: ContactPhase,
    pub location: PhysicalPosition<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::session) enum ContactPhase {
    Started,
    Moved,
    Ended,
    Cancelled,
}

#[derive(Clone, Copy)]
pub(in crate::session) enum MouseSample {
    Moved {
        position: PhysicalPosition<f64>,
        entered: bool,
    },
    Left,
    Button {
        position: PhysicalPosition<f64>,
        button: PointerButton,
        pressed: bool,
    },
}

pub(in crate::session) enum PlatformPointer {
    Mouse(PlatformDevice, MouseSample),
    Touch(TouchSample),
}

impl PlatformPointer {
    pub(in crate::session) fn from_winit(event: &WindowEvent) -> Option<Self> {
        use WindowEvent::{PointerButton as Button, PointerEntered, PointerLeft, PointerMoved};

        let mouse = |id, sample| Some(Self::Mouse(platform_device(id), sample));
        let touch = |id, finger: winit::event::FingerId, phase, location| {
            Some(Self::Touch(TouchSample {
                device_id: platform_device(id),
                id: finger.into_raw() as u64,
                phase,
                location,
            }))
        };
        match event {
            PointerEntered {
                device_id,
                position,
                kind: PointerKind::Mouse | PointerKind::Unknown,
                ..
            } => mouse(
                *device_id,
                MouseSample::Moved {
                    position: *position,
                    entered: true,
                },
            ),
            PointerMoved {
                device_id,
                position,
                source: PointerSource::Mouse | PointerSource::Unknown,
                ..
            } => mouse(
                *device_id,
                MouseSample::Moved {
                    position: *position,
                    entered: false,
                },
            ),
            PointerLeft {
                device_id,
                kind: PointerKind::Mouse | PointerKind::Unknown,
                ..
            } => mouse(*device_id, MouseSample::Left),
            Button {
                device_id,
                position,
                button: ButtonSource::Mouse(button),
                state,
                ..
            } => mouse(
                *device_id,
                MouseSample::Button {
                    position: *position,
                    button: mouse_button(*button),
                    pressed: state.is_pressed(),
                },
            ),
            Button {
                device_id,
                position,
                button: ButtonSource::Unknown(code),
                state,
                ..
            } => mouse(
                *device_id,
                MouseSample::Button {
                    position: *position,
                    button: PointerButton::Other(*code),
                    pressed: state.is_pressed(),
                },
            ),
            // Touch enters before its press. A leave without a release cancels that contact.
            Button {
                device_id,
                position,
                button: ButtonSource::Touch { finger_id, .. },
                state,
                ..
            } => {
                let phase = if state.is_pressed() {
                    ContactPhase::Started
                } else {
                    ContactPhase::Ended
                };
                touch(*device_id, *finger_id, phase, *position)
            }
            PointerMoved {
                device_id,
                position,
                source: PointerSource::Touch { finger_id, .. },
                ..
            } => touch(*device_id, *finger_id, ContactPhase::Moved, *position),
            PointerLeft {
                device_id,
                position,
                kind: PointerKind::Touch(finger_id),
                ..
            } => touch(
                *device_id,
                *finger_id,
                ContactPhase::Cancelled,
                position.unwrap_or_default(),
            ),
            _ => None,
        }
    }
}

pub(in crate::session) fn mouse_button(button: MouseButton) -> PointerButton {
    match button {
        MouseButton::Left => PointerButton::Primary,
        MouseButton::Right => PointerButton::Secondary,
        MouseButton::Middle => PointerButton::Middle,
        other => PointerButton::Other(u16::from(other as u8) + 1),
    }
}
