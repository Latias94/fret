use super::*;
impl Parser<'_> {
    pub(super) fn expr(&mut self, min: u8) {
        let m = self.mark();
        if self.depth >= self.limits.depth() {
            self.missing(D::DepthLimitExceeded, "expression depth limit");
            return;
        }
        self.depth += 1;
        if matches!(self.kind(), K::Bang | K::Minus) {
            self.bump();
            self.expr(9);
            self.finish(m, K::PrefixExpr);
        } else {
            self.primary();
        }
        let mut seen = 0u16;
        let mut chain = 0;
        loop {
            let k = self.kind();
            if chain >= self.limits.depth() {
                if infix(k).is_some() || matches!(k, K::Dot | K::LBracket) {
                    self.error(D::DepthLimitExceeded, "expression chain limit");
                }
                break;
            }
            if min <= 10 && k == K::Dot {
                self.bump();
                self.ident(value);
                self.finish(m, K::PostfixField);
            } else if min <= 10 && k == K::LBracket {
                self.delimited(K::LBracket, K::RBracket, |p| p.expr(1));
                self.finish(m, K::PostfixIndex);
            } else if let Some((power, right, non)) = infix(k) {
                if power < min {
                    break;
                }
                if non && seen & (1 << power) != 0 {
                    self.error(D::ChainedComparison, "chained non-associative operator");
                }
                if non {
                    seen |= 1 << power;
                }
                self.bump();
                if k == K::Question {
                    self.expr(1);
                    if self.expect(K::Colon) {
                        self.expr(power);
                    }
                    self.finish(m, K::TernaryExpr);
                } else {
                    self.expr(power + u8::from(!right));
                    self.finish(m, K::BinaryExpr);
                }
            } else {
                break;
            }
            chain += 1;
        }
        self.depth -= 1;
    }
    fn primary(&mut self) {
        match self.kind() {
            K::Ident if self.at("match") => self.node(K::MatchExpr, |p| {
                p.bump();
                p.condition();
                p.args(K::LBrace, K::RBrace, false, |p| {
                    p.node(K::ValueArm, |p| {
                        p.pattern();
                        p.expect(K::Arrow);
                        p.expr(1);
                    })
                });
            }),
            K::Ident if !matches!(self.word(), "true" | "false" | "null") => {
                let m = self.mark();
                self.name();
                if self.kind() == K::LParen {
                    self.args(K::LParen, K::RParen, true, |p| {
                        if p.named(&[K::Colon]) {
                            p.record_field();
                        } else {
                            p.expr(1);
                        }
                    });
                    self.finish(m, K::CallExpr);
                } else {
                    self.finish(m, K::NameExpr);
                }
            }
            K::FmtOpen => self.format_expr(),
            K::QueryOpen => self.node(K::Query, |p| {
                p.delimited(K::QueryOpen, K::RParen, |p| {
                    if p.next() == K::ColonColon {
                        p.ident(value);
                        p.expect(K::ColonColon);
                    }
                    p.path();
                })
            }),
            K::Amp => self.reference(),
            K::LParen => self.node(K::ParenExpr, |p| p.condition()),
            K::LBracket => self.node(K::ListExpr, |p| {
                p.args(K::LBracket, K::RBracket, true, |p| p.expr(1))
            }),
            K::LBrace => self.node(K::RecordExpr, |p| {
                p.args(K::LBrace, K::RBrace, true, Self::record_field)
            }),
            _ => self.node(K::LiteralExpr, Self::literal),
        }
    }
    pub(super) fn condition(&mut self) {
        self.delimited(K::LParen, K::RParen, |p| p.expr(1));
    }
    pub(super) fn named(&self, bindings: &[K]) -> bool {
        self.kind() == K::Ident && value(self.word()) && bindings.contains(&self.next())
    }
    pub(super) fn record_field(&mut self) {
        self.node(K::RecordField, |p| {
            p.ident(value);
            p.expect(K::Colon);
            p.expr(1);
        });
    }
    pub(super) fn literal(&mut self) {
        match self.kind() {
            K::NumCandidate => {
                self.numeric(Num::Any);
            }
            K::String | K::Raw | K::Color => {
                self.bump();
            }
            K::Ident if matches!(self.word(), "true" | "false" | "null") => {
                self.bump();
            }
            _ => {
                self.missing(D::MissingExpression, "expected scalar expression");
            }
        }
    }
    pub(super) fn pattern(&mut self) {
        self.node(K::Pattern, |p| {
            if p.eat_word("_") {
                return;
            }
            if p.eat(K::Minus) {
                p.numeric(Num::Number);
            } else {
                p.literal();
            }
        });
    }
    pub(super) fn writable(&mut self) {
        self.node(K::Writable, |p| {
            p.ident(value);
            loop {
                if p.eat(K::Dot) {
                    p.ident(value);
                } else if p.kind() == K::LBracket {
                    p.delimited(K::LBracket, K::RBracket, |p| {
                        p.numeric(Num::Uint);
                    });
                } else {
                    break;
                }
            }
        });
    }
    pub(super) fn binding(&mut self) {
        self.node(K::Binding, |p| {
            if p.eat(K::Colon) {
                p.expr(1);
            } else if p.expect(K::Bind) {
                p.writable();
                if p.eat_word("using") {
                    p.choice(&["change", "blur", "enter"]);
                }
            }
        });
    }
    fn format_expr(&mut self) {
        self.node(K::FmtString, |p| {
            let open = p.bump();
            let balanced = p.balanced.contains(&open.range.start);
            p.mode(balanced, |p| {
                while !matches!(p.kind(), K::FmtClose | K::Eof | K::Newline) {
                    let before = p.tokens.len();
                    if matches!(p.kind(), K::FmtText | K::FmtEscape) {
                        p.bump();
                    } else if p.kind() == K::InterpOpen {
                        p.interpolation(true);
                    } else {
                        p.error(D::UnexpectedToken, "expected format segment");
                    }
                    p.progress(before);
                }
                p.expect(K::FmtClose);
            });
        });
    }
    pub(super) fn interpolation(&mut self, braced: bool) {
        self.node(K::Interpolation, |p| {
            if braced {
                p.bump();
            }
            p.expr(1);
            if p.eat(K::FmtColon) {
                let token = p.peek(0);
                if p.expect(K::FmtPrecision)
                    && !p.text(token).strip_prefix('.').is_some_and(|digits| {
                        !digits.is_empty()
                            && digits.len() <= 2
                            && digits.bytes().all(|byte| byte.is_ascii_digit())
                            && digits.parse::<u8>().is_ok_and(|value| value <= 18)
                    })
                {
                    p.error_at(
                        D::InvalidPrecision,
                        token.range,
                        "expected precision 0 through 18",
                    );
                }
            }
            if braced {
                p.expect(K::InterpClose);
            }
        });
    }
    pub(super) fn selector(&mut self, flat: bool) {
        self.node(if flat { K::FlatSelector } else { K::Selector }, |p| {
            let has_name = p.kind() == K::Ident;
            let mut part = false;
            if has_name {
                p.node(K::SelectorName, |p| {
                    p.ident(id);
                });
                while p.kind() == K::ColonColon && p.adjacent() {
                    let m = p.mark();
                    p.bump();
                    if !p.adjacent() {
                        p.error(D::InvalidSelector, "trivia in qualified selector");
                    }
                    if p.at("part") && p.next() == K::LParen {
                        if flat || !p.adjacent_next() {
                            p.error(D::InvalidSelector, "invalid part tail");
                        }
                        p.bump();
                        p.delimited(K::LParen, K::RParen, |p| {
                            p.key();
                        });
                        p.finish(m, K::PartTail);
                        part = true;
                        break;
                    }
                    p.node(K::SelectorName, |p| {
                        p.ident(id);
                    });
                }
            }
            let mut atoms = 0;
            while matches!(p.kind(), K::Dot | K::Colon | K::Amp | K::LBracket)
                && ((!has_name && atoms == 0) || p.adjacent())
            {
                match p.kind() {
                    K::Amp => {
                        if part || !p.adjacent_next() {
                            p.error(D::InvalidSelector, "invalid selector handle");
                        }
                        p.reference();
                    }
                    K::LBracket => p.node(K::Attribute, |p| {
                        p.delimited(K::LBracket, K::RBracket, |p| {
                            p.key();
                            if p.eat(K::Eq) {
                                p.literal();
                            }
                        })
                    }),
                    k => {
                        let m = p.mark();
                        p.bump();
                        if !p.adjacent() {
                            p.error(D::InvalidSelector, "trivia after selector sigil");
                        }
                        if k == K::Colon
                            && matches!(p.word(), "is" | "not")
                            && p.next() == K::LParen
                        {
                            if flat || !p.adjacent_next() {
                                p.error(D::InvalidSelector, "invalid predicate function");
                            }
                            p.bump();
                            p.args(K::LParen, K::RParen, false, |p| p.selector(true));
                            p.finish(m, K::PredFn);
                        } else {
                            p.key();
                            p.finish(
                                m,
                                if k == K::Dot {
                                    K::ClassSelector
                                } else {
                                    K::StateSelector
                                },
                            );
                        }
                    }
                }
                atoms += 1;
            }
            if !has_name && atoms == 0 {
                p.missing(D::InvalidSelector, "expected selector compound");
            }
        });
    }
}
fn infix(k: K) -> Option<(u8, bool, bool)> {
    Some(match k {
        K::Question => (1, true, false),
        K::Coalesce => (2, true, false),
        K::Or => (3, false, false),
        K::And => (4, false, false),
        K::EqEq | K::NotEq => (5, false, true),
        K::Lt | K::Le | K::Gt | K::Ge => (6, false, true),
        K::Plus | K::Minus => (7, false, false),
        K::Star | K::Slash | K::Percent => (8, false, false),
        _ => return None,
    })
}
