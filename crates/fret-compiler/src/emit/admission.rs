//! Derive admission requirements from the emitted Mod ROM and expression DAGs.

use std::collections::BTreeMap;

use fret_loader::*;
use fret_syntax::SyntaxKind;

use super::{CAPACITY, INVALID, dag, rom};
use crate::typecheck::expr::length_parts;

const BOUNDS: LoadError = LoadError::ModPolicyOrBoundsViolation;

pub(super) fn derive_min<'a>(
    section: impl Fn(SectionKind) -> Option<&'a [u8]>,
    profile: &MountProfile,
) -> Result<StaticAdmissionSummary, LoadError> {
    let mut minimum = StaticAdmissionSummary::default();
    if let Some(assets) = section(SectionKind::AssetAndFontTable) {
        let mut records = Records(assets);
        let header = records.header::<16>()?;
        for record in records.take(u32_at(header, 0)?, 32)?.as_chunks::<32>().0 {
            let bytes = u32_at(SafeBytes(record), 24)?;
            let total = match SafeBytes(record).u8_at(28) {
                Some(4) => &mut minimum.font_atlas_bytes,
                Some(1..=3 | 5) => &mut minimum.texture_atlas_bytes,
                _ => return Err(INVALID),
            };
            *total = total.checked_add(bytes).ok_or(CAPACITY)?;
        }
        records.take(u32_at(header, 4)?, 16)?;
    }

    let symbols = Symbols::read(section(SectionKind::StringAndSymPool).ok_or(INVALID)?)?;
    let mut dags = Dags::read(section(SectionKind::FlatExprDag))?;
    let pools = Pools::read(&section)?;
    if let Some(styles) = section(SectionKind::SkinAndKeyframe) {
        let mut records = Records(styles);
        let header = records.header::<16>()?;
        let tracks = u32_at(header, 4)?;
        for _ in 0..u32_at(header, 0)? {
            let owner = records.header::<12>()?;
            read_bindings(
                &mut records,
                u32_at(owner, 8)?,
                &symbols,
                &mut dags,
                &pools,
                profile,
                &mut minimum,
            )?;
        }
        records.take(tracks, rom::TRACK_LEN)?;
        records.take(u32_at(header, 8)?, 12)?;
        add_tracks(&mut minimum, tracks)?;
    }

    let mut records = Records(section(SectionKind::ModOverrides).ok_or(INVALID)?);
    let header = records.header::<16>()?;
    for _ in 0..u32_at(header, 0)? {
        let part = records.header::<32>()?;
        let peak = u32::from(part.u8_at(17).ok_or(INVALID)?);
        let tracks = u32_at(part, 28)?;
        if peak > tracks || peak > 4 {
            return Err(BOUNDS);
        }
        records.take(u32_at(part, 20)?, 8)?;
        records.take(tracks, rom::TRACK_LEN)?;
        add_tracks(&mut minimum, peak)?;
        read_bindings(
            &mut records,
            u32_at(part, 24)?,
            &symbols,
            &mut dags,
            &pools,
            profile,
            &mut minimum,
        )?;
    }
    if !records.0.is_empty() {
        return Err(INVALID);
    }

    // Both pools contain only offline values. The DAGs whose ROM bindings
    // select a static pool entry do not allocate any dynamic slots.
    dags.count_dynamic_slots(&mut minimum)?;
    Ok(minimum)
}

fn add_tracks(summary: &mut StaticAdmissionSummary, tracks: u32) -> Result<(), LoadError> {
    summary.concurrent_anim_tracks = summary
        .concurrent_anim_tracks
        .checked_add(u16::try_from(tracks).map_err(|_| CAPACITY)?)
        .ok_or(CAPACITY)?;
    Ok(())
}

struct Records<'a>(&'a [u8]);

impl<'a> Records<'a> {
    fn take(&mut self, count: u32, width: usize) -> Result<&'a [u8], LoadError> {
        let size = (count as usize).checked_mul(width).ok_or(INVALID)?;
        let (records, remaining) = self.0.split_at_checked(size).ok_or(INVALID)?;
        self.0 = remaining;
        Ok(records)
    }

    fn header<const N: usize>(&mut self) -> Result<SafeBytes<'a>, LoadError> {
        self.take(1, N).map(SafeBytes)
    }
}

fn u32_at(bytes: SafeBytes<'_>, offset: usize) -> Result<u32, LoadError> {
    bytes.u32_le(offset).ok_or(INVALID)
}

struct Symbols<'a> {
    strings: SafeBytes<'a>,
    text: SafeBytes<'a>,
    constants: SafeBytes<'a>,
}

impl<'a> Symbols<'a> {
    fn read(section: &'a [u8]) -> Result<Self, LoadError> {
        let mut records = Records(section);
        let header = records.header::<32>()?;
        let strings = records.take(u32_at(header, 0)?, 8)?;
        let text = records.take(u32_at(header, 4)?, 1)?;
        records.take(u32_at(header, 8)?, 4)?;
        let constants = records.take(u32_at(header, 12)?, 24)?;
        Ok(Self {
            strings: SafeBytes(strings),
            text: SafeBytes(text),
            constants: SafeBytes(constants),
        })
    }

    fn name(&self, id: u32) -> Result<&'a [u8], LoadError> {
        let offset = (id as usize).checked_mul(8).ok_or(INVALID)?;
        let record = SafeBytes(self.strings.slice(offset, 8).ok_or(INVALID)?);
        self.text
            .slice(u32_at(record, 0)? as usize, u32_at(record, 4)? as usize)
            .ok_or(INVALID)
    }

    fn scalar(&self, id: u32) -> Result<Option<(u16, u64)>, LoadError> {
        let offset = (id as usize).checked_mul(24).ok_or(INVALID)?;
        let record = SafeBytes(self.constants.slice(offset, 24).ok_or(INVALID)?);
        if record.u8_at(2) != Some(0) {
            return Ok(None);
        }
        Ok(Some((
            record.u16_le(0).ok_or(INVALID)?,
            record.u64_le(8).ok_or(INVALID)?,
        )))
    }
}

#[derive(Default)]
struct Pools {
    clamps: u32,
    calcs: u32,
    inks: u32,
    gradients: u32,
    images: u32,
    metrics: u32,
}

impl Pools {
    fn read<'a>(section: &impl Fn(SectionKind) -> Option<&'a [u8]>) -> Result<Self, LoadError> {
        let mut pools = Self::default();
        if let Some(bytes) = section(SectionKind::SizingAndCalcPool) {
            let mut records = Records(bytes);
            let header = records.header::<16>()?;
            pools.clamps = u32_at(header, 0)?;
            pools.calcs = u32_at(header, 4)?;
            records.take(pools.clamps, 24)?;
            for _ in 0..pools.calcs {
                let terms = records.header::<4>()?.u8_at(0).ok_or(INVALID)?;
                records.take(u32::from(terms), 8)?;
            }
        }
        if let Some(bytes) = section(SectionKind::InkAndGradient) {
            let mut records = Records(bytes);
            let header = records.header::<16>()?;
            pools.inks = u32_at(header, 0)?;
            pools.gradients = u32_at(header, 4)?;
            pools.images = u32_at(header, 8)?;
            records.take(pools.inks, 16)?;
            records.take(pools.gradients, GRADIENT_TEMPLATE_LEN)?;
            records.take(pools.images, BG_IMAGE_TEMPLATE_LEN)?;
        }
        if let Some(bytes) = section(SectionKind::TextMetricsPool) {
            let mut records = Records(bytes);
            pools.metrics = u32_at(records.header::<16>()?, 0)?;
            records.take(pools.metrics, 80)?;
        }
        Ok(pools)
    }

    fn is_static(&self, pool: u8, handle: u32) -> Result<bool, LoadError> {
        match pool {
            0 if handle == 0 => Ok(false),
            1 if handle < self.clamps => Ok(true),
            2 if handle < self.calcs => Ok(true),
            3 => {
                verify_and_relocate_rom_ink(
                    InkSlotId(handle),
                    true,
                    self.inks,
                    self.gradients,
                    &PoolRelocationBase::default(),
                    |schema, slot| Some((schema, slot)),
                )?;
                Ok(true)
            }
            4 if handle < self.images => Ok(true),
            5 if handle < self.metrics => Ok(true),
            _ => Err(BOUNDS),
        }
    }
}

struct Dags<'a> {
    directory: &'a [[u8; 16]],
    ops: &'a [[u8; 8]],
    static_bindings: Vec<bool>,
}

impl<'a> Dags<'a> {
    fn read(section: Option<&'a [u8]>) -> Result<Self, LoadError> {
        let Some(section) = section else {
            return Ok(Self {
                directory: &[],
                ops: &[],
                static_bindings: Vec::new(),
            });
        };
        let (count, base) = verify_flat_expr_dag_directory(section, BundleRole::Mod)?;
        let directory = section.get(16..base).ok_or(INVALID)?.as_chunks::<16>().0;
        let ops = section.get(base..).ok_or(INVALID)?.as_chunks::<8>().0;
        Ok(Self {
            directory,
            ops,
            static_bindings: vec![false; count],
        })
    }

    fn get(&self, id: usize) -> Result<Dag<'a>, LoadError> {
        let desc = SafeBytes(self.directory.get(id).ok_or(INVALID)?);
        let start = u32_at(desc, 0)? as usize;
        let end = start
            .checked_add(usize::from(desc.u16_le(4).ok_or(INVALID)?))
            .ok_or(INVALID)?;
        Ok(Dag {
            ops: self.ops.get(start..end).ok_or(INVALID)?,
            const_base: u32_at(desc, 12)?,
        })
    }

    fn count_dynamic_slots(&self, minimum: &mut StaticAdmissionSummary) -> Result<(), LoadError> {
        for (id, &is_static) in self.static_bindings.iter().enumerate() {
            if is_static {
                continue;
            }
            for &[op, flags, _, _, _, _, mode_lo, mode_hi] in self.get(id)?.ops {
                let mode = u16::from_le_bytes([mode_lo, mode_hi]);
                let length_bucket = builtin_coarse_ty(TY_LENGTH_ID) == Some((flags >> 3) & 0x0f);
                let slots = match op {
                    OP_PURE_COLOR_OP => &mut minimum.dynamic_ink_slots,
                    OP_BUILD_GRADIENT => &mut minimum.dynamic_gradient_slots,
                    OP_PURE_ARITH
                        if length_bucket
                            && matches!(mode, dag::ARITH_ADD..=dag::ARITH_DIV)
                            && flags & 7 == 3 =>
                    {
                        &mut minimum.dynamic_clamp_calc_slots
                    }
                    OP_PURE_CLAMP | OP_CONSTRUCT_SIZE if length_bucket && flags & 7 == 7 => {
                        &mut minimum.dynamic_clamp_calc_slots
                    }
                    _ => continue,
                };
                *slots = slots.checked_add(1).ok_or(CAPACITY)?;
            }
        }
        Ok(())
    }
}

struct Dag<'a> {
    ops: &'a [[u8; 8]],
    const_base: u32,
}

impl Dag<'_> {
    fn scalar(&self, symbols: &Symbols<'_>, op: &[u8; 8]) -> Result<Option<(u16, u64)>, LoadError> {
        let &[opcode, _, a, b, ..] = op;
        if opcode != OP_CONST_SCALAR {
            return Ok(None);
        }
        let index = self
            .const_base
            .checked_add(u32::from(u16::from_le_bytes([a, b])))
            .ok_or(INVALID)?;
        symbols.scalar(index)
    }

    fn field(&self, slot: u32) -> Result<&[u8; 8], LoadError> {
        let mut index = self.ops.len().checked_sub(1).ok_or(INVALID)?;
        loop {
            let &[opcode, flags, a, b, c, d, e, f] = self.ops.get(index).ok_or(INVALID)?;
            let prior = usize::from(u16::from_le_bytes([a, b]));
            let value = usize::from(u16::from_le_bytes([c, d]));
            let last = u16::from_le_bytes([e, f]);
            let reg = match (opcode, flags & 7, slot) {
                (OP_MAKE_COMPOSITE, 0b110, 0) => value,
                (OP_MAKE_COMPOSITE, 0b110, 1) => usize::from(last),
                (OP_MAKE_COMPOSITE, 0b010 | 0b011, slot) if slot == u32::from(last) => value,
                (OP_MAKE_COMPOSITE, 0b011, _) if prior < index => {
                    index = prior;
                    continue;
                }
                _ => return Err(INVALID),
            };
            return self.ops.get(reg).filter(|_| reg < index).ok_or(INVALID);
        }
    }

    fn blur_radius(&self, symbols: &Symbols<'_>, op: &[u8; 8], cap: f32) -> Result<f32, LoadError> {
        let Some((TY_LENGTH_ID, bits)) = self.scalar(symbols, op)? else {
            return Ok(cap);
        };
        let (unit, bits) = length_parts(bits);
        let radius = f32::from_bits(bits);
        if !matches!(unit, LEN_TAG_DP | LEN_TAG_PX) || !(0.0..=cap).contains(&radius) {
            return Err(BOUNDS);
        }
        Ok(radius)
    }
}

fn read_bindings(
    records: &mut Records<'_>,
    count: u32,
    symbols: &Symbols<'_>,
    dags: &mut Dags<'_>,
    pools: &Pools,
    profile: &MountProfile,
    minimum: &mut StaticAdmissionSummary,
) -> Result<(), LoadError> {
    let tree = records.header::<4>()?;
    let mut composite_properties = BTreeMap::new();
    for _ in 0..u32_at(tree, 0)? {
        let record = records.header::<{ rom::TREE_RECORD_LEN }>()?;
        let refs = records.take(u32::from(record.u16_le(2).ok_or(INVALID)?), 4)?;
        let words = records.take(u32::from(record.u16_le(18).ok_or(INVALID)?), 4)?;
        if record.u16_le(0) == Some(SyntaxKind::Property as u16) {
            let name = symbols.name(u32_at(record, 8)?)?;
            if matches!(
                name,
                b"backdrop_blur" | b"box_shadow" | b"isolation" | b"blend_mode"
            ) {
                composite_properties.insert(
                    u32_at(SafeBytes(refs), 0)? as usize,
                    (name, SafeBytes(words).u32_le(0)),
                );
            }
        }
    }
    for (index, binding) in records
        .take(count, rom::BINDING_LEN)?
        .as_chunks::<{ rom::BINDING_LEN }>()
        .0
        .iter()
        .enumerate()
    {
        let binding = SafeBytes(binding);
        let id = u32_at(binding, 4)? as usize;
        *dags.static_bindings.get_mut(id).ok_or(INVALID)? |=
            pools.is_static(binding.u8_at(13).ok_or(INVALID)?, u32_at(binding, 16)?)?;
        let Some((name, blur_slot)) = composite_properties.remove(&index) else {
            continue;
        };
        let dag = dags.get(id)?;
        let result = dag.ops.last().ok_or(INVALID)?;
        let (offscreen, radius) = match name {
            b"backdrop_blur" => {
                let radius =
                    dag.blur_radius(symbols, result, profile.max_mod_blur_radius_dp.min(64.0))?;
                (radius > 0.0, radius)
            }
            b"box_shadow" => {
                let radius = blur_slot.map_or(Ok(0.0), |slot| {
                    dag.blur_radius(symbols, dag.field(slot)?, 64.0)
                })?;
                (radius > 0.0, radius)
            }
            b"isolation" | b"blend_mode" => {
                let default = if name == b"isolation" {
                    b"auto".as_slice()
                } else {
                    b"normal".as_slice()
                };
                let offscreen = dag
                    .scalar(symbols, result)?
                    .is_none_or(|(_, value)| value != crate::blake3_64(default));
                (offscreen, 0.0)
            }
            _ => continue,
        };
        minimum.offscreen_layers = minimum
            .offscreen_layers
            .checked_add(u16::from(offscreen))
            .ok_or(CAPACITY)?;
        minimum.max_blur_radius_dp = minimum.max_blur_radius_dp.max(radius);
    }
    if !composite_properties.is_empty() {
        return Err(INVALID);
    }
    Ok(())
}
