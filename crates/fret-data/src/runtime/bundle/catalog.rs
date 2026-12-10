use fret_loader::{LoadError, SafeBytes};

use super::{CAPACITY, INVALID, symbols::SymbolPool, take};

const MAX_DEPTH: usize = 16;
const MAX_PARTS: usize = 4096;
const MAX_VARIANTS: usize = 128;

#[derive(Clone, Copy)]
pub(super) struct Signature {
    pub(super) args: u16,
    pub(super) inline: u16,
}

#[derive(Default)]
pub(super) struct Catalog(Vec<Signature>);

impl Catalog {
    pub(super) fn decode(
        section: Option<(&[u8], u32)>,
        symbols: &SymbolPool,
        raw_symbols: &[u8],
    ) -> Result<Self, LoadError> {
        let Some((mut records, count)) = section else {
            return Ok(Self::default());
        };
        let header = SafeBytes(take(&mut records, 1, 16).ok_or(INVALID)?);
        if header.u32_le(0) != Some(count)
            || !header.is_all_zero(4, 16)
            || count > u32::from(u16::MAX)
        {
            return Err(INVALID);
        }
        let offsets = take(&mut records, count as usize, 4)
            .ok_or(INVALID)?
            .as_chunks::<4>()
            .0;
        let mut locales = Vec::new();
        locales
            .try_reserve_exact(symbols.locale_count())
            .map_err(|_| CAPACITY)?;
        for id in 1..symbols.locale_count() {
            let id = u16::try_from(id).map_err(|_| INVALID)?;
            locales.push((symbols.locale_id(raw_symbols, id).ok_or(INVALID)?, id));
        }
        locales.sort_unstable_by_key(|&(string_id, _)| string_id);
        let context = CatalogReader {
            symbols,
            raw_symbols,
            locales,
        };
        let mut signatures = Vec::new();
        signatures
            .try_reserve_exact(offsets.len())
            .map_err(|_| CAPACITY)?;
        let mut cursor = 0usize;
        for (index, &offset) in offsets.iter().enumerate() {
            let end = offsets
                .get(index + 1)
                .map_or(records.len(), |&next| u32::from_le_bytes(next) as usize);
            if u32::from_le_bytes(offset) as usize != cursor {
                return Err(INVALID);
            }
            signatures.push(context.verify_group(records.get(cursor..end).ok_or(INVALID)?)?);
            cursor = end;
        }
        if cursor != records.len() {
            return Err(INVALID);
        }
        Ok(Self(signatures))
    }

    pub(super) fn signature(&self, id: u16) -> Option<Signature> {
        self.0.get(usize::from(id)).copied()
    }
}

struct CatalogReader<'a> {
    symbols: &'a SymbolPool,
    raw_symbols: &'a [u8],
    locales: Vec<(u32, u16)>,
}

impl CatalogReader<'_> {
    fn verify_group(&self, mut remaining: &[u8]) -> Result<Signature, LoadError> {
        let header = SafeBytes(take(&mut remaining, 1, 12).ok_or(INVALID)?);
        let locale_count = header.u16_le(4).ok_or(INVALID)?;
        let args = header.u16_le(6).ok_or(INVALID)?;
        let inline = header.u16_le(8).ok_or(INVALID)?;
        let signature = Signature { args, inline };
        let name_count = usize::from(args) + usize::from(inline);
        if locale_count == 0 || header.u16_le(10) != Some(0) || name_count > MAX_PARTS {
            return Err(INVALID);
        }
        self.string_ref(header.u32_le(0).ok_or(INVALID)?, true)?;
        let names = take(&mut remaining, name_count, 4).ok_or(INVALID)?;
        let mut name_ids = Vec::new();
        name_ids
            .try_reserve_exact(name_count)
            .map_err(|_| CAPACITY)?;
        for &name in names.as_chunks::<4>().0 {
            let name = u32::from_le_bytes(name);
            self.string_ref(name, true)?;
            name_ids.push(name);
        }
        name_ids.sort_unstable();
        if name_ids.windows(2).any(|pair| pair.first() == pair.last()) {
            return Err(INVALID);
        }

        let mut canonical = 0;
        let mut previous = 0;
        let mut used = [false; MAX_PARTS];
        for index in 0..locale_count {
            let row = SafeBytes(take(&mut remaining, 1, 8).ok_or(INVALID)?);
            let id = row.u32_le(0).ok_or(INVALID)?;
            let pos = self
                .locales
                .binary_search_by_key(&id, |&(string_id, _)| string_id)
                .map_err(|_| INVALID)?;
            let &(_, locale) = self.locales.get(pos).ok_or(INVALID)?;
            if index == 0 {
                canonical = locale;
            } else if locale == canonical || locale <= previous {
                return Err(INVALID);
            } else {
                previous = locale;
            }
            let pattern =
                take(&mut remaining, row.u32_le(4).ok_or(INVALID)? as usize, 1).ok_or(INVALID)?;
            let used = used.get_mut(..name_count).ok_or(INVALID)?;
            used.fill(false);
            let mut budget = MAX_PARTS;
            self.verify_pattern(pattern, signature, &mut budget, used, 0)?;
            if used.contains(&false) {
                return Err(INVALID);
            }
        }
        if !remaining.is_empty() {
            return Err(INVALID);
        }
        Ok(signature)
    }

    fn verify_pattern(
        &self,
        mut remaining: &[u8],
        sig: Signature,
        budget: &mut usize,
        used: &mut [bool],
        depth: usize,
    ) -> Result<(), LoadError> {
        let count = usize::from(read_u16(&mut remaining)?);
        if depth > MAX_DEPTH || count == 0 {
            return Err(INVALID);
        }
        *budget = budget.checked_sub(count).ok_or(INVALID)?;
        for _ in 0..count {
            match read_u8(&mut remaining)? {
                0x01 => self.string_ref(read_u32(&mut remaining)?, false)?,
                0x02 => mark(used, read_u16(&mut remaining)?, sig.args, 0)?,
                0x03 => {
                    mark(
                        used,
                        read_u16(&mut remaining)?,
                        sig.inline,
                        usize::from(sig.args),
                    )?;
                    let fallback = read_pattern(&mut remaining)?;
                    if !fallback.is_empty() {
                        self.verify_pattern(fallback, sig, budget, used, depth + 1)?;
                    }
                }
                0x04 => {
                    mark(used, read_u16(&mut remaining)?, sig.args, 0)?;
                    let arms = usize::from(read_u16(&mut remaining)?);
                    let default = usize::from(read_u16(&mut remaining)?);
                    if default >= arms || arms > MAX_VARIANTS {
                        return Err(INVALID);
                    }
                    let mut keys = [(0u8, 0u64); MAX_VARIANTS];
                    let keys = keys.get_mut(..arms).ok_or(INVALID)?;
                    for key in keys.iter_mut() {
                        *key = match read_u8(&mut remaining)? {
                            0 => {
                                let label = read_u32(&mut remaining)?;
                                self.string_ref(label, true)?;
                                (0, u64::from(label))
                            }
                            1 => {
                                let bits = SafeBytes(take(&mut remaining, 1, 8).ok_or(INVALID)?)
                                    .u64_le(0)
                                    .ok_or(INVALID)?;
                                if !f64::from_bits(bits).is_finite() {
                                    return Err(INVALID);
                                }
                                (1, bits)
                            }
                            _ => return Err(INVALID),
                        };
                        self.verify_pattern(
                            read_pattern(&mut remaining)?,
                            sig,
                            budget,
                            used,
                            depth + 1,
                        )?;
                    }
                    keys.sort_unstable();
                    if keys.windows(2).any(|pair| pair.first() == pair.last()) {
                        return Err(INVALID);
                    }
                }
                _ => return Err(INVALID),
            }
        }
        if !remaining.is_empty() {
            return Err(INVALID);
        }
        Ok(())
    }

    fn string_ref(&self, id: u32, nonempty: bool) -> Result<(), LoadError> {
        let text = self.symbols.str_ref(self.raw_symbols, id).ok_or(INVALID)?;
        if nonempty && text.len == 0 {
            Err(INVALID)
        } else {
            Ok(())
        }
    }
}

fn mark(used: &mut [bool], id: u16, count: u16, offset: usize) -> Result<(), LoadError> {
    if id >= count {
        return Err(INVALID);
    }
    *used.get_mut(offset + usize::from(id)).ok_or(INVALID)? = true;
    Ok(())
}

fn read_u8(remaining: &mut &[u8]) -> Result<u8, LoadError> {
    take(remaining, 1, 1)
        .and_then(|bytes| bytes.first().copied())
        .ok_or(INVALID)
}

fn read_u16(remaining: &mut &[u8]) -> Result<u16, LoadError> {
    SafeBytes(take(remaining, 1, 2).ok_or(INVALID)?)
        .u16_le(0)
        .ok_or(INVALID)
}

fn read_u32(remaining: &mut &[u8]) -> Result<u32, LoadError> {
    SafeBytes(take(remaining, 1, 4).ok_or(INVALID)?)
        .u32_le(0)
        .ok_or(INVALID)
}

fn read_pattern<'a>(remaining: &mut &'a [u8]) -> Result<&'a [u8], LoadError> {
    let len = read_u32(remaining)? as usize;
    take(remaining, len, 1).ok_or(INVALID)
}
