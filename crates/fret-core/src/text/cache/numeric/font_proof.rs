//! Conservative OpenType checks for reusing one glyph and advance per ASCII character.
//!
//! Consider every lookup, including alternate feature variations. If a sequence lookup can
//! reach this repertoire, use Parley. Fonts with missing or unfamiliar table data also fall back.

use smallvec::SmallVec;

pub(super) fn independent(font: swash::FontRef<'_>, ids: &mut SmallVec<[u16; 32]>) -> Option<()> {
    let table = |tag| font.table(u32::from_be_bytes(tag));
    if [*b"mort", *b"morx", *b"kerx", *b"kern", *b"trak"]
        .into_iter()
        .any(|tag| table(tag).is_some())
    {
        return None;
    }
    if let Some(gsub) = table(*b"GSUB") {
        let lookups = subtables(gsub, 7)?;
        loop {
            let before = ids.len();
            for &(kind, data) in &lookups {
                if kind == 1 {
                    for index in 0..ids.len() {
                        let glyph = ids[index];
                        if let Some(row) = coverage(data.at(2)?, glyph)? {
                            let next = match data.u16(0)? {
                                1 => glyph.wrapping_add(data.u16(4)?),
                                2 if row < data.count(4)? => data.u16(6 + row * 2)?,
                                _ => return None,
                            };
                            if !ids.contains(&next) {
                                if next == 0 || ids.len() >= 128 {
                                    return None;
                                }
                                ids.push(next);
                            }
                        }
                    }
                }
            }
            if ids.len() == before {
                break;
            }
        }
        for (kind, data) in lookups {
            match kind {
                1 => (),
                4 => ligatures_miss(data, ids)?,
                5 | 6 if data.u16(0)? == 3 => context_misses(data, kind == 6, ids)?,
                2..=6 | 8 => coverage_misses(data.at(2)?, ids)?,
                _ => return None,
            }
        }
    }
    if let Some(gpos) = table(*b"GPOS") {
        for (kind, data) in subtables(gpos, 9)? {
            match kind {
                1 => (),
                2 => pair_positions_are_zero(data, ids)?,
                7 | 8 if data.u16(0)? == 3 => context_misses(data, kind == 8, ids)?,
                3..=8 => coverage_misses(data.at(2)?, ids)?,
                _ => return None,
            }
        }
    }
    Some(())
}

#[derive(Clone, Copy)]
struct Table<'a>(&'a [u8]);

impl<'a> Table<'a> {
    fn u16(self, at: usize) -> Option<u16> {
        Some(u16::from_be_bytes(
            self.0.get(at..at.checked_add(2)?)?.try_into().ok()?,
        ))
    }

    fn count(self, at: usize) -> Option<usize> {
        usize::from(self.u16(at)?).into()
    }

    fn at(self, at: usize) -> Option<Self> {
        self.0.get(self.count(at)?..).map(Self)
    }

    fn extension(self) -> Option<(u16, Self)> {
        if self.u16(0)? != 1 {
            return None;
        }
        let start = u32::from_be_bytes(self.0.get(4..8)?.try_into().ok()?) as usize;
        Some((self.u16(2)?, Self(self.0.get(start..)?)))
    }
}

fn subtables(bytes: &[u8], extension: u16) -> Option<Vec<(u16, Table<'_>)>> {
    let table = Table(bytes);
    if table.u16(0)? != 1 {
        return None;
    }
    let lookups = table.at(8)?;
    let mut subtables = Vec::new();
    for index in 0..lookups.count(0)? {
        let lookup = lookups.at(2 + index * 2)?;
        let kind = lookup.u16(0)?;
        for index in 0..lookup.count(4)? {
            if subtables.len() == 4096 {
                return None;
            }
            let data = lookup.at(6 + index * 2)?;
            subtables.push(if kind == extension {
                data.extension()?
            } else {
                (kind, data)
            });
        }
    }
    Some(subtables)
}

fn coverage(table: Table<'_>, glyph: u16) -> Option<Option<usize>> {
    match table.u16(0)? {
        1 => {
            for index in 0..table.count(2)? {
                if table.u16(4 + index * 2)? == glyph {
                    return Some(Some(index));
                }
            }
        }
        2 => {
            for index in 0..table.count(2)? {
                let at = 4 + index * 6;
                let start = table.u16(at)?;
                if (start..=table.u16(at + 2)?).contains(&glyph) {
                    return Some(Some(table.count(at + 4)? + usize::from(glyph - start)));
                }
            }
        }
        _ => return None,
    }
    Some(None)
}

fn coverage_misses(table: Table<'_>, ids: &[u16]) -> Option<()> {
    for &glyph in ids {
        if coverage(table, glyph)?.is_some() {
            return None;
        }
    }
    Some(())
}

fn context_misses(data: Table<'_>, chaining: bool, ids: &[u16]) -> Option<()> {
    // Format 3 names a coverage for every glyph in the rule. A rule cannot match when
    // any one of these coverages has an empty intersection with the repertoire.
    let mut start = if chaining { 2 } else { 4 };
    let groups = if chaining { 3 } else { 1 };
    for _ in 0..groups {
        let count = data.count(if chaining { start } else { 2 })?;
        start += 2;
        for index in 0..count {
            let table = data.at(start + index * 2)?;
            let mut matches = false;
            for &glyph in ids {
                matches |= coverage(table, glyph)?.is_some();
            }
            if !matches {
                return Some(());
            }
        }
        start += count * 2;
    }
    None
}

fn ligatures_miss(data: Table<'_>, ids: &[u16]) -> Option<()> {
    if data.u16(0)? != 1 {
        return None;
    }
    for &glyph in ids {
        let Some(row) = coverage(data.at(2)?, glyph)? else {
            continue;
        };
        if row >= data.count(4)? {
            return None;
        }
        let set = data.at(6 + row * 2)?;
        for index in 0..set.count(0)? {
            let ligature = set.at(2 + index * 2)?;
            let count = ligature.count(2)?;
            let mut matches = true;
            for component in 1..count {
                matches &= ids.contains(&ligature.u16(2 + component * 2)?);
            }
            if matches {
                return None;
            }
        }
    }
    Some(())
}

fn pair_positions_are_zero(data: Table<'_>, ids: &[u16]) -> Option<()> {
    let formats = data.u16(4)? | data.u16(6)?;
    if formats & !0xff != 0 {
        return None;
    }
    let stride = (data.u16(4)?.count_ones() + data.u16(6)?.count_ones()) as usize * 2;
    for &glyph in ids {
        let Some(row) = coverage(data.at(2)?, glyph)? else {
            continue;
        };
        match data.u16(0)? {
            1 if row < data.count(8)? => {
                let pairs = data.at(10 + row * 2)?;
                for index in 0..pairs.count(0)? {
                    let at = 2 + index * (stride + 2);
                    if ids.contains(&pairs.u16(at)?) {
                        zero_record(pairs, at + 2, stride)?;
                    }
                }
            }
            2 => {
                let left = class(data.at(8)?, glyph)?;
                let right_count = data.count(14)?;
                if left >= data.count(12)? {
                    return None;
                }
                for &right in ids {
                    let right = class(data.at(10)?, right)?;
                    if right >= right_count {
                        return None;
                    }
                    let cell = left.checked_mul(right_count)?.checked_add(right)?;
                    let at = cell.checked_mul(stride)?.checked_add(16)?;
                    zero_record(data, at, stride)?;
                }
            }
            _ => return None,
        }
    }
    Some(())
}

fn zero_record(data: Table<'_>, at: usize, stride: usize) -> Option<()> {
    data.0
        .get(at..at.checked_add(stride)?)?
        .iter()
        .all(|&byte| byte == 0)
        .then_some(())
}

fn class(data: Table<'_>, glyph: u16) -> Option<usize> {
    match data.u16(0)? {
        1 => {
            if let Some(index) = glyph.checked_sub(data.u16(2)?)
                && usize::from(index) < data.count(4)?
            {
                return data.count(6 + usize::from(index) * 2);
            }
        }
        2 => {
            for row in 0..data.count(2)? {
                let at = 4 + row * 6;
                if (data.u16(at)?..=data.u16(at + 2)?).contains(&glyph) {
                    return data.count(at + 4);
                }
            }
        }
        _ => return None,
    }
    Some(0)
}
