use super::*;

pub(super) type Binders<'a> = std::collections::BTreeMap<&'a str, TextRange>;

#[derive(Default)]
pub(super) enum ArgumentStyle {
    #[default]
    Unset,
    Named,
    Positional,
    Rest,
}

impl<'a> Parser<'a> {
    pub(super) fn expr(&mut self) {
        self.pratt(0, true);
    }

    pub(super) fn expr_no_record(&mut self) {
        self.pratt(0, false);
    }

    fn pratt(&mut self, min: u8, allow_record: bool) {
        let mark = self.mark();
        if self.depth >= self.limits.depth() {
            self.missing(D::DepthLimitExceeded, "expression depth limit exceeded");
            return;
        }
        self.depth += 1;
        if matches!(self.kind(), K::Bang | K::Minus) {
            let operator = self.bump().kind;
            self.newlines();
            if operator == K::Minus {
                self.check_negative_unsigned();
            }
            self.pratt(90, allow_record);
            self.finish(mark, K::PrefixExpr);
        } else {
            self.primary(allow_record);
        }
        let mut comparison = None;
        let mut chain = 0;
        loop {
            let kind = self.kind();
            let postfix = matches!(kind, K::Dot | K::QuestionDot | K::LBracket);
            let infix = infix(kind).filter(|&(power, _, _)| power >= min);
            if !postfix && infix.is_none() {
                break;
            }
            if chain >= self.limits.depth() {
                self.error(D::DepthLimitExceeded, "expression chain limit exceeded");
                break;
            }
            if postfix {
                self.postfix(mark, kind);
            } else if let Some((power, right, non_associative)) = infix {
                if non_associative {
                    if comparison == Some(power) {
                        self.error(D::ChainedComparison, "chained non-associative operator");
                    }
                    comparison = Some(power);
                }
                self.bump();
                self.newlines();
                if kind == K::Question {
                    self.pratt(0, allow_record);
                    if self.expect_cont(K::Colon) {
                        self.pratt(power, allow_record);
                    }
                    self.finish(mark, K::TernaryExpr);
                } else {
                    self.pratt(power + u8::from(!right), allow_record);
                    self.finish(mark, K::BinaryExpr);
                }
            }
            chain += 1;
        }
        self.depth -= 1;
    }

    fn postfix(&mut self, mark: usize, operator: K) {
        if operator != K::LBracket {
            self.bump();
            self.newlines();
        }
        if operator == K::LBracket || operator == K::QuestionDot && self.kind() == K::LBracket {
            self.delimited(K::LBracket, K::RBracket, Self::expr);
            self.finish(mark, K::PostfixIndex);
        } else {
            self.project_member(member);
            self.finish(mark, K::PostfixField);
        }
    }

    fn project_member(&mut self, identifier: fn(&str) -> bool) {
        if self.kind() != K::NumCandidate {
            self.ident(identifier);
            return;
        }
        let token = self.peek(0);
        let text = self.text(token);
        if let Some((first, second)) = text.split_once('.')
            && tuple_index(first)
            && tuple_index(second)
        {
            self.split_token(
                &[(K::NumCandidate, first.len() as u32), (K::Dot, 1)],
                K::NumCandidate,
            );
        } else if !tuple_index(text) {
            self.error_at(
                D::InvalidIdentifier,
                token.range,
                "expected an underscore-free tuple index without leading zeros",
            );
        }
        self.bump();
    }

    fn primary(&mut self, allow_record: bool) {
        match self.kind() {
            K::Ident if self.at("match") => self.match_value(),
            K::Ident if id(self.word()) => {
                let mark = self.mark();
                self.path_ref();
                if self.kind() == K::LParen {
                    self.arguments();
                    self.finish(mark, K::CallExpr);
                } else {
                    self.finish(mark, K::NameExpr);
                }
            }
            K::Ident if !scalar_word(self.word()) => self.node(K::ErrorNode, |p| {
                p.error(D::InvalidIdentifier, "expected a symbol or scalar literal");
                p.bump();
            }),
            K::Dot => self.dot_enum(),
            K::Dollar => self.node(K::Query, |p| {
                p.bump();
                p.require_adjacency("expected a token path immediately after '$'");
                p.path();
            }),
            K::Amp => self.reference(),
            K::FmtOpen => self.format_expr(),
            K::LParen => self.paren_expr(),
            K::LBracket => self.list_expr(),
            K::LBrace if allow_record => self.record_expr(),
            K::ErrorToken => self.node(K::ErrorNode, |p| {
                p.bump();
            }),
            _ => self.node(K::LiteralExpr, Self::literal),
        }
    }

    fn paren_expr(&mut self) {
        let mark = self.mark();
        let mut kind = K::ParenExpr;
        self.delimited(K::LParen, K::RParen, |p| {
            p.expr();
            if p.eat(K::Comma) {
                kind = K::TupleExpr;
                p.list(K::RParen, false, Self::expr);
            }
        });
        self.finish(mark, kind);
    }

    fn match_value(&mut self) {
        self.node(K::MatchExpr, |p| {
            p.bump();
            p.expr_no_record();
            p.args(K::LBrace, K::RBrace, true, |p| {
                p.node(K::ValueArm, |p| {
                    p.arm_pattern();
                    p.expect_cont(K::Arrow);
                    p.expr();
                });
            });
        });
    }

    pub(super) fn named(&self, separators: &[K]) -> bool {
        self.kind() == K::Ident && value(self.word()) && separators.contains(&self.peek(1).kind)
    }

    pub(super) fn arguments(&mut self) {
        self.args(K::LParen, K::RParen, true, |p| {
            p.arg();
        });
    }

    // Arg: `V :` is the only named form. Other heads start an expression.
    pub(super) fn arg(&mut self) -> Option<LexToken> {
        let mut name = None;
        self.node(K::Arg, |p| {
            if p.named(&[K::Colon]) {
                name = p.key();
                p.expect_cont(K::Colon);
            }
            p.expr();
        });
        name
    }

    fn list_expr(&mut self) {
        self.node(K::ListExpr, |p| {
            p.args(K::LBracket, K::RBracket, true, |p| {
                if p.kind() == K::Ellipsis {
                    p.node(K::ListSpread, |p| {
                        p.bump();
                        p.expr();
                    });
                } else {
                    p.expr();
                }
            });
        });
    }

    fn record_expr(&mut self) {
        self.node(K::RecordExpr, |p| {
            p.args(K::LBrace, K::RBrace, true, |p| {
                if p.kind() == K::Ellipsis {
                    p.node(K::RecordSpread, |p| {
                        p.bump();
                        p.expr();
                    });
                } else {
                    p.node(K::RecordField, |p| {
                        p.key();
                        p.expect_cont(K::Colon);
                        p.expr();
                    });
                }
            });
        });
    }

    pub(super) fn dot_enum(&mut self) {
        self.node(K::DotEnum, |p| {
            p.expect(K::Dot);
            p.ident(member);
            if p.kind() == K::LParen {
                p.arguments();
            }
        });
    }

    pub(super) fn literal(&mut self) {
        match self.kind() {
            K::NumCandidate | K::String | K::Raw | K::Color | K::ErrorToken => {
                self.bump();
            }
            K::Ident if scalar_word(self.word()) => {
                self.bump();
            }
            _ => self.missing(D::MissingExpression, "expected expression"),
        }
    }

    pub(super) fn check_negative_unsigned(&mut self) {
        if self.kind() == K::NumCandidate
            && self.word().ends_with("u64")
            && !self.word().contains('.')
        {
            self.error(
                D::InvalidNumberSuffix,
                "unsigned magnitude cannot be negative",
            );
        }
    }

    pub(super) fn arm_pattern(&mut self) {
        self.pattern(&mut Binders::new());
    }

    fn pattern(&mut self, enclosing: &mut Binders<'a>) {
        self.node(K::Pattern, |p| {
            let mut first = Binders::new();
            p.case(&mut first);
            while p.eat(K::Pipe) {
                let start = p.peek(0).range.start;
                let mut alternative = Binders::new();
                p.case(&mut alternative);
                if first.len() != alternative.len()
                    || first.keys().any(|key| !alternative.contains_key(key))
                {
                    p.error_at(
                        D::UnexpectedToken,
                        TextRange::new(start, p.previous.max(start)),
                        "or-pattern alternatives must bind identical names",
                    );
                }
            }
            for (name, range) in first {
                p.record_binder(enclosing, name, range);
            }
        });
    }

    fn case(&mut self, binders: &mut Binders<'a>) {
        self.node(K::Case, |p| match p.kind() {
            K::LParen => p.node(K::TuplePattern, |p| {
                p.delimited(K::LParen, K::RParen, |p| {
                    p.pattern(binders);
                    if p.expect(K::Comma) {
                        p.list(K::RParen, false, |p| p.pattern(binders));
                    }
                });
            }),
            K::Dot => p.node(K::DotCase, |p| {
                p.bump();
                p.ident(member);
                p.pattern_arguments(binders);
            }),
            K::Minus => {
                p.bump();
                p.check_negative_unsigned();
                p.expect(K::NumCandidate);
            }
            K::Ident if !scalar_word(p.word()) => {
                // Case: a qualified path is a variant, a bare V is a binder.
                if id(p.word()) && p.peek(1).kind == K::ColonColon {
                    p.node(K::VariantName, |p| {
                        p.ident(id);
                        let mut last = None;
                        while p.eat(K::ColonColon) {
                            last = p.ident(id);
                        }
                        if let Some(last) = last.filter(|&token| !type_name(p.text(token))) {
                            p.error_at(
                                D::InvalidIdentifier,
                                last.range,
                                "variant name must end in a PascalCase name",
                            );
                        }
                    });
                    p.pattern_arguments(binders);
                } else {
                    p.binder(binders);
                }
            }
            _ => p.literal(),
        });
    }

    fn pattern_arguments(&mut self, binders: &mut Binders<'a>) {
        if self.kind() != K::LParen {
            return;
        }
        let mut style = ArgumentStyle::default();
        self.args(K::LParen, K::RParen, true, |p| {
            p.node(K::PatArg, |p| {
                // PatArg: a V followed by `:` precedes the nested pattern.
                let named = p.named(&[K::Colon]);
                if p.argument_style(&mut style, named) {
                    return;
                }
                if named {
                    p.key();
                    p.expect_cont(K::Colon);
                }
                p.pattern(binders);
            });
        });
    }

    pub(super) fn argument_style(&mut self, style: &mut ArgumentStyle, named: bool) -> bool {
        use ArgumentStyle::*;
        if matches!(style, Rest) {
            self.error(D::UnexpectedToken, "rest must be the final argument");
        }
        if self.eat(K::Ellipsis) {
            *style = Rest;
            return true;
        }
        if matches!(style, Positional) && named || matches!(style, Named) && !named {
            self.error(
                D::UnexpectedToken,
                "cannot mix named and positional arguments here",
            );
        }
        *style = if named { Named } else { Positional };
        false
    }

    pub(super) fn let_pattern(&mut self, binders: &mut Binders<'a>) {
        self.node(K::LetPattern, |p| {
            if p.kind() == K::LParen {
                p.delimited(K::LParen, K::RParen, |p| {
                    p.let_pattern(binders);
                    if p.expect(K::Comma) {
                        p.list(K::RParen, false, |p| p.let_pattern(binders));
                    }
                });
            } else {
                p.binder(binders);
            }
        });
    }

    pub(super) fn binder(&mut self, binders: &mut Binders<'a>) -> Option<LexToken> {
        let mut binder = None;
        self.node(K::LocalBind, |p| {
            binder = p.ident(local_bind);
            if let Some(token) = binder.filter(|&token| p.text(token) != "_") {
                p.record_binder(binders, p.text(token), token.range);
            }
        });
        binder
    }

    fn record_binder(&mut self, binders: &mut Binders<'a>, name: &'a str, range: TextRange) {
        use std::collections::btree_map::Entry;
        match binders.entry(name) {
            Entry::Occupied(first) => {
                let before = self.diagnostics.len();
                self.error_at(D::DuplicateBinding, range, "duplicate binding");
                if let Some(diagnostic) = self.diagnostics.get_mut(before) {
                    diagnostic.related.push(*first.get());
                }
            }
            Entry::Vacant(entry) => {
                entry.insert(range);
            }
        }
    }

    pub(super) fn writable(&mut self) {
        self.node(K::Writable, |p| {
            p.symbol(bindable);
            loop {
                match p.kind() {
                    K::Dot => p.node(K::PlaceField, |p| {
                        p.eat_cont(K::Dot);
                        p.project_member(value);
                    }),
                    K::LBracket => p.node(K::PlaceIndex, |p| {
                        p.delimited(K::LBracket, K::RBracket, Self::expr);
                    }),
                    _ => break,
                }
            }
        });
    }

    pub(super) fn binding(&mut self) {
        self.node(K::Binding, |p| {
            if p.eat_cont(K::Colon) {
                p.expr();
            } else {
                if p.eat_cont(K::BindForward) {
                    p.expr();
                } else if p.expect_cont(K::Bind) {
                    p.writable();
                }
                if p.at("using") {
                    p.node(K::Policy, |p| {
                        p.bump();
                        loop {
                            p.expect(K::Dot);
                            if let Some(choice) = p.key()
                                && !matches!(p.text(choice), "change" | "blur" | "enter")
                            {
                                p.error_at(
                                    D::UnexpectedToken,
                                    choice.range,
                                    "unknown binding commit policy",
                                );
                            }
                            if !p.eat(K::Pipe) {
                                break;
                            }
                        }
                    });
                }
            }
        });
    }

    fn format_expr(&mut self) {
        self.node(K::FmtString, |p| {
            p.bump();
            while !matches!(p.kind(), K::FmtClose | K::Eof | K::Newline) {
                match p.kind() {
                    K::FmtText | K::FmtEscape | K::ErrorToken => {
                        p.bump();
                    }
                    K::InterpOpen => p.with_mode(NlMode::Soft, |p| p.interpolation(true)),
                    _ => {
                        p.error(D::UnexpectedToken, "expected a format segment");
                        p.bump();
                    }
                }
            }
            p.expect(K::FmtClose);
        });
    }

    pub(super) fn interpolation(&mut self, braced: bool) {
        self.node(K::Interpolation, |p| {
            if braced {
                p.bump();
            }
            p.expr();
            if p.eat(K::FmtColon) {
                p.expect(K::FmtPrecision);
            }
            if braced {
                p.expect(K::InterpClose);
            }
        });
    }
}

fn infix(kind: K) -> Option<(u8, bool, bool)> {
    Some(match kind {
        K::Question => (10, true, false),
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
