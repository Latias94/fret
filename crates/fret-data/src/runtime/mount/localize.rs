//! Projects the verified catalog into the same scratch writer as formatted strings.

use std::fmt::Write;

use fret_loader::{SafeBytes, SectionKind};

use super::{
    DataStore, FretBundle,
    rom::{ReadRecord, Reader},
    vm::{LocaleRequest, Localized, TextScratch, ValueRef},
};

pub(super) fn format(
    bundle: &FretBundle,
    store: &DataStore,
    input_roles: &[(smol_str::SmolStr, fret_core::SeatId)],
    presentation_seat: fret_core::SeatId,
    request: LocaleRequest<'_>,
    writer: &mut TextScratch<'_, '_>,
) -> Option<Localized> {
    let locale = store.catalog_locale();
    if request.key == u16::MAX {
        let args = request.args?;
        let action = args.field(0)?.as_text()?;
        let seat = if let Some(seat) = args.field(1) {
            let role = writer.resolve(seat.as_text()?)?;
            input_roles
                .iter()
                .find_map(|(name, seat)| (name == role).then_some(*seat))?
        } else {
            presentation_seat
        };
        let (family, engaged) = writer.prompt_profile(seat);
        let prompt = store
            .localizer()?
            .input_prompt(writer.resolve(action)?, family, engaged)?;
        let size = [prompt.width, prompt.height];
        let token = fret_core::text::RichToken::new(0, size, prompt.alt)?;
        writer.write_str(token.alt()).ok()?;
        return Some(Localized::Prompt(size));
    }
    let group = group(bundle, request.key, locale)?;
    pattern(bundle, group, request, writer, 0)?;
    if request.inline.is_some() {
        Some(Localized::Rich)
    } else {
        Some(Localized::Text)
    }
}

struct Pattern<'a> {
    text: &'a [u8],
    locale: &'a str,
}

fn group<'a>(bundle: &'a FretBundle, key: u16, locale: Option<&str>) -> Option<Pattern<'a>> {
    let mut reader = Reader::new(bundle.section(SectionKind::I18nCatalog)?);
    let header = reader.record(16).ok()?;
    let group_count = header.count(0).ok()?;
    let offsets = reader.take(group_count, 4).ok()?;
    let start = offsets.count(usize::from(key) * 4).ok()?;
    reader.take(start, 1).ok()?;
    let header = reader.record(12).ok()?;
    reader
        .take(
            usize::from(header.short(6).ok()?) + usize::from(header.short(8).ok()?),
            4,
        )
        .ok()?;
    let mut selected = None;
    let mut fallback = None;
    for _ in 0..header.short(4).ok()? {
        let row = reader.record(8).ok()?;
        let language = bundle.string(row.word(0).ok()?)?;
        let bytes = reader.take(row.count(4).ok()?, 1).ok()?.0;
        let candidate = Pattern {
            text: bytes,
            locale: language,
        };
        if locale.is_some_and(|locale| language.eq_ignore_ascii_case(locale)) {
            return Some(candidate);
        }
        if selected.is_none()
            && locale.is_some_and(|locale| primary(language).eq_ignore_ascii_case(primary(locale)))
        {
            selected = Some(Pattern {
                text: bytes,
                locale: language,
            });
        }
        if fallback.is_none() {
            fallback = Some(candidate);
        }
    }
    selected.or(fallback)
}

fn primary(locale: &str) -> &str {
    locale.split('-').next().unwrap_or_default()
}

fn pattern(
    bundle: &FretBundle,
    current: Pattern<'_>,
    request: LocaleRequest<'_>,
    writer: &mut TextScratch<'_, '_>,
    depth: u8,
) -> Option<()> {
    if depth > 16 {
        return None;
    }
    let mut reader = Reader::new(current.text);
    for _ in 0..reader.record(2).ok()?.short(0).ok()? {
        match reader.record(1).ok()?.byte(0).ok()? {
            1 => {
                let text = bundle.string(reader.record(4).ok()?.word(0).ok()?)?;
                writer.write_str(text).ok()?;
            }
            2 => {
                let ordinal = reader.record(2).ok()?.short(0).ok()?;
                write_value(request.args?.field(usize::from(ordinal))?, writer)?;
            }
            3 => {
                let ordinal = reader.record(2).ok()?.short(0).ok()?;
                let fallback = read_pattern(&mut reader)?;
                if request
                    .inline
                    .and_then(|record| record.field(usize::from(ordinal)))
                    .is_some()
                {
                    writer.push_inline(ordinal).ok()?;
                } else if !fallback.is_empty() {
                    pattern(
                        bundle,
                        Pattern {
                            text: fallback,
                            locale: current.locale,
                        },
                        request,
                        writer,
                        depth + 1,
                    )?;
                }
            }
            4 => {
                let select = reader.record(6).ok()?;
                let value = request.args?.field(usize::from(select.short(0).ok()?))?;
                let variant = choose(bundle, &mut reader, select, value, current.locale, writer)?;
                pattern(
                    bundle,
                    Pattern {
                        text: variant,
                        locale: current.locale,
                    },
                    request,
                    writer,
                    depth + 1,
                )?;
            }
            _ => return None,
        }
    }
    reader.done().ok()
}

fn read_pattern<'a>(reader: &mut Reader<'a>) -> Option<&'a [u8]> {
    let len = reader.record(4).ok()?.count(0).ok()?;
    Some(reader.take(len, 1).ok()?.0)
}

fn write_value(value: ValueRef<'_>, writer: &mut TextScratch<'_, '_>) -> Option<()> {
    if let Some(text) = value.as_text() {
        return writer.push_text(text).ok();
    }
    if let Some(value) = value.as_i64() {
        return write!(writer, "{value}").ok();
    }
    if let Some(value) = value.as_u64() {
        return write!(writer, "{value}").ok();
    }
    if let Some(value) = value.as_f64() {
        return write!(writer, "{value}").ok();
    }
    write!(writer, "{}", value.as_bool()?).ok()
}

fn choose<'a>(
    bundle: &FretBundle,
    reader: &mut Reader<'a>,
    select: SafeBytes<'_>,
    value: ValueRef<'_>,
    locale: &str,
    writer: &TextScratch<'_, '_>,
) -> Option<&'a [u8]> {
    let number = value
        .as_f64()
        .or_else(|| value.as_i64().map(|x| x as f64))
        .or_else(|| value.as_u64().map(|x| x as f64));
    let keyword = value
        .as_text()
        .and_then(|text| writer.resolve(text))
        .or_else(|| {
            value
                .as_bool()
                .map(|value| if value { "true" } else { "false" })
        });
    let default = select.short(4).ok()?;
    let mut best = None;
    let mut rank = 0;
    for index in 0..select.short(2).ok()? {
        let next_rank = match reader.record(1).ok()?.byte(0).ok()? {
            0 => {
                let label = bundle.string(reader.record(4).ok()?.word(0).ok()?)?;
                if keyword == Some(label) || number.is_some_and(|n| cardinal(locale, n) == label) {
                    2
                } else {
                    0
                }
            }
            1 => {
                let exact = f64::from_bits(reader.record(8).ok()?.quad(0).ok()?);
                if number == Some(exact) { 3 } else { 0 }
            }
            _ => return None,
        }
        .max(u8::from(index == default));
        let body = read_pattern(reader)?;
        if next_rank > rank {
            best = Some(body);
            rank = next_rank;
        }
    }
    best
}

fn cardinal(locale: &str, number: f64) -> &'static str {
    let n = number.abs();
    if n.fract() != 0.0 {
        return "other";
    }
    match primary(locale) {
        "fr" | "pt" if n <= 1.0 => "one",
        "ar" => match n {
            0.0 => "zero",
            1.0 => "one",
            2.0 => "two",
            _ if (3.0..=10.0).contains(&(n % 100.0)) => "few",
            _ if (11.0..=99.0).contains(&(n % 100.0)) => "many",
            _ => "other",
        },
        "ru" | "uk" => match (n % 10.0, n % 100.0) {
            (1.0, v) if v != 11.0 => "one",
            (a, b) if (2.0..=4.0).contains(&a) && !(12.0..=14.0).contains(&b) => "few",
            _ => "many",
        },
        "ja" | "ko" | "zh" => "other",
        _ if n == 1.0 => "one",
        _ => "other",
    }
}
