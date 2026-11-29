use std::path::PathBuf;

use fret_core::InputEvent;

use super::HostSession;
use crate::dock::HostWindowId;

#[derive(Debug, Default)]
pub(super) struct FileDrag {
    hovered: Vec<PathBuf>,
    hover_changed: bool,
    published_at: Option<[f32; 2]>,
    dropped: Vec<PathBuf>,
    drop_point: Option<[f32; 2]>,
}

impl FileDrag {
    pub(super) fn hover(&mut self, path: PathBuf) {
        self.hovered.push(path);
        self.hover_changed = true;
    }

    pub(super) fn leave(&mut self) {
        self.hovered.clear();
    }

    pub(super) fn needs_drop_point(&self) -> bool {
        self.dropped.is_empty()
    }

    pub(super) fn drop_file(&mut self, path: PathBuf, point: Option<[f32; 2]>) {
        if self.needs_drop_point() {
            self.drop_point = point;
            self.leave();
        }
        self.dropped.push(path);
    }

    pub(super) fn is_hovering(&self) -> bool {
        !self.hovered.is_empty()
    }

    pub(super) fn pending(&self) -> bool {
        self.is_hovering() || self.published_at.is_some() || !self.dropped.is_empty()
    }

    // Winit delivers one event per file. Publish the complete list once per native batch.
    pub(super) fn drain(&mut self, point: Option<[f32; 2]>) -> Option<InputEvent> {
        if !self.dropped.is_empty() {
            self.published_at = None;
            let paths = std::mem::take(&mut self.dropped);
            return Some(match self.drop_point.take() {
                Some([x, y]) => InputEvent::ExternalFileDrop { paths, x, y },
                None => InputEvent::ExternalFileLeave,
            });
        }
        let Some([x, y]) = point.filter(|_| self.is_hovering()) else {
            return self
                .published_at
                .take()
                .map(|_| InputEvent::ExternalFileLeave);
        };
        let changed = self.published_at.replace([x, y]) != Some([x, y]);
        (std::mem::take(&mut self.hover_changed) || changed).then(|| {
            InputEvent::ExternalFileHover {
                paths: self.hovered.clone(),
                x,
                y,
            }
        })
    }
}

impl HostSession {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    pub(super) fn file_pointer(&mut self, id: HostWindowId) -> Option<[f32; 2]> {
        let (target, cursor) = super::window::native_drop_target(self, id)?;
        if target != id {
            return None;
        }
        self.windows.get(&id)?.point(cursor)
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    pub(super) fn file_pointer(&mut self, id: HostWindowId) -> Option<[f32; 2]> {
        let window = self.windows.get(&id)?;
        #[cfg(target_os = "linux")]
        {
            use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
            use x11rb::protocol::xproto::ConnectionExt;

            let xid = match window.window.window_handle().ok()?.as_raw() {
                RawWindowHandle::Xlib(handle) => u32::try_from(handle.window).ok(),
                RawWindowHandle::Xcb(handle) => Some(handle.window.get()),
                _ => None,
            };
            if let Some(xid) = xid {
                if self.file_pointer_connection.is_none() {
                    self.file_pointer_connection = Some(x11rb::connect(None).ok()?.0);
                }
                let connection = self.file_pointer_connection.as_ref()?;
                let position = connection.query_pointer(xid).ok()?.reply().ok()?;
                if !position.same_screen {
                    return None;
                }
                let cursor = winit::dpi::PhysicalPosition::new(
                    f64::from(position.win_x),
                    f64::from(position.win_y),
                );
                return window.point(cursor);
            }
        }
        window
            .cursor
            .filter(|_| window.cursor_entered)
            .and_then(|cursor| window.point(cursor))
    }
}

#[cfg(test)]
#[path = "../../tests/support/native_files.rs"]
mod tests;
