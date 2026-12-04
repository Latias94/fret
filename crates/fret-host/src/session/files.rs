use std::path::PathBuf;
#[cfg(target_os = "linux")]
use std::sync::{Arc, Mutex};

use fret_core::InputEvent;

use super::HostSession;
use crate::HostWindowId;

#[cfg(target_os = "linux")]
pub(super) type X11Connection = (x11rb::rust_connection::RustConnection, usize);

#[cfg(target_os = "linux")]
type X11Slot = Mutex<Option<Arc<X11Connection>>>;

#[cfg(target_os = "linux")]
#[derive(Default)]
pub(super) struct X11(Arc<X11Slot>);

#[cfg(target_os = "linux")]
impl X11 {
    pub(super) fn connect(&self) {
        if std::env::var_os("DISPLAY").is_some() {
            let shared = self.0.clone();
            std::thread::spawn(move || {
                if let Ok(connection) = x11rb::connect(None)
                    && let Ok(mut slot) = shared.lock()
                {
                    *slot = Some(Arc::new(connection));
                }
            });
        }
    }

    pub(super) fn get(&self) -> Option<Arc<X11Connection>> {
        self.0.lock().ok()?.clone()
    }

    pub(super) fn query_pointer(
        &self,
        xid: u32,
    ) -> Option<x11rb::protocol::xproto::QueryPointerReply> {
        use x11rb::errors::ReplyError;
        use x11rb::protocol::xproto::ConnectionExt;

        let connection = self.get()?;
        match connection
            .0
            .query_pointer(xid)
            .map_err(ReplyError::from)
            .and_then(|cookie| cookie.reply())
        {
            Ok(position) => Some(position),
            Err(ReplyError::ConnectionError(_)) => {
                if let Ok(mut slot) = self.0.lock()
                    && slot
                        .as_ref()
                        .is_some_and(|active| Arc::ptr_eq(active, &connection))
                {
                    *slot = None;
                }
                None
            }
            Err(ReplyError::X11Error(_)) => None,
        }
    }
}

#[cfg(target_os = "linux")]
pub(super) fn xid(window: &winit::window::Window) -> Option<u32> {
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match window.window_handle().ok()?.as_raw() {
        RawWindowHandle::Xlib(handle) => u32::try_from(handle.window).ok(),
        RawWindowHandle::Xcb(handle) => Some(handle.window.get()),
        _ => None,
    }
}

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

    pub(super) fn invalidate_hover(&mut self) {
        self.hover_changed = true;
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
        if let Some(position) = xid(&window.window).and_then(|xid| self.x11.query_pointer(xid)) {
            return position
                .same_screen
                .then(|| {
                    winit::dpi::PhysicalPosition::new(
                        f64::from(position.win_x),
                        f64::from(position.win_y),
                    )
                })
                .and_then(|cursor| window.point(cursor));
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
