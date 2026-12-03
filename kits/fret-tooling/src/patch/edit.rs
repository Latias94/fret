use std::ops::Range;
use std::sync::Arc;

use fret_data::{BlueprintEntry, BlueprintNode, PropExpr, SourceSpan};

use crate::format::{Token, tokens};
use crate::{Source, TextEdit};

use super::{PatchError, encode, property_key};

pub(super) struct FileEdits<'a> {
    text: &'a str,
    newline: &'a str,
    edits: Vec<TextEdit>,
}

impl<'a> FileEdits<'a> {
    pub(super) fn new(text: &'a str) -> Self {
        let newline = text.find(is_newline).map_or("\n", |start| {
            let tail = &text[start..];
            if tail.starts_with("\r\n") {
                &tail[..2]
            } else {
                &tail[..tail.chars().next().map_or(0, char::len_utf8)]
            }
        });
        Self {
            text,
            newline,
            edits: Vec::new(),
        }
    }

    pub(super) fn merge(&mut self, other: Self) {
        self.edits.extend(other.edits);
    }

    pub(super) fn apply(mut self, uri: &str) -> Result<Option<Source>, PatchError> {
        self.edits.sort_unstable_by(|a, b| {
            (a.start, a.end, &a.replacement).cmp(&(b.start, b.end, &b.replacement))
        });
        self.edits.dedup();
        let source = Source::new(uri, self.text);
        let changed = source
            .apply(source.version(), &self.edits)
            .map_err(|error| PatchError::InvalidEdits {
                uri: uri.to_owned(),
                error,
            })?;
        Ok((source.version() != changed.version()).then_some(changed))
    }

    pub(super) fn amend(
        &mut self,
        node: &mut BlueprintNode,
        props: Vec<BlueprintEntry>,
        mut children: Vec<BlueprintNode>,
    ) -> Result<Vec<BlueprintNode>, PatchError> {
        let (range, raw) = self.slice(node.span)?;
        let layout = node_layout(raw);
        let mut header = self.properties(node, props)?;
        if !children.is_empty() && layout.close.is_none() {
            node.has_block = true;
            self.write_block(&mut header, node.span, &mut children)?;
        } else if let Some(close) = layout.close {
            self.append_children(node, range.start + close, &mut children)?;
        }
        self.insert(range.start + layout.header_end, &header);
        Ok(children)
    }

    fn properties(
        &mut self,
        node: &mut BlueprintNode,
        mut props: Vec<BlueprintEntry>,
    ) -> Result<String, PatchError> {
        if props.is_empty() {
            return Ok(String::new());
        }
        let original = Arc::clone(&node.entries);
        let changed = |entry| {
            props
                .iter()
                .any(|prop| property_key(node, prop) == property_key(node, entry))
        };
        let mut entries: Vec<_> = original
            .iter()
            .filter(|entry| !changed(entry))
            .cloned()
            .collect();
        // UpdateProps appends its winners after unmodified declarations. Keep the existing
        // positions when those winners already occupy the same suffix of the header.
        let in_place = original[entries.len()..]
            .iter()
            .zip(&props)
            .take_while(|(old, new)| property_key(node, old) == property_key(node, new))
            .count();
        let matched = original.len() - entries.len();
        let in_place = if in_place == matched { in_place } else { 0 };
        let mut added = String::new();
        let mut position = entries.iter().filter(|entry| entry.name.is_none()).count();
        if in_place == 0 {
            for entry in original.iter().filter(|entry| changed(entry)) {
                self.remove_entry(entry)?;
            }
        }
        for (index, prop) in props.iter_mut().enumerate() {
            prop.span = SourceSpan {
                file_id: node.span.file_id,
                ..SourceSpan::default()
            };
            if index < in_place {
                self.replace_entry(&original[entries.len()], prop, &node.tag, position)?;
            } else {
                encode::entry(&mut added, &node.tag, position, prop)?;
            }
            position += usize::from(prop.name.is_none());
            entries.push(prop.clone());
        }
        node.entries = entries.into();
        Ok(added)
    }

    pub(super) fn definition(
        &mut self,
        node: &mut BlueprintNode,
        tag: &str,
        value: PropExpr,
    ) -> Result<(), PatchError> {
        let entries = Arc::make_mut(&mut node.entries);
        let index = entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.name.is_none())
            .nth(1)
            .map(|(index, _)| index)
            .ok_or(PatchError::InvalidSpan(node.span))?;
        let old = entries[index].clone();
        let entry = &mut entries[index];
        entry.value = value;
        entry.annotation = None;
        self.replace_entry(&old, entry, tag, 1)?;
        if node.tag != tag {
            self.expand_state_type(node, &old)?;
            self.replace_tag(node.span, tag)?;
            node.tag = tag.into();
        }
        Ok(())
    }

    fn expand_state_type(
        &mut self,
        state: &BlueprintNode,
        value: &BlueprintEntry,
    ) -> Result<(), PatchError> {
        // The compiler projects `state name: type = value` to a synthetic `type` entry.
        // For a computed declaration, keep that entry using ordinary KDL property syntax.
        let name = state.arg(0).ok_or(PatchError::InvalidSpan(state.span))?;
        let (name_range, _) = self.slice(name.span)?;
        let Some(kind) = state.entries.iter().find(|entry| {
            entry.name.as_deref() == Some("type") && entry.span.start == name_range.end
        }) else {
            return Ok(());
        };
        let (type_range, raw) = self.slice(kind.span)?;
        let token = significant(raw)
            .next()
            .ok_or(PatchError::InvalidSpan(kind.span))?;
        let type_token = token_range(type_range.start, &token);
        let separator = significant(&self.text[type_range.end..value.span.start])
            .next()
            .filter(|token| token.text == "=")
            .ok_or(PatchError::InvalidSpan(state.span))?;
        let separator = token_range(type_range.end, &separator);
        let name = name.as_str().ok_or(PatchError::InvalidSpan(name.span))?;
        self.replace(name_range, encode::identifier(name));
        self.replace(type_token, format!("type={}", token.text));
        let glue = separator.start == type_range.end && separator.end == value.span.start;
        self.replace(separator, if glue { " ".to_owned() } else { String::new() });
        Ok(())
    }

    pub(super) fn replace_node(
        &mut self,
        old: &BlueprintNode,
        new: &mut BlueprintNode,
    ) -> Result<(), PatchError> {
        let (range, raw) = self.slice(old.span)?;
        let layout = node_layout(raw);
        new.has_block |= !new.children.is_empty();
        if old.exported == new.exported
            && (!old.exported || old.tag == new.tag)
            && old.has_block == layout.close.is_some()
            && (!old.has_block || new.has_block)
        {
            new.span = old.span;
            if old.tag != new.tag {
                self.replace_tag(old.span, &new.tag)?;
            }
            let mut header = String::new();
            let mut position = 0;
            for (index, new_entry) in Arc::make_mut(&mut new.entries).iter_mut().enumerate() {
                new_entry.span = old.span;
                if let Some(old_entry) = old.entries.get(index) {
                    self.replace_entry(old_entry, new_entry, &new.tag, position)?;
                } else {
                    encode::entry(&mut header, &new.tag, position, new_entry)?;
                }
                position += usize::from(new_entry.name.is_none());
            }
            for entry in old.entries.iter().skip(new.entries.len()) {
                self.remove_entry(entry)?;
            }
            if let Some(close) = layout.close {
                for (old, new) in old.children.iter().zip(&mut new.children) {
                    self.replace_node(old, new)?;
                }
                for child in old.children.iter().skip(new.children.len()) {
                    self.remove_node(child)?;
                }
                if new.children.len() > old.children.len() {
                    self.append_children(
                        old,
                        range.start + close,
                        &mut new.children[old.children.len()..],
                    )?;
                }
            } else if new.has_block {
                self.write_block(&mut header, old.span, &mut new.children)?;
            }
            self.insert(range.start + layout.header_end, &header);
        } else {
            let indent = self.indent_at(range.start);
            let mut replacement = String::new();
            for comment in comments(raw) {
                replacement.push_str(comment);
                replacement.push_str(self.newline);
                replacement.push_str(indent);
            }
            encode::node(
                new,
                &mut replacement,
                old.span.file_id,
                indent,
                self.newline,
                0,
            )?;
            self.replace(range, replacement);
        }
        Ok(())
    }

    fn replace_tag(&mut self, span: SourceSpan, tag: &str) -> Result<(), PatchError> {
        let (range, raw) = self.slice(span)?;
        let mut lexemes = significant(raw).peekable();
        let annotation = lexemes.peek().is_some_and(|token| token.text == "(");
        let token = lexemes
            .nth(if annotation { 3 } else { 0 })
            .ok_or(PatchError::InvalidSpan(span))?;
        self.replace(token_range(range.start, &token), encode::identifier(tag));
        Ok(())
    }

    fn remove_entry(&mut self, entry: &BlueprintEntry) -> Result<(), PatchError> {
        let (range, raw) = self.slice(entry.span)?;
        entry_tokens(raw, entry)?;
        self.replace(range, keep_trivia(raw));
        Ok(())
    }

    pub(super) fn remove_node(&mut self, node: &BlueprintNode) -> Result<(), PatchError> {
        let (range, raw) = self.slice(node.span)?;
        // A semicolon belongs to the removed node even if an inline comment precedes it.
        if let Some(token) = tokens(&self.text[range.end..])
            .find(|token| !token.text.starts_with("/*") && !token.text.starts_with('\\'))
            && token.text == ";"
        {
            self.replace(token_range(range.end, &token), String::new());
        }
        let replacement = if comments(raw).next().is_some() {
            keep_trivia(raw)
        } else {
            String::new()
        };
        self.replace(range, replacement);
        Ok(())
    }

    fn replace_entry(
        &mut self,
        old: &BlueprintEntry,
        new: &mut BlueprintEntry,
        tag: &str,
        position: usize,
    ) -> Result<(), PatchError> {
        if old.name == new.name && old.value == new.value && old.annotation == new.annotation {
            return Ok(());
        }
        let (range, raw) = self.slice(old.span)?;
        let lexemes = entry_tokens(raw, old)?;
        let atom = encode::value(tag, position, new)?;
        let mut substitutions = Vec::with_capacity(lexemes.len());
        if old.name.is_some() {
            match new.name.as_deref() {
                Some(name) if new.name != old.name => {
                    substitutions.extend([encode::identifier(name), "=".to_owned()])
                }
                Some(_) => substitutions.extend([lexemes[0].text.to_owned(), "=".to_owned()]),
                None => substitutions.extend([String::new(), String::new()]),
            }
        }
        if old.annotation.is_some() {
            match new.annotation.as_deref() {
                Some(name) => {
                    let index = 2 * usize::from(old.name.is_some()) + 1;
                    let name = if new.annotation == old.annotation {
                        lexemes[index].text.to_owned()
                    } else {
                        encode::identifier(name)
                    };
                    substitutions.extend(["(".to_owned(), name, ")".to_owned()]);
                }
                None => substitutions.extend([String::new(), String::new(), String::new()]),
            }
        }
        let mut value = if old.annotation.is_none() {
            encode::annotation(new.annotation.as_deref())
        } else {
            String::new()
        };
        if old.value == new.value && old.annotation == new.annotation {
            value.push_str(lexemes.last().map_or("", |token| token.text));
        } else {
            value.push_str(&atom);
        }
        substitutions.push(value);
        if old.name.is_none()
            && let Some(name) = &new.name
        {
            substitutions[0].insert_str(0, &format!("{}=", encode::identifier(name)));
        }
        let mut replacement = String::new();
        let mut cursor = 0;
        for (token, substitute) in lexemes.iter().zip(substitutions) {
            replacement.push_str(&raw[cursor..token.start]);
            replacement.push_str(&substitute);
            cursor = token.start + token.text.len();
        }
        replacement.push_str(&raw[cursor..]);
        self.replace(range, replacement);
        Ok(())
    }

    fn append_children(
        &mut self,
        parent: &BlueprintNode,
        close: usize,
        children: &mut [BlueprintNode],
    ) -> Result<(), PatchError> {
        if children.is_empty() {
            return Ok(());
        }
        let parent_indent = self.indent_at(parent.span.start);
        let child_indent = parent
            .children
            .iter()
            .find_map(|child| {
                let indent = self.indent_at(child.span.start);
                (indent.len() > parent_indent.len()).then_some(indent.to_owned())
            })
            .unwrap_or_else(|| format!("{parent_indent}    "));
        let line = self.line_start(close);
        let own_line = self.text[line..close].chars().all(char::is_whitespace);
        let mut added = self.render_nodes(children, parent.span.file_id, &child_indent)?;
        if own_line {
            added.drain(..self.newline.len());
            self.insert(line, &added);
        } else {
            added.push_str(parent_indent);
            self.insert(close, &added);
        }
        Ok(())
    }

    fn write_block(
        &self,
        output: &mut String,
        span: SourceSpan,
        nodes: &mut [BlueprintNode],
    ) -> Result<(), PatchError> {
        output.push_str(" {");
        if !nodes.is_empty() {
            let indent = self.indent_at(span.start);
            let inner = format!("{indent}    ");
            output.push_str(&self.render_nodes(nodes, span.file_id, &inner)?);
            output.push_str(indent);
        }
        output.push('}');
        Ok(())
    }

    pub(super) fn append_declarations(
        &mut self,
        nodes: &mut [BlueprintNode],
    ) -> Result<(), PatchError> {
        let Some(first) = nodes.first() else {
            return Ok(());
        };
        let mut rendered = self.render_nodes(nodes, first.span.file_id, "")?;
        if self.text.is_empty() || self.text.ends_with(is_newline) {
            rendered.drain(..self.newline.len());
        }
        self.insert(self.text.len(), &rendered);
        Ok(())
    }

    fn render_nodes(
        &self,
        nodes: &mut [BlueprintNode],
        file_id: u32,
        indent: &str,
    ) -> Result<String, PatchError> {
        let mut output = self.newline.to_owned();
        for node in nodes {
            output.push_str(indent);
            encode::node(node, &mut output, file_id, indent, self.newline, 0)?;
            output.push_str(self.newline);
        }
        Ok(output)
    }

    fn slice(&self, span: SourceSpan) -> Result<(Range<usize>, &'a str), PatchError> {
        let end = span
            .start
            .checked_add(span.len)
            .ok_or(PatchError::InvalidSpan(span))?;
        let range = span.start..end;
        let text = self
            .text
            .get(range.clone())
            .filter(|text| !text.is_empty())
            .ok_or(PatchError::InvalidSpan(span))?;
        Ok((range, text))
    }

    fn line_start(&self, start: usize) -> usize {
        self.text[..start]
            .rmatch_indices(is_newline)
            .next()
            .map_or(0, |(at, nl)| at + nl.len())
    }

    fn indent_at(&self, start: usize) -> &'a str {
        let prefix = &self.text[self.line_start(start)..start];
        prefix
            .get(
                ..prefix
                    .find(|ch: char| !ch.is_whitespace())
                    .unwrap_or(prefix.len()),
            )
            .unwrap_or("")
    }

    fn insert(&mut self, at: usize, text: &str) {
        if text.is_empty() {
            return;
        }
        if let Some(edit) = self
            .edits
            .iter_mut()
            .find(|edit| edit.start == at && edit.end == at)
        {
            edit.replacement.push_str(text);
        } else {
            self.replace(at..at, text.to_owned());
        }
    }

    fn replace(&mut self, range: Range<usize>, replacement: String) {
        if self.text[range.clone()] != replacement {
            self.edits.push(TextEdit {
                start: range.start,
                end: range.end,
                replacement,
            });
        }
    }
}

fn token_range(base: usize, token: &Token<'_>) -> Range<usize> {
    let start = base + token.start;
    start..start + token.text.len()
}

fn entry_tokens<'a>(text: &'a str, entry: &BlueprintEntry) -> Result<Vec<Token<'a>>, PatchError> {
    let tokens: Vec<_> = significant(text).collect();
    let header = if entry.name.is_some() { 2 } else { 0 };
    let annotation = if entry.annotation.is_some() { 3 } else { 0 };
    if tokens.len() != header + annotation + 1
        || header != 0 && tokens[1].text != "="
        || annotation != 0 && (tokens[header].text != "(" || tokens[header + 2].text != ")")
    {
        return Err(PatchError::Unsupported(format!(
            "property at {:?} has no independent authored value",
            entry.span
        )));
    }
    Ok(tokens)
}

struct NodeLayout {
    header_end: usize,
    close: Option<usize>,
}

fn node_layout(text: &str) -> NodeLayout {
    let mut header_end = 0;
    let mut close = None;
    let mut depth = 0;
    let mut discarded = false;
    let mut active = false;
    let mut at_header = true;
    for token in significant(text) {
        match token.text {
            "/-" if depth == 0 => discarded = true,
            "{" => {
                if depth == 0 {
                    active = !discarded;
                    at_header = false;
                }
                depth += 1;
            }
            "}" => {
                depth -= 1;
                if depth == 0 {
                    discarded = false;
                    if active {
                        close = Some(token.start);
                    }
                }
            }
            _ if at_header => {
                header_end = token.start + token.text.len();
                discarded = false;
            }
            _ => {}
        }
    }
    NodeLayout { header_end, close }
}

fn is_newline(ch: char) -> bool {
    matches!(
        ch,
        '\r' | '\n' | '\u{b}' | '\u{c}' | '\u{85}' | '\u{2028}' | '\u{2029}'
    )
}

fn significant(text: &str) -> impl Iterator<Item = Token<'_>> {
    tokens(text).filter(|token| !is_trivia(token.text))
}

fn is_trivia(text: &str) -> bool {
    text.starts_with("//")
        || text.starts_with("/*")
        || text.starts_with('\\')
        || text.starts_with(is_newline)
}

fn comments(text: &str) -> impl Iterator<Item = &str> {
    tokens(text)
        .flat_map(|token| tokens(token.text.strip_prefix('\\').unwrap_or(token.text)))
        .filter_map(|token| {
            (token.text.starts_with("//") || token.text.starts_with("/*")).then_some(token.text)
        })
}

fn keep_trivia(text: &str) -> String {
    let mut output = String::new();
    let mut end = 0;
    for token in tokens(text) {
        output.push_str(&text[end..token.start]);
        if is_trivia(token.text) {
            output.push_str(token.text.strip_prefix('\\').unwrap_or(token.text));
        }
        end = token.start + token.text.len();
    }
    output.push_str(&text[end..]);
    output
}
