//! Checked views of the compiler's ABI v1 template and override records.

use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
};

use fret_loader::{
    BundleRole, DagOwnerKind, LoadError, OP_CONST_SCALAR, SafeBytes, SectionKind, TAINT_PUBLIC,
    blake3_64,
};
use smol_str::SmolStr;

use crate::runtime::{FretBundle, bundle::ConstantValue};

pub(super) const INVALID: LoadError = LoadError::InvalidHeaderOrDigest;
pub(super) const QUOTA: LoadError = LoadError::QuotaExceededFailClosed;
pub(super) const NO_REF: u32 = u32::MAX;

// 0x0B stores numeric structural tags, including in parser-free builds. Keep
// these values aligned with the compiler's preorder records.
macro_rules! rom_tags {
    ($($name:ident: $tag:literal),* $(,)?) => {
        $(pub(super) const $name: u16 = $tag;)*
    };
}

rom_tags! {
    EXTERN: 101, STATE: 103, COMPUTED: 104, LET: 105, PURE_ALIAS: 106,
    SKIN: 111, SKIN_PARAM: 112, SKIN_BODY: 113, SKIN_SPREAD: 114, SKIN_LEAF_BODY: 115,
    PROPERTY: 117, MOD_PART_BODY: 121, WHEN: 122, KEYFRAMES: 123, FRAME: 124, TRACK: 132,
    CHOREO: 125, EDGE: 126, EDGE_STATES: 127, HANDOFF: 129, MOTION_CUE: 130, MOTION_TARGET: 131,
    KEYMAP: 135, COMPONENT: 136, COMPONENT_PARAMS: 137, PARAM: 138, WRAPS: 139, COMPONENT_BODY: 140,
    EVENT: 141, OUT: 142, NODE: 143, ACTUALS: 145, ACTUAL: 146, ROOT_SPREAD: 147, BINDING: 148,
    PART: 154, NODE_BODY: 155, OVERRIDE_PART: 156, EXPORT_PART: 157, FILL: 158, FILL_ARG: 159,
    COMMAND_CONTEXT: 160, CONTEXT_ENTRY: 161, CONTEXT_MASK: 162, SLOT: 163,
    SLOT_ARGS: 164, SLOT_HEAD_ARG: 165, BODY: 166,
    IF: 169, ELSE: 170, MATCH: 171, ARM: 172, FOR: 173, PROVIDE: 176, CONSUME: 177,
    ON: 178, BIND_FIELD: 180, HANDLER: 181, IF_HANDLER: 182, ELSE_HANDLER: 183,
    MATCH_HANDLER: 184, HANDLER_ARM: 185, SET: 186, EMIT: 187,
    DIRECTIVE: 194, DIRECTIVE_ATTACHMENT: 195, DIRECTIVE_PAYLOAD: 196,
}

pub(super) const NODE_COMPONENT: u16 = 1;
pub(super) const NODE_TEXT: u16 = 1 << 1;
pub(super) const NODE_SECRET: u16 = 1 << 2;
pub(super) const FILL_RELAY: u16 = 1;

pub(super) const MOTION_EXIT: u16 = 1 << 0;
pub(super) const MOTION_INFINITE: u16 = 1 << 1;
pub(super) const MOTION_KEEP: u16 = 1 << 2;
const MOTION_ENTER: u16 = 1 << 3;
const MOTION_TRANSITION: u16 = 1 << 8;
const MOTION_CHOREOGRAPHY: u16 = 1 << 9;

#[derive(Clone, Copy, Debug)]
pub(super) struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    pub(super) fn new(bytes: &'a [u8]) -> Self {
        Self(bytes)
    }

    pub(super) fn take(&mut self, count: usize, width: usize) -> Result<SafeBytes<'a>, LoadError> {
        let (head, tail) = self
            .0
            .split_at_checked(count.checked_mul(width).ok_or(INVALID)?)
            .ok_or(INVALID)?;
        self.0 = tail;
        Ok(SafeBytes(head))
    }

    pub(super) fn record(&mut self, width: usize) -> Result<SafeBytes<'a>, LoadError> {
        self.take(1, width)
    }

    pub(super) fn done(self) -> Result<(), LoadError> {
        self.0.is_empty().then_some(()).ok_or(INVALID)
    }
}

pub(super) trait ReadRecord {
    fn byte(self, offset: usize) -> Result<u8, LoadError>;
    fn short(self, offset: usize) -> Result<u16, LoadError>;
    fn word(self, offset: usize) -> Result<u32, LoadError>;
    fn count(self, offset: usize) -> Result<usize, LoadError>;
    fn quad(self, offset: usize) -> Result<u64, LoadError>;
}

impl ReadRecord for SafeBytes<'_> {
    fn byte(self, offset: usize) -> Result<u8, LoadError> {
        self.u8_at(offset).ok_or(INVALID)
    }
    fn short(self, offset: usize) -> Result<u16, LoadError> {
        self.u16_le(offset).ok_or(INVALID)
    }
    fn word(self, offset: usize) -> Result<u32, LoadError> {
        self.u32_le(offset).ok_or(INVALID)
    }
    fn count(self, offset: usize) -> Result<usize, LoadError> {
        Ok(self.word(offset)? as usize)
    }
    fn quad(self, offset: usize) -> Result<u64, LoadError> {
        self.u64_le(offset).ok_or(INVALID)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Binding {
    pub(super) name: u32,
    pub(super) dag: u32,
    pub(super) slot: Option<u16>,
    pub(super) taint: u8,
    pub(super) pool: u8,
    pub(super) handle: u32,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Record {
    pub(super) tag: u16,
    pub(super) end: usize,
    pub(super) symbol: u32,
    pub(super) handle: u32,
    pub(super) flags: u16,
    pub(super) site_ordinal: u32,
    refs: Range<usize>,
    payload: Range<usize>,
}

#[derive(Clone, Copy, Debug)]
#[cfg_attr(test, derive(PartialEq))]
pub(super) struct OutputSite {
    pub(super) ty: u16,
}

#[derive(Debug)]
#[cfg_attr(test, derive(PartialEq))]
pub(super) struct Owner {
    pub(super) id: u16,
    pub(super) name: u32,
    pub(super) record_bytes: usize,
    pub(super) records: Vec<Record>,
    pub(super) bindings: Vec<Binding>,
    pub(super) outputs: BTreeMap<u16, OutputSite>,
    pub(super) motion: BTreeMap<usize, MotionTrack>,
    pub(super) frames: Vec<KeyframePoint>,
    pub(super) repeated_loop_headers: BTreeSet<u64>,
    words: Vec<u32>,
}

impl Owner {
    fn read(
        bundle: &FretBundle,
        reader: &mut Reader<'_>,
        id: u16,
        name: u32,
        kind: DagOwnerKind,
        bindings: usize,
    ) -> Result<Self, LoadError> {
        let count = reader.record(4)?.count(0)?;
        if count == 0 || count > reader.0.len() / 20 {
            return Err(INVALID);
        }
        let before_records = reader.0.len();
        let mut records = Vec::new();
        records.try_reserve_exact(count).map_err(|_| QUOTA)?;
        let mut words = Vec::new();
        let mut outputs = BTreeMap::new();
        let mut ends = [0; 128];
        let mut depth = 0usize;
        let mut site_ordinal = 0;
        for index in 0..count {
            while depth != 0 && ends[depth - 1] == index {
                depth -= 1;
            }
            let header = reader.record(20)?;
            let tag = header.short(0)?;
            let end = index
                .checked_add(header.count(4)?)
                .filter(|&e| e > index)
                .ok_or(INVALID)?;
            if end > count
                || (depth == 0 && (index != 0 || end != count))
                || (depth > 0 && end > ends[depth - 1])
                || tag < 70
            {
                return Err(INVALID);
            }
            *ends.get_mut(depth).ok_or(QUOTA)? = end;
            depth += 1;
            let symbol = header.word(8)?;
            let handle = header.word(12)?;
            for string in [symbol, handle] {
                if string != NO_REF && bundle.string(string).is_none() {
                    return Err(INVALID);
                }
            }
            let n_refs = usize::from(header.short(2)?);
            let n_payload = usize::from(header.short(18)?);
            let flags = header.short(16)?;
            let start = words.len();
            for (i, raw) in reader
                .take(n_refs + n_payload, 4)?
                .0
                .as_chunks::<4>()
                .0
                .iter()
                .enumerate()
            {
                let word = u32::from_le_bytes(*raw);
                if i < n_refs && word as usize >= bindings {
                    return Err(INVALID);
                }
                words.push(word);
            }
            let payload = start + n_refs..words.len();
            if tag == NODE && flags & NODE_TEXT == 0 {
                let port_start = payload.start + usize::from(flags & NODE_COMPONENT != 0);
                let (ports, tail) = words
                    .get(port_start..payload.end)
                    .ok_or(INVALID)?
                    .as_chunks::<3>();
                if !tail.is_empty() {
                    return Err(INVALID);
                }
                for &[name, slot, ty] in ports {
                    let slot = u16::try_from(slot).map_err(|_| INVALID)?;
                    let ty = u16::try_from(ty).map_err(|_| INVALID)?;
                    if bundle.string(name).is_none()
                        || bundle.taint(ty) != Some(TAINT_PUBLIC)
                        || outputs.insert(slot, OutputSite { ty }).is_some()
                    {
                        return Err(INVALID);
                    }
                }
            }
            records.push(Record {
                tag,
                end,
                symbol,
                handle,
                flags,
                site_ordinal,
                refs: start..start + n_refs,
                payload,
            });
            if matches!(tag, NODE | SLOT) {
                site_ordinal += 1;
            }
        }
        let record_bytes = before_records - reader.0.len();
        let bindings: Vec<Binding> = reader
            .take(bindings, 20)?
            .0
            .as_chunks::<20>()
            .0
            .iter()
            .map(|bytes| {
                let r = SafeBytes(bytes);
                let name = r.word(0)?;
                let dag = r.word(4)?;
                let ty = r.short(10)?;
                let taint = r.byte(12)?;
                let pool = r.byte(13)?;
                let handle = r.word(16)?;
                let desc = bundle.dag(dag).ok_or(LoadError::InvalidExprDagTopology)?;
                if desc.owner != id
                    || desc.kind != kind
                    || desc.result_ty != ty
                    || desc.taint != taint
                    || bundle.string(name).is_none()
                    || r.short(14)? != 0
                    || pool > 5
                    || (pool == 0 && handle != 0)
                {
                    return Err(INVALID);
                }
                let slot = r.short(8)?;
                Ok(Binding {
                    name,
                    dag,
                    slot: (slot != u16::MAX).then_some(slot),
                    taint,
                    pool,
                    handle,
                })
            })
            .collect::<Result<_, _>>()?;
        let mut owner = Self {
            id,
            name,
            record_bytes,
            records,
            bindings,
            outputs,
            motion: BTreeMap::new(),
            frames: Vec::new(),
            repeated_loop_headers: BTreeSet::new(),
            words,
        };
        let mut loop_headers = BTreeSet::new();
        for record in &owner.records {
            match record.tag {
                STATE => {
                    for binding in owner.refs(record) {
                        owner.state_type(bundle, record, binding).ok_or(INVALID)?;
                    }
                }
                FOR => {
                    let &[_, _, _, _, _, lo, hi] = owner.payload(record) else {
                        return Err(INVALID);
                    };
                    let header = u64::from(lo) | u64::from(hi) << 32;
                    if !loop_headers.insert(header) {
                        owner.repeated_loop_headers.insert(header);
                    }
                }
                _ => {}
            }
        }
        Ok(owner)
    }

    fn named(
        bundle: &FretBundle,
        reader: &mut Reader<'_>,
        role: BundleRole,
        skin: bool,
    ) -> Result<Self, LoadError> {
        let record = reader.record(12)?;
        let kind = match (role, skin, record.byte(2)?) {
            (BundleRole::App, false, 0) => DagOwnerKind::AppComponent,
            (BundleRole::App, true, 1) => DagOwnerKind::AppSkin,
            (BundleRole::Mod, true, 3) => DagOwnerKind::ModSkin,
            _ => return Err(INVALID),
        };
        let name = record.word(4)?;
        if record.byte(3)? != 0 || bundle.string(name).is_none() {
            return Err(INVALID);
        }
        Self::read(
            bundle,
            reader,
            record.short(0)?,
            name,
            kind,
            record.count(8)?,
        )
    }

    pub(super) fn children(&self, index: usize) -> impl Iterator<Item = (usize, &Record)> {
        let (mut next, end) = self
            .records
            .get(index)
            .map_or((0, 0), |r| (index + 1, r.end));
        std::iter::from_fn(move || {
            let current = next;
            let child = self.records.get(current).filter(|_| current < end)?;
            next = child.end;
            Some((current, child))
        })
    }

    pub(super) fn refs(&self, record: &Record) -> impl Iterator<Item = Binding> + '_ {
        self.words
            .get(record.refs.clone())
            .into_iter()
            .flatten()
            .filter_map(|&id| self.bindings.get(id as usize).copied())
    }

    pub(super) fn payload(&self, record: &Record) -> &[u32] {
        self.words.get(record.payload.clone()).unwrap_or_default()
    }

    pub(super) fn state_type(
        &self,
        bundle: &FretBundle,
        record: &Record,
        binding: Binding,
    ) -> Option<u16> {
        let initializer = bundle.dag(binding.dag)?.result_ty;
        let ty = match self.payload(record) {
            [] => initializer,
            &[ty] => u16::try_from(ty).ok()?,
            _ => return None,
        };
        (bundle.taint(ty).is_some() && fret_loader::type_assignable_to_slot(initializer, ty))
            .then_some(ty)
    }

    pub(super) fn directive_bindings(&self, index: usize) -> impl Iterator<Item = Binding> + '_ {
        self.children(index)
            .filter(|(_, record)| record.tag == DIRECTIVE_PAYLOAD)
            .flat_map(|(payload, _)| self.children(payload))
            .flat_map(|(_, record)| self.refs(record))
    }

    fn link_motion(
        &mut self,
        bundle: &FretBundle,
        mut track: MotionTrack,
    ) -> Result<(), LoadError> {
        let record = self.records.get(track.record).ok_or(INVALID)?;
        if track.flags & MOTION_CHOREOGRAPHY != 0 {
            if record.tag != TRACK
                || bundle.header().role != BundleRole::App
                || track.key == 0
                || track.transition() != (track.frames == u16::MAX)
                || track.iterations != 1.0
                || track.flags & MOTION_INFINITE != 0
                || track.restart_dag != NO_REF
                || self.motion.insert(track.record, track).is_some()
            {
                return Err(INVALID);
            }
            return Ok(());
        }
        let directive = if track.transition() {
            "transition"
        } else {
            "animation"
        };
        if record.tag != DIRECTIVE_ATTACHMENT || bundle.string(record.symbol) != Some(directive) {
            return Err(INVALID);
        }
        for (dag, name) in [
            (track.duration_dag, "duration"),
            (track.delay_dag, "delay"),
            (track.iterations_dag, "iterations"),
            (track.curve_dag, "curve"),
            (track.restart_dag, "restart"),
        ] {
            if dag != NO_REF
                && !self.directive_bindings(track.record).any(|binding| {
                    binding.dag == dag
                        && binding.taint == TAINT_PUBLIC
                        && bundle
                            .string(binding.name)
                            .and_then(|name| name.strip_prefix('@'))
                            .and_then(|name| name.split_once(':'))
                            == Some((directive, name))
                })
            {
                return Err(INVALID);
            }
        }
        if !track.transition() {
            let name = self
                .directive_bindings(track.record)
                .find(|binding| {
                    binding.taint == TAINT_PUBLIC
                        && bundle.string(binding.name) == Some("@animation:track")
                })
                .and_then(|binding| literal_text(bundle, binding.dag))
                .filter(|name| !name.is_empty() && blake3_64(name.as_bytes()) == track.key)
                .ok_or(INVALID)?;
            track.name = Some(SmolStr::new(name));
        }
        if track.key == 0
            || track.transition() != (track.frames == u16::MAX)
            || self.motion.insert(track.record, track).is_some()
        {
            return Err(INVALID);
        }
        Ok(())
    }
}

pub(super) fn literal(bundle: &FretBundle, id: u32) -> Option<crate::runtime::bundle::Constant> {
    let dag = bundle.dag(id)?;
    let [[OP_CONST_SCALAR, _, lo, hi, ..]] = dag.ops.as_chunks::<8>().0 else {
        return None;
    };
    bundle.constant(
        dag.const_base
            .checked_add(u32::from(u16::from_le_bytes([*lo, *hi])))?,
    )
}

pub(super) fn literal_text(bundle: &FretBundle, id: u32) -> Option<&str> {
    let ConstantValue::String(text) = literal(bundle, id)?.value else {
        return None;
    };
    let offset = text.byte_offset();
    str::from_utf8(
        bundle
            .text_bytes()
            .get(offset..offset.checked_add(text.len as usize)?)?,
    )
    .ok()
}

#[derive(Debug)]
#[cfg_attr(test, derive(PartialEq))]
pub(super) struct MotionTrack {
    pub(super) duration_ms: f32,
    pub(super) delay_ms: f32,
    pub(super) iterations: f32,
    pub(super) flags: u16,
    pub(super) key: u64,
    pub(super) frames: u16,
    pub(super) record: usize,
    pub(super) duration_dag: u32,
    pub(super) delay_dag: u32,
    pub(super) iterations_dag: u32,
    pub(super) curve_dag: u32,
    pub(super) restart_dag: u32,
    pub(super) name: Option<SmolStr>,
}

impl MotionTrack {
    pub(super) fn choreography(&self) -> bool {
        self.flags & MOTION_CHOREOGRAPHY != 0
    }

    pub(super) fn transition(&self) -> bool {
        self.flags & MOTION_TRANSITION != 0
    }

    pub(super) fn exiting(&self) -> bool {
        self.flags & MOTION_EXIT != 0
    }
}

#[derive(Debug)]
#[cfg_attr(test, derive(PartialEq))]
pub(super) struct KeyframePoint {
    pub(super) record: usize,
    pub(super) position: f32,
}

#[derive(Debug)]
#[cfg_attr(test, derive(PartialEq))]
pub(super) struct Skin {
    pub(super) owner: u16,
    pub(super) parameters: Vec<SkinParameter>,
    pseudo_mask: u16,
    rows: Vec<BTreeMap<u32, bool>>,
    entries: Vec<u16>,
}

#[derive(Debug)]
#[cfg_attr(test, derive(PartialEq))]
pub(super) struct SkinParameter {
    pub(super) slot: u16,
    pub(super) ty: u16,
    cases: u16,
}

impl Skin {
    pub(super) fn row(
        &self,
        values: &[(u16, crate::UiValue)],
        pseudo: u16,
    ) -> Option<&BTreeMap<u32, bool>> {
        let mut variant = 0;
        let mut stride = 1;
        for parameter in &self.parameters {
            let (_, value) = values.iter().find(|(slot, _)| *slot == parameter.slot)?;
            let ordinal = match value {
                crate::UiValue::Bool(value) => u16::from(*value),
                crate::UiValue::U64(value) => u16::try_from(*value).ok()?,
                crate::UiValue::Null if parameter.ty & fret_loader::NULLABLE_TYPE_BIT != 0 => {
                    parameter.cases - 1
                }
                _ => return None,
            };
            if ordinal >= parameter.cases {
                return None;
            }
            variant += usize::from(ordinal) * stride;
            stride *= usize::from(parameter.cases);
        }
        let mut mask = self.pseudo_mask;
        let mut state = 0;
        let mut bit = 1;
        while mask != 0 {
            let lowest = mask.isolate_lowest_one();
            if pseudo & lowest != 0 {
                state |= bit;
            }
            mask ^= lowest;
            bit <<= 1;
        }
        let &row = self.entries.get(variant * bit + state)?;
        self.rows.get(usize::from(row))
    }
}

#[derive(Debug)]
#[cfg_attr(test, derive(PartialEq))]
pub(super) struct Templates {
    pub(super) symbol_limit: u32,
    pub(super) owners: BTreeMap<u16, Owner>,
    pub(super) entries: BTreeMap<SmolStr, u16>,
    pub(super) caps: BTreeMap<(u64, u64), u8>,
    pub(super) survivors: BTreeMap<(u16, u64, u64), u16>,
    pub(super) globals: Vec<u16>,
    pub(super) skins: BTreeMap<u32, Skin>,
    pub(super) skin_luts: u32,
    pub(super) keyframes: u32,
    pub(super) tracks: u32,
}

impl Templates {
    pub(super) fn same_style_sites(&self, other: &Self) -> bool {
        self.skin_luts == other.skin_luts
            && self.keyframes == other.keyframes
            && self.tracks == other.tracks
            && self.owners.len() == other.owners.len()
            && self
                .owners
                .iter()
                .zip(&other.owners)
                .all(|((id, left), (next_id, right))| {
                    id == next_id
                        && left.name == right.name
                        && (left.records[0].tag == COMPONENT
                            || (left.records == right.records
                                && left.words == right.words
                                && left.bindings == right.bindings))
                        && left.motion.len() == right.motion.len()
                        && left.motion.iter().zip(&right.motion).all(
                            |((site, before), (next, after))| {
                                site == next
                                    && before.flags == after.flags
                                    && before.key == after.key
                                    && before.frames == after.frames
                                    && before.duration_dag == after.duration_dag
                                    && before.delay_dag == after.delay_dag
                                    && before.iterations_dag == after.iterations_dag
                                    && before.curve_dag == after.curve_dag
                                    && before.restart_dag == after.restart_dag
                            },
                        )
                })
    }

    pub(super) fn read(bundle: &FretBundle) -> Result<Self, LoadError> {
        let mut rom = Self {
            symbol_limit: 0,
            owners: BTreeMap::new(),
            entries: BTreeMap::new(),
            caps: BTreeMap::new(),
            survivors: BTreeMap::new(),
            globals: Vec::new(),
            skins: BTreeMap::new(),
            skin_luts: 0,
            keyframes: 0,
            tracks: 0,
        };
        if let Some(section) = bundle.section(SectionKind::TemplateRom) {
            let mut reader = Reader::new(section);
            let header = reader.record(16)?;
            for _ in 0..header.count(0)? {
                let owner = Owner::named(bundle, &mut reader, BundleRole::App, false)?;
                if owner.records.first().is_none_or(|r| r.tag != COMPONENT) {
                    return Err(INVALID);
                }
                for &id in owner.payload(&owner.records[0]) {
                    let name = bundle
                        .string(id)
                        .filter(|name| !name.is_empty())
                        .ok_or(INVALID)?;
                    if rom.entries.insert(name.into(), owner.id).is_some() {
                        return Err(INVALID);
                    }
                }
                rom.insert(owner)?;
            }
            for bytes in reader.take(header.count(4)?, 24)?.0.as_chunks::<24>().0 {
                let r = SafeBytes(bytes);
                let caps = r.byte(16)?;
                if !r.is_all_zero(17, 24)
                    || rom.caps.insert((r.quad(0)?, r.quad(8)?), caps).is_some()
                {
                    return Err(INVALID);
                }
            }
            for raw in reader.take(header.count(8)?, 24)?.0.as_chunks::<24>().0 {
                let r = SafeBytes(raw);
                if !r.is_all_zero(20, 24)
                    || rom
                        .survivors
                        .insert((r.short(16)?, r.quad(0)?, r.quad(8)?), r.short(18)?)
                        .is_some()
                {
                    return Err(INVALID);
                }
            }
            for _ in 0..header.count(12)? {
                let owner = Owner::named(bundle, &mut reader, BundleRole::App, false)?;
                rom.globals.push(owner.id);
                rom.insert(owner)?;
            }
            // The compiler emits dependencies before their use, even when a
            // declaration appears later in source or in another module.
            rom.globals.sort_unstable_by_key(|id| {
                let owner = &rom.owners[id];
                owner
                    .refs(&owner.records[0])
                    .next()
                    .map(|binding| binding.dag)
            });
            reader.done()?;
            for (&(owner, _, _), &slot) in &rom.survivors {
                let owner = rom.owners.get(&owner).ok_or(INVALID)?;
                if !owner
                    .records
                    .iter()
                    .filter(|record| record.tag == STATE)
                    .flat_map(|record| owner.refs(record))
                    .any(|binding| binding.slot == Some(slot))
                {
                    return Err(INVALID);
                }
            }
        }
        if let Some(section) = bundle.section(SectionKind::SkinAndKeyframe) {
            let mut reader = Reader::new(section);
            let header = reader.record(16)?;
            for _ in 0..header.count(0)? {
                let owner = Owner::named(bundle, &mut reader, bundle.header().role, true)?;
                rom.insert(owner)?;
            }
            rom.tracks = header.word(4)?;
            for track in read_tracks(&mut reader, header.count(4)?, bundle.header().role)? {
                let (id, track) = track?;
                if !track.transition()
                    && rom
                        .owners
                        .get(&track.frames)
                        .and_then(|owner| owner.records.first())
                        .is_none_or(|record| record.tag != KEYFRAMES)
                {
                    return Err(INVALID);
                }
                rom.owners
                    .get_mut(&id)
                    .ok_or(INVALID)?
                    .link_motion(bundle, track)?;
            }
            rom.keyframes = header.word(8)?;
            for raw in reader.take(header.count(8)?, 12)?.0.as_chunks::<12>().0 {
                let r = SafeBytes(raw);
                let position = r.f32_le(8).ok_or(INVALID)?;
                let emits = r.short(2)?;
                let record = r.count(4)?;
                let owner = rom.owners.get_mut(&r.short(0)?).ok_or(INVALID)?;
                if owner
                    .records
                    .first()
                    .is_none_or(|record| record.tag != KEYFRAMES)
                    || owner
                        .records
                        .get(record)
                        .is_none_or(|record| record.tag != FRAME)
                {
                    return Err(INVALID);
                }
                if !(0.0..=1.0).contains(&position)
                    || emits
                        != u16::from(owner.children(record).any(|(_, record)| record.tag == EMIT))
                    || emits > u16::from(bundle.header().role == BundleRole::App)
                {
                    return Err(LoadError::ModPolicyOrBoundsViolation);
                }
                if owner
                    .frames
                    .last()
                    .is_some_and(|old| (old.position, old.record) >= (position, record))
                {
                    return Err(INVALID);
                }
                owner.frames.push(KeyframePoint { record, position });
            }
            for owner in rom.owners.values().filter(|owner| {
                owner
                    .records
                    .first()
                    .is_some_and(|record| record.tag == SKIN)
            }) {
                for track in owner.motion.values().filter(|track| !track.transition()) {
                    let frames = rom.owners.get(&track.frames).ok_or(INVALID)?;
                    if frames.frames.iter().any(|point| {
                        frames
                            .children(point.record)
                            .any(|(_, record)| record.tag == EMIT)
                    }) {
                        return Err(LoadError::ModPolicyOrBoundsViolation);
                    }
                }
            }
            rom.skin_luts = header.word(12)?;
            for _ in 0..rom.skin_luts {
                let lut = reader.record(16)?;
                let variants = lut.short(4)?;
                let pseudo_mask = lut.short(2)?;
                let entry_count = usize::from(lut.short(10)?);
                let row_count = usize::from(lut.short(8)?);
                if !(1..=64).contains(&variants)
                    || pseudo_mask >= (1 << 15)
                    || entry_count > 512
                    || entry_count != usize::from(variants) << pseudo_mask.count_ones()
                    || row_count > entry_count
                {
                    return Err(INVALID);
                }
                let owner = lut.short(0)?;
                if rom
                    .owners
                    .get(&owner)
                    .and_then(|o| o.records.first())
                    .is_none_or(|r| r.tag != SKIN)
                {
                    return Err(INVALID);
                }
                let mut product = 1u16;
                let mut parameters = Vec::new();
                for raw in reader
                    .take(usize::from(lut.short(6)?), 8)?
                    .0
                    .as_chunks::<8>()
                    .0
                {
                    let parameter = SafeBytes(raw);
                    let slot = parameter.short(0)?;
                    let ty = parameter.short(2)?;
                    let cases = parameter.short(4)?;
                    let base = ty & !fret_loader::NULLABLE_TYPE_BIT;
                    let present = if base == fret_loader::TY_BOOL_ID {
                        2
                    } else if bundle.nominal_kind(base) == Some(fret_loader::NominalTypeKind::Enum)
                    {
                        let count = bundle
                            .child_count(base)
                            .filter(|&count| count <= 64)
                            .ok_or(INVALID)?;
                        if (0..count).any(|index| bundle.child_type(base, index).is_some()) {
                            return Err(INVALID);
                        }
                        count
                    } else {
                        return Err(INVALID);
                    };
                    if present == 0
                        || cases != present + u16::from(base != ty)
                        || parameter.short(6)? != 0
                    {
                        return Err(INVALID);
                    }
                    product = product
                        .checked_mul(cases)
                        .filter(|&n| n <= variants)
                        .ok_or(INVALID)?;
                    parameters.push(SkinParameter { slot, ty, cases });
                }
                if product != variants {
                    return Err(INVALID);
                }
                let mut rows = Vec::with_capacity(row_count);
                for _ in 0..row_count {
                    let guards = reader.record(4)?.count(0)?;
                    let mut row = BTreeMap::new();
                    for raw in reader.take(guards, 8)?.0.as_chunks::<8>().0 {
                        let guard = SafeBytes(raw);
                        let id = guard.word(0)?;
                        let evaluate = guard.word(4)?;
                        if evaluate > 1
                            || bundle.dag(id).is_none_or(|dag| {
                                dag.owner != owner || dag.result_ty != fret_loader::TY_BOOL_ID
                            })
                            || row.insert(id, evaluate != 0).is_some()
                        {
                            return Err(INVALID);
                        }
                    }
                    rows.push(row);
                }
                let mut entries = Vec::with_capacity(entry_count);
                for &index in reader.take(entry_count, 2)?.0.as_chunks::<2>().0 {
                    let index = u16::from_le_bytes(index);
                    if usize::from(index) >= row_count {
                        return Err(INVALID);
                    }
                    entries.push(index);
                }
                if rom
                    .skins
                    .insert(
                        lut.word(12)?,
                        Skin {
                            owner,
                            parameters,
                            pseudo_mask,
                            rows,
                            entries,
                        },
                    )
                    .is_some()
                {
                    return Err(INVALID);
                }
            }
            reader.done()?;
        }
        rom.symbol_limit = rom.owners.values().fold(0, |limit, owner| {
            let symbols = std::iter::once(owner.name)
                .chain(owner.bindings.iter().map(|binding| binding.name))
                .chain(owner.records.iter().flat_map(|record| {
                    let payload = owner.payload(record);
                    let symbols = match record.tag {
                        COMPONENT | PART | EXPORT_PART => payload.iter().step_by(1),
                        EVENT => payload.iter().step_by(2),
                        EMIT if record.flags == 2 => {
                            payload.get(2..).unwrap_or_default().iter().step_by(3)
                        }
                        NODE if record.flags & NODE_TEXT == 0 => payload
                            .get(usize::from(record.flags & NODE_COMPONENT != 0)..)
                            .unwrap_or_default()
                            .iter()
                            .step_by(3),
                        _ => [].iter().step_by(1),
                    };
                    [record.symbol, record.handle]
                        .into_iter()
                        .chain(symbols.copied())
                }));
            symbols
                .filter(|&id| id != NO_REF)
                .max()
                .map_or(limit, |id| limit.max(id + 1))
        });
        Ok(rom)
    }

    fn insert(&mut self, owner: Owner) -> Result<(), LoadError> {
        if self.owners.insert(owner.id, owner).is_some() {
            return Err(INVALID);
        }
        Ok(())
    }
}

#[derive(Debug)]
pub(super) struct Override {
    pub(super) part: (u64, u64),
    pub(super) caps: u8,
    pub(super) peak: u8,
    pub(super) guards: BTreeMap<u32, OverrideGuard>,
    pub(super) owner: Owner,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct OverrideGuard {
    required: u16,
    forbidden: u16,
}

impl OverrideGuard {
    pub(super) fn matches(self, pseudo: u16) -> bool {
        pseudo & self.required == self.required && pseudo & self.forbidden == 0
    }
}

pub(super) fn overrides(bundle: &FretBundle) -> Result<Vec<Override>, LoadError> {
    let mut reader = Reader::new(bundle.section(SectionKind::ModOverrides).ok_or(INVALID)?);
    let header = reader.record(16)?;
    if !header.is_all_zero(4, 16) {
        return Err(INVALID);
    }
    let mut out = Vec::new();
    for _ in 0..header.count(0)? {
        let r = reader.record(32)?;
        let caps = r.byte(16)?;
        let peak = r.byte(17)?;
        let tracks = r.count(28)?;
        let owner_id = r.short(18)?;
        if peak > 4 || usize::from(peak) > tracks || (tracks != 0 && peak == 0) {
            return Err(LoadError::ModPolicyOrBoundsViolation);
        }
        let mut guards = BTreeMap::new();
        for b in reader.take(r.count(20)?, 8)?.0.as_chunks::<8>().0 {
            let b = SafeBytes(b);
            let required = b.short(0)?;
            let forbidden = b.short(2)?;
            let dag = b.word(4)?;
            if (required | forbidden) >= (1 << 15)
                || bundle.dag(dag).is_none_or(|dag| {
                    dag.owner != owner_id || dag.result_ty != fret_loader::TY_BOOL_ID
                })
            {
                return Err(INVALID);
            }
            guards.insert(
                dag,
                OverrideGuard {
                    required,
                    forbidden,
                },
            );
        }
        let tracks = read_tracks(&mut reader, tracks, BundleRole::Mod)?;
        let mut owner = Owner::read(
            bundle,
            &mut reader,
            owner_id,
            NO_REF,
            DagOwnerKind::ModOverride,
            r.count(24)?,
        )?;
        if owner
            .records
            .first()
            .is_none_or(|record| record.tag != MOD_PART_BODY)
        {
            return Err(INVALID);
        }
        for track in tracks {
            let (id, track) = track?;
            if id != owner_id {
                return Err(INVALID);
            }
            owner.link_motion(bundle, track)?;
        }
        out.push(Override {
            part: (r.quad(0)?, r.quad(8)?),
            caps,
            peak,
            guards,
            owner,
        });
    }
    reader.done()?;
    Ok(out)
}

fn read_tracks<'a>(
    reader: &mut Reader<'a>,
    count: usize,
    role: BundleRole,
) -> Result<impl Iterator<Item = Result<(u16, MotionTrack), LoadError>> + use<'a>, LoadError> {
    Ok(reader
        .take(count, 52)?
        .0
        .as_chunks::<52>()
        .0
        .iter()
        .map(move |raw| {
            let r = SafeBytes(raw);
            let track = MotionTrack {
                duration_ms: r.f32_le(0).ok_or(INVALID)?,
                delay_ms: r.f32_le(4).ok_or(INVALID)?,
                iterations: r.f32_le(8).ok_or(INVALID)?,
                flags: r.short(12)?,
                key: r.quad(16)?,
                frames: r.short(24)?,
                record: r.count(28)?,
                duration_dag: r.word(32)?,
                delay_dag: r.word(36)?,
                iterations_dag: r.word(40)?,
                curve_dag: r.word(44)?,
                restart_dag: r.word(48)?,
                name: None,
            };
            let phases = MOTION_ENTER | MOTION_EXIT;
            if r.short(26)? != 0
                || track.flags & !0x03ff != 0
                || track.flags & phases == phases
                || ![track.duration_ms, track.delay_ms, track.iterations]
                    .into_iter()
                    .all(f32::is_finite)
            {
                return Err(INVALID);
            }
            if role == BundleRole::Mod {
                fret_loader::verify_mod_motion_timing(
                    track.duration_ms,
                    track.delay_ms,
                    track.iterations,
                    track.exiting(),
                    track.flags & MOTION_INFINITE != 0,
                    track.flags & MOTION_KEEP != 0,
                )?;
            }
            Ok((r.short(14)?, track))
        }))
}
