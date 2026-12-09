use super::*;

impl Parser<'_> {
    pub(super) fn index_trees(&mut self, close: K) {
        while self.kind() != K::Eof && self.kind() != close {
            let kind = self.kind();
            if let Some(end) = kind.closer() {
                let group = if kind == K::FmtOpen {
                    K::FormatTree
                } else {
                    K::TokenTreeGroup
                };
                self.node(group, |p| {
                    p.bump();
                    p.index_trees(end);
                    if !p.eat(end) {
                        p.inferred_closer(end);
                    }
                });
            } else if kind.is_closer() {
                if close != K::Eof {
                    break;
                }
                let mark = self.mark();
                let token = self.bump();
                self.error_at(
                    D::UnexpectedToken,
                    token.range,
                    "unmatched closing delimiter",
                );
                self.finish(mark, K::ErrorNode);
            } else {
                self.bump();
            }
        }
    }
}
