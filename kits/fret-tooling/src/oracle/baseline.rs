//! Parser and exact-match lookup for the optional `fret-audit-baseline.toml`.
//!
//! The supported TOML subset is a sequence of `[[waiver]]` array tables,
//! with one bare-key assignment per line and optional `#` comments.
//! Empty and comment-only files are valid. For example:
//!
//! ```toml
//! [[waiver]]
//! rule = "indicator-geometry-alignment"
//! file = "registries/stories/app/overlays.fret"
//! story = "menu"
//! rationale = "Tracked in issue #123"
//! owner = "design-system"
//! expires = 2027-01-31
//! ```
//!
//! Only `story` may be omitted. Strings are single-line TOML basic (`"..."`)
//! or literal (`'...'`) strings. `expires` accepts a TOML local date or the
//! same date as a quoted string. Other TOML syntax is not supported.
//! A waiver stops applying on its expiry date. The caller supplies the date
//! and a canonical project-relative path using `/` separators.

use std::{collections::BTreeMap, fmt, str::FromStr};

pub const AUDIT_BASELINE_FILE_NAME: &str = "fret-audit-baseline.toml";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct AuditDate {
    year: u16,
    month: u8,
    day: u8,
}

impl AuditDate {
    /// Converts a host-supplied UTC day since 1970-01-01.
    pub fn from_unix_days(days: u64) -> Result<Self, AuditDateError> {
        let mut days = days.checked_add(719_468).ok_or(AuditDateError)?;
        let era = days / 146_097;
        days %= 146_097;
        let year_of_era = (days - days / 1_460 + days / 36_524 - days / 146_096) / 365;
        let day_of_year = days - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
        let march_month = (5 * day_of_year + 2) / 153;
        let day = day_of_year - (153 * march_month + 2) / 5 + 1;
        let month = (march_month + 2) % 12 + 1;
        let year = u16::try_from(era * 400 + year_of_era + u64::from(month <= 2))
            .map_err(|_| AuditDateError)?;
        if year > 9999 {
            return Err(AuditDateError);
        }
        Ok(Self {
            year,
            month: month as u8,
            day: day as u8,
        })
    }
}

impl fmt::Display for AuditDate {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{:04}-{:02}-{:02}",
            self.year, self.month, self.day
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuditDateError;

impl fmt::Display for AuditDateError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("expected a valid Gregorian date in YYYY-MM-DD format")
    }
}

impl std::error::Error for AuditDateError {}

impl FromStr for AuditDate {
    type Err = AuditDateError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let bytes = value.as_bytes();
        if bytes.len() != 10
            || !bytes.iter().enumerate().all(|(index, byte)| {
                if matches!(index, 4 | 7) {
                    *byte == b'-'
                } else {
                    byte.is_ascii_digit()
                }
            })
        {
            return Err(AuditDateError);
        }
        let year: u16 = value[..4].parse().map_err(|_| AuditDateError)?;
        let month: u8 = value[5..7].parse().map_err(|_| AuditDateError)?;
        let day: u8 = value[8..].parse().map_err(|_| AuditDateError)?;
        let last_day = match month {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            2 if year.is_multiple_of(4)
                && (!year.is_multiple_of(100) || year.is_multiple_of(400)) =>
            {
                29
            }
            2 => 28,
            _ => return Err(AuditDateError),
        };
        if year == 0 || !(1..=last_day).contains(&day) {
            return Err(AuditDateError);
        }
        Ok(Self { year, month, day })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditBaselineError {
    pub line: usize,
    pub message: String,
}

impl AuditBaselineError {
    fn at(line: usize, message: impl Into<String>) -> Self {
        Self {
            line,
            message: message.into(),
        }
    }
}

impl fmt::Display for AuditBaselineError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for AuditBaselineError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditBaselineEntry {
    pub rule: String,
    pub file: String,
    pub story: Option<String>,
    pub rationale: String,
    pub owner: String,
    pub expires: AuditDate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuditBaselineMatch<'a> {
    Active(&'a AuditBaselineEntry),
    Expired(&'a AuditBaselineEntry),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuditBaseline {
    entries: Vec<AuditBaselineEntry>,
}

impl AuditBaseline {
    pub fn parse(source: &str) -> Result<Self, AuditBaselineError> {
        let mut baseline = Self::default();
        let mut pending = None;
        for (offset, raw) in source.lines().enumerate() {
            let line = offset + 1;
            if raw
                .bytes()
                .any(|byte| byte.is_ascii_control() && byte != b'\t')
            {
                return Err(AuditBaselineError::at(line, "unexpected control character"));
            }
            let text = horizontal_trim(raw);
            if text.is_empty() || text.starts_with('#') {
                continue;
            }
            if let Some((table, trailing)) = text
                .strip_prefix("[[")
                .and_then(|text| text.split_once("]]"))
                && horizontal_trim(table) == "waiver"
                && end_of_line(trailing)
            {
                if let Some(entry) = pending.take() {
                    baseline.add(entry)?;
                }
                pending = Some(PendingEntry::new(line));
                continue;
            }
            let entry = pending
                .as_mut()
                .ok_or_else(|| AuditBaselineError::at(line, "expected [[waiver]]"))?;
            entry.read_field(line, text)?;
        }
        if let Some(entry) = pending {
            baseline.add(entry)?;
        }
        Ok(baseline)
    }

    pub fn entries(&self) -> &[AuditBaselineEntry] {
        &self.entries
    }

    /// Only `Active` grants a waiver. A missing story matches only `None`.
    pub fn lookup(
        &self,
        rule: &str,
        file: &str,
        story: Option<&str>,
        today: AuditDate,
    ) -> Option<AuditBaselineMatch<'_>> {
        self.find(rule, file, story).map(|entry| {
            if today < entry.expires {
                AuditBaselineMatch::Active(entry)
            } else {
                AuditBaselineMatch::Expired(entry)
            }
        })
    }

    fn find(&self, rule: &str, file: &str, story: Option<&str>) -> Option<&AuditBaselineEntry> {
        self.entries.iter().find(|entry| {
            entry.rule == rule && entry.file == file && entry.story.as_deref() == story
        })
    }

    fn add(&mut self, pending: PendingEntry<'_>) -> Result<(), AuditBaselineError> {
        let line = pending.line;
        let entry = pending.finish()?;
        if self
            .find(&entry.rule, &entry.file, entry.story.as_deref())
            .is_some()
        {
            return Err(AuditBaselineError::at(
                line,
                "duplicate rule/file/story waiver",
            ));
        }
        self.entries.push(entry);
        Ok(())
    }
}

struct PendingEntry<'a> {
    line: usize,
    fields: BTreeMap<&'a str, (usize, String)>,
}

impl<'a> PendingEntry<'a> {
    fn new(line: usize) -> Self {
        Self {
            line,
            fields: BTreeMap::new(),
        }
    }

    fn read_field(&mut self, line: usize, text: &'a str) -> Result<(), AuditBaselineError> {
        let (key, value) = text
            .split_once('=')
            .ok_or_else(|| AuditBaselineError::at(line, "expected a waiver field assignment"))?;
        let key = horizontal_trim(key);
        if !matches!(
            key,
            "rule" | "file" | "story" | "rationale" | "owner" | "expires"
        ) {
            return Err(AuditBaselineError::at(
                line,
                format!("unknown field `{key}`"),
            ));
        }
        if self.fields.contains_key(key) {
            return Err(AuditBaselineError::at(
                line,
                format!("duplicate field `{key}`"),
            ));
        }
        let value = horizontal_trim(value);
        let decoded = if key == "expires" && !value.starts_with(['"', '\'']) {
            horizontal_trim(value.split('#').next().unwrap_or(value)).to_owned()
        } else {
            quoted_string(value)
                .map_err(|reason| AuditBaselineError::at(line, format!("`{key}`: {reason}")))?
        };
        if decoded.trim().is_empty() {
            return Err(AuditBaselineError::at(line, format!("empty field `{key}`")));
        }
        self.fields.insert(key, (line, decoded));
        Ok(())
    }

    fn finish(mut self) -> Result<AuditBaselineEntry, AuditBaselineError> {
        let mut required = |key| {
            self.fields
                .remove(key)
                .ok_or_else(|| AuditBaselineError::at(self.line, format!("missing field `{key}`")))
        };
        let (_, rule) = required("rule")?;
        let (file_line, file) = required("file")?;
        if file.contains(['\\', ':'])
            || file.chars().any(char::is_control)
            || file.split('/').any(|part| matches!(part, "" | "." | ".."))
        {
            return Err(AuditBaselineError::at(
                file_line,
                "`file` must be a canonical project-relative path with `/` separators",
            ));
        }
        let (_, rationale) = required("rationale")?;
        let (_, owner) = required("owner")?;
        let (date_line, date) = required("expires")?;
        let expires = date.parse().map_err(|error: AuditDateError| {
            AuditBaselineError::at(date_line, format!("`expires`: {error}"))
        })?;
        let story = self.fields.remove("story").map(|(_, value)| value);
        Ok(AuditBaselineEntry {
            rule,
            file,
            story,
            rationale,
            owner,
            expires,
        })
    }
}

fn horizontal_trim(text: &str) -> &str {
    text.trim_matches([' ', '\t'])
}

fn end_of_line(text: &str) -> bool {
    let text = horizontal_trim(text);
    text.is_empty() || text.starts_with('#')
}

fn quoted_string(value: &str) -> Result<String, &'static str> {
    let mut chars = value.char_indices();
    let Some((_, delimiter @ ('"' | '\''))) = chars.next() else {
        return Err("expected a quoted string");
    };
    let mut decoded = String::new();
    while let Some((offset, character)) = chars.next() {
        if character == delimiter {
            return if end_of_line(&value[offset + 1..]) {
                Ok(decoded)
            } else {
                Err("unexpected text after quoted string")
            };
        }
        let character = if delimiter == '"' && character == '\\' {
            match chars.next().map(|(_, character)| character) {
                Some('"') => '"',
                Some('\\') => '\\',
                Some('b') => '\x08',
                Some('t') => '\t',
                Some('n') => '\n',
                Some('f') => '\x0c',
                Some('r') => '\r',
                Some(escape @ ('u' | 'U')) => {
                    let width = if escape == 'u' { 4 } else { 8 };
                    let scalar = (0..width)
                        .try_fold(0u32, |scalar, _| {
                            let (_, digit) = chars.next()?;
                            Some(scalar * 16 + digit.to_digit(16)?)
                        })
                        .and_then(char::from_u32);
                    scalar.ok_or("invalid Unicode escape")?
                }
                _ => return Err("invalid string escape"),
            }
        } else {
            character
        };
        decoded.push(character);
    }
    Err("unterminated quoted string")
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "registries/stories/app/overlays.fret";
    const WAIVER: &str = r#"
        [[waiver]] # Temporary until the fixture is fixed.
        rule = "focus-ring"
        file = 'registries/stories/app/overlays.fret'
        story = "menu"
        rationale = "Issue #42: \"ring\" = \u2713" # Keep the issue number.
        owner = 'design\systems'
        expires = 2027-01-31 # Exclusive.
    "#;

    #[test]
    fn parses_empty_and_commented_baselines() {
        assert_eq!(
            AuditBaseline::parse(" \t# no waivers\r\n\r\n").unwrap(),
            AuditBaseline::default()
        );
        let baseline = AuditBaseline::parse(WAIVER).unwrap();
        let [entry] = baseline.entries() else {
            panic!("expected one waiver");
        };
        assert_eq!(entry.rationale, "Issue #42: \"ring\" = ✓");
        assert_eq!(entry.owner, "design\\systems");
        assert_eq!(entry.expires.to_string(), "2027-01-31");
    }

    #[test]
    fn matches_exact_rule_file_and_story_without_fallback() {
        let file_level = WAIVER.replace("story = \"menu\"", "# no story");
        let baseline = AuditBaseline::parse(&format!("{WAIVER}{file_level}")).unwrap();
        let today = "2027-01-30".parse().unwrap();
        for story in [None, Some("menu")] {
            let Some(AuditBaselineMatch::Active(entry)) =
                baseline.lookup("focus-ring", FILE, story, today)
            else {
                panic!("expected an active waiver");
            };
            assert_eq!(entry.story.as_deref(), story);
        }
        assert_eq!(baseline.lookup("focus", FILE, Some("menu"), today), None);
        assert_eq!(
            baseline.lookup("focus-ring", FILE, Some("Menu"), today),
            None
        );
        assert_eq!(
            baseline.lookup("focus-ring", "overlays.fret", Some("menu"), today),
            None
        );
        assert_eq!(
            baseline.lookup("focus-ring", &format!("./{FILE}"), None, today),
            None
        );
    }

    #[test]
    fn expiry_day_and_later_return_metadata_without_an_active_waiver() {
        let baseline = AuditBaseline::parse(&WAIVER.replace("2027-01-31", "'2027-01-31'")).unwrap();
        for today in ["2027-01-31", "2027-02-01"] {
            let result = baseline.lookup("focus-ring", FILE, Some("menu"), today.parse().unwrap());
            assert_eq!(
                result,
                Some(AuditBaselineMatch::Expired(&baseline.entries()[0]))
            );
        }
    }

    #[test]
    fn validates_calendar_dates() {
        assert!("2000-02-29".parse::<AuditDate>().is_ok());
        assert!("2028-02-29".parse::<AuditDate>().is_ok());
        for invalid in [
            "1900-02-29",
            "2027-02-29",
            "2027-04-31",
            "2027-01-00",
            "2027-13-01",
            "2027-1-01",
            "0000-01-01",
            "202٧-01-01",
        ] {
            assert!(invalid.parse::<AuditDate>().is_err(), "{invalid}");
        }
        assert!(
            AuditBaseline::parse(&WAIVER.replace("2027-01-31", "2027-01-31T00:00:00Z")).is_err()
        );
    }

    #[test]
    fn rejects_ambiguous_or_incomplete_entries() {
        for (source, message) in [
            (
                format!("{WAIVER}\npriority = 1"),
                "unknown field `priority`",
            ),
            (
                format!("{WAIVER}\nowner = 'other'"),
                "duplicate field `owner`",
            ),
            (
                format!("{WAIVER}{WAIVER}"),
                "duplicate rule/file/story waiver",
            ),
            (
                WAIVER.replace("owner = 'design\\systems'", "# missing owner"),
                "missing field `owner`",
            ),
            (
                WAIVER.replace("story = \"menu\"", "story = ' '"),
                "empty field `story`",
            ),
            (
                WAIVER.replace("story = \"menu\"", "story = \"menu\" extra"),
                "unexpected text after quoted string",
            ),
            (
                WAIVER.replace("story = \"menu\"", r#"story = "\uD800""#),
                "invalid Unicode escape",
            ),
            (
                WAIVER.replace("story = \"menu\"", "story = 'menu"),
                "unterminated quoted string",
            ),
            ("owner = 'out of table'".into(), "expected [[waiver]]"),
        ] {
            let error = AuditBaseline::parse(&source).unwrap_err();
            assert!(error.message.contains(message), "{error}");
            assert!(error.line > 0);
        }
    }

    #[test]
    fn rejects_noncanonical_project_paths() {
        for path in [
            "/overlays.fret",
            "../overlays.fret",
            "./overlays.fret",
            "app//overlays.fret",
            "app/./overlays.fret",
            "app/../overlays.fret",
            "app\\overlays.fret",
            "C:/overlays.fret",
            "app/",
        ] {
            let error = AuditBaseline::parse(&WAIVER.replace(FILE, path)).unwrap_err();
            assert_eq!(error.line, 4);
            assert!(error.message.contains("project-relative path"));
        }
    }
}
