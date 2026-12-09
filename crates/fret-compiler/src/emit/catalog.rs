//! App-only `0x0C` message programs. The frozen envelope defines the section kind and role.
//!
//! The payload begins with a 16-byte header containing the `u32` group count and twelve zero
//! bytes. The following `u32` directory contains offsets relative to the end of the directory.
//! A group's directory ordinal is its `OP_LOAD_I18N` operand. Each group has a `u32` key string
//! ID, `u16` locale/argument/inline counts and a reserved zero `u16`. Its ordered argument names
//! and then inline names are `u32` string IDs. This order is also the field order of each operand
//! record supplied by the caller.
//!
//! Locale rows start with a `u32` locale string ID and a `u32` byte length followed by a pattern.
//! The first row is canonical. Translation rows follow in UTF-8 locale order. Each pattern starts
//! with its `u16` instruction count. Select arms and nonempty inline fallbacks are length-prefixed
//! nested patterns. All integers are little-endian, and a zero inline fallback length denotes an
//! empty fallback. Text and select labels reference the shared string pool.
//!
//! Instructions are text `01 + string_id:u32`, argument `02 + field:u16`, inline
//! `03 + field:u16 + byte_len:u32 + fallback`, and select
//! `04 + field:u16 + arm_count:u16 + default_arm:u16 + arms`. Each arm is a key tag (`0` for
//! `string_id:u32`, `1` for `f64_bits:u64`) and a length-prefixed pattern.
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::collections::{BTreeMap, BTreeSet};

use fret_loader::{LoadError, SectionKind};

use super::{CAPACITY, INVALID, Section, Strings, count};
use crate::typecheck::i18n::{MAX_MESSAGE_GROUPS, MessageGroup, Part, Pattern, VariantKey};

const TEXT: u8 = 0x01;
const ARGUMENT: u8 = 0x02;
const INLINE: u8 = 0x03;
const SELECT: u8 = 0x04;
const SELECT_NAME: u8 = 0;
const SELECT_NUMBER: u8 = 1;

/// Encodes declared groups in the order used by localization DAG operands.
pub(super) fn encode(groups: &[MessageGroup], strings: &mut Strings) -> Result<Section, LoadError> {
    if groups.len() > MAX_MESSAGE_GROUPS {
        return Err(CAPACITY);
    }
    let group_count = count(groups.len())?;
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&group_count.to_le_bytes());
    bytes.extend_from_slice(&[0; 12]);
    let mut records = Vec::new();
    for group in groups {
        bytes.extend_from_slice(&count(records.len())?.to_le_bytes());
        encode_group(group, strings, &mut records)?;
    }
    count(bytes.len().checked_add(records.len()).ok_or(CAPACITY)?)?;
    bytes.extend(records);
    Ok(Section {
        kind: SectionKind::I18nCatalog,
        count: group_count,
        bytes,
    })
}

#[derive(Clone, Copy)]
enum Slot {
    Argument(u16),
    Inline(u16),
}

fn encode_group(
    group: &MessageGroup,
    strings: &mut Strings,
    bytes: &mut Vec<u8>,
) -> Result<(), LoadError> {
    let inline = group.inline_names();
    let canonical = &group.canonical;
    let args: BTreeSet<_> = canonical.variables.difference(inline).cloned().collect();
    if group.canonical_locale.is_empty()
        || group.translations.contains_key(&group.canonical_locale)
        || !group.matches_arguments(&args, inline)
        || group
            .translations
            .values()
            .any(|translation| !canonical.same_signature(translation))
    {
        return Err(INVALID);
    }
    strings.encode_id(&group.key, bytes)?;
    let locale_count = group.translations.len().checked_add(1).ok_or(CAPACITY)?;
    for len in [locale_count, args.len(), inline.len()] {
        bytes.extend_from_slice(&short_count(len)?.to_le_bytes());
    }
    bytes.extend_from_slice(&[0; 2]);
    let mut slots = BTreeMap::new();
    for (names, slot) in [
        (&args, Slot::Argument as fn(u16) -> Slot),
        (inline, Slot::Inline),
    ] {
        for (index, name) in names.iter().enumerate() {
            strings.encode_id(name, bytes)?;
            slots.insert(name.as_str(), slot(short_count(index)?));
        }
    }
    for (locale, pattern) in std::iter::once((group.canonical_locale.as_str(), &canonical.pattern))
        .chain(
            group
                .translations
                .iter()
                .map(|(locale, message)| (locale.as_str(), &message.pattern)),
        )
    {
        if locale.is_empty() || pattern.parts().is_empty() {
            return Err(INVALID);
        }
        strings.encode_id(locale, bytes)?;
        encode_sized_pattern(pattern, &slots, strings, bytes)?;
    }
    Ok(())
}

fn short_count(len: usize) -> Result<u16, LoadError> {
    u16::try_from(len).map_err(|_| CAPACITY)
}

fn encode_sized_pattern(
    pattern: &Pattern,
    slots: &BTreeMap<&str, Slot>,
    strings: &mut Strings,
    bytes: &mut Vec<u8>,
) -> Result<(), LoadError> {
    let length_at = bytes.len();
    bytes.extend_from_slice(&[0; 4]);
    if !pattern.parts().is_empty() {
        let body = bytes.len();
        encode_pattern(pattern, slots, strings, bytes)?;
        let length = count(bytes.len() - body)?;
        bytes
            .get_mut(length_at..body)
            .ok_or(INVALID)?
            .copy_from_slice(&length.to_le_bytes());
    }
    Ok(())
}

fn encode_pattern(
    pattern: &Pattern,
    slots: &BTreeMap<&str, Slot>,
    strings: &mut Strings,
    bytes: &mut Vec<u8>,
) -> Result<(), LoadError> {
    bytes.extend_from_slice(&short_count(pattern.parts().len())?.to_le_bytes());
    for part in pattern.parts() {
        match part {
            Part::Text(text) => {
                bytes.push(TEXT);
                strings.encode_id(text, bytes)?;
            }
            Part::Variable(name) => match slots.get(name.as_str()).ok_or(INVALID)? {
                Slot::Argument(index) => {
                    bytes.push(ARGUMENT);
                    bytes.extend_from_slice(&index.to_le_bytes());
                }
                Slot::Inline(index) => {
                    bytes.push(INLINE);
                    bytes.extend_from_slice(&index.to_le_bytes());
                    bytes.extend_from_slice(&[0; 4]);
                }
            },
            Part::Inline { slot, fallback } => {
                let Some(Slot::Inline(index)) = slots.get(slot.as_str()) else {
                    return Err(INVALID);
                };
                bytes.push(INLINE);
                bytes.extend_from_slice(&index.to_le_bytes());
                encode_sized_pattern(fallback, slots, strings, bytes)?;
            }
            Part::Select {
                selector,
                variants,
                default,
            } => {
                let Some(Slot::Argument(index)) = slots.get(selector.as_str()) else {
                    return Err(INVALID);
                };
                if usize::from(*default) >= variants.len() {
                    return Err(INVALID);
                }
                bytes.push(SELECT);
                for field in [*index, short_count(variants.len())?, *default] {
                    bytes.extend_from_slice(&field.to_le_bytes());
                }
                for variant in variants {
                    match &variant.key {
                        VariantKey::Name(name) => {
                            bytes.push(SELECT_NAME);
                            strings.encode_id(name, bytes)?;
                        }
                        VariantKey::Number(bits) => {
                            bytes.push(SELECT_NUMBER);
                            bytes.extend_from_slice(&bits.to_le_bytes());
                        }
                    }
                    encode_sized_pattern(&variant.pattern, slots, strings, bytes)?;
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]
mod tests {
    use fret_loader::SafeBytes;

    use super::*;
    use crate::typecheck::i18n::{ParsedMessage, parse_catalog};

    fn message(key: &str, value: &str) -> ParsedMessage {
        parse_catalog("en.ftl", &format!("{key} = {value}"))
            .unwrap()
            .remove(key)
            .unwrap()
    }

    fn group(key: &str, value: &str) -> MessageGroup {
        MessageGroup::new(key.to_owned(), "en".to_owned(), message(key, value))
    }

    fn string_at<'a>(strings: &'a Strings, bytes: &SafeBytes<'_>, offset: usize) -> &'a str {
        &strings.values[bytes.u32_le(offset).unwrap() as usize]
    }

    fn locale_at<'a>(bytes: &SafeBytes<'a>, offset: usize) -> (SafeBytes<'a>, usize) {
        let len = bytes.u32_le(offset + 4).unwrap() as usize;
        (
            SafeBytes(bytes.slice(offset + 8, len).unwrap()),
            offset + 8 + len,
        )
    }

    #[test]
    fn keeps_each_groups_translations_with_its_canonical_ordinal() {
        let key = "hud.hold";
        let mut app = group(key, "Hold { $key } to charge { $ability }.");
        app.translations
            .insert("fr".into(), message(key, "{ $ability } : { $key }"));
        app.translations
            .insert("de".into(), message(key, "{ $key } halten: { $ability }"));
        assert!(app.bind_arguments(&["ability".to_owned()].into(), &["key".to_owned()].into()));
        let dependency = group(key, "Library text");
        let groups = [app, dependency];
        let mut strings = Strings::default();
        let section = encode(&groups, &mut strings).unwrap();
        assert_eq!(section.kind, SectionKind::I18nCatalog);
        assert_eq!(section.count, 2);
        let bytes = SafeBytes(&section.bytes);
        assert_eq!(bytes.u32_le(0), Some(2));
        assert_eq!(bytes.slice(4, 12), Some([0; 12].as_slice()));

        assert_eq!(bytes.u32_le(16), Some(0));
        let first = 24;
        let second = first + bytes.u32_le(20).unwrap() as usize;
        assert_eq!(string_at(&strings, &bytes, first), key);
        assert_eq!(string_at(&strings, &bytes, second), key);
        assert_eq!(bytes.u16_le(first + 4), Some(3));
        assert_eq!(bytes.u16_le(second + 4), Some(1));
        assert_eq!(bytes.u16_le(first + 6), Some(1));
        assert_eq!(bytes.u16_le(first + 8), Some(1));
        assert_eq!(string_at(&strings, &bytes, first + 12), "ability");
        assert_eq!(string_at(&strings, &bytes, first + 16), "key");

        let canonical = first + 20;
        assert_eq!(string_at(&strings, &bytes, canonical), "en");
        let (program, translation) = locale_at(&bytes, canonical);
        assert_eq!(program.u16_le(0), Some(5));
        assert_eq!(program.u8_at(2), Some(TEXT));
        assert_eq!(string_at(&strings, &program, 3), "Hold ");
        assert_eq!(program.u8_at(7), Some(INLINE));
        assert_eq!(program.u16_le(8), Some(0));
        assert_eq!(program.u32_le(10), Some(0));
        assert_eq!(program.u8_at(19), Some(ARGUMENT));

        assert_eq!(string_at(&strings, &bytes, translation), "de");
        let (_, translation) = locale_at(&bytes, translation);
        assert_eq!(string_at(&strings, &bytes, translation), "fr");
        let (_, next_group) = locale_at(&bytes, translation);
        assert_eq!(next_group, second);
        let (program, end) = locale_at(&bytes, second + 12);
        assert_eq!(end, section.bytes.len());
        assert_eq!(program.u16_le(0), Some(1));
        assert_eq!(string_at(&strings, &program, 3), "Library text");

        assert!(strings.values.iter().all(|value| !value.contains("{ $")));
        let mut next_strings = Strings::default();
        let next = encode(&groups, &mut next_strings).unwrap();
        assert_eq!(next.bytes, section.bytes);
        assert_eq!(next_strings.values, strings.values);
    }

    #[test]
    fn encodes_select_keys_and_patterns_without_source_syntax() {
        let group = group(
            "amount",
            "{ $n ->\n    [-1.5] Negative\n   *[other] { $n } units\n}",
        );
        let mut strings = Strings::default();
        let section = encode(&[group], &mut strings).unwrap();
        let (program, end) = locale_at(&SafeBytes(&section.bytes), 36);
        assert_eq!(end, section.bytes.len());
        assert_eq!(program.u16_le(0), Some(1));
        assert_eq!(program.u8_at(2), Some(SELECT));
        assert_eq!(program.u16_le(3), Some(0));
        assert_eq!(program.u16_le(5), Some(2));
        assert_eq!(program.u16_le(7), Some(1));
        assert_eq!(program.u8_at(9), Some(SELECT_NUMBER));
        assert_eq!(program.u64_le(10), Some((-1.5f64).to_bits()));
        assert_eq!(program.u32_le(18), Some(7));
        assert_eq!(string_at(&strings, &program, 25), "Negative");
        assert_eq!(program.u8_at(29), Some(SELECT_NAME));
        assert_eq!(string_at(&strings, &program, 30), "other");
        assert_eq!(program.u8_at(40), Some(ARGUMENT));
        assert!(strings.values.iter().all(|value| !value.contains("->")));
    }
}
