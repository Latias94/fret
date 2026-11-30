use std::path::PathBuf;

use fret_core::InputEvent;

use super::HostSession;
use crate::dock::HostWindowId;

#[derive(Debug, Default)]
pub(super) struct FileDrag {
    hovered: Vec<PathBuf>,
    hover_changed: bool,
    published_at: Option<[f32; 2]>,
    cursor_left_at: Option<[f32; 2]>,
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
        self.cursor_left_at = None;
    }

    #[cfg(any(test, target_os = "linux"))]
    pub(super) fn cursor_left(&mut self, point: Option<[f32; 2]>) {
        // Wayland can clear the mouse position before delivering the file drop.
        self.cursor_left_at = point.or_else(|| self.published_at.filter(|_| self.is_hovering()));
    }

    #[cfg(any(test, target_os = "linux"))]
    pub(super) fn cursor_entered(&mut self) {
        self.cursor_left_at = None;
    }

    pub(super) fn needs_drop_point(&self) -> bool {
        self.dropped.is_empty()
    }

    pub(super) fn drop_file(&mut self, path: PathBuf, point: Option<[f32; 2]>) {
        if self.needs_drop_point() {
            self.drop_point = point.or(self.cursor_left_at);
            self.leave();
        }
        self.dropped.push(path);
    }

    pub(super) fn is_hovering(&self) -> bool {
        !self.hovered.is_empty()
    }

    pub(super) fn pending(&self) -> bool {
        self.is_hovering()
            || self.published_at.is_some()
            || self.cursor_left_at.is_some()
            || !self.dropped.is_empty()
    }

    // Winit delivers one event per file. Publish the complete list once per native batch.
    pub(super) fn drain(&mut self, point: Option<[f32; 2]>) -> Option<InputEvent> {
        if !self.dropped.is_empty() {
            self.published_at = None;
            let paths = std::mem::take(&mut self.dropped);
            return Some(match self.drop_point.take() {
                Some([x, y]) => InputEvent::ExternalFileDrop {
                    paths,
                    point: [x, y],
                },
                None => InputEvent::ExternalFileLeave,
            });
        }
        let hovering = self.is_hovering();
        if !hovering {
            self.cursor_left_at = None;
        }
        let Some([x, y]) = point.filter(|_| hovering) else {
            return self
                .published_at
                .take()
                .map(|_| InputEvent::ExternalFileLeave);
        };
        let changed = self.published_at.replace([x, y]) != Some([x, y]);
        (std::mem::take(&mut self.hover_changed) || changed).then(|| {
            InputEvent::ExternalFileHover {
                paths: self.hovered.clone(),
                point: [x, y],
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

            let xid = match window.window.window_handle().ok()?.as_raw() {
                RawWindowHandle::Xlib(handle) => u32::try_from(handle.window).ok(),
                RawWindowHandle::Xcb(handle) => Some(handle.window.get()),
                _ => None,
            };
            if let Some(xid) = xid {
                let cursor = x11_pointer(&mut self.file_pointer_connection, xid)?;
                return window.point(cursor);
            }
        }
        window
            .cursor
            .filter(|_| window.cursor_entered)
            .and_then(|cursor| window.point(cursor))
    }
}

#[cfg(target_os = "linux")]
fn x11_pointer(
    connection: &mut Option<x11rb::rust_connection::RustConnection>,
    xid: u32,
) -> Option<winit::dpi::PhysicalPosition<f64>> {
    use x11rb::errors::ReplyError;
    use x11rb::protocol::xproto::ConnectionExt;

    if connection.is_none() {
        *connection = Some(x11rb::connect(None).ok()?.0);
    }
    let position = connection
        .as_ref()?
        .query_pointer(xid)
        .map_err(ReplyError::from)
        .and_then(|cookie| cookie.reply());
    match position {
        Ok(position) if position.same_screen => Some(winit::dpi::PhysicalPosition::new(
            f64::from(position.win_x),
            f64::from(position.win_y),
        )),
        Err(ReplyError::ConnectionError(_)) => {
            *connection = None;
            None
        }
        _ => None,
    }
}

#[cfg(test)]
#[path = "../../tests/support/native_files.rs"]
mod tests;
