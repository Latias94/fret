//! Lossless source-backed syntax for the Fret language.
#![forbid(unsafe_code)]
#![warn(missing_debug_implementations)]

pub mod ast;
mod cst;
mod diagnostic;
mod kind;
pub mod lexer;
mod parser;
mod revision;
mod source;
mod span;
mod string_literal;

pub use cst::*;
pub use diagnostic::*;
pub use kind::*;
use parser::Entry;
pub use parser::{BuiltinDirective, value as is_value_name};
pub use source::*;
pub use span::*;
use std::sync::Arc;
pub use string_literal::{decode_cooked_string_body, decode_string_literal};

/// Resource budgets for lexing and parsing untrusted source text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParseLimits {
    pub max_bytes: u32,
    pub max_depth: usize,
    pub max_errors: usize,
}
impl Default for ParseLimits {
    fn default() -> Self {
        Self {
            max_bytes: 8 * 1024 * 1024,
            max_depth: 128,
            max_errors: 128,
        }
    }
}
impl ParseLimits {
    pub(crate) fn depth(self) -> usize {
        self.max_depth.min(128)
    }
    fn accepts_bytes(self, len: usize) -> bool {
        len <= self.max_bytes as usize
    }
    fn token_budget(self) -> usize {
        (self.max_bytes as usize).min(1 << 20)
    }
    fn checkpoint_budget(self) -> usize {
        self.token_budget().min(1 << 19)
    }
}
/// Immutable syntax snapshot, including recovery diagnostics.
#[derive(Clone, Debug)]
pub struct Parse {
    source: Source,
    green: Arc<GreenNode>,
    diagnostics: Vec<Diagnostic>,
    limits: ParseLimits,
    entry: Entry,
    revision: Option<TextRange>,
    checkpoints: Arc<Vec<lexer::LexerCheckpoint>>,
    delimiter_depth: usize,
}
impl Parse {
    pub fn root(&self) -> SyntaxNode {
        SyntaxNode::root(self.source.clone(), self.green.clone())
    }
    pub fn source(&self) -> &str {
        &self.source
    }
    pub fn diagnostics(&self) -> &[Diagnostic] {
        &self.diagnostics
    }
    /// The exact decimal revision spelling selected by the source envelope.
    pub fn revision(&self) -> Option<&str> {
        let range = self.revision?;
        self.source.get(range.start as usize..range.end as usize)
    }
    pub fn is_ok(&self) -> bool {
        self.diagnostics.is_empty()
    }
    pub fn line_index(&self) -> LineIndex {
        LineIndex::from_source(self.source.clone())
    }
    pub fn checkpoints(&self) -> &[lexer::LexerCheckpoint] {
        &self.checkpoints
    }
    pub fn lossless_print(&self) -> String {
        self.root().lossless_print()
    }
}
fn parse_entry(source: &str, limits: ParseLimits, entry: Entry) -> Parse {
    if !limits.accepts_bytes(source.len()) {
        return byte_limit_parse(limits, entry);
    }
    parse_snapshot(Source::Shared(Arc::from(source)), limits, entry)
}
fn byte_limit_parse(limits: ParseLimits, entry: Entry) -> Parse {
    Parse {
        source: Source::Shared(Arc::from("")),
        green: GreenNode::new(entry.root_kind(), Vec::new()),
        diagnostics: vec![Diagnostic::new(
            DiagnosticCode::ByteLimitExceeded,
            TextRange::default(),
            "source byte limit exceeded",
        )],
        limits,
        entry,
        revision: None,
        checkpoints: Arc::default(),
        delimiter_depth: 0,
    }
}

fn parse_byte_entry(source: &[u8], limits: ParseLimits, entry: Entry) -> Result<Parse, Diagnostic> {
    if !limits.accepts_bytes(source.len()) {
        return Ok(byte_limit_parse(limits, entry));
    }
    let source = std::str::from_utf8(source).map_err(|error| {
        let start = error.valid_up_to() as u32;
        Diagnostic::new(
            DiagnosticCode::InvalidUtf8,
            TextRange::new(start, start + 1),
            "invalid UTF-8",
        )
    })?;
    Ok(parse_entry(source, limits, entry))
}
struct ParsedParts {
    green: Arc<GreenNode>,
    diagnostics: Vec<Diagnostic>,
    checkpoints: Vec<lexer::LexerCheckpoint>,
    delimiter_depth: usize,
    revision: Option<TextRange>,
}
fn parse_parts(
    source: &str,
    limits: ParseLimits,
    entry: Entry,
    at_source_end: bool,
) -> ParsedParts {
    let mut lexed = match entry {
        Entry::Interpolation => lexer::lex_interpolation(source, limits),
        Entry::Module | Entry::TokenTree => lexer::lex_envelope(source, limits),
        _ => lexer::lex(source, limits),
    };
    let checkpoints = std::mem::take(&mut lexed.checkpoints);
    let delimiter_depth = lexed.delimiter_depth;
    let header = revision::inspect(
        source,
        &mut lexed,
        limits,
        matches!(entry, Entry::Module | Entry::TokenTree),
    );
    let selected = if entry == Entry::Module
        && !header.is_some_and(|header| {
            &source[header.revision.start as usize..header.revision.end as usize] == "1"
        }) {
        Entry::TokenTree
    } else {
        entry
    };
    if selected == Entry::Module {
        lexer::validate_numbers(source, &mut lexed, limits);
    }
    let (green, diagnostics) =
        parser::Parser::run(source, lexed, limits, selected, header, at_source_end);
    ParsedParts {
        green,
        diagnostics,
        checkpoints,
        delimiter_depth,
        revision: header.map(|header| header.revision),
    }
}
fn parse_snapshot(source: Source, limits: ParseLimits, entry: Entry) -> Parse {
    let ParsedParts {
        green,
        diagnostics,
        checkpoints,
        delimiter_depth,
        revision,
    } = parse_parts(&source, limits, entry, true);
    Parse {
        source,
        green,
        diagnostics,
        limits,
        entry,
        revision,
        checkpoints: Arc::new(checkpoints),
        delimiter_depth,
    }
}
pub fn parse(source: &str) -> Parse {
    parse_with_limits(source, ParseLimits::default())
}
/// Parse a module within the supplied budgets. An oversized input returns an
/// empty snapshot with a [`DiagnosticCode::ByteLimitExceeded`] diagnostic.
pub fn parse_with_limits(source: &str, limits: ParseLimits) -> Parse {
    parse_entry(source, limits, Entry::Module)
}
/// Parse a byte source without substituting invalid UTF-8.
pub fn parse_bytes(source: &[u8]) -> Result<Parse, Diagnostic> {
    parse_bytes_with_limits(source, ParseLimits::default())
}
pub fn parse_bytes_with_limits(source: &[u8], limits: ParseLimits) -> Result<Parse, Diagnostic> {
    parse_byte_entry(source, limits, Entry::Module)
}
/// Index the frozen token envelope without parsing any revision's item grammar.
pub fn index_token_tree(source: &str) -> Parse {
    index_token_tree_with_limits(source, ParseLimits::default())
}
pub fn index_token_tree_with_limits(source: &str, limits: ParseLimits) -> Parse {
    parse_entry(source, limits, Entry::TokenTree)
}
pub fn index_token_tree_bytes(source: &[u8], limits: ParseLimits) -> Result<Parse, Diagnostic> {
    parse_byte_entry(source, limits, Entry::TokenTree)
}
pub fn parse_expr(source: &str) -> Parse {
    parse_entry(source, ParseLimits::default(), Entry::Expr)
}
pub fn parse_selector(source: &str) -> Parse {
    parse_entry(source, ParseLimits::default(), Entry::Selector)
}
/// Parse an interpolation body such as `hp:.2`, optionally enclosed in `{}`.
/// A leading `{` is the interpolation opener; group a record expression to
/// use it as an unbraced body.
pub fn parse_interpolation(source: &str) -> Parse {
    parse_entry(source, ParseLimits::default(), Entry::Interpolation)
}
pub fn parse_type(source: &str) -> Parse {
    parse_entry(source, ParseLimits::default(), Entry::Type)
}
pub fn parse_token_path(source: &str) -> Parse {
    parse_entry(source, ParseLimits::default(), Entry::Path)
}
pub fn parse_body_item(source: &str) -> Parse {
    parse_entry(source, ParseLimits::default(), Entry::Body)
}
pub fn parse_top_item(source: &str) -> Parse {
    parse_entry(source, ParseLimits::default(), Entry::Top)
}
/// Syntactic attachment context for typed directive fragments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirectiveOwner {
    Module,
    Theme,
    Template,
    Node,
    Style,
    Param,
    Extern,
    State,
    Action,
    Consume,
    Slot,
    Arm,
    /// Suffix on an eager inner `for` loop.
    For,
    /// The `@virtual` source in a `for` header.
    VirtualFor,
    Keyframes,
    Frame,
    Keymap,
    Body,
    Declaration,
    NodeHead,
    Conditional,
    NodeWhen,
    Skin,
    Mod,
}
/// Parse a complete standalone directive in a node context.
pub fn parse_directive_payload(source: &str) -> Parse {
    parse_directive(source, DirectiveOwner::Node, true)
}
/// Parse a directive, including its `@key` head, in its actual owner context.
pub fn parse_directive(source: &str, owner: DirectiveOwner, standalone: bool) -> Parse {
    parse_entry(
        source,
        ParseLimits::default(),
        Entry::Directive(owner, standalone),
    )
}
/// Reparse an edited snapshot, widening to the full entry point when necessary.
/// An invalid range or an edit exceeding the byte budget leaves the previous
/// snapshot unchanged and adds a diagnostic.
pub fn reparse_incremental(prev: &Parse, edit: TextEdit) -> Parse {
    let a = edit.range.start as usize;
    let b = edit.range.end as usize;
    if a > b || !prev.source.is_char_boundary(a) || !prev.source.is_char_boundary(b) {
        return rejected_edit(
            prev,
            edit.range.start.min(prev.source.len() as u32),
            DiagnosticCode::InvalidEdit,
            format!(
                "invalid edit range {}..{}",
                edit.range.start, edit.range.end
            ),
        );
    }
    let Some(new_len) = prev
        .source
        .len()
        .checked_sub(b - a)
        .and_then(|len| len.checked_add(edit.replacement.len()))
        .filter(|&len| prev.limits.accepts_bytes(len))
    else {
        return rejected_edit(
            prev,
            edit.range.start,
            DiagnosticCode::ByteLimitExceeded,
            "edited source byte limit exceeded".into(),
        );
    };
    let mut source = String::with_capacity(new_len);
    source.push_str(&prev.source[..a]);
    source.push_str(&edit.replacement);
    source.push_str(&prev.source[b..]);
    let source = Source::Edited(Arc::new(source));
    if let Some(result) = reparse_item(prev, &source, &edit) {
        return result;
    }
    let mut result = parse_snapshot(source, prev.limits, prev.entry);
    // Reuse equal, unaffected green subtrees from the previous snapshot.
    let old = prev.green.children();
    let new = result.green.children();
    let mut children = new.to_vec();
    let mut offset = 0;
    for (i, child) in new.iter().enumerate() {
        let end = offset + child.text_len();
        if end <= edit.range.start && old.get(i) == Some(child) {
            children[i] = old[i].clone();
        }
        offset = end;
    }
    let mut old_offset = prev.green.text_len();
    let mut new_offset = result.green.text_len();
    for (i, (old_child, new_child)) in old.iter().rev().zip(new.iter().rev()).enumerate() {
        old_offset -= old_child.text_len();
        new_offset -= new_child.text_len();
        if old_offset < edit.range.end
            || new_offset
                < edit
                    .range
                    .start
                    .saturating_add(edit.replacement.len().min(u32::MAX as usize) as u32)
            || old_child != new_child
        {
            break;
        }
        let index = new.len() - 1 - i;
        children[index] = old_child.clone();
    }
    result.green = GreenNode::new(result.green.kind(), children);
    result
}

fn rejected_edit(prev: &Parse, mut offset: u32, code: DiagnosticCode, message: String) -> Parse {
    while !prev.source.is_char_boundary(offset as usize) {
        offset -= 1;
    }
    let mut result = prev.clone();
    result
        .diagnostics
        .truncate(prev.limits.max_errors.max(1) - 1);
    result.diagnostics.push(Diagnostic::new(
        code,
        TextRange::new(offset, offset),
        message,
    ));
    result
}

/// Try the innermost independently restartable declaration, then its enclosing
/// top-level item. Dirty boundaries and ambiguous entry/exit conditions widen
/// to the full module.
fn reparse_item(prev: &Parse, source: &Source, edit: &TextEdit) -> Option<Parse> {
    if prev.entry != Entry::Module || prev.revision() != Some("1") || !prev.is_ok() {
        return None;
    }
    let mut candidates = Vec::new();
    let mut path = Vec::new();
    find_regions(&prev.green, 0, 0, edit.range, &mut path, &mut candidates);
    for region in candidates.iter().rev() {
        if let Some(result) = reparse_region(prev, source, edit, region) {
            return Some(result);
        }
    }
    None
}

struct Region {
    path: Vec<usize>,
    start: u32,
    end: u32,
    enclosing_depth: usize,
    kind: SyntaxKind,
    entry: Entry,
}
fn find_regions(
    node: &GreenNode,
    mut start: u32,
    mut enclosing_depth: usize,
    edit: TextRange,
    path: &mut Vec<usize>,
    regions: &mut Vec<Region>,
) {
    for (index, child) in node.children().iter().enumerate() {
        let end = start + child.text_len();
        // On a clean tree, complete sibling nodes on the path to a region
        // are balanced. Track the delimiter tokens in the enclosing nodes.
        if let GreenElement::Token(token) = child {
            if token.kind.closer().is_some() {
                enclosing_depth += 1;
            } else if token.kind.is_closer() {
                enclosing_depth = enclosing_depth.saturating_sub(1);
            }
        } else if let GreenElement::Node(child) = child
            && start < edit.start
            && edit.end < end
        {
            path.push(index);
            let entry = if path.len() == 1 && child.kind() != SyntaxKind::FretHeader {
                Some(Entry::Top)
            } else if child.kind() == SyntaxKind::Property
                && property_value_start(child).is_some_and(|value| start + value < edit.start)
            {
                // The property key participates in its enclosing block's
                // dispatch. Only the value is independently restartable.
                Some(Entry::SkinProp)
            } else {
                None
            };
            if let Some(entry) = entry {
                regions.push(Region {
                    path: path.clone(),
                    start,
                    end,
                    enclosing_depth,
                    kind: child.kind(),
                    entry,
                });
            }
            find_regions(child, start, enclosing_depth, edit, path, regions);
            path.pop();
            break;
        }
        start = end;
    }
}
fn property_value_start(node: &GreenNode) -> Option<u32> {
    let mut offset = 0;
    for element in node.children() {
        offset += element.text_len();
        if matches!(element, GreenElement::Token(token) if token.kind == SyntaxKind::Colon) {
            return Some(offset);
        }
    }
    None
}

fn replace_green(node: &GreenNode, path: &[usize], replacement: &Arc<GreenNode>) -> Arc<GreenNode> {
    let Some((&index, rest)) = path.split_first() else {
        return replacement.clone();
    };
    let mut children = node.children().to_vec();
    if let GreenElement::Node(child) = &children[index] {
        children[index] = GreenElement::Node(replace_green(child, rest, replacement));
    }
    GreenNode::new(node.kind(), children)
}
fn reparse_region(
    prev: &Parse,
    source: &Source,
    edit: &TextEdit,
    region: &Region,
) -> Option<Parse> {
    let Region {
        start,
        end,
        enclosing_depth,
        kind,
        entry,
        path,
    } = region;
    let (start, end) = (*start, *end);
    // The source suffix must start at a stable separator. A property must
    // retain its explicit leaf terminator when parsed independently.
    let last_byte = prev.source.as_bytes()[end as usize - 1];
    if (*entry == Entry::SkinProp && !matches!(last_byte, b';' | b'\n'))
        || (end as usize != prev.source.len() && !matches!(last_byte, b'}' | b';' | b'\n'))
    {
        return None;
    }
    let new_end = end
        .checked_sub(edit.range.len())?
        .checked_add(u32::try_from(edit.replacement.len()).ok()?)?;
    let first = prev
        .checkpoints
        .binary_search_by_key(&start, |c| c.offset)
        .ok()?;
    let last = prev
        .checkpoints
        .binary_search_by_key(&end, |c| c.offset)
        .ok()?;
    // Both endpoints are normal-mode checkpoints. The unchanged source
    // suffix and a complete locally parsed declaration establish convergence.
    let ParsedParts {
        green,
        diagnostics,
        checkpoints: local_checkpoints,
        delimiter_depth: local_depth,
        revision: _,
    } = parse_parts(
        source.get(start as usize..new_end as usize)?,
        prev.limits,
        *entry,
        new_end as usize == source.len(),
    );
    if !diagnostics.is_empty() {
        return None;
    }
    let [GreenElement::Node(new_node), GreenElement::Token(eof)] = green.children() else {
        return None;
    };
    if eof.kind != SyntaxKind::Eof
        || new_node.kind() != *kind
        || new_node.text_len() != new_end - start
    {
        return None;
    }
    // Nested entry points omit enclosing parser frames. A conservative bound
    // proves the local result cannot exhaust the original depth budget.
    if path.len() > 1 && (new_node.height() as usize + path.len()) * 2 + 8 > prev.limits.depth() {
        return None;
    }
    let region_depth = enclosing_depth + local_depth;
    if region_depth > prev.limits.depth() {
        return None;
    }
    let token_start = prev.checkpoints[first].token_index;
    let token_end = token_start + local_checkpoints.last()?.token_index;
    let old_token_end = prev.checkpoints[last].token_index;
    let suffix = &prev.checkpoints[last + 1..];
    let checkpoint_count = first + local_checkpoints.len() + suffix.len();
    let token_count = token_end + prev.checkpoints.last()?.token_index - old_token_end;
    if checkpoint_count - 1 > prev.limits.checkpoint_budget()
        || token_count > prev.limits.token_budget()
    {
        return None;
    }
    let mut checkpoints = Vec::with_capacity(checkpoint_count);
    checkpoints.extend_from_slice(&prev.checkpoints[..first]);
    checkpoints.extend(
        local_checkpoints
            .into_iter()
            .map(|c| lexer::LexerCheckpoint {
                offset: start + c.offset,
                token_index: token_start + c.token_index,
            }),
    );
    checkpoints.extend(suffix.iter().map(|c| lexer::LexerCheckpoint {
        offset: new_end + (c.offset - end),
        token_index: token_end + (c.token_index - old_token_end),
    }));
    Some(Parse {
        source: source.clone(),
        green: replace_green(&prev.green, path, new_node),
        diagnostics: Vec::new(),
        limits: prev.limits,
        entry: prev.entry,
        revision: prev.revision,
        checkpoints: Arc::new(checkpoints),
        delimiter_depth: prev.delimiter_depth.max(region_depth),
    })
}
