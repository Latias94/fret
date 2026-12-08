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
            let op = self.bump();
            if op.kind == K::Minus {
                self.check_negative_unsigned();
            }
            self.expr(90);
            self.finish(m, K::PrefixExpr);
        } else {
            self.primary();
        }
        let mut seen = None;
        let mut chain = 0;
        loop {
            let k = self.kind();
            if chain >= self.limits.depth() {
                if self.infix().is_some() || matches!(k, K::Dot | K::LBracket) {
                    self.error(D::DepthLimitExceeded, "expression chain limit");
                }
                break;
            }
            if min <= 100 && k == K::Dot {
                self.bump();
                self.ident(value);
                self.finish(m, K::PostfixField);
            } else if min <= 100 && k == K::LBracket {
                self.delimited(K::LBracket, K::RBracket, |p| p.expr(1));
                self.finish(m, K::PostfixIndex);
            } else if let Some((power, right, non)) = self.infix() {
                if power < min {
                    break;
                }
                if non && seen == Some(power) {
                    self.error(D::ChainedComparison, "chained non-associative operator");
                }
                if non {
                    seen = Some(power);
                }
                self.bump();
                self.newlines();
                if k == K::Question {
                    self.expr(1);
                    if self.expect_cont(K::Colon) {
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
                let arity = p.scrutinees();
                p.args(K::LBrace, K::RBrace, false, |p| {
                    p.node(K::ValueArm, |p| {
                        p.arm_pattern(arity);
                        p.expect_cont(K::Arrow);
                        p.expr(1);
                    })
                });
            }),
            K::Ident if !scalar_word(self.word()) => {
                let m = self.mark();
                self.path_ref(true);
                if self.kind() == K::LParen {
                    self.args(K::LParen, K::RParen, true, Self::arg);
                    self.finish(m, K::CallExpr);
                } else {
                    self.finish(m, K::NameExpr);
                }
            }
            K::FmtOpen => self.format_expr(),
            K::QueryOpen => self.node(K::Query, |p| {
                p.delimited(K::QueryOpen, K::RParen, |p| {
                    while p.kind() == K::Ident && value(p.word()) && p.next() == K::ColonColon {
                        p.ident(value);
                        p.expect(K::ColonColon);
                    }
                    p.path();
                })
            }),
            K::Amp => self.reference(),
            K::LParen => self.node(K::ParenExpr, |p| p.condition()),
            K::LBracket => self.list_expr(),
            K::LBrace => self.record_expr(),
            _ => self.node(K::LiteralExpr, Self::literal),
        }
    }
    pub(super) fn condition(&mut self) {
        self.delimited(K::LParen, K::RParen, |p| p.expr(1));
    }

    pub(super) fn scrutinees(&mut self) -> usize {
        let mut arity = 0;
        self.args(K::LParen, K::RParen, false, |p| {
            arity += 1;
            if arity == 9 {
                p.error(D::UnexpectedToken, "match accepts at most eight scrutinees");
            }
            p.expr(1);
        });
        arity
    }
    pub(super) fn named(&self, bindings: &[K]) -> bool {
        self.kind() == K::Ident && value(self.word()) && bindings.contains(&self.next())
    }
    pub(super) fn arg(&mut self) {
        if self.named(&[K::Colon]) {
            self.node(K::RecordField, Self::named_value);
        } else {
            self.expr(1);
        }
    }

    pub(super) fn list_expr(&mut self) {
        self.node(K::ListExpr, |p| {
            p.args(K::LBracket, K::RBracket, true, |p| {
                if p.kind() == K::Ellipsis {
                    p.node(K::ListSpread, |p| {
                        p.bump();
                        p.expr(1);
                    });
                } else {
                    p.expr(1);
                }
            });
        });
    }

    pub(super) fn record_expr(&mut self) {
        self.node(K::RecordExpr, |p| {
            p.args(K::LBrace, K::RBrace, true, Self::record_field);
        });
    }

    fn record_field(&mut self) {
        self.node(K::RecordField, |p| {
            if p.eat(K::Ellipsis) {
                p.expr(1);
            } else if p.named(&[K::Colon]) {
                p.named_value();
            } else {
                p.ident(bindable);
            }
        });
    }

    fn named_value(&mut self) {
        self.ident(value);
        self.expect_cont(K::Colon);
        self.expr(1);
    }

    pub(super) fn literal(&mut self) {
        match self.kind() {
            K::NumCandidate => {
                self.numeric(Num::Any);
            }
            K::String | K::Raw | K::Color => {
                self.bump();
            }
            K::Ident if scalar_word(self.word()) => {
                self.bump();
            }
            _ => {
                self.missing(D::MissingExpression, "expected scalar expression");
            }
        }
    }
    pub(super) fn arm_pattern(&mut self, arity: usize) {
        if self.kind() == K::LParen {
            loop {
                let start = self.peek(0).range.start;
                let mut items = 0;
                self.node(K::TuplePattern, |p| {
                    p.args(K::LParen, K::RParen, false, |p| {
                        items += 1;
                        p.pattern();
                    });
                });
                let range = TextRange::new(start, self.previous.max(start));
                if arity == 1 {
                    self.error_at(
                        D::UnexpectedToken,
                        range,
                        "tuple pattern requires multiple scrutinees",
                    );
                } else if arity != items {
                    self.error_at(
                        D::UnexpectedToken,
                        range,
                        "tuple pattern arity must match the scrutinee count",
                    );
                }
                if !self.eat_cont(K::Pipe) {
                    break;
                }
            }
        } else {
            if arity > 1 && !(self.at("_") && self.next() == K::Arrow) {
                self.error(
                    D::UnexpectedToken,
                    "multiple scrutinees require a tuple pattern or `_`",
                );
            }
            self.pattern();
        }
    }

    fn pattern(&mut self) {
        self.node(K::Pattern, |p| {
            p.case();
            while p.eat_cont(K::Pipe) {
                p.case();
            }
        });
    }
    fn case(&mut self) {
        self.node(K::Case, |p| {
            if p.eat_word("_") {
                return;
            }
            if p.eat(K::Minus) {
                p.check_negative_unsigned();
                p.numeric(Num::Any);
            } else if p.kind() == K::Ident && !scalar_word(p.word()) {
                if p.word().starts_with('_') {
                    p.ident(local_bind);
                    return;
                }
                if matches!(p.word(), "let" | "match")
                    && !matches!(p.next(), K::ColonColon | K::LParen)
                {
                    p.error(
                        D::InvalidIdentifier,
                        "reserved word cannot bind a pattern value",
                    );
                }
                p.name();
                if p.kind() == K::LParen {
                    p.args(K::LParen, K::RParen, false, Self::pat_arg);
                }
            } else {
                p.literal();
            }
        });
    }

    fn pat_arg(&mut self) {
        self.node(K::PatArg, |p| {
            if p.eat(K::Ellipsis) {
                if !(p.kind() == K::RParen || p.kind() == K::Comma && p.next() == K::RParen) {
                    p.error(
                        D::UnexpectedToken,
                        "rest pattern must be the final argument",
                    );
                }
                return;
            }
            if p.named(&[K::Colon]) {
                p.ident(value);
                p.expect(K::Colon);
            }
            p.pattern();
        });
    }
    fn check_negative_unsigned(&mut self) {
        if self.kind() == K::NumCandidate && self.word().ends_with("u64") {
            self.error(
                D::InvalidNumberSuffix,
                "unsigned magnitude cannot be negative",
            );
        }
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
            if p.eat_cont(K::Colon) {
                p.expr(1);
            } else {
                if p.eat_cont(K::BindForward) {
                    p.expr(1);
                } else if p.expect_cont(K::Bind) {
                    p.writable();
                }
                if p.eat_word("using") {
                    p.choice(&["change", "blur", "enter"]);
                }
            }
        });
    }
    fn format_expr(&mut self) {
        self.node(K::FmtString, |p| {
            let open = p.bump();
            let balanced = p.balanced.contains_key(&open.range.start);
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
                        if p.at("part") && p.next() == K::LParen {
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
                    if !p.adjacent_next() {
                        p.error(D::InvalidSelector, "trivia in selector reference");
                    }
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
                                p.numeric(Num::Any);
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
                        && self.next() == K::LParen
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
    fn infix(&self) -> Option<(u8, bool, bool)> {
        Some(match self.kind() {
            K::Question => (10, true, false),
            K::Ident if self.at("recover") => (20, true, false),
            K::Coalesce => (30, true, false),
            K::Or => (35, false, false),
            K::And => (40, false, false),
            K::EqEq | K::NotEq => (50, false, true),
            K::Lt | K::Le | K::Gt | K::Ge => (60, false, true),
            K::Plus | K::Minus => (70, false, false),
            K::Star | K::Slash | K::Percent => (80, false, false),
            _ => return None,
        })
    }
}

fn scalar_word(word: &str) -> bool {
    matches!(word, "true" | "false" | "null" | "auto")
}
