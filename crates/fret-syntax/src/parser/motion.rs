use super::*;

const TRACK_FIELDS: &[&str] = &["duration", "curve", "phase", "reduced_motion", "at"];

impl Parser<'_> {
    pub(super) fn keyframes(&mut self, public: bool) {
        self.bump();
        self.decl_value_name(public);
        self.decl_suffixes();
        self.block(|p| {
            p.node(K::Frame, |p| {
                p.frame_position();
                p.block(|p| {
                    if p.at("emit") {
                        p.property_or(K::EmitOp, |p| {
                            p.emit_tail();
                            p.leaf_end();
                        });
                    } else {
                        p.property();
                    }
                });
                p.block_end();
            });
        });
        self.block_end();
    }

    fn frame_position(&mut self) {
        if self.eat_word("from") || self.eat_word("to") {
            return;
        }
        if self.kind() != K::NumCandidate {
            self.expect(K::NumCandidate);
            return;
        }
        let position = self.bump();
        if !frame_percentage(self.text(position)) {
            self.error_at(
                D::UnexpectedToken,
                position.range,
                "frame position requires a percentage from 0% through 100%",
            );
        }
    }

    pub(super) fn choreo(&mut self) {
        self.bump();
        self.symbol(bindable);
        self.delimited(K::LParen, K::RParen, Self::expr);
        self.block(|p| {
            p.node(K::Edge, |p| {
                p.expect_word("from");
                p.edge_states();
                p.expect(K::ThinArrow);
                p.edge_states();
                p.block(Self::motion_item);
                p.block_end();
            });
        });
        self.block_end();
    }

    fn edge_states(&mut self) {
        self.node(K::EdgeStates, |p| {
            if !p.eat(K::Star) {
                loop {
                    p.node(K::EdgeState, |p| {
                        if p.eat(K::Dot) {
                            p.ident(member);
                        } else if !p.eat_word("true") && !p.eat_word("false") {
                            p.name();
                        }
                    });
                    if !p.eat(K::Pipe) {
                        break;
                    }
                }
            }
        });
    }

    fn motion_item(&mut self) {
        match self.word() {
            "handoff" => self.node(K::Handoff, |p| {
                p.bump();
                p.expect_cont(K::Colon);
                p.dot_enum();
                p.leaf_end();
            }),
            "cue" => self.node(K::MotionCue, |p| {
                p.bump();
                p.args(K::LParen, K::RParen, false, |p| {
                    p.arg();
                });
                if p.eat_word("at") {
                    p.expr();
                }
                p.leaf_end();
            }),
            _ if self.kind() == K::Amp => self.node(K::MotionTarget, |p| {
                p.reference();
                p.block(|p| p.node(K::Track, Self::track));
                p.block_end();
            }),
            _ => {
                self.error(D::UnexpectedToken, "expected handoff, cue or motion target");
                self.recover_line();
            }
        }
    }

    fn track(&mut self) {
        if self.eat_word("play") {
            self.name();
        } else if self.eat_word("transition") {
            self.expect(K::Dot);
            self.key();
        } else {
            self.error(D::UnexpectedToken, "expected play or transition");
            self.recover_line();
            return;
        }
        let mut fields = [false; 4];
        loop {
            self.lines_before_word(TRACK_FIELDS);
            let Some(index) = TRACK_FIELDS.iter().position(|&field| self.at(field)) else {
                break;
            };
            if index == fields.len() {
                self.node(K::TrackOffset, |p| {
                    p.bump();
                    p.expr();
                });
                break;
            }
            self.node(K::TrackField, |p| {
                if fields[index] {
                    p.error(D::DuplicateModifier, "duplicate track field");
                }
                fields[index] = true;
                p.bump();
                p.expect_cont(K::Colon);
                p.expr();
            });
        }
        if !fields[0] {
            self.error(D::UnexpectedToken, "track requires a duration");
        }
        self.leaf_end();
    }
}

fn frame_percentage(text: &str) -> bool {
    let Some(number) = text.strip_suffix('%') else {
        return false;
    };
    let (whole, fraction) = number.split_once('.').unwrap_or((number, ""));
    lexer::uint_value(whole).is_some_and(|whole| {
        whole < 100 || whole == 100 && fraction.bytes().all(|byte| matches!(byte, b'0' | b'_'))
    })
}
