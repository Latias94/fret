use fret_syntax::{Parse, SyntaxElement, SyntaxToken};

pub fn assert_lossless(parsed: &Parse, source: &str) -> Vec<SyntaxToken> {
    let root = parsed.root();
    assert_eq!(root.text(), source);
    assert_eq!(parsed.lossless_print(), source);
    let mut rebuilt = String::new();
    let mut leaves = Vec::new();
    let mut stack = vec![SyntaxElement::Node(root)];
    while let Some(element) = stack.pop() {
        match element {
            SyntaxElement::Node(node) => {
                let children: Vec<_> = node.children_with_tokens().collect();
                stack.extend(children.into_iter().rev());
            }
            SyntaxElement::Token(token) => {
                assert_eq!(token.range().start as usize, rebuilt.len());
                rebuilt.push_str(token.text());
                if !token.range().is_empty() {
                    leaves.push(token);
                }
            }
        }
    }
    assert_eq!(rebuilt, source);
    leaves
}
