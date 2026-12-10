//! Channel C wire format. It carries owned action values in borrowed frame tapes.

use std::{fmt::Write, mem};

use fret_core::{ChangeReason, ChangeSource, EditMode, EditPhase, UiValue, layout::Length};
use fret_data::DataStore;

use crate::{
    abi::*,
    arena::{Allocator, Buffer},
};

pub const FRET_PATCH_NULL: u16 = 1;
pub const FRET_PATCH_BOOL: u16 = 2;
pub const FRET_PATCH_I64: u16 = 3;
pub const FRET_PATCH_U64: u16 = 4;
pub const FRET_PATCH_F64: u16 = 5;
pub const FRET_PATCH_SYMBOL: u16 = 6;
pub const FRET_PATCH_FORMAT_SCALAR: u16 = 7;
pub const FRET_PATCH_UTF8: u16 = 8;

pub const FRET_ACTION_TRIGGER: u32 = 1;
pub const FRET_ACTION_EDIT: u32 = 2;
pub const FRET_ACTION_SETTLEMENT: u32 = 3;
pub const FRET_ACTION_PATCH_RESULT: u32 = 4;
pub const FRET_ACTION_OTHER: u32 = 5;

pub const FRET_PHASE_BEGIN: u32 = 1;
pub const FRET_PHASE_LIVE: u32 = 2;
pub const FRET_PHASE_COMMIT: u32 = 3;
pub const FRET_PHASE_CANCEL: u32 = 4;
pub const FRET_EDIT_ABSOLUTE: u32 = 1;
pub const FRET_EDIT_RELATIVE: u32 = 2;
pub const FRET_EDIT_RATIO: u32 = 3;

pub const FRET_VALUE_ABSENT: u32 = 0;
pub const FRET_VALUE_NULL: u32 = 1;
pub const FRET_VALUE_BOOL: u32 = 2;
pub const FRET_VALUE_I64: u32 = 3;
pub const FRET_VALUE_U64: u32 = 4;
pub const FRET_VALUE_F64: u32 = 5;
pub const FRET_VALUE_UTF8: u32 = 6;
pub const FRET_VALUE_LIST: u32 = 7;
pub const FRET_VALUE_OBJECT: u32 = 8;
pub const FRET_VALUE_VEC2: u32 = 9;
pub const FRET_VALUE_VEC3: u32 = 10;
pub const FRET_VALUE_VEC4: u32 = 11;
pub const FRET_VALUE_COLOR: u32 = 12;
pub const FRET_VALUE_TEXTURE: u32 = 13;
pub const FRET_VALUE_LENGTH: u32 = 14;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FretTapeRange {
    pub offset: u32,
    pub len: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FretValuePod {
    pub kind: u32,
    pub bytes: FretTapeRange,
    pub reserved: u32,
    pub bits: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FretActionPod {
    pub kind: u32,
    pub phase: u32,
    pub mode: u32,
    pub reason: u32,
    pub cancel_reason: u32,
    pub status: FretStatus,
    pub seat: u32,
    pub channel: u32,
    pub tx: u64,
    pub source_identity: u64,
    pub revision: u64,
    pub name: FretTapeRange,
    pub payload: FretValuePod,
    pub edit: FretValuePod,
    pub source_kind: u32,
    pub flags: u32,
    /// When flags & 1 is set, these are the bit patterns of two logical f32 coordinates.
    pub point_bits: [u32; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct FretActionFrame {
    pub actions: *const FretActionPod,
    pub count: usize,
    pub action_str_tape: FretBytes,
}

pub(crate) struct ActionTape {
    pub(crate) actions: Buffer<FretActionPod>,
    strings: Buffer<u8>,
    taken: bool,
}

impl ActionTape {
    pub(crate) fn new(allocator: Allocator, actions: usize, bytes: usize) -> FretResult<Self> {
        let mut tape = Self {
            actions: Buffer::new(allocator),
            strings: Buffer::new(allocator),
            taken: false,
        };
        tape.actions.reserve(actions)?;
        tape.strings.reserve(bytes)?;
        Ok(tape)
    }

    pub(crate) fn prepare_append(&mut self, count: usize) -> FretResult<()> {
        if mem::take(&mut self.taken) {
            self.actions.clear();
            self.strings.clear();
        }
        self.actions.reserve(count)
    }

    pub(crate) fn reserve_strings(&mut self, bytes: usize) -> FretResult<()> {
        self.strings
            .len()
            .checked_add(bytes)
            .filter(|end| u32::try_from(*end).is_ok())
            .ok_or(FRET_ERR_CAPACITY)?;
        self.strings.reserve(bytes)
    }

    pub(crate) fn take(&mut self) -> FretActionFrame {
        if mem::replace(&mut self.taken, true) {
            return FretActionFrame::default();
        }
        FretActionFrame {
            actions: if self.actions.is_empty() {
                std::ptr::null()
            } else {
                self.actions.as_ptr()
            },
            count: self.actions.len(),
            action_str_tape: FretBytes::of(&self.strings),
        }
    }

    pub(crate) fn write(&mut self, bytes: &[u8]) -> FretResult<FretTapeRange> {
        let start = self.strings.len();
        let end = start.checked_add(bytes.len()).ok_or(FRET_ERR_CAPACITY)?;
        let span = range(start, end)?;
        self.strings.extend_from_slice(bytes)?;
        Ok(span)
    }

    pub(crate) fn value(&mut self, value: &UiValue) -> FretResult<FretValuePod> {
        let (kind, bits) = value_header(value)?;
        let start = self.strings.len();
        if uses_tape(kind) {
            if let UiValue::Str(text) = value {
                self.strings.extend_from_slice(text.as_bytes())?;
            } else if let Err(error) = encode_value(&mut self.strings, value, 0) {
                self.strings.truncate(start);
                return Err(error);
            }
        }
        Ok(FretValuePod {
            kind,
            bits,
            bytes: range(start, self.strings.len())?,
            ..Default::default()
        })
    }

    pub(crate) fn edit(
        &mut self,
        pod: &mut FretActionPod,
        phase: EditPhase,
        reason: ChangeReason,
        mode: &EditMode,
    ) -> FretResult<()> {
        pod.phase = match phase {
            EditPhase::Begin => FRET_PHASE_BEGIN,
            EditPhase::Live => FRET_PHASE_LIVE,
            EditPhase::Commit => FRET_PHASE_COMMIT,
            EditPhase::Cancel => FRET_PHASE_CANCEL,
        };
        pod.reason = reason_code(reason);
        (pod.mode, pod.edit) = match mode {
            EditMode::Absolute(value) => (FRET_EDIT_ABSOLUTE, self.value(value)?),
            &EditMode::RelativeDelta(delta) => (FRET_EDIT_RELATIVE, scalar(delta)),
            &EditMode::ScaleRatio(ratio) => (FRET_EDIT_RATIO, scalar(ratio)),
        };
        Ok(())
    }
}

fn uses_tape(kind: u32) -> bool {
    matches!(
        kind,
        FRET_VALUE_UTF8
            | FRET_VALUE_LIST
            | FRET_VALUE_OBJECT
            | FRET_VALUE_VEC2
            | FRET_VALUE_VEC3
            | FRET_VALUE_VEC4
            | FRET_VALUE_COLOR
            | FRET_VALUE_LENGTH
    )
}

pub(crate) fn scalar(n: f64) -> FretValuePod {
    FretValuePod {
        kind: FRET_VALUE_F64,
        bits: n.to_bits(),
        ..Default::default()
    }
}

pub(crate) fn reason_code(reason: ChangeReason) -> u32 {
    match reason {
        ChangeReason::Escape => 1,
        ChangeReason::OutsidePress => 2,
        ChangeReason::TriggerToggle => 3,
        ChangeReason::Drag => 4,
        ChangeReason::Typing => 5,
        ChangeReason::ImeCommit => 6,
        ChangeReason::StepKey => 7,
        ChangeReason::Wheel => 8,
        ChangeReason::Blur => 9,
        ChangeReason::CaptureLost => 10,
        ChangeReason::External => 11,
        _ => 0,
    }
}

pub(crate) fn source_code(source: ChangeSource) -> u32 {
    match source {
        ChangeSource::Programmatic => 0,
        ChangeSource::Mouse => 1,
        ChangeSource::Touch => 2,
        ChangeSource::Pen => 3,
        ChangeSource::Ray3D => 4,
        ChangeSource::Gamepad => 5,
        ChangeSource::Keyboard => 6,
        ChangeSource::Agent => 7,
    }
}

fn range(start: usize, end: usize) -> FretResult<FretTapeRange> {
    let end = u32::try_from(end).map_err(|_| FRET_ERR_CAPACITY)?;
    let start = u32::try_from(start).map_err(|_| FRET_ERR_CAPACITY)?;
    Ok(if start == end {
        FretTapeRange::default()
    } else {
        FretTapeRange {
            offset: start,
            len: end - start,
        }
    })
}

fn value_header(value: &UiValue) -> FretResult<(u32, u64)> {
    Ok(match *value {
        UiValue::Null => (FRET_VALUE_NULL, 0),
        UiValue::Bool(value) => (FRET_VALUE_BOOL, value.into()),
        UiValue::I64(value) => (FRET_VALUE_I64, value as u64),
        UiValue::U64(value) => (FRET_VALUE_U64, value),
        UiValue::F64(value) => (FRET_VALUE_F64, value.to_bits()),
        UiValue::Str(_) => (FRET_VALUE_UTF8, 0),
        UiValue::List(_) => (FRET_VALUE_LIST, 0),
        UiValue::Object(_) => (FRET_VALUE_OBJECT, 0),
        UiValue::Vec2(_) => (FRET_VALUE_VEC2, 0),
        UiValue::Vec3(_) => (FRET_VALUE_VEC3, 0),
        UiValue::Vec4(_) => (FRET_VALUE_VEC4, 0),
        UiValue::Color(_) => (FRET_VALUE_COLOR, 0),
        UiValue::Texture(id) => (FRET_VALUE_TEXTURE, id.0.into()),
        UiValue::Length(Length::Calc(_)) => return Err(FRET_ERR_UNSUPPORTED),
        UiValue::Length(_) => (FRET_VALUE_LENGTH, 0),
    })
}

fn word(tape: &mut Buffer<u8>, word: usize) -> FretResult<()> {
    tape.extend_from_slice(
        &u32::try_from(word)
            .map_err(|_| FRET_ERR_CAPACITY)?
            .to_le_bytes(),
    )
}

fn floats(tape: &mut Buffer<u8>, values: &[f32]) -> FretResult<()> {
    for value in values {
        tape.extend_from_slice(&value.to_le_bytes())?;
    }
    Ok(())
}

fn encode_value(tape: &mut Buffer<u8>, value: &UiValue, depth: u8) -> FretResult<()> {
    if depth == 64 {
        return Err(FRET_ERR_CAPACITY);
    }
    let (kind, bits) = value_header(value)?;
    tape.push(kind as u8)?;
    match value {
        UiValue::Str(text) => {
            word(tape, text.len())?;
            tape.extend_from_slice(text.as_bytes())
        }
        UiValue::List(items) => {
            word(tape, items.len())?;
            for item in items.iter() {
                encode_value(tape, item, depth + 1)?;
            }
            Ok(())
        }
        UiValue::Object(fields) => {
            word(tape, fields.len())?;
            for (key, item) in fields.iter() {
                word(tape, key.len())?;
                tape.extend_from_slice(key.as_bytes())?;
                encode_value(tape, item, depth + 1)?;
            }
            Ok(())
        }
        UiValue::Vec2(value) => floats(tape, value),
        UiValue::Vec3(value) => floats(tape, value),
        UiValue::Vec4(value) => floats(tape, value),
        UiValue::Color(value) => floats(tape, &value.to_array()),
        UiValue::Length(length) => {
            let (tag, edge, amount) = match *length {
                Length::Auto => (0, 0, 0.0),
                Length::Px(n) => (1, 0, n),
                Length::Percent(n) => (2, 0, n),
                Length::Vw(n) => (3, 0, n),
                Length::Vh(n) => (4, 0, n),
                Length::Vmin(n) => (5, 0, n),
                Length::Vmax(n) => (6, 0, n),
                Length::Rem(n) => (7, 0, n),
                Length::SafeInset(edge, n) => (8, edge as u8, n),
                Length::MinContent => (9, 0, 0.0),
                Length::MaxContent => (10, 0, 0.0),
                Length::Calc(_) => return Err(FRET_ERR_UNSUPPORTED),
            };
            tape.extend_from_slice(&[tag, edge])?;
            floats(tape, &[amount])
        }
        UiValue::Null => Ok(()),
        UiValue::Bool(_) => tape.push(bits as u8),
        UiValue::Texture(_) => tape.extend_from_slice(&(bits as u32).to_le_bytes()),
        _ => tape.extend_from_slice(&bits.to_le_bytes()),
    }
}

#[derive(Clone, Copy)]
struct Symbol {
    bytes: FretTapeRange,
    hash: u64,
}

pub(crate) struct Symbols {
    entries: Buffer<Symbol>,
    bytes: Buffer<u8>,
}

fn hash(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &byte| {
        (h ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

impl Symbols {
    pub(crate) fn new(allocator: Allocator) -> Self {
        Self {
            entries: Buffer::new(allocator),
            bytes: Buffer::new(allocator),
        }
    }

    pub(crate) fn insert(&mut self, text: &str) -> FretResult<FretSymbolId> {
        let digest = hash(text.as_bytes());
        if let Some(index) = self
            .entries
            .iter()
            .position(|entry| entry.hash == digest && self.bytes_of(*entry) == text.as_bytes())
        {
            return Ok(FretSymbolId {
                id: index as u32 + 1,
            });
        }
        let id = u32::try_from(self.entries.len() + 1).map_err(|_| FRET_ERR_CAPACITY)?;
        let start = self.bytes.len();
        let end = start.checked_add(text.len()).ok_or(FRET_ERR_CAPACITY)?;
        let bytes = range(start, end)?;
        self.entries.reserve(1)?;
        self.bytes.extend_from_slice(text.as_bytes())?;
        self.entries.push(Symbol {
            bytes,
            hash: digest,
        })?;
        Ok(FretSymbolId { id })
    }

    pub(crate) fn get(&self, id: u32) -> FretResult<&str> {
        let index = id.checked_sub(1).ok_or(FRET_ERR_INVALID_ARGUMENT)?;
        let entry = self
            .entries
            .get(index as usize)
            .ok_or(FRET_ERR_INVALID_ARGUMENT)?;
        // SAFETY: Only interned UTF-8 strings are written, and entries preserve byte ranges.
        Ok(unsafe { std::str::from_utf8_unchecked(self.bytes_of(*entry)) })
    }

    fn bytes_of(&self, entry: Symbol) -> &[u8] {
        let start = entry.bytes.offset as usize;
        &self.bytes[start..start + entry.bytes.len as usize]
    }
}

pub(crate) fn apply_patch(
    tape: &[u8],
    symbols: &Symbols,
    store: &mut DataStore,
    extern_paths: &[fret_data::PathId],
    output: &mut ActionTape,
) -> FretResult<()> {
    let mut count = 0;
    let mut remaining = tape;
    while let Some(record) = Record::next(&mut remaining)? {
        let _ = symbols.get(record.path)?;
        record.value(symbols, &mut Formatted::default())?;
        count += 1;
    }
    output.prepare_append(count)?;
    let mut remaining = tape;
    let mut scratch = Formatted::default();
    for index in 0..count {
        let record = Record::next(&mut remaining)?.ok_or(FRET_ERR_INVALID_ARGUMENT)?;
        let name = symbols.get(record.path)?;
        let value = record.value(symbols, &mut scratch)?;
        let mut receipt = FretActionPod {
            kind: FRET_ACTION_PATCH_RESULT,
            tx: index as u64,
            status: FRET_ERR_REJECTED,
            ..Default::default()
        };
        if let Some(path) = store.find_path(name)
            && extern_paths.binary_search(&path).is_ok()
            && let Some(current) = store.public_value(path)
        {
            let unchanged = match (&value, current) {
                (PatchValue::Str(new), UiValue::Str(old)) => {
                    new.len() == old.len()
                        && hash(new.as_bytes()) == hash(old.as_bytes())
                        && *new == &**old
                }
                (PatchValue::Scalar(new), old) => new == old,
                _ => false,
            };
            if unchanged || store.set(path, value.into_value()) {
                receipt.status = FRET_OK;
                receipt.revision = store.revision(path).unwrap_or(0);
            }
        }
        output.actions.push(receipt)?;
    }
    Ok(())
}

struct Record<'a> {
    tag: u16,
    path: u32,
    body: &'a [u8],
}

impl<'a> Record<'a> {
    fn next(remaining: &mut &'a [u8]) -> FretResult<Option<Self>> {
        if remaining.is_empty() {
            return Ok(None);
        }
        let (header, data) = remaining
            .split_first_chunk::<8>()
            .ok_or(FRET_ERR_INVALID_ARGUMENT)?;
        let [a, b, 0, 0, e, f, g, h] = *header else {
            return Err(FRET_ERR_INVALID_ARGUMENT);
        };
        let size = u32::from_le_bytes([e, f, g, h]) as usize;
        let (payload, rest) = data
            .split_at_checked(size)
            .ok_or(FRET_ERR_INVALID_ARGUMENT)?;
        let (path, body) = payload
            .split_first_chunk::<4>()
            .ok_or(FRET_ERR_INVALID_ARGUMENT)?;
        *remaining = rest;
        Ok(Some(Self {
            tag: u16::from_le_bytes([a, b]),
            path: u32::from_le_bytes(*path),
            body,
        }))
    }

    fn value<'b>(
        &'b self,
        symbols: &'b Symbols,
        scratch: &'b mut Formatted,
    ) -> FretResult<PatchValue<'b>> {
        use PatchValue::{Scalar, Str};
        let value = match (self.tag, self.body) {
            (FRET_PATCH_NULL, []) => Scalar(UiValue::Null),
            (FRET_PATCH_BOOL, &[value @ 0..=1]) => Scalar(UiValue::Bool(value != 0)),
            (FRET_PATCH_I64, &[a, b, c, d, e, f, g, h]) => {
                Scalar(UiValue::I64(i64::from_le_bytes([a, b, c, d, e, f, g, h])))
            }
            (FRET_PATCH_U64, &[a, b, c, d, e, f, g, h]) => {
                Scalar(UiValue::U64(u64::from_le_bytes([a, b, c, d, e, f, g, h])))
            }
            (FRET_PATCH_F64, &[a, b, c, d, e, f, g, h]) => {
                Scalar(UiValue::F64(finite(u64::from_le_bytes([
                    a, b, c, d, e, f, g, h,
                ]))?))
            }
            (FRET_PATCH_SYMBOL, &[a, b, c, d]) => {
                Str(symbols.get(u32::from_le_bytes([a, b, c, d]))?)
            }
            (
                FRET_PATCH_FORMAT_SCALAR,
                &[kind, precision @ 0..=12, 0, 0, a, b, c, d, e, f, g, h],
            ) => Str(scratch.format(
                kind,
                precision as usize,
                u64::from_le_bytes([a, b, c, d, e, f, g, h]),
            )?),
            (FRET_PATCH_UTF8, bytes) => {
                Str(simdutf8::basic::from_utf8(bytes).map_err(|_| FRET_ERR_INVALID_ARGUMENT)?)
            }
            _ => return Err(FRET_ERR_INVALID_ARGUMENT),
        };
        Ok(value)
    }
}

enum PatchValue<'a> {
    Scalar(UiValue),
    Str(&'a str),
}

impl PatchValue<'_> {
    fn into_value(self) -> UiValue {
        match self {
            Self::Scalar(value) => value,
            Self::Str(text) => text.into(),
        }
    }
}

fn finite(bits: u64) -> FretResult<f64> {
    let n = f64::from_bits(bits);
    n.is_finite().then_some(n).ok_or(FRET_ERR_INVALID_ARGUMENT)
}

struct Formatted {
    bytes: [u8; 384],
    len: usize,
}
impl Default for Formatted {
    fn default() -> Self {
        Self {
            bytes: [0; 384],
            len: 0,
        }
    }
}

impl Write for Formatted {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let end = self.len + s.len();
        self.bytes
            .get_mut(self.len..end)
            .ok_or(std::fmt::Error)?
            .copy_from_slice(s.as_bytes());
        self.len = end;
        Ok(())
    }
}

impl Formatted {
    fn format(&mut self, kind: u8, precision: usize, bits: u64) -> FretResult<&str> {
        self.len = 0;
        match u16::from(kind) {
            FRET_PATCH_I64 => write!(self, "{}", bits as i64),
            FRET_PATCH_U64 => write!(self, "{bits}"),
            FRET_PATCH_F64 => write!(self, "{:.*}", precision, finite(bits)?),
            _ => return Err(FRET_ERR_INVALID_ARGUMENT),
        }
        .map_err(|_| FRET_ERR_CAPACITY)?;
        simdutf8::basic::from_utf8(&self.bytes[..self.len]).map_err(|_| FRET_ERR_INVALID_ARGUMENT)
    }
}
