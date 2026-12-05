use super::*;

impl Parser<'_> {
    pub(super) fn index_trees(&mut self) {
        self.mode(true, |p| {
            p.trees(K::Eof, false);
        });
    }

    pub(super) fn trees(&mut self, close: K, recover_declaration: bool) -> bool {
        while !matches!(self.kind(), K::Eof) && self.kind() != close {
            let kind = self.kind();
            if recover_declaration && kind == K::Newline {
                if self.declaration_boundary() {
                    return true;
                }
                self.newlines();
                continue;
            }
            if self.inferred && !self.soft && kind == K::Newline {
                break;
            }
            if let Some(end) = kind.closer() {
                let recover =
                    recover_declaration && !self.balanced.contains_key(&self.peek(0).range.start);
                let mut boundary = false;
                self.node(
                    if kind == K::FmtOpen {
                        K::FormatTree
                    } else {
                        K::TokenTreeGroup
                    },
                    |p| {
                        p.bump();
                        boundary = p.trees(end, recover);
                        if boundary || !p.eat(end) {
                            p.inferred_closer(end);
                        }
                    },
                );
                if boundary {
                    return true;
                }
            } else if kind.is_closer() {
                if close != K::Eof {
                    break;
                }
                self.node(K::ErrorNode, |p| {
                    p.error(D::UnexpectedToken, "unmatched closing delimiter");
                    p.bump();
                });
            } else {
                self.bump();
            }
        }
        false
    }
}
