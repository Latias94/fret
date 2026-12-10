use std::ops::Range;

use fret_syntax::{GreenElement, GreenNode, SyntaxKind as K};

use super::{FormatError, FormatOptions, Printed, TextEdit};

const HEADER: &str = "@fret(1)";
const STORY_PRAGMA: &str = "// fret-story ";

#[derive(Clone, Copy, Default)]
enum Gap {
    #[default]
    Auto,
    Spaces(usize),
    Lines(usize),
    TopLevel(usize),
    Group(usize, usize),
    Suffix {
        end: usize,
        lines: usize,
    },
    Track {
        end: usize,
    },
    Header {
        leading_newline: bool,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Style {
    List { padding: usize, trailing: bool },
    Block,
}

struct Group {
    open: usize,
    close: usize,
    fit_end: usize,
    owner: K,
    style: Style,
    force_break: bool,
}

impl Group {
    fn padding(&self) -> usize {
        match self.style {
            Style::List { padding, .. } => padding,
            Style::Block => 1,
        }
    }
}

struct Atom {
    range: Range<usize>,
    kind: K,
    owner: K,
    before: Gap,
    opens: Option<usize>,
    closes: Option<usize>,
    comma_after: Option<usize>,
    optional_comma: bool,
}

pub(super) struct Layout<'a> {
    source: &'a str,
    atoms: Vec<Atom>,
    groups: Vec<Group>,
    last_code: Option<usize>,
    after_comma: Option<usize>,
    moved_header: Option<usize>,
    detached_doc: Option<usize>,
}

impl<'a> Layout<'a> {
    pub(super) fn new(source: &'a str, root: &GreenNode) -> Result<Self, FormatError> {
        let mut layout = Self {
            source,
            atoms: Vec::new(),
            groups: Vec::new(),
            last_code: None,
            after_comma: None,
            moved_header: None,
            detached_doc: None,
        };
        layout.collect(root, 0, None)?;
        layout.finish_groups();
        layout.place_header();
        Ok(layout)
    }

    pub(super) fn source(&self) -> &'a str {
        self.source
    }

    pub(super) fn trailing_commas(&self) -> impl Iterator<Item = usize> + '_ {
        self.atoms
            .iter()
            .filter(|a| a.optional_comma)
            .map(|a| a.range.start)
    }

    // Comments are trivia in the tree, so their owning node may change as the
    // parser consumes layout. Their order among the other retained atoms is fixed.
    pub(super) fn anchors(&self) -> impl Iterator<Item = (K, &'a str)> + '_ {
        self.atoms
            .iter()
            .filter(|atom| !atom.optional_comma && atom.kind != K::FretHeader)
            .map(|atom| (atom.kind, self.text(atom)))
    }

    fn text(&self, atom: &Atom) -> &'a str {
        &self.source[atom.range.clone()]
    }

    fn push(&mut self, range: Range<usize>, kind: K, owner: K) -> usize {
        let index = self.atoms.len();
        let mut before = Gap::Auto;
        if !is_comment(kind) {
            self.last_code = Some(index);
            if let Some(group) = self.after_comma.take() {
                before = Gap::Group(group, 1);
            }
        }
        self.atoms.push(Atom {
            range,
            kind,
            owner,
            before,
            opens: None,
            closes: None,
            comma_after: None,
            optional_comma: false,
        });
        index
    }

    fn collect(
        &mut self,
        node: &GreenNode,
        start: usize,
        payload_group: Option<usize>,
    ) -> Result<(), FormatError> {
        let owner = node.kind();
        let mut offset = start;
        let mut delimiter = None;
        let mut top_lines = 1;
        let mut suffixes = Vec::new();
        let mut last_suffix = None;
        let mut track_fields = Vec::new();
        let header_end = if owner == K::FretHeader {
            let end = start + HEADER.len();
            if self.source.get(start..end) != Some(HEADER) {
                return Err(FormatError::LosslessPrint);
            }
            self.push(start..end, owner, owner);
            end
        } else {
            start
        };
        for child in node.children() {
            let end = offset + child.text_len() as usize;
            match child {
                GreenElement::Node(child) => {
                    let before = self.last_code;
                    let first = self.atoms.len();
                    let group = delimiter.map(|(_, group)| group);
                    self.collect(
                        child,
                        offset,
                        group.filter(|_| child.kind() == K::PayloadDecl),
                    )?;
                    if let Some(head) =
                        (first..self.atoms.len()).find(|&index| !is_comment(self.atoms[index].kind))
                    {
                        if owner == K::Module && child.kind() != K::FretHeader {
                            self.atoms[head].before = Gap::TopLevel(top_lines);
                            top_lines = 2;
                        }
                        if let Some(group) = group
                            && self.groups[group].style == Style::Block
                        {
                            self.block_item(group, owner, head, before);
                        }
                        if matches!(
                            (owner, child.kind()),
                            (K::Node, K::DirectiveAttachment | K::PartSpec)
                                | (K::Skin, K::DeclSuffix)
                        ) && let Some(last) = self.last_code
                        {
                            suffixes.push(head);
                            last_suffix = Some(last);
                        }
                        if owner == K::Track
                            && matches!(child.kind(), K::TrackField | K::TrackOffset)
                        {
                            track_fields.push(head);
                        }
                    }
                }
                GreenElement::Token(token)
                    if offset >= header_end
                        && offset != end
                        && (!token.kind.is_trivia()
                            || is_comment(token.kind)
                            || token.kind == K::Bom) =>
                {
                    if self.source.get(offset..end).is_none() {
                        return Err(FormatError::LosslessPrint);
                    }
                    let previous = self.last_code;
                    let kind = token.kind;
                    let index = self.push(offset..end, kind, owner);
                    if let Some((close, id)) = delimiter {
                        if kind == close {
                            self.close_group(id, index, previous);
                            delimiter = None;
                        }
                    } else if let Some((close, style)) = group_style(node, kind) {
                        delimiter = Some((close, self.open_group(index, style, owner)));
                    }
                    if kind == K::Comma
                        && let Some(id) = delimiter.map(|(_, id)| id).or(payload_group)
                        && matches!(self.groups[id].style, Style::List { .. })
                    {
                        self.after_comma = Some(id);
                    }
                }
                _ => {}
            }
            offset = end;
        }
        if let Some(end) = last_suffix {
            for head in suffixes {
                self.atoms[head].before = Gap::Suffix { end, lines: 0 };
            }
        }
        if owner == K::Track
            && let Some(end) = self.last_code
        {
            for head in track_fields {
                self.atoms[head].before = Gap::Track { end };
            }
        }
        Ok(())
    }

    fn open_group(&mut self, open: usize, style: Style, owner: K) -> usize {
        let id = self.groups.len();
        self.groups.push(Group {
            open,
            close: open,
            fit_end: open,
            owner,
            style,
            force_break: style == Style::Block
                && !matches!(
                    owner,
                    K::WhenBlock | K::Keyframes | K::Frame | K::MotionTarget
                ),
        });
        id
    }

    fn finish_groups(&mut self) {
        for id in 0..self.groups.len() {
            let group = &self.groups[id];
            if group.owner == K::ImportList {
                let fit_end = (group.close + 1..self.atoms.len())
                    .find(|&index| matches!(self.atoms[index].kind, K::String | K::Raw))
                    .unwrap_or(group.close);
                self.groups[id].fit_end = fit_end;
            }
        }
    }

    fn block_item(&mut self, id: usize, owner: K, head: usize, previous: Option<usize>) {
        self.atoms[head].before = Gap::Group(id, 1);
        // An inline Hard block still needs item terminators. Frames always end
        // in their own block; other compact forms need a semicolon between items.
        if let Some(previous) = previous
            && previous != self.groups[id].open
            && self.atoms[previous].kind != K::Semicolon
            && owner != K::Keyframes
        {
            self.groups[id].force_break = true;
        }
    }

    fn close_group(&mut self, id: usize, close: usize, previous: Option<usize>) {
        let group = &mut self.groups[id];
        let open = group.open;
        if close == open + 1 {
            return;
        }
        group.close = close;
        group.fit_end = close;
        self.atoms[open].opens = Some(id);
        self.atoms[close].closes = Some(id);
        self.atoms[close].before = Gap::Group(id, group.padding());
        if let Some(mut last) = previous
            && last != open
            && matches!(group.style, Style::List { trailing: true, .. })
        {
            if self.atoms[last].kind == K::Comma {
                self.atoms[last].optional_comma = true;
                if let Some(item) = (open + 1..last).rfind(|&i| !is_comment(self.atoms[i].kind)) {
                    last = item;
                }
            }
            self.atoms[last].comma_after = Some(id);
        }
    }

    fn place_header(&mut self) {
        let bom = usize::from(self.atoms.first().is_some_and(|a| a.kind == K::Bom));
        let mut first = bom;
        while self
            .atoms
            .get(first)
            .is_some_and(|a| a.kind == K::LineComment && self.text(a).starts_with(STORY_PRAGMA))
        {
            first += 1;
        }
        if !self.atoms.get(first).is_some_and(|a| is_comment(a.kind)) {
            return;
        }
        self.moved_header = self
            .atoms
            .iter()
            .position(|atom| atom.kind == K::FretHeader)
            .filter(|&header| first < header);
        if let Some(header) = self.moved_header {
            self.atoms[first].before = Gap::Header {
                leading_newline: first > bom,
            };
            // If a doc was trailing the header, keep it detached after moving
            // the revision in front of the preamble.
            let end = self.atoms[header].range.end;
            let line_end = self.source[end..]
                .find('\n')
                .map_or(self.source.len(), |n| end + n);
            self.detached_doc = (header + 1..self.atoms.len())
                .take_while(|&i| self.atoms[i].range.start < line_end)
                .find(|&i| self.atoms[i].kind == K::DocComment);
        }
    }

    fn omitted(&self, index: usize) -> bool {
        self.atoms[index].optional_comma || self.moved_header == Some(index)
    }

    fn gaps(&self) -> Vec<Gap> {
        let mut gaps = vec![Gap::Spaces(0); self.atoms.len()];
        let (mut previous, mut code, mut first_line) = (None, None, None);
        let mut leading_comment = None;
        for (index, right) in self.atoms.iter().enumerate() {
            if self.omitted(index) {
                continue;
            }
            if let Gap::Header { leading_newline } = right.before {
                gaps[index] = Gap::Header { leading_newline };
            } else if let Some(left) = previous.map(|i: usize| &self.atoms[i])
                && (is_comment(left.kind) || is_comment(right.kind))
            {
                let lines = self.line_breaks(left, right);
                gaps[index] = if left.kind == K::Bom {
                    Gap::Spaces(0)
                } else if self.detached_doc.is_some() && self.detached_doc == previous {
                    Gap::Lines(2)
                } else if lines > 0 || is_line_comment(left.kind) {
                    Gap::Lines(lines.max(1))
                } else {
                    Gap::Spaces(1)
                };
                if matches!(gaps[index], Gap::Lines(_)) {
                    first_line.get_or_insert(index);
                    if is_comment(right.kind) && lines > 0 {
                        leading_comment.get_or_insert(index);
                    }
                }
            }
            if !is_comment(right.kind) {
                if let Some(left) = code {
                    if let Gap::TopLevel(lines) = right.before {
                        let boundary = if previous == code {
                            index
                        } else {
                            leading_comment.or(first_line).unwrap_or(index)
                        };
                        let preceding = self.atoms.get(boundary.saturating_sub(1));
                        let lines = if boundary == index
                            && preceding.is_some_and(|atom| {
                                atom.kind == K::BlockComment && self.text(atom).contains('\n')
                            }) {
                            1
                        } else {
                            lines
                        };
                        let existing = match gaps[boundary] {
                            Gap::Lines(lines) => lines,
                            _ => 0,
                        };
                        gaps[boundary] = Gap::Lines(lines.max(existing));
                    } else {
                        self.code_gap(&mut gaps, left, index, previous != code, first_line);
                    }
                }
                code = Some(index);
                first_line = None;
                leading_comment = None;
            }
            previous = Some(index);
        }
        gaps
    }

    fn code_gap(
        &self,
        gaps: &mut [Gap],
        left: usize,
        right: usize,
        comments: bool,
        first_line: Option<usize>,
    ) {
        let lhs = &self.atoms[left];
        let rhs = &self.atoms[right];
        let gap = match rhs.before {
            Gap::Auto => lhs.opens.map_or_else(
                || Gap::Spaces(usize::from(self.space_between(lhs, rhs, right))),
                |id| Gap::Group(id, self.groups[id].padding()),
            ),
            gap => gap,
        };
        if !comments {
            gaps[right] = match gap {
                Gap::Group(id, _) if self.groups[id].force_break => {
                    Gap::Lines(self.line_breaks(lhs, rhs).max(1))
                }
                gap => gap,
            };
            return;
        }
        match gap {
            Gap::Lines(lines) => {
                let at = first_line.unwrap_or(right);
                let existing = match gaps[at] {
                    Gap::Lines(lines) => lines,
                    _ => 0,
                };
                gaps[at] = Gap::Lines(lines.max(existing));
            }
            Gap::Group(id, _) => {
                if lhs.opens == rhs.closes && rhs.closes.is_some() {
                    let first_comment = left + 1;
                    if !matches!(gaps[first_comment], Gap::Lines(_)) {
                        gaps[first_comment] = Gap::Group(id, 1);
                    }
                }
                if (first_line.is_none() || rhs.closes == Some(id))
                    && !matches!(gaps[right], Gap::Lines(_))
                {
                    gaps[right] = Gap::Group(id, 1);
                }
            }
            Gap::Suffix { end, .. } => {
                let lines = match gaps[right] {
                    Gap::Lines(lines) => lines,
                    _ => 0,
                };
                gaps[right] = Gap::Suffix { end, lines };
            }
            Gap::Track { end } => gaps[right] = Gap::Track { end },
            _ => {}
        }
    }

    fn line_breaks(&self, left: &Atom, right: &Atom) -> usize {
        self.source[left.range.end..right.range.start]
            .bytes()
            .filter(|&b| b == b'\n')
            .take(2)
            .count()
    }

    fn space_between(&self, left: &Atom, right: &Atom, index: usize) -> bool {
        match (left.kind, right.kind) {
            (K::Bom, _) => false,
            (K::FretHeader, _) => true,
            (_, K::Colon) => right.owner == K::TernaryExpr,
            (_, K::Question) if right.owner == K::TypeExpr => false,
            (_, K::Bang) if right.owner == K::Param => false,
            (_, K::Lt | K::Gt) if matches!(right.owner, K::TypeArgs | K::TypeParams) => false,
            (K::Lt, _) if matches!(left.owner, K::TypeArgs | K::TypeParams) => false,
            (K::Bang | K::Minus, _) if left.owner == K::PrefixExpr => false,
            (K::Minus, _) if left.owner == K::Case => false,
            // Adjacent braces here would lex as a literal `{{` escape.
            (K::InterpOpen, K::LBrace) => true,
            // `1 .0` projects a field of an integer. `1.0` lexes as a decimal.
            (K::NumCandidate, K::Dot)
                if left.owner == K::LiteralExpr && right.owner == K::PostfixField =>
            {
                self.text(left)
                    .bytes()
                    .all(|b| b.is_ascii_digit() || b == b'_')
                    && self
                        .atoms
                        .get(index + 1)
                        .is_some_and(|next| next.kind == K::NumCandidate)
            }
            (
                K::At
                | K::Amp
                | K::Dollar
                | K::Ellipsis
                | K::LParen
                | K::LBracket
                | K::Dot
                | K::QuestionDot
                | K::ColonColon
                | K::FmtOpen
                | K::FmtText
                | K::FmtEscape
                | K::InterpOpen
                | K::FmtColon,
                _,
            )
            | (
                _,
                K::Comma
                | K::Semicolon
                | K::RParen
                | K::RBracket
                | K::QuestionDot
                | K::ColonColon
                | K::FmtText
                | K::FmtEscape
                | K::FmtClose
                | K::InterpOpen
                | K::InterpClose
                | K::FmtColon,
            ) => false,
            (_, K::Dot)
                if matches!(right.owner, K::PostfixField | K::PlaceField | K::TokenPath) =>
            {
                false
            }
            (_, K::LBracket)
                if matches!(right.owner, K::PostfixIndex | K::PlaceIndex | K::TokenPath) =>
            {
                false
            }
            (_, K::LParen) if tight_parens(right.owner) => false,
            (K::LBrace, K::RBrace) => false,
            _ => true,
        }
    }

    pub(super) fn print(
        &self,
        options: FormatOptions,
        with_edits: bool,
        max_bytes: usize,
    ) -> Result<Printed, FormatError> {
        let gaps = self.gaps();
        let widths = self.flat_widths(&gaps);
        let mut printer = Printer {
            text: String::with_capacity(self.source.len()),
            edits: with_edits.then(Vec::new),
            source: self.source,
            cursor: 0,
            column: 0,
            max_bytes,
        };
        let mut broken = vec![false; self.groups.len()];
        let mut level = 0usize;
        let mut hanging = None;
        let mut comma = false;
        for (index, (atom, gap)) in self.atoms.iter().zip(gaps).enumerate() {
            if self.omitted(index) {
                continue;
            }
            if atom.closes.is_some_and(|id| broken[id]) {
                level -= 1;
            }
            let mut gap = gap;
            if let Gap::Suffix { end, lines } = gap {
                let fit_end = self.after_close(end);
                let (width, hard_lines) = width_between(&widths, index, fit_end);
                if hanging == Some(end)
                    || lines > 0
                    || hard_lines > 0
                    || printer.column.saturating_add(width) > options.line_width
                {
                    hanging = Some(end);
                    gap = Gap::Lines(lines.max(1));
                } else {
                    gap = Gap::Spaces(1);
                }
            }
            if let Gap::Track { end } = gap {
                let (width, hard_lines) = width_between(&widths, index, end);
                if hanging == Some(end)
                    || hard_lines > 0
                    || printer.column.saturating_add(width) > options.line_width
                {
                    hanging = Some(end);
                    gap = Gap::Lines(1);
                } else {
                    gap = Gap::Spaces(1);
                }
            }
            let indent = (level + usize::from(hanging.is_some())) * options.indent_width;
            if let Gap::Group(id, spaces) = gap {
                gap = if broken[id] {
                    Gap::Lines(1)
                } else {
                    Gap::Spaces(spaces)
                };
            }
            printer.gap(atom.range.start, gap, indent, comma)?;
            if let Some(id) = atom.opens {
                let group = &self.groups[id];
                let fit_end = if group.fit_end != group.close {
                    group.fit_end
                } else if matches!(group.style, Style::List { .. }) {
                    self.after_close(group.close)
                } else {
                    group.close
                };
                let (width, lines) = width_between(&widths, index + 1, fit_end);
                let columns = printer
                    .column
                    .saturating_add(self.text(atom).chars().count())
                    .saturating_add(width);
                broken[id] = group.force_break || lines > 0 || columns > options.line_width;
                level += usize::from(broken[id]);
            }
            printer.atom(self.text(atom), atom.kind == K::Bom, atom.range.end)?;
            comma = atom.comma_after.is_some_and(|id| broken[id]);
            if hanging == Some(index) {
                hanging = None;
            }
        }
        printer.gap(self.source.len(), Gap::Lines(1), 0, comma)?;
        Ok(Printed {
            text: printer.text,
            edits: printer.edits.unwrap_or_default(),
        })
    }

    fn after_close(&self, index: usize) -> usize {
        // Keep the adjoining opening brace with a declaration or node header.
        if self
            .atoms
            .get(index + 1)
            .is_some_and(|next| next.kind == K::LBrace && next.owner != K::RecordExpr)
        {
            index + 1
        } else {
            index
        }
    }

    fn flat_widths(&self, gaps: &[Gap]) -> Vec<(usize, usize)> {
        let (mut width, mut lines) = (0usize, 0usize);
        let mut widths = vec![(width, lines)];
        for (index, (atom, gap)) in self.atoms.iter().zip(gaps).enumerate() {
            if !self.omitted(index) {
                match gap {
                    Gap::Spaces(n) => width += n,
                    Gap::Group(id, _) if self.groups[*id].force_break => lines += 1,
                    Gap::Group(_, n) => width += n,
                    Gap::Suffix { lines: 0, .. } => width += 1,
                    Gap::Suffix { lines: count, .. } => lines += count,
                    Gap::Track { .. } => width += 1,
                    Gap::Lines(n) => lines += n,
                    Gap::Auto | Gap::TopLevel(_) | Gap::Header { .. } => {}
                }
                let text = self.text(atom);
                width += text.chars().count();
                lines += text.bytes().filter(|&b| b == b'\n').count();
            }
            widths.push((width, lines));
        }
        widths
    }
}

fn width_between(widths: &[(usize, usize)], start: usize, end: usize) -> (usize, usize) {
    let (width, lines) = widths[end + 1];
    let (before_width, before_lines) = widths[start];
    (width - before_width, lines - before_lines)
}

fn is_comment(kind: K) -> bool {
    is_line_comment(kind) || kind == K::BlockComment
}

fn is_line_comment(kind: K) -> bool {
    matches!(kind, K::LineComment | K::DocComment)
}

fn tight_parens(owner: K) -> bool {
    matches!(
        owner,
        K::PackageVisibility
            | K::Choreo
            | K::EnumCase
            | K::Action
            | K::Event
            | K::EmitOp
            | K::DirectivePayload
    ) || argument_list(owner)
}

fn argument_list(owner: K) -> bool {
    matches!(
        owner,
        K::Actuals
            | K::SlotArgs
            | K::FillSlot
            | K::CallExpr
            | K::FnParams
            | K::CompParams
            | K::Skin
            | K::SkinSpread
            | K::On
            | K::Case
            | K::DotCase
            | K::DotEnum
            | K::MotionCue
    )
}

fn group_style(node: &GreenNode, token: K) -> Option<(K, Style)> {
    let owner = node.kind();
    let list = |close, padding, trailing| Some((close, Style::List { padding, trailing }));
    let has = |kinds: &[K]| {
        node.children().iter().any(
            |child| matches!(child, GreenElement::Node(child) if kinds.contains(&child.kind())),
        )
    };
    match (owner, token) {
        (K::Enum | K::ImportList | K::RecordExpr | K::MatchExpr, K::LBrace) => list(K::RBrace, 1, true),
        (_, K::LBrace) => Some((K::RBrace, Style::Block)),
        (K::TypeArgs | K::TypeParams, K::Lt) => list(K::Gt, 0, true),
        (K::ListExpr, K::LBracket) => list(K::RBracket, 0, true),
        (K::EnumCase | K::Event | K::Action, K::LParen) => list(K::RParen, 0, node.children().iter().any(|child| {
            matches!(child, GreenElement::Node(payload) if payload.kind() == K::PayloadDecl
                && payload.children().iter().any(|item| matches!(item, GreenElement::Node(field) if field.kind() == K::PayloadField)))
        })),
        (K::EmitOp, K::LParen) => list(K::RParen, 0, !has(&[K::ChannelTarget])),
        // `@virtual(adapter)` parses the first comma only if an option follows.
        (K::DirectivePayload, K::LParen) => list(K::RParen, 0, has(&[K::Arg, K::DeprecatedField, K::VirtualOpt])),
        (K::ParenExpr, K::LParen) => list(K::RParen, 0, false),
        (K::TuplePattern | K::TupleExpr | K::TupleType | K::LetPattern, K::LParen) => list(K::RParen, 0, true),
        (_, K::LParen) if argument_list(owner) => list(K::RParen, 0, true),
        _ => None,
    }
}

struct Printer<'a> {
    text: String,
    edits: Option<Vec<TextEdit>>,
    source: &'a str,
    cursor: usize,
    column: usize,
    max_bytes: usize,
}

impl Printer<'_> {
    fn reserve(&self, additional: usize) -> Result<(), FormatError> {
        if additional > self.max_bytes - self.text.len() {
            return Err(FormatError::OutputLimit);
        }
        Ok(())
    }

    fn gap(&mut self, end: usize, gap: Gap, indent: usize, comma: bool) -> Result<(), FormatError> {
        let start = self.text.len();
        let len = match gap {
            Gap::Lines(n) => n + indent,
            Gap::Spaces(n) => n,
            Gap::Header { leading_newline } => HEADER.len() + 1 + usize::from(leading_newline),
            _ => return Err(FormatError::UnstableLayout),
        };
        self.reserve(len + usize::from(comma))?;
        if comma {
            self.text.push(',');
        }
        match gap {
            Gap::Lines(n) => {
                self.text.extend(std::iter::repeat_n('\n', n));
                self.text.extend(std::iter::repeat_n(' ', indent));
                self.column = indent;
            }
            Gap::Spaces(n) => {
                self.text.extend(std::iter::repeat_n(' ', n));
                self.column += n + usize::from(comma);
            }
            Gap::Header { leading_newline } => {
                if leading_newline {
                    self.text.push('\n');
                }
                self.text.push_str(HEADER);
                self.text.push('\n');
                self.column = 0;
            }
            _ => return Err(FormatError::UnstableLayout),
        }
        if let Some(edits) = &mut self.edits {
            gap_edits(
                self.cursor,
                &self.source[self.cursor..end],
                &self.text[start..],
                edits,
            );
        }
        self.cursor = end;
        Ok(())
    }

    fn atom(&mut self, text: &str, bom: bool, end: usize) -> Result<(), FormatError> {
        self.reserve(text.len())?;
        self.text.push_str(text);
        if !bom {
            self.column = text.rsplit_once('\n').map_or_else(
                || self.column + text.chars().count(),
                |(_, tail)| tail.chars().count(),
            );
        }
        self.cursor = end;
        Ok(())
    }
}

fn gap_edits(start: usize, original: &str, replacement: &str, edits: &mut Vec<TextEdit>) {
    let (prefix, suffix) = common_boundaries(original, replacement);
    if prefix == original.len() && prefix == replacement.len() {
        return;
    }
    let start = start + prefix;
    let original = &original[prefix..original.len() - suffix];
    let replacement = &replacement[prefix..replacement.len() - suffix];
    // Keep shared line terminators as anchors inside a changed gap. Treat CRLF
    // as a unit so both endpoints are addressable by LSP's line index.
    let mut old_lines = newline_ranges(original);
    let (mut old, mut new) = (0, 0);
    for line in newline_ranges(replacement) {
        let Some(matching) =
            old_lines.find(|range| original[range.clone()] == replacement[line.clone()])
        else {
            break;
        };
        push_edit(
            start + old,
            &original[old..matching.start],
            &replacement[new..line.start],
            edits,
        );
        old = matching.end;
        new = line.end;
    }
    push_edit(start + old, &original[old..], &replacement[new..], edits);
}

fn newline_ranges(text: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    text.match_indices('\n').map(|(index, _)| {
        let crlf = index > 0 && text.as_bytes()[index - 1] == b'\r';
        (index - usize::from(crlf))..index + 1
    })
}

fn push_edit(start: usize, original: &str, replacement: &str, edits: &mut Vec<TextEdit>) {
    if original == replacement {
        return;
    }
    let (prefix, suffix) = common_boundaries(original, replacement);
    edits.push(TextEdit {
        start: (start + prefix) as u32,
        end: (start + original.len() - suffix) as u32,
        replacement: replacement[prefix..replacement.len() - suffix].to_owned(),
    });
}

fn common_boundaries(old: &str, new: &str) -> (usize, usize) {
    let mut prefix = old
        .chars()
        .zip(new.chars())
        .take_while(|(a, b)| a == b)
        .map(|(ch, _)| ch.len_utf8())
        .sum::<usize>();
    if splits_crlf(old, prefix) || splits_crlf(new, prefix) {
        prefix -= 1;
    }
    let mut suffix = old[prefix..]
        .chars()
        .rev()
        .zip(new[prefix..].chars().rev())
        .take_while(|(a, b)| a == b)
        .map(|(ch, _)| ch.len_utf8())
        .sum::<usize>();
    if splits_crlf(old, old.len() - suffix) || splits_crlf(new, new.len() - suffix) {
        suffix -= 1;
    }
    (prefix, suffix)
}

fn splits_crlf(text: &str, at: usize) -> bool {
    at > 0 && text.as_bytes().get(at - 1..=at) == Some(b"\r\n")
}
