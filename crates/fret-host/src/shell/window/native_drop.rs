use std::io::ErrorKind;
use std::path::PathBuf;

use super::super::HostSession;
#[cfg(target_os = "linux")]
use super::super::files;
use crate::{HostWindowId, records};
use fret_core::InputEvent;
use winit::data_transfer::{DataTransferId, TypeHint};
use winit::dpi::PhysicalPosition;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, AsyncRequestSerial, DndAction};
#[cfg(any(target_os = "macos", target_os = "windows"))]
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::Window;

/// Whether the backend can test desktop z-order for a point delivered to this window.
pub(in crate::session) fn supports_desktop_hit(window: &dyn Window) -> bool {
    #[cfg(target_os = "linux")]
    {
        files::xid(window).is_some()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = window;
        cfg!(any(target_os = "macos", target_os = "windows"))
    }
}

records! {
    // AppKit can keep delivering the drag to its press window. Ask it which view a new press would hit.
    #[cfg(target_os = "macos")]
    pub(in crate::session) fn native_drop_target(host: &HostSession, _source: HostWindowId) -> Option<(HostWindowId, PhysicalPosition<f64>)> {
        use objc2_app_kit::{NSApplication, NSEvent, NSWindow};
        use objc2_foundation::MainThreadMarker;
        let main = MainThreadMarker::new()?;
        let cursor = NSEvent::mouseLocation();
        let number = NSWindow::windowNumberAtPoint_belowWindowWithWindowNumber(cursor, 0, main);
        let native = NSApplication::sharedApplication(main).windowWithWindowNumber(number)?;
        let mut views = vec![native.contentView()?];
        let (view, id, window) = loop {
            let view = views.pop()?;
            let address = std::ptr::from_ref(&*view).cast_mut().cast();
            if let Some((&id, window)) = host.windows.iter().find(|(_, w)| !w.retiring && matches!(
                w.window.window_handle().map(|handle| handle.as_raw()),
                Ok(RawWindowHandle::AppKit(handle)) if handle.ns_view.as_ptr() == address,
            )) {
                break (view, id, window);
            }
            views.extend(view.subviews().iter());
        };
        let point = view.convertPoint_fromView(native.convertPointFromScreen(cursor), None);
        let scale = window.window.scale_factor();
        let y = if view.isFlipped() { point.y } else { view.bounds().size.height - point.y };
        Some((id, PhysicalPosition::new(point.x * scale, y * scale)))
    }
    #[cfg(target_os = "windows")]
    pub(in crate::session) fn native_drop_target(host: &HostSession, _source: HostWindowId) -> Option<(HostWindowId, PhysicalPosition<f64>)> {
        use winsafe::{GetCursorPos, HWND};
        let cursor = GetCursorPos().ok()?;
        let native = HWND::WindowFromPoint(cursor)?;
        let (&id, _) = host.windows.iter().find(|(_, w)| !w.retiring && matches!(
            w.window.window_handle().map(|handle| handle.as_raw()),
            Ok(RawWindowHandle::Win32(handle)) if handle.hwnd.get() == native.ptr() as isize,
        ))?;
        let point = native.ScreenToClient(cursor).ok()?;
        Some((id, PhysicalPosition::new(f64::from(point.x), f64::from(point.y))))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    pub(in crate::session) fn native_drop_target(host: &HostSession, source: HostWindowId) -> Option<(HostWindowId, PhysicalPosition<f64>)> {
        #[cfg(target_os = "linux")]
        {
            use x11rb::connection::Connection;
            let source = host.windows.get(&source)?;
            files::xid(source.window.as_ref())?;
            let x11 = host.x11.get();
            let (connection, screen) = x11.as_deref()?;
            let mut native = connection.setup().roots.get(*screen)?.root;
            for _ in 0..32 {
                let pointer = host.x11.query_pointer(native)?;
                if let Some((&id, window)) = host.windows.iter().find(|(_, window)|
                    !window.retiring && files::xid(window.window.as_ref()) == Some(native)) {
                    let point = PhysicalPosition::new(pointer.win_x.into(), pointer.win_y.into());
                    window.point(point)?;
                    return pointer.same_screen.then_some((id, point));
                }
                if pointer.child == 0 || !pointer.same_screen { return None; }
                native = pointer.child;
            }
            None
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (host, source);
            None
        }
    }
}

#[derive(Debug)]
struct FileOffer {
    id: DataTransferId,
    serial: AsyncRequestSerial,
    position: Option<PhysicalPosition<f64>>,
    paths: Option<Vec<PathBuf>>,
    dropped: bool,
}

#[derive(Debug, Default)]
pub(in crate::session) struct FileDrag {
    offer: Option<FileOffer>,
    hover_changed: bool,
    published_at: Option<[f32; 2]>,
}

impl FileDrag {
    fn begin(
        &mut self,
        id: DataTransferId,
        serial: AsyncRequestSerial,
        position: Option<PhysicalPosition<f64>>,
    ) {
        self.offer = Some(FileOffer {
            id,
            serial,
            position,
            paths: None,
            dropped: false,
        });
        self.hover_changed = true;
    }

    fn position(&mut self, id: DataTransferId, position: PhysicalPosition<f64>) {
        if let Some(offer) = &mut self.offer
            && offer.id == id
            && !offer.dropped
        {
            offer.position = Some(position);
        }
    }

    fn drop_offer(&mut self, id: DataTransferId) {
        if let Some(offer) = &mut self.offer
            && offer.id == id
        {
            offer.dropped = true;
        }
    }

    fn leave_offer(&mut self, id: DataTransferId) {
        if self
            .offer
            .as_ref()
            .is_some_and(|offer| offer.id == id && !offer.dropped)
        {
            self.leave();
        }
    }

    pub(in crate::session) fn leave(&mut self) {
        self.offer = None;
    }

    fn received(
        &mut self,
        id: DataTransferId,
        serial: AsyncRequestSerial,
        paths: impl FnOnce() -> std::io::Result<Vec<PathBuf>>,
    ) {
        let Some(offer) = self
            .offer
            .as_mut()
            .filter(|offer| offer.id == id && offer.serial == serial && offer.paths.is_none())
        else {
            return;
        };
        match paths() {
            Ok(paths) if !paths.is_empty() => offer.paths = Some(paths),
            Err(error) if error.kind() == ErrorKind::WouldBlock => {}
            _ => self.leave(),
        }
    }

    pub(in crate::session) fn is_hovering(&self) -> bool {
        self.offer
            .as_ref()
            .is_some_and(|offer| !offer.dropped && offer.paths.is_some())
    }

    pub(in crate::session) fn cursor(&self) -> Option<PhysicalPosition<f64>> {
        self.offer.as_ref()?.position
    }

    pub(in crate::session) fn pending(&self) -> bool {
        self.published_at.is_some()
            || self
                .offer
                .as_ref()
                .is_some_and(|offer| offer.paths.is_some())
    }

    pub(in crate::session) fn invalidate_hover(&mut self) {
        self.hover_changed = true;
    }

    pub(in crate::session) fn drain(&mut self, point: Option<[f32; 2]>) -> Option<InputEvent> {
        if let Some(offer) = self
            .offer
            .take_if(|offer| offer.dropped && offer.paths.is_some())
        {
            let was_hovering = self.published_at.take().is_some();
            return point
                .zip(offer.paths)
                .map(|(point, paths)| InputEvent::ExternalFileDrop { paths, point })
                .or_else(|| was_hovering.then_some(InputEvent::ExternalFileLeave));
        }
        let Some(point) = point.filter(|_| self.is_hovering()) else {
            return self
                .published_at
                .take()
                .map(|_| InputEvent::ExternalFileLeave);
        };
        let changed = self.published_at.replace(point) != Some(point);
        if std::mem::take(&mut self.hover_changed) || changed {
            let paths = self.offer.as_ref()?.paths.as_ref()?.clone();
            return Some(InputEvent::ExternalFileHover { paths, point });
        }
        None
    }
}

pub(super) fn winit_file_drag(
    events: &dyn ActiveEventLoop,
    drag: &mut FileDrag,
    event: WindowEvent,
    enabled: bool,
) {
    match event {
        WindowEvent::DragEntered { id, position } => {
            drag.leave();
            let accepts = enabled
                && events
                    .data_transfer(id)
                    .is_ok_and(|offer| offer.has_type(&TypeHint::UriList));
            if !accepts {
                let _ = events.set_valid_dnd_actions(id, &[]);
            } else if events.set_valid_dnd_actions(id, &[DndAction::Copy]).is_ok()
                && let Ok(serial) = events.fetch_data_transfer(id, &TypeHint::UriList)
            {
                drag.begin(id, serial, position);
            }
        }
        WindowEvent::DragPosition { id, position, .. } => drag.position(id, position),
        WindowEvent::DragDropped { id, .. } => drag.drop_offer(id),
        WindowEvent::DragLeft { id } => drag.leave_offer(id),
        WindowEvent::DataTransferReceived { id, serial, value } => {
            drag.received(id, serial, || {
                Ok(value
                    .try_as_uris()?
                    .iter()
                    .filter_map(|uri| url::Url::parse(uri).ok()?.to_file_path().ok())
                    .collect())
            });
        }
        _ => {}
    }
}

#[cfg(test)]
#[path = "../../../tests/support/native_files.rs"]
mod tests;
