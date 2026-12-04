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
        let mut offset = self.offset;
        let parent = Arc::new(self.clone());
        self.green.children.iter().map(move |child| {
            let result = match child {
                GreenElement::Node(green) => SyntaxElement::Node(Self {
                    source: self.source.clone(),
                    green: green.clone(),
                    offset,
                    parent: Some(parent.clone()),
                }),
                GreenElement::Token(green) => SyntaxElement::Token(SyntaxToken {
                    source: self.source.clone(),
                    green: *green,
                    offset,
                    parent: parent.clone(),
                }),
            };
            offset += child.text_len();
            result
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
