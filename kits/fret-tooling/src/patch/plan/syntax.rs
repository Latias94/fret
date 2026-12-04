use fret_syntax::{SyntaxElement, SyntaxToken};

use super::*;
use crate::format::{format_fragment, minimize_edit};

pub(super) fn is_list_item(node: &SyntaxNode) -> bool {
    use K::*;
    matches!(
        node.kind(),
        Import
            | Enum
            | Struct
            | Choreo
            | Edge
            | StyleFact
            | Template
            | Param
            | Extern
            | State
            | Computed
            | Action
            | Theme
            | LayerBlock
            | SharedStyle
            | InlineStyle
            | Keyframes
            | Frame
            | Keymap
            | Node
            | Property
            | IfNode
            | MatchNode
            | NodeArm
            | ForNode
            | Slot
            | Provide
            | Consume
            | CommandContext
            | ContextEntry
            | On
            | IfHandler
            | SetOp
            | EmitOp
            | StandaloneBlock
            | StandaloneLeaf
    )
}

pub(crate) fn is_rich_text_inline(node: &SyntaxNode) -> bool {
    node.kind() == K::RecordField && node.parent().is_some_and(|list| accepts_inline(list, node))
}

pub(crate) fn is_rich_text_inline_list(node: &SyntaxNode) -> bool {
    matches!(
        rich_text_argument(node).as_ref().map(SyntaxToken::text),
        Some("inline" | "args")
    )
}

fn rich_text_argument(list: &SyntaxNode) -> Option<SyntaxToken> {
    if list.kind() != K::RecordExpr {
        return None;
    }
    let argument = list
        .parent()
        .filter(|parent| parent.kind() == K::RecordField)?;
    let callee = argument
        .parent()
        .filter(|parent| parent.kind() == K::CallExpr)
        .and_then(|parent| child(parent, K::Name))?;
    (compact_name(&callee) == "t")
        .then(|| head_tokens(argument).next())
        .flatten()
}

pub(super) fn accepts_inline(list: &SyntaxNode, entry: &SyntaxNode) -> bool {
    match rich_text_argument(list).as_ref().map(SyntaxToken::text) {
        Some("inline") => true,
        Some("args") => child(entry, K::CallExpr)
            .and_then(|call| child(&call, K::Name))
            .is_some_and(|name| compact_name(&name) == "input_prompt"),
        _ => false,
    }
}

/// Includes the delimiter and same-line comments attached after it.
pub(super) fn inline_delimiter(node: &SyntaxNode) -> Option<TextRange> {
    let parent = node.parent()?;
    let comma = parent
        .children_with_tokens()
        .filter(|element| !element.kind().is_trivia())
        .skip_while(|element| element.range() != node.range())
        .nth(1)
        .filter(|element| element.kind() == K::Comma)
        .map(|element| element.range())?;
    let mut leaves = Vec::new();
    flatten(parent, &mut leaves);
    let mut end = comma.end;
    for token in leaves
        .iter()
        .skip_while(|token| token.range().start < comma.end)
    {
        match token.kind() {
            K::Whitespace if !token.text().contains('\n') => {}
            K::LineComment | K::DocComment | K::BlockComment => {
                end = token.range().end;
                if token.text().contains('\n') {
                    break;
                }
            }
            _ => break,
        }
    }
    Some(TextRange::new(comma.start, end))
}

pub(super) fn declaration(node: &SyntaxNode) -> &str {
    let range = declaration_range(node);
    let start = node.range().start;
    &node.text()[(range.start - start) as usize..(range.end - start) as usize]
}

pub(super) fn declaration_range(node: &SyntaxNode) -> TextRange {
    let start = node.range().start;
    let end = node.range().end;
    let mut all = Vec::new();
    flatten(node, &mut all);
    let significant = |token: &&SyntaxToken| !token.kind().is_trivia() && !token.range().is_empty();
    let first = all
        .iter()
        .find(significant)
        .map_or(start, |token| token.range().start);
    let last = all
        .iter()
        .rev()
        .filter(significant)
        .find(|token| token.kind() != K::Semicolon)
        .map_or(end, |token| token.range().end);
    TextRange::new(first, last)
}

fn flatten(node: &SyntaxNode, output: &mut Vec<SyntaxToken>) {
    for element in node.children_with_tokens() {
        match element {
            SyntaxElement::Node(child) => flatten(&child, output),
            SyntaxElement::Token(token) => output.push(token),
        }
    }
}

impl Fragment {
    pub(super) fn reject_outer_comments(&self) -> Result<()> {
        let core = declaration_range(&self.node);
        let mut leaves = Vec::new();
        flatten(&self.parsed.root(), &mut leaves);
        if leaves.iter().any(|token| {
            let range = token.range();
            matches!(
                token.kind(),
                K::DocComment | K::LineComment | K::BlockComment
            ) && range.start >= self.range.start
                && range.end <= self.range.end
                && (range.start < core.start || range.end > core.end)
        }) {
            return Err(conflict("Replace does not accept outer comments"));
        }
        Ok(())
    }

    pub(super) fn in_parent(parent: &SyntaxNode, text: &str) -> Result<Self> {
        let (prefix, suffix) = match parent.kind() {
            K::Module => ("@fret(1)\n", "\n"),
            K::Template => ("@fret(1)\ntemplate Fragment {\n", "\n}\n"),
            K::Node => ("@fret(1)\ntemplate Fragment {\nbox {\n", "\n}\n}\n"),
            K::Theme => ("@fret(1)\ntheme fragment {\n", "\n}\n"),
            K::LayerBlock => ("@fret(1)\nlayer base {\n", "\n}\n"),
            K::InlineStyle | K::SharedStyle => ("@fret(1)\nstyle (box) {\n", "\n}\n"),
            K::Handler | K::IfHandler => (
                "@fret(1)\ntemplate Fragment { box { on click => {\n",
                "\n}\n}\n}\n",
            ),
            K::Slot | K::IfNode | K::ForNode | K::NodeArm => {
                ("@fret(1)\ntemplate Fragment { if (true) {\n", "\n}\n}\n")
            }
            K::MatchNode => ("@fret(1)\ntemplate Fragment { match (true) {\n", "\n}\n}\n"),
            K::Choreo => (
                "@fret(1)\ntemplate Fragment { choreography mode (true) {\n",
                "\n}\n}\n",
            ),
            K::StandaloneBlock if key(parent).as_deref() == Some("style-facts") => {
                ("@fret(1)\n@style-facts {\n", "\n}\n")
            }
            K::Keyframes => ("@fret(1)\nkeyframes fragment {\n", "\n}\n"),
            K::Frame => ("@fret(1)\nkeyframes fragment { from {\n", "\n}\n}\n"),
            K::Keymap => ("@fret(1)\nkeymap {\n", "\n}\n"),
            K::CommandContext => (
                "@fret(1)\ntemplate Fragment { box { command-context {\n",
                "\n}\n}\n}\n",
            ),
            K::StandaloneBlock if key(parent).as_deref() == Some("tokens") => {
                ("@fret(1)\n@tokens {\n", "\n}\n")
            }
            _ => return Err(conflict("unsupported declaration list")),
        };
        Self::wrapped(text, prefix, suffix, is_list_item)
    }

    pub(super) fn rich_text_inline(text: &str) -> Result<Self> {
        Self::wrapped(
            text,
            "@fret(1)\ntemplate Fragment { rich_text(t(\"message\", inline: {",
            "\n})) }\n",
            is_rich_text_inline,
        )
    }

    pub(super) fn export_part(text: &str) -> Result<Self> {
        Self::wrapped(
            text,
            "@fret(1)\ntemplate Fragment { box ",
            "\n}\n",
            |node| node.kind() == K::ExportPart,
        )
    }

    pub(super) fn property(text: &str) -> Result<Self> {
        Self::wrapped(
            text,
            "@fret(1)\ntemplate Fragment { box {\n",
            "\n}\n}\n",
            |node| node.kind() == K::Property,
        )
    }

    pub(super) fn actual(text: &str) -> Result<Self> {
        Self::wrapped(
            text,
            "@fret(1)\ntemplate Fragment { box(",
            ")\n}\n",
            |node| node.kind() == K::Actual,
        )
    }

    pub(super) fn attachment(owner: K, text: &str) -> Result<Self> {
        let (prefix, suffix) = match owner {
            K::Node => ("@fret(1)\ntemplate Fragment { box ", "\n}\n"),
            K::Template => ("@fret(1)\ntemplate Fragment ", " {}\n"),
            K::Param => ("@fret(1)\ntemplate Fragment { param value: Bool ", "\n}\n"),
            K::Extern => ("@fret(1)\nextern value: Bool ", "\n"),
            K::State => ("@fret(1)\nstate value: Bool = true ", "\n"),
            K::Action => ("@fret(1)\naction value() ", "\n"),
            K::Theme => ("@fret(1)\ntheme fragment ", " {}\n"),
            K::InlineStyle | K::SharedStyle => ("@fret(1)\nstyle (box) ", " {}\n"),
            _ => return Err(conflict("unsupported attachment owner")),
        };
        Self::wrapped(text, prefix, suffix, |node| {
            node.kind() == K::DirectiveAttachment
        })
    }

    fn wrapped(
        text: &str,
        prefix: &str,
        suffix: &str,
        accept: impl Fn(&SyntaxNode) -> bool,
    ) -> Result<Self> {
        let source = format!("{prefix}{text}{suffix}");
        let parsed = strict(&source)?;
        let range = TextRange::new(prefix.len() as u32, (prefix.len() + text.len()) as u32);
        let root = parsed.root();
        let mut matches = root.descendants().filter(|node| {
            if !accept(node) || node.range().start < range.start || node.range().start >= range.end
            {
                return false;
            }
            let core = declaration_range(node);
            core.start >= range.start
                && core.end <= range.end
                && node.parent().is_none_or(|parent| {
                    let parent_range = declaration_range(parent);
                    parent_range.start < range.start || parent_range.end > range.end
                })
        });
        let node = matches
            .next()
            .ok_or_else(|| conflict("replacement must contain one declaration"))?;
        if matches.next().is_some() {
            return Err(conflict("replacement contains multiple declarations"));
        }
        let core = declaration_range(&node);
        // Reject extraneous sibling tokens even when a fragment entry permits them.
        let mut leaves = Vec::new();
        flatten(&root, &mut leaves);
        if leaves.iter().any(|token| {
            let token_range = token.range();
            token_range.start >= range.start
                && token_range.end <= range.end
                && (token_range.start < core.start || token_range.end > core.end)
                && !token.kind().is_trivia()
                && token.kind() != K::Semicolon
                && !token_range.is_empty()
        }) {
            return Err(conflict("replacement contains unrelated syntax"));
        }
        Ok(Self {
            parsed,
            node,
            range,
        })
    }
}

impl Planner<'_> {
    pub(super) fn replace_syntax(
        &mut self,
        input: &Input,
        old: &SyntaxNode,
        new: &SyntaxNode,
    ) -> Result<()> {
        let range = declaration_range(old);
        let edits = declaration_edits(old, new);
        self.record(input, range, edits)
    }

    pub(super) fn print_fragment(&self, fragment: &Fragment) -> Result<String> {
        let text = declaration(&fragment.node);
        let parsed = match fragment.node.kind() {
            K::Property | K::Node | K::On | K::Slot => fret_syntax::parse_body_item(text),
            K::State | K::Computed => fret_syntax::parse_top_item(text),
            _ => return Ok(text.into()),
        };
        let printed =
            format_fragment(&check_parse(parsed)?).map_err(|error| conflict(error.to_string()))?;
        Ok(printed)
    }
}

// Match CST leaves within each declaration and preserve unchanged runs even if
// multiple independent values in the same syntax node change.
fn declaration_edits(old: &SyntaxNode, new: &SyntaxNode) -> Vec<TextEdit> {
    fn leaves(node: &SyntaxNode) -> Vec<SyntaxToken> {
        let core = declaration_range(node);
        let mut tokens = Vec::new();
        flatten(node, &mut tokens);
        tokens.retain(|token| {
            let range = token.range();
            !range.is_empty() && range.start >= core.start && range.end <= core.end
        });
        tokens
    }
    let old_tokens = leaves(old);
    let new_tokens = leaves(new);
    let old_range = declaration_range(old);
    let new_range = declaration_range(new);
    let mut edits = Vec::new();
    // Equal lexical shape admits independent per-token edits, including trivia.
    if old_tokens.len() == new_tokens.len()
        && old_tokens
            .iter()
            .zip(&new_tokens)
            .all(|(old, new)| old.kind() == new.kind())
    {
        return old_tokens
            .iter()
            .zip(&new_tokens)
            .filter_map(|(old, new)| {
                minimize_edit(old.range().start as usize, old.text(), new.text())
            })
            .collect();
    }
    let equal = |a: &SyntaxToken, b: &SyntaxToken| a.kind() == b.kind() && a.text() == b.text();
    let prefix = old_tokens
        .iter()
        .zip(&new_tokens)
        .take_while(|(a, b)| equal(a, b))
        .count();
    let suffix = old_tokens[prefix..]
        .iter()
        .rev()
        .zip(new_tokens[prefix..].iter().rev())
        .take_while(|(a, b)| equal(a, b))
        .count();
    let before = &old_tokens[prefix..old_tokens.len() - suffix];
    let after = &new_tokens[prefix..new_tokens.len() - suffix];
    let end_old = old_tokens
        .get(old_tokens.len() - suffix)
        .map_or(old_range.end, |token| token.range().start);
    let end_new = new_tokens
        .get(new_tokens.len() - suffix)
        .map_or(new_range.end, |token| token.range().start);
    let mut old_cursor = before.first().map_or(end_old, |token| token.range().start);
    let mut new_cursor = after.first().map_or(end_new, |token| token.range().start);
    let mut emit = |a: u32, b: u32, c: u32, d: u32| {
        let old_text =
            &old.text()[(a - old.range().start) as usize..(b - old.range().start) as usize];
        let new_text =
            &new.text()[(c - new.range().start) as usize..(d - new.range().start) as usize];
        if let Some(edit) = minimize_edit(a as usize, old_text, new_text) {
            edits.push(edit);
        }
    };
    // Bound the alignment table independently of declaration size. Large edits
    // retain their common boundary tokens and use one edit for the changed span.
    if before.len().saturating_mul(after.len()) <= 65_536 && !before.is_empty() && !after.is_empty()
    {
        let stride = after.len() + 1;
        let mut lengths = vec![0usize; (before.len() + 1) * stride];
        for i in (0..before.len()).rev() {
            for j in (0..after.len()).rev() {
                lengths[i * stride + j] = if equal(&before[i], &after[j]) {
                    lengths[(i + 1) * stride + j + 1] + 1
                } else {
                    lengths[(i + 1) * stride + j].max(lengths[i * stride + j + 1])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < before.len() && j < after.len() {
            if equal(&before[i], &after[j]) {
                emit(
                    old_cursor,
                    before[i].range().start,
                    new_cursor,
                    after[j].range().start,
                );
                old_cursor = before[i].range().end;
                new_cursor = after[j].range().end;
                i += 1;
                j += 1;
            } else if lengths[(i + 1) * stride + j] >= lengths[i * stride + j + 1] {
                i += 1;
            } else {
                j += 1;
            }
        }
    }
    emit(old_cursor, end_old, new_cursor, end_new);
    edits
}
