use super::*;

impl Parser<'_> {
    pub(super) fn keyframes(&mut self) {
        self.bump();
        self.ident(value);
        self.attachments(Owner::Keyframes);
        self.block(|p| {
            p.node(K::Frame, |p| {
                if !p.eat_word("from") && !p.eat_word("to") {
                    p.numeric(Num::Unit);
                }
                p.block(|p| {
                    if p.kind() == K::At {
                        p.directive(Owner::Frame, true);
                    } else if p.at("emit") && !p.property_head() {
                        p.operation();
                        p.leaf_end();
                    } else {
                        p.property();
                    }
                });
                p.block_end();
            });
        });
        self.block_end();
    }

    pub(super) fn choreo(&mut self) {
        self.bump();
        self.ident(value);
        self.condition();
        self.block(|p| {
            p.node(K::Edge, |p| {
                p.expect_word("from");
                p.edge_states();
                p.expect_cont(K::ThinArrow);
                p.edge_states();
                let mut handoff = false;
                p.block(|p| match p.word() {
                    "handoff" => {
                        if handoff {
                            p.error(D::UnexpectedToken, "duplicate handoff");
                        }
                        handoff = true;
                        p.node(K::Handoff, |p| {
                            p.bump();
                            p.expect(K::Colon);
                            let start = p.peek(0).range.start;
                            match p.key() {
                                "overlap" => p.condition(),
                                "wait-exit" => {}
                                _ => p.error_at(
                                    D::UnexpectedToken,
                                    TextRange::new(start, p.previous.max(start)),
                                    "expected overlap or wait-exit",
                                ),
                            }
                            p.leaf_end();
                        });
                    }
                    "cue" => p.node(K::MotionCue, |p| {
                        p.bump();
                        p.delimited(K::LParen, K::RParen, |p| p.cue_payload(false));
                        p.expect_word("at");
                        p.expr(1);
                        p.leaf_end();
                    }),
                    _ if p.kind() == K::Amp => p.node(K::MotionTarget, |p| {
                        p.reference();
                        p.block(|p| p.node(K::Track, Self::track));
                        p.block_end();
                    }),
                    _ => {
                        p.error(D::UnexpectedToken, "expected handoff, cue or motion target");
                        p.recover_line();
                    }
                });
                p.block_end();
            })
        });
        self.block_end();
    }

    fn edge_states(&mut self) {
        if !self.eat(K::Star) {
            self.name();
            while self.eat_cont(K::Pipe) {
                self.name();
            }
        }
    }

    fn track(&mut self) {
        if self.eat_word("play") {
            self.motion_reference(|p| {
                p.string();
            });
        } else if self.eat_word("transition") {
            self.key();
        } else {
            self.error(D::UnexpectedToken, "expected play or transition");
            self.recover_line();
            return;
        }
        let mut fields = HashSet::new();
        while matches!(self.word(), "duration" | "curve" | "phase") {
            self.node(K::TrackField, |p| {
                let field = p.bump();
                let name = p.text(field);
                if !fields.insert(name) {
                    p.error_at(D::UnexpectedToken, field.range, "duplicate track field");
                }
                p.expect(K::Colon);
                let start = p.peek(0).range.start;
                p.expr(1);
                let range = TextRange::new(start, p.previous.max(start));
                if name == "phase"
                    && !matches!(
                        &p.source[range.start as usize..range.end as usize],
                        "enter" | "exit"
                    )
                {
                    p.error_at(D::UnexpectedToken, range, "expected enter or exit phase");
                }
            });
        }
        if self.eat_word("at") {
            self.expr(1);
        }
        if !matches!(self.kind(), K::Semicolon | K::Newline | K::RBrace | K::Eof) {
            self.error(D::UnexpectedToken, "expected duration, curve, phase or at");
            self.recover_line();
        } else {
            if !fields.contains("duration") || !fields.contains("curve") {
                self.error(D::UnexpectedToken, "track requires duration and curve");
            }
            self.leaf_end();
        }
    }
}
