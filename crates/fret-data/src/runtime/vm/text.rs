use core::fmt::{self, Write};

use fret_core::{
    UiTree,
    runtime::{FrameScratchBytes, StrRef},
    value::UiValue,
};
use fret_loader::*;

use super::value::{Payload, Read, Scope, ValueRef, is_nullable};
use super::{MAX_DAG_LEN, Operands, Register, Source, ValSlot, VmFault, VmResult};

pub(in crate::runtime) trait ResolveText {
    fn resolve_str<'a>(&'a self, rom: &'a [u8], text: StrRef) -> Option<&'a str>;
}

impl ResolveText for UiTree {
    fn resolve_str<'a>(&'a self, rom: &'a [u8], text: StrRef) -> Option<&'a str> {
        self.resolve_str(rom, text)
    }
}

pub(in crate::runtime) enum Scratch<'a> {
    Live(&'a mut UiTree),
    Detached(&'a UiTree, &'a mut FrameScratchBytes),
}

impl Scratch<'_> {
    pub(in crate::runtime) fn tree(&self) -> &UiTree {
        match self {
            Self::Live(tree) => tree,
            Self::Detached(tree, _) => tree,
        }
    }

    pub(in crate::runtime) fn live(&mut self) -> Option<&mut UiTree> {
        match self {
            Self::Live(tree) => Some(tree),
            Self::Detached(..) => None,
        }
    }

    fn push_str(&mut self, text: &str) -> Option<StrRef> {
        match self {
            Self::Live(tree) => tree.push_scratch_str(text),
            Self::Detached(_, bytes) => bytes.push_str(text),
        }
    }

    fn format(&mut self, args: fmt::Arguments<'_>) -> Option<StrRef> {
        match self {
            Self::Live(tree) => tree.format_into_scratch(args),
            Self::Detached(_, bytes) => bytes.write_fmt(args),
        }
    }
}

impl ResolveText for Scratch<'_> {
    fn resolve_str<'a>(&'a self, rom: &'a [u8], text: StrRef) -> Option<&'a str> {
        match self {
            Self::Live(tree) => tree.resolve_str(rom, text),
            Self::Detached(_, bytes) => bytes.resolve(rom, text),
        }
    }
}

#[derive(Clone, Copy)]
pub(in crate::runtime) enum Text<'a> {
    Borrowed(&'a str),
    Ref(StrRef),
}

impl fmt::Debug for Text<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Text").finish_non_exhaustive()
    }
}

impl<'a> Text<'a> {
    pub(super) fn len(self) -> usize {
        match self {
            Self::Borrowed(text) => text.len(),
            Self::Ref(text) => text.len as usize,
        }
    }

    pub(in crate::runtime) fn resolve<'t>(
        self,
        text: &'t (impl ResolveText + ?Sized),
        rom: &'t [u8],
    ) -> Option<&'t str>
    where
        'a: 't,
    {
        match self {
            Self::Borrowed(text) => Some(text),
            Self::Ref(reference) => text.resolve_str(rom, reference),
        }
    }
}

/// A localization request using the compiler's ordered argument and inline records.
#[derive(Debug, Clone, Copy)]
pub(in crate::runtime) struct LocaleRequest<'a> {
    pub(in crate::runtime) source: Source,
    pub(in crate::runtime) key: u16,
    pub(in crate::runtime) args: Option<ValueRef<'a>>,
    pub(in crate::runtime) inline: Option<ValueRef<'a>>,
}

/// Selects the result assembled by the scratch writer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::runtime) enum Localized {
    Text,
    Rich,
    Prompt([f32; 2]),
}

#[derive(Clone, Copy)]
pub(super) enum Piece {
    Text(StrRef),
    Inline {
        record: Register,
        ordinal: u16,
        len: usize,
    },
}

impl Piece {
    pub(super) const EMPTY: Self = Self::Text(StrRef { offset: 0, len: 0 });
}

/// A writer for one formatting or localization operation.
/// Text is appended to the current frame and inline placements retain register references.
pub(in crate::runtime) struct TextScratch<'a, 'tree> {
    tree: &'a mut Scratch<'tree>,
    rom: &'a [u8],
    text: Option<StrRef>,
    pieces: &'a mut [Piece],
    used: usize,
    inline: Option<Register>,
    bytes_left: Option<usize>,
    failed: bool,
}

impl fmt::Debug for TextScratch<'_, '_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TextScratch").finish_non_exhaustive()
    }
}

impl<'a, 'tree> TextScratch<'a, 'tree> {
    fn new(
        tree: &'a mut Scratch<'tree>,
        scope: Scope<'a>,
        pieces: &'a mut [Piece],
        inline: Option<Register>,
    ) -> Self {
        Self {
            tree,
            rom: scope.bundle.text_bytes(),
            text: None,
            pieces,
            used: 0,
            inline,
            bytes_left: scope
                .inputs
                .sandbox_limits()
                .map(|limits| limits.max_string_bytes),
            failed: false,
        }
    }

    pub(in crate::runtime) fn resolve<'s>(&'s self, text: Text<'s>) -> Option<&'s str> {
        text.resolve(self.tree, self.rom)
    }

    pub(in crate::runtime) fn prompt_profile(
        &self,
        seat: fret_core::SeatId,
    ) -> (&'static str, bool) {
        let tree = self.tree.tree();
        let family = tree.controller_glyph_family_for_seat(seat).as_str();
        let engaged = tree.focused_for_seat(seat).is_some_and(|node| {
            tree.pseudo_state(node)
                .contains(fret_core::PseudoState::ENGAGED)
        });
        (family, engaged)
    }

    pub(in crate::runtime) fn push_text(&mut self, text: Text<'_>) -> fmt::Result {
        self.spend(text.len())?;
        let result = match text {
            Text::Borrowed(text) => self.tree.push_str(text),
            Text::Ref(text) if !text.is_scratch() => {
                let start = text.byte_offset();
                start
                    .checked_add(text.len as usize)
                    .and_then(|end| self.rom.get(start..end))
                    .and_then(|bytes| core::str::from_utf8(bytes).ok())
                    .and_then(|text| self.tree.push_str(text))
            }
            Text::Ref(text) => self.copy_scratch(text),
        };
        self.append(result)
    }

    fn spend(&mut self, bytes: usize) -> fmt::Result {
        if let Some(left) = &mut self.bytes_left {
            let Some(remaining) = left.checked_sub(bytes) else {
                self.failed = true;
                return Err(fmt::Error);
            };
            *left = remaining;
        }
        Ok(())
    }

    pub(in crate::runtime) fn push_inline(&mut self, ordinal: u16) -> fmt::Result {
        let Some(record) = self.inline else {
            self.failed = true;
            return Err(fmt::Error);
        };
        self.flush_text()?;
        self.push_piece(Piece::Inline {
            record,
            ordinal,
            len: 0,
        })
    }

    fn copy_scratch(&mut self, text: StrRef) -> Option<StrRef> {
        self.tree.resolve_str(self.rom, text)?;
        let start = self.tree.push_str("")?;
        // Reuse the prefix at the current end. Older references are copied in UTF-8 chunks.
        if self.text.is_none()
            && text.byte_offset().checked_add(text.len as usize)? == start.byte_offset()
        {
            return Some(text);
        }
        let len = text.len as usize;
        let mut copied = 0usize;
        let mut buffer = [0u8; 256];
        while copied < len {
            let offset = u32::try_from(text.byte_offset().checked_add(copied)?).ok()?;
            let mut bytes = (len - copied).min(buffer.len());
            loop {
                let chunk = StrRef::from_scratch(offset, bytes as u32)?;
                if let Some(part) = self.tree.resolve_str(self.rom, chunk) {
                    buffer.get_mut(..bytes)?.copy_from_slice(part.as_bytes());
                    break;
                }
                bytes = bytes.checked_sub(1).filter(|&len| len > 0)?;
            }
            let part = core::str::from_utf8(buffer.get(..bytes)?).ok()?;
            self.tree.push_str(part)?;
            copied += bytes;
        }
        StrRef::from_scratch(u32::try_from(start.byte_offset()).ok()?, text.len)
    }

    fn append(&mut self, next: Option<StrRef>) -> fmt::Result {
        let update = || {
            let next = next?;
            let Some(current) = self.text else {
                return Some(next);
            };
            if current.byte_offset().checked_add(current.len as usize)? != next.byte_offset() {
                return None;
            }
            StrRef::from_scratch(
                u32::try_from(current.byte_offset()).ok()?,
                current.len.checked_add(next.len)?,
            )
        };
        if let Some(text) = update() {
            self.text = Some(text);
            Ok(())
        } else {
            self.failed = true;
            Err(fmt::Error)
        }
    }

    fn push_piece(&mut self, piece: Piece) -> fmt::Result {
        let Some(slot) = self.pieces.get_mut(self.used) else {
            self.failed = true;
            return Err(fmt::Error);
        };
        *slot = piece;
        self.used += 1;
        Ok(())
    }

    fn flush_text(&mut self) -> fmt::Result {
        if let Some(text) = self.text.take().filter(|text| text.len > 0) {
            self.push_piece(Piece::Text(text))?;
        }
        Ok(())
    }

    fn finish_text(self) -> VmResult<StrRef> {
        if self.failed || self.used != 0 {
            return Err(VmFault::Scratch);
        }
        self.text
            .or_else(|| self.tree.push_str(""))
            .ok_or(VmFault::Scratch)
    }
}

impl Write for TextScratch<'_, '_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        self.spend(text.len())?;
        let next = self.tree.push_str(text);
        self.append(next)
    }

    fn write_fmt(&mut self, args: fmt::Arguments<'_>) -> fmt::Result {
        if self.bytes_left.is_some() {
            return fmt::write(self, args);
        }
        let next = self.tree.format(args);
        self.append(next)
    }
}

pub(super) fn format_part<'a>(
    x: Operands<'_, 'a>,
    tree: &mut Scratch<'_>,
) -> VmResult<Payload<'a>> {
    let [a, _, spec] = x.op.operands;
    if !matches!(x.op.regs(), 2 | 3) || (x.op.regs() == 2 && a != 0) {
        return Err(VmFault::InvalidDag);
    }
    x.lifted(TY_STRING_ID, x.joined())?;
    let value = x.arg(1)?;
    let allowed = matches!(
        value.ty.inner,
        TY_STRING_ID | TY_INT_ID | TY_U64_ID | TY_NUMBER_ID | TY_RATIO_ID | TY_BOOL_ID
    );
    if value.ty.any_nullable() || !allowed {
        return Err(VmFault::Type);
    }
    let precision = if spec == 0 {
        None
    } else {
        let precision = spec & 0xff;
        if spec != (FMT_PRECISION_FLAG | precision)
            || precision > FMT_MAX_PRECISION
            || !matches!(value.ty.inner, TY_NUMBER_ID | TY_RATIO_ID)
        {
            return Err(VmFault::Type);
        }
        Some(usize::from(precision))
    };
    let mut writer = TextScratch::new(tree, x.read.scope, &mut [], None);
    if let Some((_, prefix)) = x.optional(0) {
        writer
            .push_text(string(prefix)?)
            .map_err(|_| VmFault::Scratch)?;
    }
    let result = match (value.get()?, precision) {
        (Payload::Text(text), None) => writer.push_text(text),
        (Payload::Bool(val), None) => write!(writer, "{val}"),
        (Payload::Int(val), None) => write!(writer, "{val}"),
        (Payload::Uint(val), None) => write!(writer, "{val}"),
        (Payload::Float(val), None) => write!(writer, "{val}"),
        (Payload::Float(val), Some(precision)) => write!(writer, "{val:.precision$}"),
        _ => return Err(VmFault::Type),
    };
    result.map_err(|_| VmFault::Scratch)?;
    Ok(Payload::Text(Text::Ref(writer.finish_text()?)))
}

fn string<'a>(slot: ValSlot<'a>) -> VmResult<Text<'a>> {
    if slot.ty.any_nullable() || slot.ty.inner != TY_STRING_ID {
        return Err(VmFault::Type);
    }
    match slot.get()? {
        Payload::Text(text) => Ok(text),
        _ => Err(VmFault::Type),
    }
}

pub(super) fn concat<'a>(
    scope: Scope<'_>,
    tree: &mut Scratch<'_>,
    a: ValSlot<'a>,
    b: ValSlot<'a>,
) -> VmResult<Payload<'a>> {
    let (a, b) = (string(a)?, string(b)?);
    let mut writer = TextScratch::new(tree, scope, &mut [], None);
    writer
        .push_text(a)
        .and_then(|()| writer.push_text(b))
        .map_err(|_| VmFault::Scratch)?;
    Ok(Payload::Text(Text::Ref(writer.finish_text()?)))
}

pub(super) fn localize<'a>(
    x: Operands<'_, 'a>,
    source: Source,
    tree: &mut Scratch<'_>,
    available: &mut [Piece],
    used: &mut usize,
) -> VmResult<Payload<'a>> {
    let [key, b, c] = x.op.operands;
    let prompt = key == u16::MAX;
    if x.op.regs() & 1 != 0
        || (x.optional(1).is_none() && b != 0)
        || (x.optional(2).is_none() && c != 0)
    {
        return Err(VmFault::InvalidDag);
    }
    if x.joined() != TAINT_PUBLIC || !matches!(x.out.id, TY_STRING_ID | TY_RICH_TEXT_ID) {
        return Err(VmFault::Type);
    }
    if prompt {
        let request = x.arg(1)?;
        if x.out.id != TY_RICH_TEXT_ID
            || x.optional(2).is_some()
            || !x.read.scope.is_kind(request.ty.id, NominalTypeKind::Tuple)
            || !matches!(x.read.collection_len(request)?, 1 | 2)
        {
            return Err(VmFault::Type);
        }
    } else if (x.out.id == TY_RICH_TEXT_ID) != x.optional(2).is_some() {
        return Err(VmFault::Type);
    }
    let prepare = |arg: Option<(Register, ValSlot<'a>)>, inline| {
        let Some((_, slot)) = arg else {
            return Ok(None);
        };
        if slot.ty.any_nullable() || !x.read.scope.is_record(slot.ty.id) {
            return Err(VmFault::Type);
        }
        let len = x.read.collection_len(slot)?;
        for i in 0..len {
            let value = x.read.field(slot, i)?;
            let ty = value.ty.id;
            value.get()?;
            if value.ty.taint != TAINT_PUBLIC
                || if inline {
                    !matches!(ty, TY_RICH_SPAN_ID | TY_RICH_TEXT_ID)
                } else {
                    !prompt
                        && !matches!(
                            ty,
                            TY_STRING_ID
                                | TY_INT_ID
                                | TY_U64_ID
                                | TY_NUMBER_ID
                                | TY_RATIO_ID
                                | TY_BOOL_ID
                        )
                }
            {
                return Err(VmFault::Type);
            }
        }
        Ok(Some(ValueRef::new(x.read, slot)))
    };
    let args = prepare(x.optional(1), false)?;
    let inline = prepare(x.optional(2), true)?;
    let request = LocaleRequest {
        source,
        key,
        args,
        inline,
    };
    let mut writer = TextScratch::new(
        tree,
        x.read.scope,
        available,
        x.optional(2).map(|(reg, _)| reg),
    );
    let output = x.read.scope.inputs.localize(request, &mut writer);
    if writer.failed {
        return Err(VmFault::Scratch);
    }
    let output = output.ok_or(VmFault::Localization)?;
    match (request.source.ty, output) {
        (TY_STRING_ID, Localized::Text) => Ok(Payload::Text(Text::Ref(writer.finish_text()?))),
        (TY_RICH_TEXT_ID, Localized::Prompt(size)) => Ok(Payload::Rich(Rich::Prompt {
            alt: Text::Ref(writer.finish_text()?),
            size,
        })),
        (TY_RICH_TEXT_ID, Localized::Rich) => {
            writer.flush_text().map_err(|_| VmFault::Scratch)?;
            let start = u16::try_from(*used).map_err(|_| VmFault::Scratch)?;
            let end = used.checked_add(writer.used).ok_or(VmFault::Scratch)?;
            let mut total = 0usize;
            for piece in writer
                .pieces
                .get_mut(..writer.used)
                .ok_or(VmFault::Scratch)?
            {
                let spans = match piece {
                    Piece::Text(_) => 1,
                    Piece::Inline {
                        record,
                        ordinal,
                        len,
                    } => {
                        let inline = x.read.field(x.read.reg(*record)?, usize::from(*ordinal))?;
                        *len = match inline.get()? {
                            Payload::Span(_) => 1,
                            Payload::Rich(_) => x.read.rich_len(inline)?,
                            _ => return Err(VmFault::Type),
                        };
                        *len
                    }
                };
                total = total.checked_add(spans).ok_or(VmFault::Bounds)?;
            }
            *used = end;
            Ok(Payload::Rich(Rich::Localized {
                start,
                end: u16::try_from(end).map_err(|_| VmFault::Scratch)?,
                len: total,
            }))
        }
        _ => Err(VmFault::Type),
    }
}

#[derive(Clone, Copy)]
pub(super) enum SpanStyle<'a> {
    None,
    Register(Register),
    Field(Register, u8),
    Stored(&'a UiValue),
}

#[derive(Clone, Copy)]
pub(super) struct Span<'a> {
    pub(super) text: Text<'a>,
    pub(super) style: [SpanStyle<'a>; 2],
    pub(super) inline_size: Option<[f32; 2]>,
}

impl<'a> Span<'a> {
    pub(super) fn plain(text: Text<'a>) -> Self {
        Self {
            text,
            style: [SpanStyle::None; 2],
            inline_size: None,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Rich<'a> {
    List(Register),
    Prompt {
        alt: Text<'a>,
        size: [f32; 2],
    },
    Chained {
        previous: Option<Register>,
        next: [Option<Register>; 2],
        len: usize,
    },
    Localized {
        start: u16,
        end: u16,
        len: usize,
    },
    Stored(&'a [UiValue]),
}

pub(super) fn rich_span<'a>(x: Operands<'_, 'a>) -> VmResult<Payload<'a>> {
    let [_, b, c] = x.op.operands;
    if x.op.regs() & 1 == 0
        || (x.optional(1).is_none() && b != 0)
        || (x.optional(2).is_none() && c != 0)
    {
        return Err(VmFault::InvalidDag);
    }
    let a = x.arg(0)?;
    if a.ty.any_nullable() || !matches!(a.ty.inner, TY_STRING_ID | TY_RICH_SPAN_ID) {
        return Err(VmFault::Type);
    }
    x.lifted(TY_RICH_SPAN_ID, a.ty.taint)?;
    let mut span = match a.get()? {
        Payload::Text(text) => Span::plain(text),
        Payload::Span(span) => span,
        _ => return Err(VmFault::Type),
    };
    for position in 1..=2 {
        if let Some((reg, value)) = x.optional(position) {
            if value.ty.taint != TAINT_PUBLIC {
                return Err(VmFault::Type);
            }
            let fields = span_style_fields(x.read, value)?;
            if fields == 0 {
                continue;
            }
            let style = span_style_operand(x.read, reg, value, fields);
            let mut next = [SpanStyle::None; 2];
            let mut used = 0;
            for previous in span.style {
                if let Some(previous_value) = x.read.span_style(previous)?
                    && span_style_fields(x.read, previous_value)? & !fields != 0
                {
                    next[used] = previous;
                    used += 1;
                }
            }
            *next.get_mut(used).ok_or(VmFault::Bounds)? = style;
            span.style = next;
        }
    }
    Ok(Payload::Span(span))
}

fn span_style_operand<'a>(
    read: Read<'_, 'a>,
    reg: Register,
    slot: ValSlot<'a>,
    present: u16,
) -> SpanStyle<'a> {
    use fret_loader::schema::rich_span_fields as fields;
    if read.collection_len(slot) == Ok(fields::CANONICAL_LEN) {
        // Expose the legacy scalar styles directly even when encoded in a tuple.
        for ordinal in [fields::COLOR, fields::FONT_WEIGHT] {
            if present == 1 << ordinal {
                return SpanStyle::Field(reg, ordinal as u8);
            }
        }
    }
    SpanStyle::Register(reg)
}

fn span_style_fields<'a>(read: Read<'_, 'a>, slot: ValSlot<'a>) -> VmResult<u16> {
    use fret_loader::schema::rich_span_fields as fields;
    let scalar = |value| match value {
        Payload::Null => 0,
        Payload::Color(_) => 1 << fields::COLOR,
        Payload::Int(_) => 1 << fields::FONT_WEIGHT,
        _ => 1 << fields::CANONICAL_LEN,
    };
    Ok(match slot.get()? {
        Payload::Collection(_) if read.collection_len(slot)? == fields::CANONICAL_LEN => {
            let mut present = 0;
            for field in 0..fields::CANONICAL_LEN {
                if !matches!(read.field(slot, field)?.get()?, Payload::Null) {
                    present |= 1 << field;
                }
            }
            present
        }
        Payload::Collection(_) if read.collection_len(slot)? == 2 => {
            scalar(read.field(slot, 0)?.get()?) | scalar(read.field(slot, 1)?.get()?)
        }
        value => scalar(value),
    })
}

pub(super) fn rich_text<'a>(x: Operands<'_, 'a>) -> VmResult<Payload<'a>> {
    let [a, _, c] = x.op.operands;
    x.lifted(TY_RICH_TEXT_ID, x.joined())?;
    if x.op.regs() == 1 {
        x.shape(1, 6)?;
        let (reg, list) = x.register(0)?;
        if list.ty.any_nullable() || !x.read.scope.is_kind(list.ty.inner, NominalTypeKind::List) {
            return Err(VmFault::Type);
        }
        let elem = x.read.scope.child(list.ty.inner, 0)?;
        if elem.any_nullable() || elem.inner != TY_RICH_SPAN_ID {
            return Err(VmFault::Type);
        }
        x.read.collection_len(list)?;
        return Ok(Payload::Rich(Rich::List(reg)));
    }
    if x.op.regs() & 2 == 0
        || (x.optional(0).is_none() && a != 0)
        || (x.optional(2).is_none() && c != 0)
    {
        return Err(VmFault::InvalidDag);
    }
    let previous = x
        .optional(0)
        .map(|(reg, value)| {
            if value.ty.any_nullable() || value.ty.inner != TY_RICH_TEXT_ID {
                return Err(VmFault::Type);
            }
            Ok((reg, x.read.rich_len(value)?))
        })
        .transpose()?;
    let mut len = previous.map_or(0, |(_, len)| len);
    let mut next = [None; 2];
    for (index, slot) in next.iter_mut().enumerate() {
        if let Some((reg, value)) = x.optional(index + 1) {
            checked_span(value)?;
            *slot = Some(reg);
            len = len.checked_add(1).ok_or(VmFault::Bounds)?;
        }
    }
    Ok(Payload::Rich(Rich::Chained {
        previous: previous.map(|(reg, _)| reg),
        next,
        len,
    }))
}

fn checked_span<'a>(slot: ValSlot<'a>) -> VmResult<Span<'a>> {
    if slot.ty.any_nullable() || slot.ty.inner != TY_RICH_SPAN_ID {
        return Err(VmFault::Type);
    }
    match slot.get()? {
        Payload::Span(span) => Ok(span),
        _ => Err(VmFault::Type),
    }
}

impl<'a> Read<'_, 'a> {
    pub(super) fn span_style(self, style: SpanStyle<'a>) -> VmResult<Option<ValSlot<'a>>> {
        match style {
            SpanStyle::None => Ok(None),
            SpanStyle::Register(reg) => Ok(Some(self.reg(reg)?)),
            SpanStyle::Field(reg, ordinal) => {
                Ok(Some(self.field(self.reg(reg)?, usize::from(ordinal))?))
            }
            SpanStyle::Stored(value) => super::stored::decode_style(self.scope, value),
        }
    }

    pub(super) fn rich_len(self, slot: ValSlot<'a>) -> VmResult<usize> {
        match slot.get()? {
            Payload::Rich(Rich::Chained { len, .. } | Rich::Localized { len, .. }) => Ok(len),
            Payload::Rich(Rich::Prompt { .. }) => Ok(1),
            Payload::Rich(Rich::List(reg)) => self.collection_len(self.reg(reg)?),
            Payload::Rich(Rich::Stored(spans)) => Ok(spans.len()),
            _ => Err(VmFault::Type),
        }
    }

    pub(super) fn span(self, mut slot: ValSlot<'a>, mut ordinal: usize) -> VmResult<Span<'a>> {
        if ordinal >= self.rich_len(slot)? {
            return Err(VmFault::Bounds);
        }
        let outer_taint = slot.ty.taint;
        for _ in 0..MAX_DAG_LEN {
            let Payload::Rich(rich) = slot.get()? else {
                return Err(VmFault::Type);
            };
            let elem = match rich {
                Rich::Prompt { alt, size } => {
                    return Ok(Span {
                        inline_size: Some(size),
                        ..Span::plain(alt)
                    });
                }
                Rich::List(reg) => self.field(self.reg(reg)?, ordinal)?,
                Rich::Chained { previous, next, .. } => {
                    if let Some(previous) = previous {
                        let previous = self.reg(previous)?;
                        let len = self.rich_len(previous)?;
                        if ordinal < len {
                            slot = previous;
                            continue;
                        }
                        ordinal -= len;
                    }
                    self.reg(
                        next.get(ordinal)
                            .copied()
                            .flatten()
                            .ok_or(VmFault::Bounds)?,
                    )?
                }
                Rich::Stored(spans) => {
                    let value = spans.get(ordinal).ok_or(VmFault::Bounds)?;
                    return super::stored::decode_span(value);
                }
                Rich::Localized { start, end, .. } => {
                    let pieces = self
                        .pieces
                        .get(usize::from(start)..usize::from(end))
                        .ok_or(VmFault::Bounds)?;
                    let mut selected = None;
                    for piece in pieces {
                        let len = match piece {
                            Piece::Text(_) => 1,
                            Piece::Inline { len, .. } => *len,
                        };
                        if ordinal < len {
                            selected = Some(*piece);
                            break;
                        }
                        ordinal -= len;
                    }
                    match selected.ok_or(VmFault::Bounds)? {
                        Piece::Text(text) => return Ok(Span::plain(Text::Ref(text))),
                        Piece::Inline {
                            record,
                            ordinal: field,
                            ..
                        } => {
                            let next = self.field(self.reg(record)?, usize::from(field))?;
                            if next.ty.taint != TAINT_PUBLIC || is_nullable(next.ty.id) {
                                return Err(VmFault::Type);
                            }
                            if next.ty.id == TY_RICH_TEXT_ID {
                                slot = next;
                                continue;
                            }
                            next
                        }
                    }
                }
            };
            if outer_taint == TAINT_PUBLIC && elem.ty.taint != TAINT_PUBLIC {
                return Err(VmFault::Type);
            }
            return checked_span(elem);
        }
        Err(VmFault::Bounds)
    }
}
