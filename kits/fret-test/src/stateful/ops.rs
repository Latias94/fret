use arbitrary::{Arbitrary, Result, Unstructured};

const MAX_OPS: usize = 64;
const OP_COUNT: u8 = 44;

/// Operations use small integer domains so arbitrary byte streams stay fast to replay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiOp {
    Frame,
    WriteNumber(u8),
    TypeNumber(u8),
    SubmitNumber,
    SubmitAndAck(u8),
    AckNumber(u8),
    RejectNumber {
        keep_draft: bool,
    },
    EchoNumber,
    StaleReceipt,
    Reload(u8),
    Patch {
        width: u8,
        reject: bool,
    },
    LayoutStyle(u8),
    ResizeViewport(u8),
    ListInsert {
        at: u8,
        height: u8,
    },
    ListRemove(u8),
    ListResize {
        at: u8,
        height: u8,
    },
    ListScroll(u8),
    ListPin(u8),
    TreeScroll(u8),
    TreeChange {
        at: u8,
        insert: bool,
    },
    TreeFocus {
        at: u8,
        cancel: bool,
    },
    RenameRow(u8),
    ImePreedit,
    ImeCommit,
    ImeCancel,
    Pointer(u8),
    Key(u8),
    Gamepad(i8),
    OpenLayer {
        hide_when_detached: bool,
        autofocus: bool,
    },
    ClipAnchor,
    DetachAnchor,
    DeleteAnchor,
    RemovalStorm(u8),
    WriteCaption(u8),
    CancelNumber,
    OpenMatchedLayer,
    ResizeAnchor(u8),
    GestureStorm(u8),
    SeatStorm(u8),
    DragReloadEscape(u8),
    VirtualFilterCycle(u8),
    TogglePreferences(u8),
    ImeExternalReplace(u8),
    AccessKitAction(u8),
    MenuChaos(u8),
    HoverToastChaos(u8),
    GestureNestChaos(u8),
    FormRangeChaos(u8),
    GameSeatChaos(u8),
    PinInput(u8),
    Tabs(u8),
    HoldButton(u8),
    VirtualAccessKit(u8),
    Palette(u8),
    TreeRowDrag(u8),
}

impl<'a> Arbitrary<'a> for UiOp {
    fn arbitrary(input: &mut Unstructured<'a>) -> Result<Self> {
        use UiOp::*;
        let byte = |input: &mut Unstructured<'_>| Ok(input.bytes(1)?[0]);
        let flag = |input: &mut Unstructured<'_>| Ok(byte(input)? & 1 != 0);
        let opcode = byte(input)?;
        // These reserved opcodes leave the existing modulo-44 corpus encoding intact.
        match opcode {
            0xf3 => return Ok(MenuChaos(byte(input)?)),
            0xf4 => return Ok(HoverToastChaos(byte(input)?)),
            0xf5 => return Ok(GestureNestChaos(byte(input)?)),
            0xf6 => return Ok(FormRangeChaos(byte(input)?)),
            0xf7 => return Ok(GameSeatChaos(byte(input)?)),
            0xf8 => return Ok(PinInput(byte(input)?)),
            0xf9 => return Ok(Tabs(byte(input)?)),
            0xfa => return Ok(HoldButton(byte(input)?)),
            0xfb => return Ok(VirtualAccessKit(byte(input)?)),
            0xfc => return Ok(Palette(byte(input)?)),
            0xfd => return Ok(TreeRowDrag(byte(input)?)),
            _ => {}
        }
        Ok(match opcode % OP_COUNT {
            0 => Frame,
            1 => WriteNumber(byte(input)?),
            2 => TypeNumber(byte(input)?),
            3 => SubmitNumber,
            4 => SubmitAndAck(byte(input)?),
            5 => AckNumber(byte(input)?),
            6 => RejectNumber {
                keep_draft: flag(input)?,
            },
            7 => EchoNumber,
            8 => StaleReceipt,
            9 => Reload(byte(input)?),
            10 => Patch {
                width: byte(input)?,
                reject: flag(input)?,
            },
            11 => LayoutStyle(byte(input)?),
            12 => ResizeViewport(byte(input)?),
            13 => ListInsert {
                at: byte(input)?,
                height: byte(input)?,
            },
            14 => ListRemove(byte(input)?),
            15 => ListResize {
                at: byte(input)?,
                height: byte(input)?,
            },
            16 => ListScroll(byte(input)?),
            17 => ListPin(byte(input)?),
            18 => TreeScroll(byte(input)?),
            19 => TreeChange {
                at: byte(input)?,
                insert: flag(input)?,
            },
            20 => TreeFocus {
                at: byte(input)?,
                cancel: flag(input)?,
            },
            21 => RenameRow(byte(input)?),
            22 => ImePreedit,
            23 => ImeCommit,
            24 => ImeCancel,
            25 => Pointer(byte(input)?),
            26 => Key(byte(input)?),
            27 => Gamepad(byte(input)? as i8),
            28 => OpenLayer {
                hide_when_detached: flag(input)?,
                autofocus: flag(input)?,
            },
            29 => ClipAnchor,
            30 => DetachAnchor,
            31 => DeleteAnchor,
            32 => RemovalStorm(byte(input)?),
            33 => WriteCaption(byte(input)?),
            34 => CancelNumber,
            35 => OpenMatchedLayer,
            36 => ResizeAnchor(byte(input)?),
            37 => GestureStorm(byte(input)?),
            38 => SeatStorm(byte(input)?),
            39 => DragReloadEscape(byte(input)?),
            40 => VirtualFilterCycle(byte(input)?),
            41 => TogglePreferences(byte(input)?),
            42 => ImeExternalReplace(byte(input)?),
            _ => AccessKitAction(byte(input)?),
        })
    }
}

/// Decodes the same operation stream used by corpus replay. Trailing incomplete operations
/// are ignored. Each operation consumes at least one byte.
pub fn decode_ops(bytes: &[u8]) -> Vec<UiOp> {
    decoded_ops(bytes).map(|(op, _)| op).collect()
}

pub(super) type DecodedOp<'a> = (UiOp, &'a [u8]);

pub(super) fn decoded_ops(bytes: &[u8]) -> impl Iterator<Item = DecodedOp<'_>> {
    let mut input = Unstructured::new(bytes);
    std::iter::from_fn(move || {
        let start = bytes.len() - input.len();
        let op = UiOp::arbitrary(&mut input).ok()?;
        Some((op, &bytes[start..bytes.len() - input.len()]))
    })
    .take(MAX_OPS)
}
