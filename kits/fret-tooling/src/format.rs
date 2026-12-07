//! Lossless CST formatting and source edit generation for Fret.

use std::ops::Range;

use fret_syntax::{
    GreenElement, GreenNode, Parse, SyntaxElement, SyntaxKind as K, SyntaxNode, TextRange, parse,
};

use crate::source::TextEdit;

const MAX_INDENT_WIDTH: usize = 32;

/// Local layout settings. Indivisible syntax can exceed `line_width`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FormatOptions {
    pub line_width: usize,
    pub indent_width: usize,
}

impl Default for FormatOptions {
    fn default() -> Self {
        Self {
            line_width: 100,
            indent_width: 4,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum FormatError {
    #[error("the CST does not cover the source bytes")]
    LosslessPrint,
    #[error("source has a syntax error ({0:?})")]
    InvalidSyntax(fret_syntax::DiagnosticCode),
    #[error("formatting changed the normalized CST")]
    ChangedSyntax,
    #[error("formatting did not reach a stable layout")]
    UnstableLayout,
    #[error("indent width exceeds {MAX_INDENT_WIDTH} columns")]
    IndentLimit,
    #[error("formatted output exceeds the Fret source byte limit")]
    OutputLimit,
}

/// Format a module, preserving opaque directives and literal bytes.
pub fn format_source(source: &str) -> Result<String, FormatError> {
    format_source_with_options(source, FormatOptions::default())
}

pub fn format_source_with_options(
    source: &str,
    options: FormatOptions,
) -> Result<String, FormatError> {
    Ok(format_module(source, options)?.text)
}

/// Return sorted, disjoint byte edits against `source`.
pub fn format_edits(source: &str) -> Result<Vec<TextEdit>, FormatError> {
    format_edits_with_options(source, FormatOptions::default())
}

pub fn format_edits_with_options(
    source: &str,
    options: FormatOptions,
) -> Result<Vec<TextEdit>, FormatError> {
    Ok(format_module(source, options)?.edits)
}

/// Print a parsed fragment at indent zero, without adding a terminal newline.
/// Callers choose the grammar entry point and check its parse diagnostics.
pub fn format_fragment(fragment: &Parse) -> Result<String, FormatError> {
    let root = fragment.root();
    if root.text() != fragment.source() {
        return Err(FormatError::LosslessPrint);
    }
    Ok(print(&root, FormatOptions::default(), false)?.text)
}

fn format_module(source: &str, options: FormatOptions) -> Result<Printed, FormatError> {
    if options.indent_width > MAX_INDENT_WIDTH {
        return Err(FormatError::IndentLimit);
    }
    let original = parse(source);
    let root = original.root();
    if original.source() != source || root.text() != source {
        return Err(FormatError::LosslessPrint);
    }
    if let Some(diagnostic) = original.diagnostics().first() {
        return Err(FormatError::InvalidSyntax(diagnostic.code));
    }
    let printed = print(&root, options, true)?;
    if printed.edits.is_empty() {
        return Ok(printed);
    }
    let candidate = parse(&printed.text);
    let candidate_root = candidate.root();
    if candidate_root.text() != printed.text {
        return Err(FormatError::LosslessPrint);
    }
    if !candidate.is_ok() || !same_normalized_syntax(&root, &candidate_root) {
        return Err(FormatError::ChangedSyntax);
    }
    if !print(&candidate_root, options, true)?.edits.is_empty() {
        return Err(FormatError::UnstableLayout);
    }
    Ok(printed)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Edge {
    Auto,
    Hard,
    Soft(usize),
}

struct Atom {
    range: Range<usize>,
    kind: K,
    owner: K,
    before: Edge,
    after: Edge,
    opens_block: bool,
    closes_block: bool,
    opens_group: Option<usize>,
    closes_group: bool,
    append_broken_comma: bool,
}

impl Atom {
    fn new(range: Range<usize>, kind: K, owner: K) -> Self {
        Self {
            range,
            kind,
            owner,
            before: Edge::Auto,
            after: Edge::Auto,
            opens_block: false,
            closes_block: false,
            opens_group: None,
            closes_group: false,
            append_broken_comma: false,
        }
    }
}

fn comment(kind: K) -> bool {
    matches!(kind, K::DocComment | K::LineComment | K::BlockComment)
}

fn line_breaks(text: &str) -> usize {
    text.bytes().filter(|&byte| byte == b'\n').count()
}

fn error_island(kind: K) -> bool {
    matches!(kind, K::ErrorNode | K::ErrorToken | K::BareCr)
}

/// An indivisible CST subtree. An opaque directive includes its spelling and
/// delimiters, so a newer grammar can assign any meaning to its interior trivia.
fn indivisible(node: &GreenNode) -> bool {
    match node.kind() {
        K::Selector
        | K::FlatSelector
        | K::PredRun
        | K::Query
        | K::FmtString
        | K::TokenPath
        | K::SurfaceKey
        | K::Ref
        | K::Writable
        | K::OpaqueTree => true,
        K::Name => !node.children().iter().any(
            |child| matches!(child, GreenElement::Node(child) if child.kind() == K::Turbofish),
        ),
        K::ExportPart | K::DirectiveAttachment | K::StandaloneLeaf | K::StandaloneBlock => {
            node.children().iter().any(|child| {
                match child {
                GreenElement::Node(child) if child.kind() == K::OpaqueTree => true,
                GreenElement::Node(child) if child.kind() == K::DirectivePayload => {
                    child.children().iter().any(|child| {
                        matches!(child, GreenElement::Node(child) if child.kind() == K::OpaqueTree)
                    })
                }
                _ => false,
            }
            })
        }
        _ => false,
    }
}

fn content_range(node: &GreenNode, start: usize) -> Option<Range<usize>> {
    fn boundary(node: &GreenNode, mut offset: usize, first: bool) -> Option<usize> {
        let find = |offset, child: &GreenElement| match child {
            GreenElement::Node(node) => boundary(node, offset, first),
            GreenElement::Token(token) if token.width > 0 && !token.kind.is_trivia() => {
                Some(offset + if first { 0 } else { token.width as usize })
            }
            _ => None,
        };
        if first {
            node.children().iter().find_map(|child| {
                let found = find(offset, child);
                offset += child.text_len() as usize;
                found
            })
        } else {
            offset += node.text_len() as usize;
            node.children().iter().rev().find_map(|child| {
                offset -= child.text_len() as usize;
                find(offset, child)
            })
        }
    }
    Some(boundary(node, start, true)?..boundary(node, start, false)?)
}

#[derive(Clone, Copy)]
enum Delimited {
    Block,
    List { flat_padding: usize },
}

fn delimited(owner: K, token: K, fixed_emit_args: bool) -> Option<(K, Delimited)> {
    let list = |close, flat_padding| Some((close, Delimited::List { flat_padding }));
    match (owner, token) {
        (K::Enum | K::ImportList | K::RecordExpr | K::MatchExpr, K::LBrace) => list(K::RBrace, 1),
        (_, K::LBrace) => Some((K::RBrace, Delimited::Block)),
        (K::ListExpr, K::LBracket) => list(K::RBracket, 0),
        (K::TypeExpr | K::TypeParams | K::Turbofish, K::Lt) => list(K::Gt, 0),
        (
            K::SharedStyle
            | K::InlineStyle
            | K::ExportPart
            | K::Actuals
            | K::SlotArgs
            | K::CallExpr
            | K::FnParams
            | K::On
            | K::MatchExpr
            | K::MatchNode
            | K::MatchHandler
            | K::TuplePattern
            | K::Case
            | K::EnumCase
            | K::Event
            | K::Action
            | K::DirectiveAttachment
            | K::StandaloneLeaf
            | K::StandaloneBlock,
            K::LParen,
        ) => list(K::RParen, 0),
        (K::EmitOp, K::LParen) if !fixed_emit_args => list(K::RParen, 0),
        _ => None,
    }
}

fn collect_atoms(node: &GreenNode, start: usize, source: &str, atoms: &mut Vec<Atom>) {
    let owner = node.kind();
    if owner == K::ErrorNode {
        if node.text_len() > 0 {
            atoms.push(Atom::new(
                start..start + node.text_len() as usize,
                owner,
                owner,
            ));
        }
        return;
    }
    if indivisible(node)
        && let Some(range) = content_range(node, start)
    {
        let end = range.end;
        atoms.push(Atom::new(range, owner, owner));
        collect_tail_comments(node, start, end, atoms);
        return;
    }
    let mut offset = start;
    let mut delimiter = None;
    for child in node.children() {
        let end = offset + child.text_len() as usize;
        match child {
            GreenElement::Node(child) => {
                let first = atoms.len();
                collect_atoms(child, offset, source, atoms);
                if (owner == K::Module || matches!(delimiter, Some((_, _, Delimited::Block))))
                    && let Some(atom) = atoms.get_mut(first)
                {
                    atom.before = Edge::Hard;
                }
            }
            GreenElement::Token(token)
                if offset != end
                    && (!token.kind.is_trivia()
                        || comment(token.kind)
                        || matches!(token.kind, K::BareCr | K::Bom)) =>
            {
                let kind = token.kind;
                let index = atoms.len();
                let mut atom = Atom::new(offset..end, kind, owner);
                if owner == K::DirectivePayload && kind == K::Comma {
                    atom.after = Edge::Soft(1);
                }
                if let Some((close, opener, layout)) = delimiter {
                    if kind == close {
                        close_delimiter(atoms, &mut atom, opener, layout);
                        delimiter = None;
                    } else if kind == K::Comma && matches!(layout, Delimited::List { .. }) {
                        atom.after = Edge::Soft(1);
                    }
                } else {
                    let fixed_emit_args = owner == K::EmitOp
                        && atoms
                            .iter()
                            .rfind(|prev| !comment(prev.kind))
                            .is_some_and(|prev| {
                                prev.kind == K::Ident
                                    && matches!(
                                        &source[prev.range.clone()],
                                        "emit" | "write_intent"
                                    )
                            });
                    if let Some((close, layout)) = delimited(owner, kind, fixed_emit_args) {
                        delimiter = Some((close, index, layout));
                    }
                }
                atoms.push(atom);
            }
            _ => {}
        }
        offset = end;
    }
}

fn collect_tail_comments(node: &GreenNode, start: usize, end: usize, atoms: &mut Vec<Atom>) {
    let mut offset = start;
    for child in node.children() {
        let next = offset + child.text_len() as usize;
        if next > end {
            match child {
                GreenElement::Node(child) => collect_tail_comments(child, offset, end, atoms),
                GreenElement::Token(token) if comment(token.kind) || token.kind == K::BareCr => {
                    atoms.push(Atom::new(offset..next, token.kind, node.kind()));
                }
                _ => {}
            }
        }
        offset = next;
    }
}

fn close_delimiter(atoms: &mut [Atom], closer: &mut Atom, opener: usize, layout: Delimited) {
    let index = atoms.len();
    if opener + 1 == index {
        return;
    }
    match layout {
        Delimited::Block => {
            atoms[opener].opens_block = true;
            closer.closes_block = true;
            closer.before = Edge::Hard;
        }
        Delimited::List { flat_padding } => {
            atoms[opener].opens_group = Some(index);
            atoms[opener].after = Edge::Soft(flat_padding);
            closer.closes_group = true;
            closer.before = Edge::Soft(flat_padding);
            if let Some(last) = atoms[opener + 1..]
                .iter_mut()
                .rfind(|atom| !comment(atom.kind))
                && last.kind != K::Comma
                && !matches!(
                    closer.owner,
                    K::ExportPart
                        | K::DirectiveAttachment
                        | K::StandaloneLeaf
                        | K::StandaloneBlock
                        | K::EnumCase
                        | K::Event
                        | K::Action
                )
            {
                last.append_broken_comma = true;
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Gap {
    Original,
    Spaces(usize),
    Lines(usize),
    Soft(usize),
}

fn gap(source: &str, left: &Atom, right: &Atom) -> Gap {
    let original = &source[left.range.end..right.range.start];
    if error_island(left.kind) || error_island(right.kind) {
        return Gap::Original;
    }
    if left.kind == K::Bom {
        return Gap::Spaces(0);
    }
    let lines = line_breaks(original);
    let hard = || Gap::Lines(lines.clamp(1, 2));
    if comment(right.kind) {
        // A comment that starts on the previous token's line stays there.
        return if lines == 0 { Gap::Spaces(1) } else { hard() };
    }
    if comment(left.kind) && (lines > 0 || matches!(left.kind, K::LineComment | K::DocComment)) {
        return hard();
    }
    match (right.before, left.after) {
        (Edge::Hard, _) | (_, Edge::Hard) => hard(),
        (Edge::Soft(flat), _) | (_, Edge::Soft(flat)) => Gap::Soft(flat),
        _ if comment(left.kind) => Gap::Spaces(1),
        _ => Gap::Spaces(usize::from(space_between(source, left, right))),
    }
}

fn space_between(source: &str, left: &Atom, right: &Atom) -> bool {
    match (left.kind, right.kind) {
        (_, K::Colon) => right.owner == K::TernaryExpr,
        (_, K::Lt | K::Gt | K::Question) if type_delimiter(right.owner) => false,
        (K::Lt, _) if type_delimiter(left.owner) => false,
        (K::Bang | K::Minus, _) if left.owner == K::PrefixExpr => false,
        (K::Minus, _) if left.owner == K::Case => false,
        (K::NumCandidate, K::Dot) if right.owner == K::PostfixField => true,
        (K::At | K::Ellipsis | K::LParen | K::LBracket | K::Dot | K::ColonColon, _)
        | (_, K::Comma | K::Semicolon | K::RParen | K::RBracket | K::Dot | K::ColonColon) => false,
        (_, K::LBracket) if right.owner == K::PostfixIndex => false,
        (_, K::LParen) => {
            matches!(
                right.owner,
                K::IfNode
                    | K::IfHandler
                    | K::MatchExpr
                    | K::MatchNode
                    | K::MatchHandler
                    | K::TuplePattern
                    | K::ForNode
                    | K::SharedStyle
                    | K::InlineStyle
            ) || (right.owner == K::EmitOp && &source[left.range.clone()] == "emit")
        }
        (K::LBrace, K::RBrace) => false,
        _ => true,
    }
}

fn type_delimiter(owner: K) -> bool {
    matches!(
        owner,
        K::TypeExpr | K::Forward | K::TypeParams | K::Turbofish
    )
}

struct Printed {
    text: String,
    edits: Vec<TextEdit>,
}

struct Printer<'a> {
    source: &'a str,
    printed: Printed,
    cursor: usize,
    column: usize,
    level: usize,
    newline: &'a str,
    options: FormatOptions,
}

impl<'a> Printer<'a> {
    fn push_gap(
        &mut self,
        end: usize,
        gap: Gap,
        broken: bool,
        comma: bool,
    ) -> Result<(), FormatError> {
        let start = self.printed.text.len();
        let padding = |lines| lines * self.newline.len() + self.level * self.options.indent_width;
        let len = match gap {
            Gap::Original => end - self.cursor,
            Gap::Spaces(count) => count,
            Gap::Soft(count) if !broken => count,
            Gap::Soft(_) => padding(1),
            Gap::Lines(count) => padding(count),
        };
        check_output_size(start + len + usize::from(comma))?;
        if comma {
            self.printed.text.push(',');
        }
        match gap {
            Gap::Original => self.printed.text.push_str(&self.source[self.cursor..end]),
            Gap::Spaces(count) => self.pad(count),
            Gap::Soft(count) if !broken => self.pad(count),
            Gap::Soft(_) => self.lines(1),
            Gap::Lines(count) => self.lines(count),
        }
        let replacement = &self.printed.text[start..];
        self.column = advance_column(self.column, replacement);
        gap_edits(
            self.cursor,
            &self.source[self.cursor..end],
            replacement,
            &mut self.printed.edits,
        );
        self.cursor = end;
        Ok(())
    }

    fn pad(&mut self, count: usize) {
        self.printed.text.extend(std::iter::repeat_n(' ', count));
    }

    fn lines(&mut self, count: usize) {
        for _ in 0..count {
            self.printed.text.push_str(self.newline);
        }
        self.pad(self.level * self.options.indent_width);
    }
}

fn advance_column(column: usize, text: &str) -> usize {
    text.rsplit_once('\n').map_or_else(
        || column + text.chars().count(),
        |(_, tail)| tail.chars().count(),
    )
}

fn check_output_size(len: usize) -> Result<(), FormatError> {
    if len > fret_syntax::ParseLimits::default().max_bytes as usize {
        return Err(FormatError::OutputLimit);
    }
    Ok(())
}

fn print(
    root: &SyntaxNode,
    options: FormatOptions,
    terminal_newline: bool,
) -> Result<Printed, FormatError> {
    let source = root.text();
    check_output_size(source.len())?;
    let mut atoms = Vec::new();
    collect_atoms(root.green(), 0, source, &mut atoms);
    let mut gaps = vec![Gap::Spaces(0)];
    gaps.extend(atoms.windows(2).map(|pair| gap(source, &pair[0], &pair[1])));
    if atoms.first().is_some_and(|atom| error_island(atom.kind)) {
        gaps[0] = Gap::Original;
    }
    let mut printer = Printer {
        source,
        printed: Printed {
            text: String::with_capacity(source.len()),
            edits: Vec::new(),
        },
        cursor: 0,
        column: 0,
        level: 0,
        newline: layout_newline(source, &atoms),
        options,
    };
    let flat = flat_prefixes(source, &atoms, &gaps);
    let mut groups = Vec::new();
    let mut comma = false;
    for (index, atom) in atoms.iter().enumerate() {
        if atom.closes_block || (atom.closes_group && groups.last() == Some(&true)) {
            printer.level -= 1;
        }
        let broken = groups.last().copied().unwrap_or(false);
        // A synthesized comma is part of the following byte gap, even when
        // a trailing comment or a line break follows the list element.
        printer.push_gap(atom.range.start, gaps[index], broken, comma)?;
        if let Some(end) = atom.opens_group {
            let width = flat[end + 1].0 - flat[index + 1].0;
            let hard_lines = flat[end + 1].1 != flat[index + 1].1;
            let opener = &source[atom.range.clone()];
            let broken =
                hard_lines || printer.column + opener.chars().count() + width > options.line_width;
            groups.push(broken);
            printer.level += usize::from(broken);
        }
        let text = &source[atom.range.clone()];
        check_output_size(printer.printed.text.len() + text.len())?;
        printer.printed.text.push_str(text);
        printer.column = advance_column(printer.column, text);
        printer.cursor = atom.range.end;
        if atom.closes_group {
            groups.pop();
        }
        printer.level += usize::from(atom.opens_block);
        comma = atom.append_broken_comma && groups.last() == Some(&true);
    }
    let tail = match atoms.last() {
        Some(atom) if error_island(atom.kind) => Gap::Original,
        Some(_) if terminal_newline => Gap::Lines(1),
        _ => Gap::Spaces(0),
    };
    printer.push_gap(source.len(), tail, false, false)?;
    Ok(printer.printed)
}

fn layout_newline<'a>(source: &'a str, atoms: &[Atom]) -> &'a str {
    let mut start = 0;
    for atom in atoms {
        let gap = &source[start..atom.range.start];
        if let Some(range) = newline_ranges(gap).next() {
            return &gap[range];
        }
        start = atom.range.end;
    }
    let tail = &source[start..];
    newline_ranges(tail)
        .next()
        .map_or("\n", |range| &tail[range])
}

// Prefix widths let each group choose between its flat and broken layout
// without rescanning nested groups or looking beyond its matching delimiter.
fn flat_prefixes(source: &str, atoms: &[Atom], gaps: &[Gap]) -> Vec<(usize, usize)> {
    let mut lengths = Vec::with_capacity(atoms.len() + 1);
    let (mut width, mut hard, mut cursor) = (0, 0, 0);
    lengths.push((width, hard));
    for (atom, gap) in atoms.iter().zip(gaps) {
        match gap {
            Gap::Spaces(n) | Gap::Soft(n) => width += n,
            Gap::Lines(n) => hard += n,
            Gap::Original => {
                let gap = &source[cursor..atom.range.start];
                hard += line_breaks(gap);
                width += gap.chars().count();
            }
        }
        let text = &source[atom.range.clone()];
        width += text.chars().count();
        hard += line_breaks(text);
        lengths.push((width, hard));
        cursor = atom.range.end;
    }
    lengths
}

fn newline_ranges(text: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    text.match_indices('\n').map(|(index, _)| {
        let crlf = index > 0 && text.as_bytes()[index - 1] == b'\r';
        (index - usize::from(crlf))..index + 1
    })
}

fn gap_edits(start: usize, original: &str, replacement: &str, edits: &mut Vec<TextEdit>) {
    let (prefix, suffix) = common_boundaries(original, replacement);
    if prefix == original.len() && prefix == replacement.len() {
        return;
    }
    let start = start + prefix;
    let original = &original[prefix..original.len() - suffix];
    let replacement = &replacement[prefix..replacement.len() - suffix];
    // A hard line can stay in place while the whitespace on both sides changes.
    let mut old_lines = newline_ranges(original);
    let mut old = 0;
    let mut new = 0;
    for line in newline_ranges(replacement) {
        let Some(matching) =
            old_lines.find(|range| original[range.clone()] == replacement[line.clone()])
        else {
            break;
        };
        edits.extend(minimize_edit(
            start + old,
            &original[old..matching.start],
            &replacement[new..line.start],
        ));
        old = matching.end;
        new = line.end;
    }
    edits.extend(minimize_edit(
        start + old,
        &original[old..],
        &replacement[new..],
    ));
}

/// Trim a CST replacement to its changed bytes, keeping scalar and CRLF
/// boundaries addressable by both byte offsets and LSP positions.
pub(super) fn minimize_edit(start: usize, original: &str, replacement: &str) -> Option<TextEdit> {
    if original == replacement {
        return None;
    }
    let (prefix, suffix) = common_boundaries(original, replacement);
    Some(TextEdit {
        start: start + prefix,
        end: start + original.len() - suffix,
        replacement: replacement[prefix..replacement.len() - suffix].to_owned(),
    })
}

fn common_boundaries(original: &str, replacement: &str) -> (usize, usize) {
    let mut prefix = original
        .chars()
        .zip(replacement.chars())
        .take_while(|(old, new)| old == new)
        .map(|(ch, _)| ch.len_utf8())
        .sum::<usize>();
    if splits_crlf(original, prefix) || splits_crlf(replacement, prefix) {
        prefix -= 1;
    }
    let mut suffix = original[prefix..]
        .chars()
        .rev()
        .zip(replacement[prefix..].chars().rev())
        .take_while(|(old, new)| old == new)
        .map(|(ch, _)| ch.len_utf8())
        .sum::<usize>();
    if splits_crlf(original, original.len() - suffix)
        || splits_crlf(replacement, replacement.len() - suffix)
    {
        suffix -= 1;
    }
    (prefix, suffix)
}

fn splits_crlf(text: &str, at: usize) -> bool {
    at > 0 && text.as_bytes().get(at - 1..=at) == Some(b"\r\n")
}

fn same_normalized_syntax(left: &SyntaxNode, right: &SyntaxNode) -> bool {
    #[derive(PartialEq, Eq)]
    enum Entry<'a> {
        Enter(K),
        Leave,
        Token(K, &'a str),
    }

    fn normalize<'a>(node: &GreenNode, source: &'a str, entries: &mut Vec<Entry<'a>>) {
        let kind = node.kind();
        entries.push(Entry::Enter(kind));
        if kind == K::ErrorNode {
            entries.push(Entry::Token(kind, source));
        } else {
            let mut offset = 0;
            let children = node.children();
            for (index, child) in children.iter().enumerate() {
                let end = offset + child.text_len() as usize;
                let text = &source[offset..end];
                match child {
                    GreenElement::Node(child) => normalize(child, text, entries),
                    GreenElement::Token(token)
                        if (!token.kind.is_trivia() || token.kind == K::BareCr)
                            && (token.kind != K::Comma
                                || !trailing_comma(kind, &children[index + 1..])) =>
                    {
                        entries.push(Entry::Token(token.kind, text));
                    }
                    _ => {}
                }
                offset = end;
            }
        }
        entries.push(Entry::Leave);
    }

    let mut lhs = Vec::new();
    let mut rhs = Vec::new();
    normalize(left.green(), left.text(), &mut lhs);
    normalize(right.green(), right.text(), &mut rhs);
    lhs == rhs
}

fn trailing_comma(owner: K, suffix: &[GreenElement]) -> bool {
    let closer = suffix
        .iter()
        .find(|element| !matches!(element, GreenElement::Token(token) if token.kind.is_trivia()));
    let Some(GreenElement::Token(closer)) = closer else {
        return false;
    };
    let opener = match closer.kind {
        K::RParen => K::LParen,
        K::RBracket => K::LBracket,
        K::RBrace => K::LBrace,
        K::Gt => K::Lt,
        _ => return false,
    };
    matches!(
        delimited(owner, opener, false),
        Some((_, Delimited::List { .. }))
    )
}

/// The physical item plus its leading docs and same-line trailing comments.
/// Indentation, line terminators, and comments owned by the parent are excluded.
pub(super) fn owned_item_range(node: &SyntaxNode) -> TextRange {
    let raw = node.range();
    let Some(core) = content_range(node.green(), raw.start as usize) else {
        return raw;
    };
    let parent = node.parent().unwrap_or(node);
    let base = parent.range().start as usize;
    let mut next = base + parent.text().len();
    for element in parent.children_with_tokens() {
        let range = element.range();
        let bounds = match element {
            SyntaxElement::Node(child) => content_range(child.green(), range.start as usize),
            SyntaxElement::Token(token) if !token.kind().is_trivia() && !range.is_empty() => {
                Some(range.start as usize..range.end as usize)
            }
            _ => None,
        };
        if let Some(bounds) = bounds
            && bounds.start >= core.end
        {
            next = bounds.start;
            break;
        }
    }
    let start = node
        .leading_doc_comments()
        .first()
        .map_or(core.start, |doc| doc.range().start as usize);
    let mut trailing = Vec::new();
    collect_comments(parent.green(), base, core.end..next, &mut trailing);
    let mut end = core.end;
    for (_, range) in trailing {
        if line_breaks(&parent.text()[end - base..range.start - base]) > 0 {
            break;
        }
        end = range.end;
        if line_breaks(&parent.text()[range.start - base..end - base]) > 0 {
            break;
        }
    }
    TextRange::new(start as u32, end as u32)
}

fn collect_comments(
    node: &GreenNode,
    offset: usize,
    within: Range<usize>,
    comments: &mut Vec<(K, Range<usize>)>,
) {
    let mut start = offset;
    for child in node.children() {
        let end = start + child.text_len() as usize;
        if within.end <= start {
            break;
        }
        if within.start < end {
            match child {
                GreenElement::Node(child) => {
                    collect_comments(child, start, within.clone(), comments)
                }
                GreenElement::Token(token)
                    if within.start <= start && end <= within.end && comment(token.kind) =>
                {
                    comments.push((token.kind, start..end));
                }
                _ => {}
            }
        }
        start = end;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn item_ranges_give_patch_moves_only_owned_comments() {
        let source = concat!(
            "@fret(1)\r\n",
            "template Main {\r\n",
            "  /// dangling docs\r\n\r\n",
            "  /// first doc\r\n",
            "  /// second doc\r\n",
            "  View &first {} /// on the first item's line\r\n",
            "  View &second /* trailing\r\n",
            "  multi-line comment */\r\n",
            "  /// docs for third\r\n",
            "  View &third\r\n",
            "  // dangling\r\n",
            "}\r\n",
        );
        let expected = [
            "/// first doc\n/// second doc\nView &first {} /// on the first item's line",
            "View &second /* trailing\n  multi-line comment */",
            "/// docs for third\nView &third",
        ];
        for text in [source.to_owned(), format_source(source).unwrap()] {
            let parsed = parse(&text);
            assert!(parsed.is_ok(), "{:?}", parsed.diagnostics());
            let items: Vec<_> = parsed
                .root()
                .descendants()
                .filter(|node| node.kind() == K::Node)
                .map(|node| {
                    let range = owned_item_range(&node);
                    let owned = &text[range.start as usize..range.end as usize];
                    owned
                        .lines()
                        .enumerate()
                        .map(|(index, line)| {
                            if index == 0 || line.contains("multi-line comment") {
                                line
                            } else {
                                line.trim_start()
                            }
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .collect();
            assert_eq!(items, expected);
        }
    }
}
