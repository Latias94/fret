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
        if let Some(((connection, screen), _)) = host.x11.get().as_deref().zip(host.windows.get(&source)
            .and_then(|window| files::xid(window.window.as_ref()))) {
            use x11rb::connection::Connection;
            let mut native = connection.setup().roots.get(*screen)?.root;
            for _ in 0..32 {
                let pointer = host.x11.query_pointer(native)?;
                if let Some((&id, _)) = host.windows.iter().find(|(_, window)|
                    !window.retiring && files::xid(window.window.as_ref()) == Some(native)) {
                    return pointer.same_screen.then(|| (id, PhysicalPosition::new(pointer.win_x.into(), pointer.win_y.into())));
                }
                if pointer.child == 0 || !pointer.same_screen { return None; }
                native = pointer.child;
            }
            return None;
        }
        let observed = host.cursor_window?;
        let window = host.windows.get(&observed).filter(|w| !w.retiring && w.window.is_minimized() != Some(true))?;
        let cursor = window.cursor?;
        let observed_hit = (window.cursor_entered && in_client(cursor, window.coordinates.pixels)).then_some((observed, cursor));
        if observed != source && observed_hit.is_some() {
            return observed_hit;
        }
        let Some(from) = super::surface_origin(window.window.as_ref()) else { return observed_hit };
        host.windows.iter().filter_map(|(&id, window)| {
            if id == source || window.retiring || window.active.is_none() { return None; }
            let to = super::surface_origin(window.window.as_ref())?;
            let point = PhysicalPosition::new(
                cursor.x + f64::from(from.x) - f64::from(to.x),
                cursor.y + f64::from(from.y) - f64::from(to.y),
            );
            let size = window.window.surface_size();
            (in_client(point, [size.width, size.height]) && window.window.is_minimized() != Some(true))
                .then_some((id, point, window.focused_at))
        }).max_by_key(|(id, _, focused_at)| (*focused_at, id.0)).map(|(id, point, _)| (id, point)).or(observed_hit)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    fn in_client(cursor: PhysicalPosition<f64>, [width, height]: [u32; 2]) -> bool {
        (0.0..f64::from(width)).contains(&cursor.x) && (0.0..f64::from(height)).contains(&cursor.y)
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
