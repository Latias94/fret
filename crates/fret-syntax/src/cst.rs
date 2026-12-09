use crate::{Source, SyntaxKind, TextRange};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GreenToken {
    pub kind: SyntaxKind,
    pub width: u32,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GreenElement {
    Node(Arc<GreenNode>),
    Token(GreenToken),
}
impl GreenElement {
    pub fn text_len(&self) -> u32 {
        match self {
            Self::Node(n) => n.text_len,
            Self::Token(t) => t.width,
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GreenNode {
    kind: SyntaxKind,
    height: u16,
    text_len: u32,
    children: Arc<[GreenElement]>,
}
impl GreenNode {
    pub(crate) fn new(kind: SyntaxKind, children: Vec<GreenElement>) -> Arc<Self> {
        Arc::new(Self {
            kind,
            height: children
                .iter()
                .filter_map(|child| match child {
                    GreenElement::Node(node) => Some(node.height),
                    _ => None,
                })
                .max()
                .unwrap_or(0)
                .saturating_add(1),
            text_len: children.iter().map(GreenElement::text_len).sum(),
            children: children.into(),
        })
    }
    pub fn kind(&self) -> SyntaxKind {
        self.kind
    }
    pub fn text_len(&self) -> u32 {
        self.text_len
    }
    pub(crate) fn height(&self) -> u16 {
        self.height
    }
    pub fn children(&self) -> &[GreenElement] {
        &self.children
    }
}
#[derive(Clone, Debug)]
pub struct SyntaxNode {
    source: Source,
    green: Arc<GreenNode>,
    offset: u32,
    parent: Option<Arc<SyntaxNode>>,
    index_in_parent: usize,
}
#[derive(Clone, Debug)]
pub struct SyntaxToken {
    source: Source,
    green: GreenToken,
    offset: u32,
    parent: Arc<SyntaxNode>,
}
#[derive(Clone, Debug)]
pub enum SyntaxElement {
    Node(SyntaxNode),
    Token(SyntaxToken),
}
impl SyntaxNode {
    pub(crate) fn root(source: Source, green: Arc<GreenNode>) -> Self {
        Self {
            source,
            green,
            offset: 0,
            parent: None,
            index_in_parent: 0,
        }
    }
    pub fn kind(&self) -> SyntaxKind {
        self.green.kind
    }
    pub fn green(&self) -> &Arc<GreenNode> {
        &self.green
    }
    pub fn range(&self) -> TextRange {
        TextRange::new(self.offset, self.offset + self.green.text_len)
    }
    pub fn text(&self) -> &str {
        let r = self.range();
        &self.source[r.start as usize..r.end as usize]
    }
    pub fn parent(&self) -> Option<&SyntaxNode> {
        self.parent.as_deref()
    }
    pub fn children_with_tokens(&self) -> impl Iterator<Item = SyntaxElement> + '_ {
        self.clone().into_children_with_tokens()
    }
    fn into_children_with_tokens(self) -> impl Iterator<Item = SyntaxElement> {
        let mut offset = self.offset;
        let parent = Arc::new(self);
        (0..parent.green.children.len()).map(move |index| {
            let child = &parent.green.children[index];
            let result = match child {
                GreenElement::Node(green) => SyntaxElement::Node(Self {
                    source: parent.source.clone(),
                    green: green.clone(),
                    offset,
                    parent: Some(parent.clone()),
                    index_in_parent: index,
                }),
                GreenElement::Token(green) => SyntaxElement::Token(SyntaxToken {
                    source: parent.source.clone(),
                    green: *green,
                    offset,
                    parent: parent.clone(),
                }),
            };
            offset += child.text_len();
            result
        })
    }
    pub(crate) fn into_children(self) -> impl Iterator<Item = SyntaxNode> {
        self.into_children_with_tokens()
            .filter_map(|element| match element {
                SyntaxElement::Node(node) => Some(node),
                SyntaxElement::Token(_) => None,
            })
    }
    pub fn children(&self) -> impl Iterator<Item = SyntaxNode> + '_ {
        self.children_with_tokens().filter_map(|e| match e {
            SyntaxElement::Node(n) => Some(n),
            _ => None,
        })
    }
    pub fn descendants(&self) -> impl Iterator<Item = SyntaxNode> {
        let mut stack = vec![self.clone()];
        std::iter::from_fn(move || {
            let node = stack.pop()?;
            let children: Vec<_> = node.children().collect();
            stack.extend(children.into_iter().rev());
            Some(node)
        })
    }

    /// The contiguous `///` lines immediately above this node, in source order.
    /// Each token retains its original spelling and byte range.
    pub fn leading_doc_comments(&self) -> Vec<SyntaxToken> {
        let mut head = self;
        // A wrapper and its first child may share their leading trivia.
        while let Some(parent) = head.parent().filter(|parent| parent.offset == self.offset) {
            head = parent;
        }
        let Some(parent) = &head.parent else {
            return Vec::new();
        };
        let mut comments = Vec::new();
        let mut following = self.offset;
        for token in preceding_tokens(parent.clone(), head.index_in_parent, self.offset) {
            match token.kind() {
                SyntaxKind::Whitespace | SyntaxKind::Newline => continue,
                SyntaxKind::DocComment => {}
                _ => break,
            }
            let range = token.range();
            let prefix = &self.source[..range.start as usize];
            let indent = prefix
                .rsplit('\n')
                .next()
                .unwrap_or_default()
                .trim_start_matches('\u{feff}');
            let gap = &self.source[range.end as usize..following as usize];
            if !indent.bytes().all(horizontal_space)
                || !gap
                    .strip_prefix("\r\n")
                    .or_else(|| gap.strip_prefix('\n'))
                    .is_some_and(|indent| indent.bytes().all(horizontal_space))
            {
                break;
            }
            following = range.start;
            comments.push(token);
        }
        comments.reverse();
        comments
    }

    pub fn lossless_print(&self) -> String {
        let mut output = String::with_capacity(self.green.text_len as usize);
        let mut offset = self.offset as usize;
        let mut pending: Vec<_> = self.green.children().iter().rev().collect();
        while let Some(element) = pending.pop() {
            match element {
                GreenElement::Node(node) => pending.extend(node.children().iter().rev()),
                GreenElement::Token(token) => {
                    let end = offset + token.width as usize;
                    if token.kind != SyntaxKind::Missing {
                        output.push_str(&self.source[offset..end]);
                    }
                    offset = end;
                }
            }
        }
        output
    }
}

// An optional tail such as `else` can consume a newline and its preceding
// docs while looking ahead. Read across trailing trivia of earlier siblings.
fn preceding_tokens(
    parent: Arc<SyntaxNode>,
    index: usize,
    mut offset: u32,
) -> impl Iterator<Item = SyntaxToken> {
    let mut stack = vec![(parent, index)];
    std::iter::from_fn(move || {
        while let Some((parent, before)) = stack.last_mut() {
            let Some(index) = before.checked_sub(1) else {
                stack.pop();
                continue;
            };
            *before = index;
            match &parent.green.children()[index] {
                GreenElement::Node(green) => {
                    let node = SyntaxNode {
                        source: parent.source.clone(),
                        green: green.clone(),
                        offset: offset - green.text_len(),
                        parent: Some(parent.clone()),
                        index_in_parent: index,
                    };
                    let len = green.children().len();
                    stack.push((Arc::new(node), len));
                }
                GreenElement::Token(green) => {
                    offset -= green.width;
                    return Some(SyntaxToken {
                        source: parent.source.clone(),
                        green: *green,
                        offset,
                        parent: parent.clone(),
                    });
                }
            }
        }
        None
    })
}

fn horizontal_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t')
}
impl SyntaxToken {
    pub fn kind(&self) -> SyntaxKind {
        self.green.kind
    }
    pub fn range(&self) -> TextRange {
        TextRange::new(self.offset, self.offset + self.green.width)
    }
    pub fn text(&self) -> &str {
        let r = self.range();
        &self.source[r.start as usize..r.end as usize]
    }
    pub fn parent(&self) -> &SyntaxNode {
        &self.parent
    }
}
impl SyntaxElement {
    pub fn kind(&self) -> SyntaxKind {
        match self {
            Self::Node(n) => n.kind(),
            Self::Token(t) => t.kind(),
        }
    }
    pub fn range(&self) -> TextRange {
        match self {
            Self::Node(n) => n.range(),
            Self::Token(t) => t.range(),
        }
    }
    pub fn text(&self) -> &str {
        match self {
            Self::Node(n) => n.text(),
            Self::Token(t) => t.text(),
        }
    }
}
