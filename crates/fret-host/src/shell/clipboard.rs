//! Clipboard access shared by all native windows in a host session.

use std::{borrow::Cow, fmt};

use thiserror::Error;
use unicode_segmentation::UnicodeSegmentation;

const MIME_LABEL_MAX: usize = 127;
pub(super) const TEXT_INPUT_LIMIT: usize = 1024 * 1024;

#[derive(Debug, Error)]
#[non_exhaustive]
pub enum ClipboardError {
    #[error("{0} is unavailable on the current clipboard backend")]
    Unsupported(&'static str),
    #[error("the clipboard has no content in the requested format")]
    ContentUnavailable,
    #[error("clipboard image must contain exactly width × height × 4 RGBA bytes")]
    InvalidImage,
    #[error("clipboard MIME type must be a bare type/subtype")]
    InvalidMime,
    #[error("clipboard payload exceeds the native transfer limit")]
    PayloadTooLarge,
    #[error("native clipboard operation failed: {0}")]
    Native(String),
}

/// A selected clipboard representation. `image/*` requests a decoded RGBA8 image;
/// an exact binary MIME name requests its encoded payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardPayload {
    Text(String),
    Html(String),
    Image(ClipboardImage),
    Binary { mime: String, bytes: Vec<u8> },
}

impl ClipboardPayload {
    fn byte_len(&self) -> usize {
        match self {
            Self::Text(text) | Self::Html(text) => text.len(),
            Self::Image(image) => image.rgba().len(),
            Self::Binary { bytes, .. } => bytes.len(),
        }
    }
}

fn limit_text(mut text: String, limit: usize) -> String {
    if text.len() > limit {
        let end = text
            .grapheme_indices(true)
            .take_while(|(start, grapheme)| start + grapheme.len() <= limit)
            .last()
            .map_or(0, |(start, grapheme)| start + grapheme.len());
        text.truncate(end);
    }
    text
}

fn negotiate(
    preferred: &[&str],
    max_bytes: usize,
    mut read: impl FnMut(&str, usize) -> Result<ClipboardPayload, ClipboardError>,
) -> Result<ClipboardPayload, ClipboardError> {
    let formats = preferred
        .iter()
        .map(|format| {
            if format.eq_ignore_ascii_case("image/*") {
                Ok(Cow::Borrowed("image/*"))
            } else {
                mime_name(format)
            }
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut too_large = false;
    for format in formats {
        match read(&format, max_bytes) {
            Ok(ClipboardPayload::Text(text)) => {
                return Ok(ClipboardPayload::Text(limit_text(text, max_bytes)));
            }
            Ok(payload) if payload.byte_len() <= max_bytes => return Ok(payload),
            Ok(_) | Err(ClipboardError::PayloadTooLarge) => too_large = true,
            Err(ClipboardError::ContentUnavailable | ClipboardError::Unsupported(_)) => {}
            Err(error) => return Err(error),
        }
    }
    Err(if too_large {
        ClipboardError::PayloadTooLarge
    } else {
        ClipboardError::ContentUnavailable
    })
}

/// A tightly packed, top-left-origin image with straight-alpha RGBA8 pixels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardImage {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

impl ClipboardImage {
    /// Requires nonzero dimensions and a byte count that fits the native bitmap formats.
    pub fn new(width: u32, height: u32, rgba: Vec<u8>) -> Result<Self, ClipboardError> {
        let byte_len = width
            .checked_mul(height)
            .and_then(|pixels| pixels.checked_mul(4));
        if width == 0 || height == 0 || byte_len.map(|len| len as usize) != Some(rgba.len()) {
            return Err(ClipboardError::InvalidImage);
        }
        Ok(Self {
            width,
            height,
            rgba,
        })
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn rgba(&self) -> &[u8] {
        &self.rgba
    }

    pub fn into_rgba(self) -> Vec<u8> {
        self.rgba
    }

    fn from_native(value: arboard::ImageData<'_>) -> Result<Self, ClipboardError> {
        let width = u32::try_from(value.width).map_err(|_| ClipboardError::InvalidImage)?;
        let height = u32::try_from(value.height).map_err(|_| ClipboardError::InvalidImage)?;
        Self::new(width, height, value.bytes.into_owned())
    }

    fn as_native(&self) -> arboard::ImageData<'_> {
        arboard::ImageData {
            width: self.width as usize,
            height: self.height as usize,
            bytes: Cow::Borrowed(&self.rgba),
        }
    }
}

/// Lazily opens the operating system clipboard on first use. Keep the service alive for the
/// session so X11 selections remain available when individual windows close.
#[derive(Default)]
pub struct ClipboardService {
    standard: Option<arboard::Clipboard>,
    #[cfg(target_os = "linux")]
    mime: linux::MimeClipboard,
}

impl fmt::Debug for ClipboardService {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ClipboardService")
            .finish_non_exhaustive()
    }
}

impl ClipboardService {
    /// Tries formats in caller preference order and retrieves at most one usable representation.
    /// `text/plain` is UTF-8 truncated at an extended grapheme boundary. HTML and image/binary
    /// payloads must fit intact. Native text and image APIs may materialize the selected item
    /// before its size can be checked. All returned payloads respect `max_bytes`.
    pub fn read_preferred(
        &mut self,
        preferred: &[&str],
        max_bytes: usize,
    ) -> Result<ClipboardPayload, ClipboardError> {
        negotiate(preferred, max_bytes, |mime, limit| match mime {
            "text/plain" => self.get_text().map(ClipboardPayload::Text),
            "text/html" => self.get_html().map(ClipboardPayload::Html),
            "image/*" => self.get_image().map(ClipboardPayload::Image),
            mime => self
                .get_mime_limited(mime, limit)
                .map(|bytes| ClipboardPayload::Binary {
                    mime: mime.to_owned(),
                    bytes,
                }),
        })
    }

    pub fn get_text_limited(&mut self, max_bytes: usize) -> Result<String, ClipboardError> {
        self.get_text().map(|text| limit_text(text, max_bytes))
    }

    pub fn get_primary_text_limited(&mut self, max_bytes: usize) -> Result<String, ClipboardError> {
        self.get_primary_text()
            .map(|text| limit_text(text, max_bytes))
    }

    pub fn get_text(&mut self) -> Result<String, ClipboardError> {
        self.standard()?.get_text().map_err(standard_error)
    }

    pub fn set_text(&mut self, text: &str) -> Result<(), ClipboardError> {
        self.standard()?.set_text(text).map_err(standard_error)
    }

    pub fn get_html(&mut self) -> Result<String, ClipboardError> {
        self.standard()?.get().html().map_err(standard_error)
    }

    /// Offers HTML with an optional plain-text alternative in the same clipboard item.
    pub fn set_html(&mut self, html: &str, plain_text: Option<&str>) -> Result<(), ClipboardError> {
        self.standard()?
            .set_html(html, plain_text)
            .map_err(standard_error)
    }

    pub fn get_image(&mut self) -> Result<ClipboardImage, ClipboardError> {
        let image = self.standard()?.get_image().map_err(standard_error)?;
        ClipboardImage::from_native(image)
    }

    pub fn set_image(&mut self, image: &ClipboardImage) -> Result<(), ClipboardError> {
        self.standard()?
            .set_image(image.as_native())
            .map_err(standard_error)
    }

    /// Reads a binary format using its lowercase, parameter-free MIME type as the native name.
    pub fn get_mime(&mut self, mime: &str) -> Result<Vec<u8>, ClipboardError> {
        self.get_mime_limited(mime, usize::MAX)
    }

    pub fn get_mime_limited(
        &mut self,
        mime: &str,
        max_bytes: usize,
    ) -> Result<Vec<u8>, ClipboardError> {
        let mime = mime_name(mime)?;
        #[cfg(target_os = "linux")]
        {
            self.mime.get(&mime, max_bytes)
        }
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        {
            native_mime::get(&mime, max_bytes)
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        {
            let _ = (mime, max_bytes);
            Err(ClipboardError::Unsupported("custom MIME"))
        }
    }

    /// Replaces the standard clipboard with the bytes of one named binary format.
    pub fn set_mime(&mut self, mime: &str, bytes: &[u8]) -> Result<(), ClipboardError> {
        let mime = mime_name(mime)?;
        #[cfg(target_os = "linux")]
        {
            self.mime.set(&mime, bytes)
        }
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        {
            native_mime::set(&mime, bytes)
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        {
            let _ = (mime, bytes);
            Err(ClipboardError::Unsupported("custom MIME"))
        }
    }

    /// Reads text from the Linux primary selection.
    pub fn get_primary_text(&mut self) -> Result<String, ClipboardError> {
        #[cfg(target_os = "linux")]
        {
            use arboard::{GetExtLinux, LinuxClipboardKind};
            self.standard()?
                .get()
                .clipboard(LinuxClipboardKind::Primary)
                .text()
                .map_err(standard_error)
        }
        #[cfg(not(target_os = "linux"))]
        Err(ClipboardError::Unsupported("primary selection"))
    }

    /// Offers text on the Linux primary selection independently of the standard clipboard.
    pub fn set_primary_text(&mut self, text: &str) -> Result<(), ClipboardError> {
        #[cfg(target_os = "linux")]
        {
            use arboard::{LinuxClipboardKind, SetExtLinux};
            self.standard()?
                .set()
                .clipboard(LinuxClipboardKind::Primary)
                .text(text)
                .map_err(standard_error)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = text;
            Err(ClipboardError::Unsupported("primary selection"))
        }
    }

    fn standard(&mut self) -> Result<&mut arboard::Clipboard, ClipboardError> {
        match &mut self.standard {
            Some(clipboard) => Ok(clipboard),
            empty => {
                #[cfg(target_os = "linux")]
                if !linux::has_display() {
                    return Err(ClipboardError::Unsupported("native clipboard"));
                }
                Ok(empty.insert(arboard::Clipboard::new().map_err(standard_error)?))
            }
        }
    }
}

fn standard_error(error: arboard::Error) -> ClipboardError {
    match error {
        arboard::Error::ContentNotAvailable => ClipboardError::ContentUnavailable,
        arboard::Error::ClipboardNotSupported => ClipboardError::Unsupported("clipboard selection"),
        error => native_error(error),
    }
}

fn native_error(error: impl fmt::Display) -> ClipboardError {
    ClipboardError::Native(error.to_string())
}

fn mime_name(value: &str) -> Result<Cow<'_, str>, ClipboardError> {
    fn label(value: &str) -> bool {
        value.len() <= MIME_LABEL_MAX
            && value
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphanumeric)
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"!#$&-^_.+".contains(&byte))
    }

    match value.split_once('/') {
        Some((kind, subtype)) if label(kind) && label(subtype) => {
            Ok(if value.bytes().any(|byte| byte.is_ascii_uppercase()) {
                Cow::Owned(value.to_ascii_lowercase())
            } else {
                Cow::Borrowed(value)
            })
        }
        _ => Err(ClipboardError::InvalidMime),
    }
}

#[cfg(target_os = "macos")]
mod native_mime {
    use objc2::{rc::autoreleasepool, runtime::ProtocolObject};
    use objc2_app_kit::{NSPasteboard, NSPasteboardItem};
    use objc2_foundation::{NSArray, NSData, NSString};

    use super::{ClipboardError, native_error};

    pub(super) fn get(mime: &str, limit: usize) -> Result<Vec<u8>, ClipboardError> {
        autoreleasepool(|_| {
            let data = NSPasteboard::generalPasteboard()
                .dataForType(&NSString::from_str(mime))
                .ok_or(ClipboardError::ContentUnavailable)?;
            if data.length() > limit {
                return Err(ClipboardError::PayloadTooLarge);
            }
            Ok(data.to_vec())
        })
    }

    pub(super) fn set(mime: &str, bytes: &[u8]) -> Result<(), ClipboardError> {
        autoreleasepool(|_| {
            let item = NSPasteboardItem::new();
            if !item.setData_forType(&NSData::with_bytes(bytes), &NSString::from_str(mime)) {
                return Err(native_error("NSPasteboardItem rejected the representation"));
            }
            let items = NSArray::from_retained_slice(&[ProtocolObject::from_retained(item)]);
            let board = NSPasteboard::generalPasteboard();
            board.clearContents();
            if board.writeObjects(&items) {
                Ok(())
            } else {
                Err(native_error("NSPasteboard rejected the item"))
            }
        })
    }
}

#[cfg(any(target_os = "windows", test))]
mod windows_mime {
    use std::num::NonZeroUsize;

    use super::ClipboardError;

    // A u64 and the MIME name, with room for native allocation padding.
    const LENGTH_RECORD_MAX: usize =
        (size_of::<u64>() + 2 * super::MIME_LABEL_MAX + 1).next_power_of_two();
    pub(super) const PAYLOAD_PADDING_MAX: usize = 4096;

    pub(super) fn registration_name(name: &str) -> std::borrow::Cow<'_, str> {
        if name.len() == 52 {
            std::borrow::Cow::Owned(format!("{name}\0"))
        } else {
            std::borrow::Cow::Borrowed(name)
        }
    }

    pub(super) fn length_record(mime: &str, len: usize) -> Vec<u8> {
        let mut record = (len as u64).to_le_bytes().to_vec();
        record.extend_from_slice(mime.as_bytes());
        record
    }

    pub(super) fn read_padding_record(
        mime: &str,
        size: Option<NonZeroUsize>,
        read: impl FnOnce(&mut [u8]) -> Result<usize, ClipboardError>,
    ) -> Result<Option<usize>, ClipboardError> {
        let Some(size) = size.filter(|size| size.get() <= LENGTH_RECORD_MAX) else {
            return Ok(None);
        };
        let mut record = [0; LENGTH_RECORD_MAX];
        let record = &mut record[..size.get()];
        if read(record)? != record.len() {
            return Ok(None);
        }
        Ok(logical_size(mime, record))
    }

    fn logical_size(mime: &str, record: &[u8]) -> Option<usize> {
        let (len, name) = record.split_first_chunk::<8>()?;
        let padding = name.strip_prefix(mime.as_bytes())?;
        if padding.iter().any(|&byte| byte != 0) {
            return None;
        }
        usize::try_from(u64::from_le_bytes(*len)).ok()
    }

    pub(super) fn read_payload(
        native_size: usize,
        logical_size: Option<usize>,
        limit: usize,
        read: impl FnOnce(&mut [u8]) -> Result<usize, ClipboardError>,
    ) -> Result<Vec<u8>, ClipboardError> {
        let logical_size = logical_size.filter(|&len| {
            native_size
                .checked_sub(len)
                .is_some_and(|padding| padding <= PAYLOAD_PADDING_MAX)
        });
        if native_size > limit && logical_size.is_none_or(|len| len > limit) {
            return Err(ClipboardError::PayloadTooLarge);
        }
        let mut bytes = vec![0; native_size];
        if read(&mut bytes)? != native_size {
            return Err(ClipboardError::ContentUnavailable);
        }
        if let Some(len) = logical_size
            && bytes[len..].iter().all(|&byte| byte == 0)
        {
            bytes.truncate(len);
        }
        if bytes.len() > limit {
            return Err(ClipboardError::PayloadTooLarge);
        }
        Ok(bytes)
    }
}

#[cfg(target_os = "windows")]
mod native_mime {
    use clipboard_win::{Clipboard, is_format_avail, raw, register_format};
    use winsafe::HWND;

    use super::{ClipboardError, native_error, windows_mime};

    const LENGTH_FORMAT: &str = "Fret Clipboard MIME Length v1";

    fn format_id(name: &str) -> Result<u32, ClipboardError> {
        register_format(&windows_mime::registration_name(name))
            .map(std::num::NonZeroU32::get)
            .ok_or_else(|| native_error("RegisterClipboardFormat failed"))
    }

    pub(super) fn get(mime: &str, limit: usize) -> Result<Vec<u8>, ClipboardError> {
        let _opened = Clipboard::new_attempts(10).map_err(native_error)?;
        let format = clipboard_win::EnumFormats::new()
            .filter_map(|id| raw::format_name_big(id).map(|name| (id, name)))
            .find_map(|(id, name)| name.eq_ignore_ascii_case(mime).then_some(id))
            .ok_or(ClipboardError::ContentUnavailable)?;
        let logical_size =
            match register_format(LENGTH_FORMAT).filter(|id| is_format_avail(id.get())) {
                Some(length) => {
                    windows_mime::read_padding_record(mime, raw::size(length.get()), |out| {
                        raw::get(length.get(), out).map_err(native_error)
                    })?
                }
                None => None,
            };
        let native_size = raw::size(format).ok_or(ClipboardError::ContentUnavailable)?;
        windows_mime::read_payload(native_size.get(), logical_size, limit, |out| {
            raw::get(format, out).map_err(native_error)
        })
    }

    pub(super) fn set(mime: &str, bytes: &[u8]) -> Result<(), ClipboardError> {
        let owner = HWND::GetActiveWindow().map_or_else(std::ptr::null_mut, |owner| owner.ptr());
        let format = format_id(mime)?;
        let length = format_id(LENGTH_FORMAT)?;
        let record = windows_mime::length_record(mime, bytes.len());
        let payload = if bytes.is_empty() { &[0] } else { bytes };
        let _opened = Clipboard::new_attempts_for(owner, 10).map_err(native_error)?;
        raw::empty().map_err(native_error)?;
        raw::set_without_clear(format, payload).map_err(native_error)?;
        raw::set_without_clear(length, &record).map_err(native_error)
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::{
        collections::{HashMap, hash_map::Entry},
        env,
        io::Read,
        sync::{Arc, Mutex},
        thread,
        time::{Duration, Instant},
    };

    use wl_clipboard_rs::{copy, paste, utils};
    use x11rb::{
        COPY_DEPTH_FROM_PARENT, CURRENT_TIME, NONE,
        connection::{Connection, RequestConnection},
        protocol::{
            Event,
            xproto::{
                Atom, AtomEnum, ChangeWindowAttributesAux, ConnectionExt, CreateWindowAux,
                EventMask, PropMode, Property, SELECTION_NOTIFY_EVENT, SelectionNotifyEvent,
                SelectionRequestEvent, Window, WindowClass,
            },
        },
        rust_connection::RustConnection,
        wrapper::ConnectionExt as _,
    };

    use super::{ClipboardError, native_error};

    pub(super) fn has_display() -> bool {
        env::var_os("WAYLAND_DISPLAY").is_some() || env::var_os("DISPLAY").is_some()
    }

    #[derive(Default)]
    pub(super) struct MimeClipboard(Option<Backend>);

    enum Backend {
        Wayland,
        X11(Box<X11Clipboard>),
    }

    impl MimeClipboard {
        fn backend(&mut self) -> Result<&mut Backend, ClipboardError> {
            match &mut self.0 {
                Some(backend) => Ok(backend),
                empty => Ok(empty.insert(Backend::open()?)),
            }
        }

        pub(super) fn get(&mut self, mime: &str, limit: usize) -> Result<Vec<u8>, ClipboardError> {
            match self.backend()? {
                Backend::X11(clipboard) => read_x11(&clipboard.reader, mime, limit),
                Backend::Wayland => {
                    let (pipe, _) = paste::get_contents(
                        paste::ClipboardType::Regular,
                        paste::Seat::Unspecified,
                        paste::MimeType::Specific(mime),
                    )
                    .map_err(|error| match error {
                        paste::Error::ClipboardEmpty | paste::Error::NoMimeType => {
                            ClipboardError::ContentUnavailable
                        }
                        paste::Error::MissingProtocol { .. } => {
                            ClipboardError::Unsupported("Wayland data control")
                        }
                        error => native_error(error),
                    })?;
                    let mut bytes = Vec::new();
                    pipe.take((limit as u64).saturating_add(1))
                        .read_to_end(&mut bytes)
                        .map_err(native_error)?;
                    if bytes.len() > limit {
                        return Err(ClipboardError::PayloadTooLarge);
                    }
                    Ok(bytes)
                }
            }
        }

        pub(super) fn set(&mut self, mime: &str, bytes: &[u8]) -> Result<(), ClipboardError> {
            match self.backend()? {
                Backend::X11(clipboard) => clipboard.write(mime, bytes),
                Backend::Wayland => copy::Options::new()
                    .copy(
                        copy::Source::Bytes(bytes.into()),
                        copy::MimeType::Specific(mime.to_owned()),
                    )
                    .map_err(|error| match error {
                        copy::Error::MissingProtocol { .. } => {
                            ClipboardError::Unsupported("Wayland data control")
                        }
                        error => native_error(error),
                    }),
            }
        }
    }

    impl Backend {
        fn open() -> Result<Self, ClipboardError> {
            if env::var_os("WAYLAND_DISPLAY").is_some() {
                match utils::is_primary_selection_supported() {
                    Ok(_) => return Ok(Self::Wayland),
                    Err(_) if env::var_os("DISPLAY").is_some() => {}
                    Err(utils::PrimarySelectionCheckError::MissingProtocol) => {
                        return Err(ClipboardError::Unsupported("Wayland data control"));
                    }
                    Err(error) => return Err(native_error(error)),
                }
            }
            if env::var_os("DISPLAY").is_some() {
                Ok(Self::X11(Box::new(X11Clipboard {
                    reader: X11Window::open()?,
                    writer: None,
                })))
            } else {
                Err(ClipboardError::Unsupported("custom MIME"))
            }
        }
    }

    struct X11Window {
        connection: RustConnection,
        window: Window,
        clipboard: Atom,
    }

    impl X11Window {
        fn open() -> Result<Self, ClipboardError> {
            let (connection, screen) = x11rb::connect(None).map_err(native_error)?;
            let root = connection
                .setup()
                .roots
                .get(screen)
                .ok_or_else(|| native_error("missing X11 screen"))?
                .root;
            let window = connection.generate_id().map_err(native_error)?;
            connection
                .create_window(
                    COPY_DEPTH_FROM_PARENT,
                    window,
                    root,
                    0,
                    0,
                    1,
                    1,
                    0,
                    WindowClass::INPUT_ONLY,
                    0,
                    &CreateWindowAux::new()
                        .event_mask(EventMask::STRUCTURE_NOTIFY | EventMask::PROPERTY_CHANGE),
                )
                .map_err(native_error)?
                .check()
                .map_err(native_error)?;
            let clipboard = atom(&connection, false, "CLIPBOARD")?;
            Ok(Self {
                connection,
                window,
                clipboard,
            })
        }
    }

    struct X11Clipboard {
        reader: X11Window,
        writer: Option<X11Writer>,
    }

    impl X11Clipboard {
        fn write(&mut self, mime: &str, bytes: &[u8]) -> Result<(), ClipboardError> {
            match &mut self.writer {
                Some(writer) => writer,
                empty => empty.insert(X11Writer::open()?),
            }
            .write(mime, bytes)
        }
    }

    struct Offer {
        target: Atom,
        bytes: Vec<u8>,
    }

    type SharedOffer = Mutex<Option<Arc<Offer>>>;

    struct X11Writer {
        owner: Arc<X11Window>,
        offer: Arc<SharedOffer>,
    }

    impl X11Writer {
        fn open() -> Result<Self, ClipboardError> {
            let owner = Arc::new(X11Window::open()?);
            let targets = atom(&owner.connection, false, "TARGETS")?;
            let incr = atom(&owner.connection, false, "INCR")?;
            let offer = Arc::new(Mutex::new(None));
            let (worker, served) = (Arc::clone(&owner), Arc::clone(&offer));
            thread::Builder::new()
                .name("fret-clipboard-x11".into())
                .spawn(move || serve_x11(&worker, &served, targets, incr))
                .map_err(native_error)?;
            Ok(Self { owner, offer })
        }

        fn write(&self, mime: &str, bytes: &[u8]) -> Result<(), ClipboardError> {
            let owner = &self.owner;
            let connection = &owner.connection;
            u32::try_from(bytes.len()).map_err(|_| ClipboardError::PayloadTooLarge)?;
            let target = atom(connection, false, mime)?;
            let next = Arc::new(Offer {
                target,
                bytes: bytes.to_vec(),
            });
            let mut offer = self.offer.lock().map_err(native_error)?;
            connection
                .set_selection_owner(owner.window, owner.clipboard, CURRENT_TIME)
                .map_err(native_error)?
                .check()
                .map_err(native_error)?;
            if selection_owner(owner)? != owner.window {
                return Err(native_error("X11 clipboard owner changed while writing"));
            }
            *offer = Some(next);
            Ok(())
        }
    }

    impl Drop for X11Writer {
        fn drop(&mut self) {
            let _ = self.owner.connection.destroy_window(self.owner.window);
            let _ = self.owner.connection.flush();
        }
    }

    fn atom(
        connection: &RustConnection,
        existing: bool,
        name: &str,
    ) -> Result<Atom, ClipboardError> {
        Ok(connection
            .intern_atom(existing, name.as_bytes())
            .map_err(native_error)?
            .reply()
            .map_err(native_error)?
            .atom)
    }

    fn selection_owner(context: &X11Window) -> Result<Window, ClipboardError> {
        Ok(context
            .connection
            .get_selection_owner(context.clipboard)
            .map_err(native_error)?
            .reply()
            .map_err(native_error)?
            .owner)
    }

    fn serve_x11(owner: &X11Window, published: &SharedOffer, targets: Atom, incr: Atom) {
        let connection = &owner.connection;
        let max_chunk = connection.maximum_request_bytes().saturating_sub(32);
        let mut transfers = Transfers::new();
        while let Ok(event) = connection.wait_for_event() {
            match event {
                Event::SelectionRequest(event)
                    if event.owner == owner.window
                        && event.selection == owner.clipboard
                        && event.requestor != owner.window =>
                {
                    let property = if event.property == NONE {
                        event.target
                    } else {
                        event.property
                    };
                    let offer = published.lock().ok().and_then(|offer| offer.clone());
                    let accepted = offer.is_some_and(|offer| {
                        let key = (event.requestor, property);
                        if transfers.contains_key(&key) {
                            return false;
                        }
                        if event.target == targets {
                            return connection
                                .change_property32(
                                    PropMode::REPLACE,
                                    event.requestor,
                                    property,
                                    AtomEnum::ATOM,
                                    &[targets, offer.target],
                                )
                                .is_ok_and(|request| request.check().is_ok());
                        }
                        if event.target != offer.target {
                            return false;
                        }
                        if offer.bytes.len() <= max_chunk {
                            return send_chunk(connection, key, offer.target, &offer.bytes);
                        }
                        start_transfer(connection, &mut transfers, key, incr, offer)
                    });
                    notify_x11(connection, event, if accepted { property } else { NONE });
                }
                Event::PropertyNotify(event) if event.state == Property::DELETE => {
                    let key = (event.window, event.atom);
                    if let Entry::Occupied(mut entry) = transfers.entry(key) {
                        let transfer = entry.get_mut();
                        let target = transfer.offer.target;
                        let chunk = transfer.next_chunk(max_chunk);
                        if !send_chunk(connection, key, target, chunk) || chunk.is_empty() {
                            entry.remove();
                            stop_watching_transfer(connection, &transfers, event.window);
                        }
                    }
                }
                Event::SelectionClear(event) if event.selection == owner.clipboard => {
                    if let Ok(mut offer) = published.lock()
                        && selection_owner(owner).is_ok_and(|current| current != owner.window)
                    {
                        *offer = None;
                    }
                }
                Event::DestroyNotify(event) if event.window == owner.window => break,
                Event::DestroyNotify(event) => {
                    transfers.retain(|&(window, _), _| window != event.window)
                }
                _ => {}
            }
        }
    }

    struct Transfer {
        offer: Arc<Offer>,
        sent: usize,
    }

    impl Transfer {
        fn next_chunk(&mut self, size: usize) -> &[u8] {
            let start = self.sent;
            self.sent = start.saturating_add(size).min(self.offer.bytes.len());
            &self.offer.bytes[start..self.sent]
        }
    }

    type Transfers = HashMap<(Window, Atom), Transfer>;

    fn start_transfer(
        connection: &RustConnection,
        transfers: &mut Transfers,
        key: (Window, Atom),
        incr: Atom,
        offer: Arc<Offer>,
    ) -> bool {
        let (window, property) = key;
        if !watch_transfer(
            connection,
            window,
            EventMask::PROPERTY_CHANGE | EventMask::STRUCTURE_NOTIFY,
        ) {
            return false;
        }
        if !connection
            .change_property32(
                PropMode::REPLACE,
                window,
                property,
                incr,
                &[offer.bytes.len() as u32],
            )
            .is_ok_and(|request| request.check().is_ok())
        {
            stop_watching_transfer(connection, transfers, window);
            return false;
        }
        transfers.insert(key, Transfer { offer, sent: 0 });
        true
    }

    fn stop_watching_transfer(connection: &RustConnection, transfers: &Transfers, window: Window) {
        if !transfers.keys().any(|&(requestor, _)| requestor == window) {
            watch_transfer(connection, window, EventMask::NO_EVENT);
        }
    }

    fn watch_transfer(connection: &RustConnection, window: Window, events: EventMask) -> bool {
        connection
            .change_window_attributes(window, &ChangeWindowAttributesAux::new().event_mask(events))
            .is_ok_and(|request| request.check().is_ok())
    }

    fn send_chunk(
        connection: &RustConnection,
        (window, property): (Window, Atom),
        target: Atom,
        bytes: &[u8],
    ) -> bool {
        connection
            .change_property8(PropMode::REPLACE, window, property, target, bytes)
            .is_ok_and(|request| request.check().is_ok())
    }

    fn notify_x11(connection: &RustConnection, request: SelectionRequestEvent, property: Atom) {
        let notify = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: request.time,
            requestor: request.requestor,
            selection: request.selection,
            target: request.target,
            property,
        };
        let _ = connection.send_event(false, request.requestor, EventMask::NO_EVENT, notify);
        let _ = connection.flush();
    }

    fn read_x11(context: &X11Window, mime: &str, limit: usize) -> Result<Vec<u8>, ClipboardError> {
        let connection = &context.connection;
        let target = atom(connection, true, mime)?;
        if target == NONE || selection_owner(context)? == NONE {
            return Err(ClipboardError::ContentUnavailable);
        }
        let incr = atom(connection, false, "INCR")?;
        let property = atom(connection, false, "FRET_CLIPBOARD_MIME")?;
        connection
            .delete_property(context.window, property)
            .map_err(native_error)?
            .check()
            .map_err(native_error)?;
        let request = connection
            .convert_selection(
                context.window,
                context.clipboard,
                target,
                property,
                CURRENT_TIME,
            )
            .map_err(native_error)?;
        let sequence = request.sequence_number();
        request.check().map_err(native_error)?;
        const REPLY_TIMEOUT: Duration = Duration::from_secs(1);
        let mut deadline = Instant::now() + REPLY_TIMEOUT;
        let mut incremental = false;
        let mut bytes = Vec::new();
        while Instant::now() < deadline {
            let Some((event, event_sequence)) = connection
                .poll_for_event_with_sequence()
                .map_err(native_error)?
            else {
                thread::sleep(Duration::from_millis(2));
                continue;
            };
            if event_sequence < sequence {
                continue;
            }
            match event {
                Event::SelectionNotify(event)
                    if !incremental
                        && event.requestor == context.window
                        && event.selection == context.clipboard
                        && event.target == target =>
                {
                    if event.property != property {
                        return Err(ClipboardError::ContentUnavailable);
                    }
                }
                Event::PropertyNotify(event)
                    if incremental
                        && event.window == context.window
                        && event.atom == property
                        && event.state == Property::NEW_VALUE => {}
                _ => continue,
            }
            let data = connection
                .get_property(
                    true,
                    context.window,
                    property,
                    AtomEnum::ANY,
                    0,
                    u32::try_from(limit.saturating_sub(bytes.len()).div_ceil(4).max(1))
                        .unwrap_or(u32::MAX / 4),
                )
                .map_err(native_error)?
                .reply()
                .map_err(native_error)?;
            if data.bytes_after != 0 {
                return Err(ClipboardError::PayloadTooLarge);
            }
            if !incremental && data.type_ == incr && data.format == 32 {
                if data
                    .value32()
                    .and_then(|mut values| values.next())
                    .is_some_and(|len| len as usize > limit)
                {
                    return Err(ClipboardError::PayloadTooLarge);
                }
                incremental = true;
            } else if data.type_ != target || data.format != 8 {
                return Err(ClipboardError::ContentUnavailable);
            } else if data.value.len() > limit.saturating_sub(bytes.len()) {
                return Err(ClipboardError::PayloadTooLarge);
            } else if !incremental {
                return Ok(data.value);
            } else if data.value.is_empty() {
                return Ok(bytes);
            } else {
                bytes.try_reserve(data.value.len()).map_err(native_error)?;
                bytes.extend(data.value);
            }
            deadline = Instant::now() + REPLY_TIMEOUT;
        }
        Err(native_error("X11 clipboard transfer timed out"))
    }

    #[cfg(test)]
    #[test]
    #[ignore = "requires an X11 session and access to its clipboard"]
    fn x11_custom_mime_and_primary_selection_round_trip() {
        use crate::ClipboardService;

        assert!(env::var_os("WAYLAND_DISPLAY").is_none());
        let mut writer = ClipboardService::default();
        let mut reader = ClipboardService::default();
        let large = X11Window::open()
            .unwrap()
            .connection
            .maximum_request_bytes()
            + 7;
        let mime = "application/vnd.fret-data";
        writer.set_primary_text("primary selection").unwrap();
        for payload in [Vec::new(), vec![3, 0, 7, 0], vec![0x8f; large]] {
            writer.set_mime(mime, &payload).unwrap();
            assert_eq!(reader.get_mime(mime).unwrap(), payload);
            assert_eq!(reader.get_primary_text().unwrap(), "primary selection");
        }
        writer.set_text("ordinary clipboard").unwrap();
        assert_eq!(reader.get_text().unwrap(), "ordinary clipboard");
        assert!(matches!(
            reader.get_mime(mime),
            Err(ClipboardError::ContentUnavailable)
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_are_read_lazily_in_preference_order_with_size_caps() {
        let mut reads = Vec::new();
        let payload = negotiate(
            &["image/*", "TEXT/HTML", "text/plain", "image/png"],
            9,
            |mime, limit| {
                reads.push(mime.to_owned());
                assert_eq!(limit, 9);
                match mime {
                    "image/*" => Ok(ClipboardPayload::Image(
                        ClipboardImage::new(3, 1, vec![0; 12]).unwrap(),
                    )),
                    "text/html" => Err(ClipboardError::ContentUnavailable),
                    "text/plain" => Ok(ClipboardPayload::Text("ab👩‍💻c".into())),
                    _ => panic!("unused representation"),
                }
            },
        )
        .unwrap();
        assert_eq!(reads, ["image/*", "text/html", "text/plain"]);
        assert_eq!(payload, ClipboardPayload::Text("ab".into()));
        assert!(matches!(
            negotiate(&["text/html"], 1, |_, _| Ok(ClipboardPayload::Html(
                "<p>".into()
            ))),
            Err(ClipboardError::PayloadTooLarge)
        ));
    }

    #[test]
    fn text_limits_respect_complete_extended_graphemes() {
        for (input, limit, expected) in [
            ("a\u{301}z", 2, ""),
            ("x🇯🇵y", 8, "x"),
            ("x🇯🇵y", 9, "x🇯🇵"),
            ("a\r\nb", 2, "a"),
            ("abc", 0, ""),
        ] {
            assert_eq!(limit_text(input.into(), limit), expected);
        }
        assert!(matches!(
            negotiate(&["invalid"], 20, |_, _| panic!(
                "invalid preference reached native backend"
            )),
            Err(ClipboardError::InvalidMime)
        ));
    }

    #[test]
    fn rgba_adapter_preserves_pixel_order_and_alpha() {
        let pixels = vec![250, 0, 0, 7, 0, 250, 0, 19];
        let image = ClipboardImage::new(2, 1, pixels.clone()).unwrap();
        let native = image.as_native();
        assert_eq!((native.width, native.height), (2, 1));
        assert_eq!(native.bytes, Cow::Borrowed(pixels.as_slice()));
        assert_eq!(ClipboardImage::from_native(native).unwrap(), image);
    }

    #[test]
    fn rgba_adapter_rejects_empty_overflowing_and_wrong_sized_images() {
        for (width, height, bytes) in [(0, 1, 0), (1, 1, 3), (1, 1, 5), (u32::MAX, 2, 0)] {
            assert!(matches!(
                ClipboardImage::new(width, height, vec![0; bytes]),
                Err(ClipboardError::InvalidImage)
            ));
        }
        let malformed = arboard::ImageData {
            width: 2,
            height: 2,
            bytes: Cow::Borrowed(&[0; 4]),
        };
        assert!(matches!(
            ClipboardImage::from_native(malformed),
            Err(ClipboardError::InvalidImage)
        ));
    }

    #[test]
    fn mime_adapter_normalizes_names_and_rejects_parameters_and_invalid_labels() {
        assert_eq!(
            mime_name("Application/Vnd.Fret+JSON").unwrap(),
            "application/vnd.fret+json"
        );
        assert!(matches!(
            mime_name("application/octet-stream"),
            Ok(Cow::Borrowed(_))
        ));
        for invalid in [
            "text",
            "/plain",
            "text/",
            "text/*",
            "text//plain",
            "text/plain; charset=utf-8",
            " application/json",
            "application/\0",
            "text/日本語",
        ] {
            assert!(matches!(
                mime_name(invalid),
                Err(ClipboardError::InvalidMime)
            ));
        }
        assert!(mime_name(&format!("application/{}", "a".repeat(127))).is_ok());
        assert!(matches!(
            mime_name(&format!("application/{}", "a".repeat(128))),
            Err(ClipboardError::InvalidMime)
        ));
    }

    #[test]
    fn windows_length_preserves_binary_zeroes_and_ignores_unrelated_records() {
        let name = "application/vnd.fret";
        let mut record = windows_mime::length_record(name, 2);
        record.extend([0; 3]);
        let padded = [42, 0, 0, 0];
        let read = |mime, record: &[u8]| windows_read(mime, record, &padded, usize::MAX).unwrap();
        assert_eq!(read("application/vnd.fret.other", &record), padded);
        assert_eq!(read(name, &windows_mime::length_record(name, 10)), padded);
        assert_eq!(read(name, &windows_mime::length_record(name, 0)), padded);
        assert_eq!(read(name, &record), [42, 0]);
        assert!(
            windows_read(
                name,
                &windows_mime::length_record(name, 0),
                &[0],
                usize::MAX
            )
            .unwrap()
            .is_empty()
        );
    }

    #[test]
    fn windows_registration_preserves_the_native_name_at_the_small_buffer_boundary() {
        let name = format!("application/{}", "x".repeat(40));
        let registered = windows_mime::registration_name(&name);
        assert_eq!(registered.strip_suffix('\0'), Some(name.as_str()));
        assert!(matches!(
            windows_mime::registration_name("application/octet-stream"),
            Cow::Borrowed(_)
        ));
    }

    #[test]
    fn windows_length_record_accepts_padding_after_the_maximum_mime_name() {
        let name = format!(
            "{}/{}",
            "a".repeat(MIME_LABEL_MAX),
            "b".repeat(MIME_LABEL_MAX)
        );
        assert!(mime_name(&name).is_ok());
        let mut record = windows_mime::length_record(&name, 2);
        record.resize(record.len().next_multiple_of(16), 0);
        let payload = [0x0f, 0, 0, 0];
        assert_eq!(
            windows_read(&name, &record, &payload, usize::MAX).unwrap(),
            [0x0f, 0]
        );
    }

    #[test]
    fn windows_length_record_is_bounded_before_copying_native_bytes() {
        use std::num::NonZeroUsize;

        let mime = "application/octet-stream";
        let payload = [42, 0, 0, 0];
        for size in [NonZeroUsize::new(513), NonZeroUsize::new(1 << 20), None] {
            let logical_size = windows_mime::read_padding_record(mime, size, |_| {
                panic!("invalid clipboard length metadata must not be read");
            })
            .unwrap();
            let read = windows_mime::read_payload(payload.len(), logical_size, usize::MAX, |out| {
                out.copy_from_slice(&payload);
                Ok(out.len())
            })
            .unwrap();
            assert_eq!(read, payload);
        }
        let mut record = windows_mime::length_record(mime, 2);
        record.resize(512, 0);
        assert_eq!(
            windows_read(mime, &record, &payload, usize::MAX).unwrap(),
            [42, 0]
        );
    }

    fn windows_read(
        mime: &str,
        record: &[u8],
        payload: &[u8],
        limit: usize,
    ) -> Result<Vec<u8>, ClipboardError> {
        let logical_size = windows_mime::read_padding_record(
            mime,
            std::num::NonZeroUsize::new(record.len()),
            |out| {
                out.copy_from_slice(record);
                Ok(out.len())
            },
        )?;
        windows_mime::read_payload(payload.len(), logical_size, limit, |out| {
            out.copy_from_slice(payload);
            Ok(out.len())
        })
    }

    #[test]
    fn windows_mime_checks_limits_after_validating_bounded_zero_padding() {
        let mime = "application/octet-stream";
        let empty = windows_mime::length_record(mime, 0);
        assert!(windows_read(mime, &empty, &[0; 16], 0).unwrap().is_empty());

        let record = windows_mime::length_record(mime, 2);
        let padded = [42, 0, 0, 0];
        assert_eq!(windows_read(mime, &record, &padded, 2).unwrap(), [42, 0]);
        for attempt in [
            windows_read(mime, &record, &padded, 1),
            windows_read(mime, &record, &[42, 0, 7, 0], 2),
            windows_read("application/other", &record, &padded, 2),
        ] {
            assert!(matches!(attempt, Err(ClipboardError::PayloadTooLarge)));
        }
        assert!(matches!(
            windows_mime::read_payload(windows_mime::PAYLOAD_PADDING_MAX + 1, Some(0), 0, |_| {
                panic!("unbounded padding must not be copied");
            }),
            Err(ClipboardError::PayloadTooLarge)
        ));
    }

    #[test]
    fn native_errors_distinguish_missing_content_from_unsupported_selection() {
        assert!(matches!(
            standard_error(arboard::Error::ContentNotAvailable),
            ClipboardError::ContentUnavailable
        ));
        assert!(matches!(
            standard_error(arboard::Error::ClipboardNotSupported),
            ClipboardError::Unsupported(_)
        ));
        assert!(matches!(
            standard_error(arboard::Error::ClipboardOccupied),
            ClipboardError::Native(_)
        ));
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn unsupported_primary_selection_does_not_open_the_default_clipboard() {
        let mut service = ClipboardService::default();
        assert!(matches!(
            service.get_primary_text(),
            Err(ClipboardError::Unsupported("primary selection"))
        ));
        assert!(matches!(
            service.set_primary_text("selected"),
            Err(ClipboardError::Unsupported("primary selection"))
        ));
        assert!(service.standard.is_none());
    }
}
