use std::{collections::HashMap, time::Duration};

use fret_core::input::{InputDeviceId, PhysicalSequenceId, PointerSequenceKey};
use fret_core::{PointerButton, PointerId};

use super::Instant;
use crate::HostWindowId;

/// Adapter identifier before the host assigns an input device ID.
pub type PlatformDevice = Option<i64>;

pub type PhysicalPress = PointerSequenceKey;

#[derive(Debug, Clone, Copy)]
pub struct NativePress<Position> {
    pub id: PhysicalPress,
    pub window: HostWindowId,
    pub position: Option<Position>,
}

#[derive(Debug, Default)]
pub struct PointerSequences<Position> {
    devices: HashMap<PlatformDevice, InputDeviceId>,
    presses: HashMap<(InputDeviceId, PointerId, PointerButton), NativePress<Position>>,
    cursors: HashMap<(HostWindowId, InputDeviceId), NativeCursor<Position>>,
    cursor_windows: HashMap<InputDeviceId, HostWindowId>,
    last_cursor: Option<(HostWindowId, InputDeviceId)>,
    releases: Vec<NativePress<Position>>,
    serial: u64,
    epoch: Option<Instant>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct NativeCursor<Position> {
    pub position: Option<Position>,
    pub outside: bool,
}

impl<Position: Copy + Default> PointerSequences<Position> {
    pub fn device(&mut self, device: PlatformDevice) -> InputDeviceId {
        if device.is_none() {
            return InputDeviceId::DEFAULT;
        }
        let index = self.devices.len() as u64 + 1;
        *self.devices.entry(device).or_insert(InputDeviceId(index))
    }

    pub fn sequence(&mut self) -> PhysicalSequenceId {
        self.serial += 1;
        PhysicalSequenceId(self.serial)
    }

    pub fn time_ns(&mut self, now: Instant) -> u64 {
        let epoch = *self.epoch.get_or_insert(now);
        u64::try_from(now.saturating_duration_since(epoch).as_nanos()).unwrap_or(u64::MAX)
    }

    pub fn instant_at(&self, time_ns: u64) -> Option<Instant> {
        self.epoch?.checked_add(Duration::from_nanos(time_ns))
    }

    pub fn begin_press(
        &mut self,
        device: InputDeviceId,
        pointer: PointerId,
        button: PointerButton,
        window: HostWindowId,
    ) -> NativePress<Position> {
        let id = PhysicalPress {
            device,
            pointer,
            button,
            sequence: self.sequence(),
        };
        let cursor = self.cursor(window, device);
        let press = NativePress {
            id,
            window,
            position: cursor.position.filter(|_| !cursor.outside),
        };
        self.presses.insert((device, pointer, button), press);
        press
    }

    pub fn primary_press(&self, device: InputDeviceId) -> Option<NativePress<Position>> {
        self.press(device, PointerId::Mouse, PointerButton::Primary)
    }

    pub fn press(
        &self,
        device: InputDeviceId,
        pointer: PointerId,
        button: PointerButton,
    ) -> Option<NativePress<Position>> {
        self.presses.get(&(device, pointer, button)).copied()
    }

    pub fn end_press(
        &mut self,
        device: InputDeviceId,
        pointer: PointerId,
        button: PointerButton,
    ) -> Option<NativePress<Position>> {
        self.presses.remove(&(device, pointer, button))
    }

    pub fn note_primary_release(&mut self, device: InputDeviceId) {
        if let Some(press) = self.primary_press(device)
            && !self.releases.iter().any(|pending| pending.id == press.id)
        {
            self.releases.push(press);
        }
    }

    pub fn take_releases(&mut self) -> Vec<NativePress<Position>> {
        std::mem::take(&mut self.releases)
    }

    /// A native window release or a subsequent press can supersede a raw release.
    pub fn reconcile_release(
        &mut self,
        released: NativePress<Position>,
    ) -> Option<NativePress<Position>> {
        let press = released.id;
        let key = (press.device, press.pointer, press.button);
        if self.presses.get(&key)?.id != press {
            return None;
        }
        self.presses.remove(&key)
    }

    pub fn forget_window(&mut self, window: HostWindowId) {
        self.presses.retain(|_, press| press.window != window);
        self.releases.retain(|press| press.window != window);
        self.cursors.retain(|&(id, _), _| id != window);
        self.cursor_windows.retain(|_, id| *id != window);
        if self.last_cursor.is_some_and(|(id, _)| id == window) {
            self.last_cursor = None;
        }
    }

    pub fn forget_uncaptured_presses(
        &mut self,
        window: HostWindowId,
        retained: impl Fn(PhysicalPress) -> bool,
    ) {
        self.presses
            .retain(|_, press| press.window != window || retained(press.id));
    }

    pub fn cursor(&self, window: HostWindowId, device: InputDeviceId) -> NativeCursor<Position> {
        self.cursors
            .get(&(window, device))
            .copied()
            .unwrap_or_default()
    }

    pub fn cursor_mut(
        &mut self,
        window: HostWindowId,
        device: InputDeviceId,
    ) -> &mut NativeCursor<Position> {
        self.cursors.entry((window, device)).or_default()
    }

    pub fn note_cursor(&mut self, window: HostWindowId, device: InputDeviceId) {
        self.cursor_windows.insert(device, window);
        self.last_cursor = Some((window, device));
    }

    pub fn has_cursor_from(&self, window: HostWindowId, device: InputDeviceId) -> bool {
        self.last_cursor == Some((window, device))
    }

    pub fn cursor_window(&self, device: InputDeviceId) -> Option<HostWindowId> {
        self.cursor_windows.get(&device).copied()
    }
}
