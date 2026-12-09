use super::*;

// The standalone selector fragment is independent of the module grammar.
impl Parser<'_> {
    pub(super) fn selector(&mut self, flat: bool) {
        self.node(if flat { K::FlatSelector } else { K::Selector }, |p| {
            if flat {
                p.predicates(true, true);
                return;
            }
            match p.kind() {
                K::Ident => {
                    p.node(K::SelectorName, |p| {
                        p.ident(id);
                    });
                    while p.kind() == K::ColonColon && p.adjacent() {
                        let mark = p.mark();
                        p.bump();
                        if !p.adjacent() {
                            p.error(D::InvalidSelector, "trivia in qualified selector");
                        }
                        if p.at("part") && p.peek(1).kind == K::LParen {
                            p.part_tail(mark);
                            break;
                        }
                        p.node(K::SelectorName, |p| {
                            p.ident(id);
                        });
                    }
                    p.predicates(false, false);
                }
                K::Amp => {
                    p.reference();
                    if p.kind() == K::ColonColon && p.adjacent() {
                        let mark = p.mark();
                        p.bump();
                        p.part_tail(mark);
                    }
                    p.predicates(false, false);
                }
                K::ColonColon => {
                    let mark = p.mark();
                    p.bump();
                    p.part_tail(mark);
                    p.predicates(false, false);
                }
                _ => p.predicates(false, true),
            }
        });
    }
    fn part_tail(&mut self, mark: usize) {
        if !self.adjacent() {
            self.error(D::InvalidSelector, "trivia before part endpoint");
        }
        self.expect_word("part");
        if !self.adjacent() {
            self.error(D::InvalidSelector, "trivia in part endpoint");
        }
        self.delimited(K::LParen, K::RParen, |p| {
            p.key();
        });
        self.finish(mark, K::PartTail);
    }
    pub(super) fn predicates(&mut self, flat: bool, required: bool) {
        let mut first = required;
        while matches!(self.kind(), K::Dot | K::Colon | K::LBracket) && (first || self.adjacent()) {
            first = false;
            match self.kind() {
                K::LBracket => self.node(K::Attribute, |p| {
                    p.delimited(K::LBracket, K::RBracket, |p| {
                        p.key();
                        if p.eat(K::Eq) {
                            if p.eat(K::Minus) {
                                p.check_negative_unsigned();
                                p.expect(K::NumCandidate);
                            } else if p.kind() == K::Ident && !scalar_word(p.word()) {
                                p.ident(id);
                            } else {
                                p.literal();
                            }
                        }
                    });
                }),
                kind => {
                    let mark = self.mark();
                    self.bump();
                    if !self.adjacent() {
                        self.error(D::InvalidSelector, "trivia after selector sigil");
                    }
                    if kind == K::Colon
                        && !flat
                        && matches!(self.word(), "is" | "not")
                        && self.peek(1).kind == K::LParen
                    {
                        self.bump();
                        if !self.adjacent() {
                            self.error(D::InvalidSelector, "trivia in predicate function");
                        }
                        self.args(K::LParen, K::RParen, false, |p| p.selector(true));
                        self.finish(mark, K::PredFn);
                    } else {
                        self.key();
                        self.finish(
                            mark,
                            if kind == K::Dot {
                                K::ClassSelector
                            } else {
                                K::StateSelector
                            },
                        );
                    }
                }
            }
        }
        if first {
            self.missing(D::InvalidSelector, "expected selector predicate");
        }
    }
}
