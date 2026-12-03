use std::sync::Arc;

use fret_data::{BlueprintError, BlueprintNode, parse_blueprint};

#[derive(Debug, thiserror::Error)]
pub enum FormatError {
    #[error(transparent)]
    Invalid(#[from] BlueprintError),
    #[error("formatting changed the parsed document")]
    MeaningChanged,
}

/// Formats structural whitespace while preserving literal spelling, comments, and slashdash.
pub fn format_source(source: &str) -> Result<String, FormatError> {
    let mut original = parse_blueprint(source)?;
    let mut formatted = String::with_capacity(source.len());
    let body = if let Some(body) = source.strip_prefix('\u{feff}') {
        formatted.push('\u{feff}');
        body
    } else {
        source
    };
    let mut previous = None;
    let mut depth = 0_usize;
    let mut at_start = true;
    for token in tokens(body) {
        match token.text {
            ";" | "{" => {
                if token.text == "{" {
                    write_token(&mut formatted, token, previous, depth, at_start);
                    depth += 1;
                }
                newline(
                    &mut formatted,
                    token.text == ";" && previous.is_some_and(continued),
                );
                at_start = true;
            }
            text if text.chars().next().is_some_and(is_newline) => {
                newline(&mut formatted, previous.is_some_and(continued));
                at_start = true;
            }
            "}" => {
                depth = depth.saturating_sub(1);
                if previous != Some("{") && !at_start {
                    newline(&mut formatted, false);
                    at_start = true;
                }
                write_token(&mut formatted, token, previous, depth, at_start);
                at_start = false;
            }
            _ => {
                write_token(&mut formatted, token, previous, depth, at_start);
                at_start = continued(token.text);
            }
        }
        previous = Some(token.text);
    }
    if !formatted.is_empty() && formatted != "\u{feff}" {
        newline(&mut formatted, false);
    }
    let mut candidate = parse_blueprint(&formatted)?;
    erase_spans(&mut original.declarations);
    erase_spans(&mut candidate.declarations);
    if original.declarations != candidate.declarations {
        return Err(FormatError::MeaningChanged);
    }
    Ok(formatted)
}

fn write_token(
    output: &mut String,
    token: Token<'_>,
    previous: Option<&str>,
    depth: usize,
    at_start: bool,
) {
    if at_start {
        output.extend(std::iter::repeat_n(' ', depth * 4));
    } else if !matches!(previous, Some("(" | ")" | "=")) && !matches!(token.text, ")" | "=") {
        output.push(' ');
    }
    output.push_str(token.text);
}

fn continued(text: &str) -> bool {
    text.starts_with('\\') && text.ends_with(is_newline)
}

fn newline(output: &mut String, after_continuation: bool) {
    // The line ending inside a continuation token cannot terminate a node.
    if after_continuation
        || !output.is_empty() && output != "\u{feff}" && !output.ends_with(is_newline)
    {
        output.push('\n');
    }
}

fn erase_spans(nodes: &mut [BlueprintNode]) {
    for node in nodes {
        node.span = Default::default();
        for entry in Arc::make_mut(&mut node.entries) {
            entry.span = Default::default();
        }
        erase_spans(&mut node.children);
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Token<'a> {
    pub(crate) start: usize,
    pub(crate) text: &'a str,
}

/// Splits only source spelling. The compiler remains responsible for validation.
pub(crate) fn tokens(mut text: &str) -> impl Iterator<Item = Token<'_>> {
    let len = text.len();
    std::iter::from_fn(move || {
        text = text.trim_start_matches(|ch: char| ch.is_whitespace() && !is_newline(ch));
        let first = text.chars().next()?;
        let start = len - text.len();
        let end = match first {
            '/' if text.starts_with("/*") => block_comment(text),
            '/' if text.starts_with("//") => line_end(text),
            '/' if text.starts_with("/-") => 2,
            '\\' => continuation(text),
            '\r' if text.starts_with("\r\n") => 2,
            ch if is_newline(ch) || "(){};=/[]".contains(ch) => ch.len_utf8(),
            _ => {
                let hashes = text.bytes().take_while(|&byte| byte == b'#').count();
                if text[hashes..].starts_with('"') {
                    quoted(text, hashes)
                } else {
                    hashes
                        + text[hashes..]
                            .find(is_boundary)
                            .unwrap_or(text.len() - hashes)
                }
            }
        };
        let (token, rest) = text.split_at(end.max(first.len_utf8()));
        text = rest;
        Some(Token { start, text: token })
    })
}

pub(crate) fn is_newline(ch: char) -> bool {
    matches!(
        ch,
        '\r' | '\n' | '\u{b}' | '\u{c}' | '\u{85}' | '\u{2028}' | '\u{2029}'
    )
}

fn is_boundary(ch: char) -> bool {
    ch.is_whitespace() || "\\/(){};[]\"#=".contains(ch)
}

fn line_end(text: &str) -> usize {
    text.find(is_newline).unwrap_or(text.len())
}

fn block_comment(text: &str) -> usize {
    let mut depth = 1;
    let mut end = 2;
    while let Some(at) = text[end..].find(['/', '*']) {
        end += at;
        if text[end..].starts_with("*/") {
            end += 2;
            depth -= 1;
            if depth == 0 {
                return end;
            }
        } else if text[end..].starts_with("/*") {
            depth += 1;
            end += 2;
        } else {
            end += 1;
        }
    }
    text.len()
}

fn continuation(text: &str) -> usize {
    let mut end = 1;
    loop {
        let rest = &text[end..];
        let trimmed = rest.trim_start_matches(|ch: char| ch.is_whitespace() && !is_newline(ch));
        end += rest.len() - trimmed.len();
        if trimmed.starts_with("/*") {
            end += block_comment(trimmed);
        } else {
            if trimmed.starts_with("//") {
                end += line_end(trimmed);
            }
            let newline = &text[end..];
            return end
                + if newline.starts_with("\r\n") {
                    2
                } else {
                    newline
                        .chars()
                        .next()
                        .filter(|&c| is_newline(c))
                        .map_or(0, char::len_utf8)
                };
        }
    }
}

fn quoted(text: &str, hashes: usize) -> usize {
    let quote = if text[hashes..].starts_with("\"\"\"") {
        "\"\"\""
    } else {
        "\""
    };
    let delimiter = if hashes == 0 {
        quote.to_owned()
    } else {
        format!("{quote}{}", &text[..hashes])
    };
    let mut end = hashes + quote.len();
    while let Some(at) = text[end..].find(['"', '\\']) {
        end += at;
        if text[end..].starts_with(&delimiter) {
            return end + delimiter.len();
        }
        if hashes == 0 && text.as_bytes()[end] == b'\\' {
            end += 1;
            end += text[end..].chars().next().map_or(0, char::len_utf8);
        } else {
            end += 1;
        }
    }
    text.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_compact_nodes_with_comments_and_slashdash() {
        let source = "// keep\ntemplate   UI{box width = 12 /- height=15 { /- box; /* keep /* nested */ */ text \"Hey\"; }}";
        let output = format_source(source).unwrap();
        assert_eq!(
            output,
            "// keep\ntemplate UI {\n    box width=12 /- height=15 {\n        /- box\n        /* keep /* nested */ */ text \"Hey\"\n    }\n}\n"
        );
        assert_eq!(format_source(&output).unwrap(), output);
    }

    #[test]
    fn preserves_raw_literals_and_continued_comments() {
        let source =
            "template Main { text value=#\"a \\\\ b // /*\"# \\ // keep\n color=\"#000000\"\n }\n";
        let output = format_source(source).unwrap();
        assert!(output.contains("#\"a \\\\ b // /*\"# \\ // keep\n"));
        assert_eq!(format_source(&output).unwrap(), output);
    }

    #[test]
    fn preserves_node_separator_after_a_continued_line_comment() {
        for slashdash in ["", "/- "] {
            let source =
                format!("template Main {{\n{slashdash}text \"a\" \\ // keep\n\ntext \"b\"\n}}\n");
            let output = format_source(&source).unwrap();
            assert_eq!(
                output,
                format!(
                    "template Main {{\n    {slashdash}text \"a\" \\ // keep\n\n    text \"b\"\n}}\n"
                )
            );
            assert_eq!(format_source(&output).unwrap(), output);
        }
    }
}
