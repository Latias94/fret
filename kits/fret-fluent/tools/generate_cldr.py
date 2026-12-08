"""Generate compact Fret tables from the Unicode CLDR JSON 48.0.0 release."""

import argparse
import json
import subprocess
import unicodedata
from pathlib import Path

KIT = Path(__file__).resolve().parents[1]
DATA = KIT / "src/cldr/data.rs"
CALENDAR = KIT / "src/cldr/calendar.rs"
PROJECTION = KIT.parent / "fret-datetime/src/calendar_data.rs"

LOCALES = {
    "en-US": "en",
    "zh-CN": "zh",
    "ja-JP": "ja",
    "de-DE": "de",
    "fr-FR": "fr",
    "es-ES": "es",
    "ar-EG": "ar-EG",
}
WEEKDAYS = ("mon", "tue", "wed", "thu", "fri", "sat", "sun")
RELATIVE_UNITS = ("second", "minute", "hour", "day", "week", "month", "quarter", "year")
PLURALS = ("zero", "one", "two", "few", "many")


def rust_string(value):
    return "".join(
        f"\\u{{{ord(char):x}}}"
        if char != " " and unicodedata.category(char) in {"Cf", "Zs", "Zl", "Zp"}
        else char
        for char in json.dumps(value, ensure_ascii=False)
    )


def rust_array(values):
    return "[\n" + "".join(f"{value},\n" for value in values) + "]"


def rust_struct(name, **fields):
    return name + " {\n" + "".join(f"{key}: {value},\n" for key, value in fields.items()) + "}"


def plural_patterns(patterns):
    other = patterns["other"]
    assert all("\n" not in pattern for pattern in patterns.values())
    variants = [patterns.get(category, "") for category in PLURALS]
    packed = "\n".join([other, *("" if value == other else value for value in variants)])
    packed = packed.rstrip("\n")
    return f"PluralPatterns({rust_string(packed)})"


def relative_time(field):
    names = sorted(
        (int(key.removeprefix("relative-type-")), pattern)
        for key, pattern in field.items()
        if key.startswith("relative-type-")
    )
    def patterns(direction):
        variants = field[f"relativeTime-type-{direction}"]
        return plural_patterns({key.rsplit("-", 1)[1]: pattern for key, pattern in variants.items()})

    return rust_struct(
        "RelativeTimePatterns",
        names="&" + rust_array(f"({offset}, {rust_string(pattern)})" for offset, pattern in names),
        past=patterns("past"),
        future=patterns("future"),
    )


def list_patterns(patterns):
    return rust_struct(
        "ListPatterns",
        **{key: rust_string(patterns[source]) for key, source in zip(
            ("pair", "start", "middle", "end"), ("2", "start", "middle", "end")
        )},
    )


def locale_data(locale, numbers, currencies, lists, date_fields, currency, digits):
    system = numbers["defaultNumberingSystem"]
    symbols = numbers[f"symbols-numberSystem-{system}"]
    decimals = numbers[f"decimalFormats-numberSystem-{system}"]
    currency_formats = numbers[f"currencyFormats-numberSystem-{system}"]
    compact = {}
    for key, pattern in decimals["short"]["decimalFormat"].items():
        threshold, category = key.split("-count-")
        compact.setdefault(int(threshold), {})[category] = pattern
    assert sorted(compact) == [10**exponent for exponent in range(3, 3 + len(compact))]
    symbols = rust_struct(
        "NumberSymbols",
        decimal=rust_string(symbols["decimal"]),
        group=rust_string(symbols["group"]),
        plus=rust_string(symbols["plusSign"]),
        minus=rust_string(symbols["minusSign"]),
        digits=rust_string(digits[system]["_digits"]),
        minimum_grouping_digits=numbers["minimumGroupingDigits"],
    )
    symbols_by_code = [
        (code, entry["symbol"])
        for code, entry in sorted(currencies.items())
        if entry.get("symbol", code) != code
    ]
    assert all(len(code) == 3 and code.isascii() and code.isupper() and "\n" not in symbol
               for code, symbol in symbols_by_code)
    packed_currencies = "concat!(\n" + "".join(
        rust_string(code + symbol + "\n") + ",\n" for code, symbol in symbols_by_code
    ) + ")"
    currency_pattern = currency_formats["standard"]
    return rust_struct(
        "LocaleData",
        locale=rust_string(locale),
        numbers=symbols,
        decimal_pattern=rust_string(decimals["standard"]),
        default_currency=rust_string(currency),
        currency_pattern=rust_string(currency_pattern),
        currency_pattern_alpha_next_to_number=rust_string(
            currency_formats.get("standard-alphaNextToNumber", currency_pattern)
        ),
        and_list=list_patterns(lists["listPattern-type-standard"]),
        or_list=list_patterns(lists["listPattern-type-or"]),
        compact_patterns="&" + rust_array(plural_patterns(compact[key]) for key in sorted(compact)),
        currencies=packed_currencies,
        relative="&" + rust_array(relative_time(date_fields[unit]) for unit in RELATIVE_UNITS),
    )


def calendar_data(locale, data, first_day):
    days = data["days"]["format"]
    months = data["months"]["stand-alone"]["wide"]
    day_periods = data["dayPeriods"]["format"]["abbreviated"]
    eras = data["eras"]["eraAbbr"]
    return rust_struct(
        "CalendarData",
        locale=rust_string(locale),
        weekdays_short=rust_array(rust_string(days["abbreviated"][day]) for day in WEEKDAYS),
        weekdays_full=rust_array(rust_string(days["wide"][day]) for day in WEEKDAYS),
        months=rust_array(rust_string(months[str(month)]) for month in range(1, 13)),
        am=rust_string(day_periods["am"]),
        pm=rust_string(day_periods["pm"]),
        eras=rust_array(rust_string(eras[era]) for era in ("0", "1")),
        first_day_of_week=WEEKDAYS.index(first_day),
    )


CALENDAR_HEADER = '''//! Gregorian calendar labels projected from Unicode CLDR 48.0.0.

#[derive(Debug)]
pub struct CalendarData {
    pub locale: &'static str,
    pub weekdays_short: [&'static str; 7],
    pub weekdays_full: [&'static str; 7],
    pub months: [&'static str; 12],
    pub am: &'static str,
    pub pm: &'static str,
    /// Gregorian era abbreviations in BCE, CE order.
    pub eras: [&'static str; 2],
    /// Zero-based weekday index with Monday at zero.
    pub first_day_of_week: u8,
}

impl CalendarData {
    /// Resolves the case-insensitive primary language, falling back to `en-US`.
    pub fn for_locale(locale: &str) -> &'static Self {
        let primary = language(locale);
        CALENDARS
            .iter()
            .find(|data| language(data.locale).eq_ignore_ascii_case(primary))
            .unwrap_or(&CALENDARS[0])
    }
}

pub(super) fn language(locale: &str) -> &str {
    locale.split(['-', '_']).next().unwrap_or_default()
}
'''


def format_rust(source):
    return subprocess.run(
        ["rustfmt", "--edition", "2024", "--emit", "stdout"],
        input=source, capture_output=True, check=True, text=True, encoding="utf-8",
    ).stdout


def generate(source):
    def read(path):
        return json.loads((source / "cldr-json" / path).read_text(encoding="utf-8"))

    def supplemental(key):
        data = read(f"cldr-core/supplemental/{key}.json")["supplemental"]
        if data["version"]["_cldrVersion"] != "48":
            raise ValueError("Expected Unicode CLDR 48.0.0")
        return data[key]

    week_starts = supplemental("weekData")["firstDay"]
    tender = supplemental("currencyData")["region"]
    digits = supplemental("numberingSystems")
    locales, calendars = [], []
    for locale, base in LOCALES.items():
        region = locale.split("-")[1]

        def localized(component, key):
            return read(f"cldr-{component}-full/main/{base}/{key}.json")["main"][base]

        currency, = (
            code for entry in tender[region] for code, dates in entry.items()
            if "_to" not in dates and dates.get("_tender") != "false"
        )
        cfg = "" if locale == "en-US" else f'#[cfg(feature = "locale-{locale.lower()}")]\n'
        locales.append(cfg + locale_data(
            locale,
            localized("numbers", "numbers")["numbers"],
            localized("numbers", "currencies")["numbers"]["currencies"],
            localized("misc", "listPatterns")["listPatterns"],
            localized("dates", "dateFields")["dates"]["fields"],
            currency,
            digits,
        ))
        calendars.append(cfg + calendar_data(
            locale,
            localized("dates", "ca-gregorian")["dates"]["calendars"]["gregorian"],
            week_starts.get(region, week_starts["001"]),
        ))

    data = format_rust(
        "//! Formatting tables projected from Unicode CLDR 48.0.0.\n\n"
        "use super::{ListPatterns, LocaleData, NumberSymbols, PluralPatterns, RelativeTimePatterns};\n\n"
        "pub(super) static LOCALES: &[LocaleData] = &" + rust_array(locales) + ";\n"
    )
    calendar = format_rust(CALENDAR_HEADER + "\nstatic CALENDARS: &[CalendarData] = &"
                           + rust_array(calendars) + ";\n")
    license_text = (source / "LICENSE").read_text(encoding="utf-8")
    return {
        DATA: data,
        CALENDAR: calendar,
        PROJECTION: calendar,
        KIT / "LICENSE-UNICODE": license_text,
        PROJECTION.parents[1] / "LICENSE-UNICODE": license_text,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, help="path to the cldr-json 48.0.0 repository")
    parser.add_argument("--check", action="store_true", help="check generated files without writing")
    args = parser.parse_args()
    if args.source is None:
        if not args.check:
            parser.error("--source is required to regenerate the tables")
        outputs = {PROJECTION: CALENDAR.read_text(encoding="utf-8")}
    else:
        outputs = generate(args.source)
    for path, text in outputs.items():
        if args.check:
            if not path.exists() or path.read_text(encoding="utf-8") != text:
                parser.exit(1, f"Generated CLDR data differs in {path}\n")
        else:
            path.write_text(text, encoding="utf-8")


if __name__ == "__main__":
    main()
