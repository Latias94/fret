use swash::zeno::{Angle, ArcSize, ArcSweep, Command, PathBuilder, Point};

pub(super) fn parse(data: &str, path: &mut Vec<Command>) -> Option<()> {
    path.clear();
    let parsed = Input(data).parse_path(path);
    if parsed.is_none() {
        path.clear();
    }
    parsed
}

enum Control {
    Cubic(Point),
    Quadratic(Point),
}

struct Input<'a>(&'a str);

impl Input<'_> {
    fn parse_path(&mut self, path: &mut Vec<Command>) -> Option<()> {
        self.whitespace();
        if !matches!(self.peek(), None | Some(b'M' | b'm')) {
            return None;
        }
        let mut current = Point::ZERO;
        let mut start = Point::ZERO;
        let mut repeat = None;
        let mut control = None;
        while let Some(byte) = self.peek() {
            let command = if byte.is_ascii_alphabetic() {
                self.0 = &self.0[1..];
                self.whitespace();
                byte
            } else {
                self.separator();
                repeat?
            };
            let absolute = command.to_ascii_uppercase();
            let origin = if command == absolute {
                Point::ZERO
            } else {
                current
            };
            if matches!(path.last(), Some(Command::Close)) && !matches!(absolute, b'M' | b'Z') {
                path.move_to(current);
            }
            repeat = Some(command);
            let previous = control.take();
            current = match absolute {
                b'M' => {
                    start = self.point(origin)?;
                    path.move_to(start);
                    repeat = Some(if command == b'M' { b'L' } else { b'l' });
                    start
                }
                b'L' => {
                    let to = self.point(origin)?;
                    path.line_to(to);
                    to
                }
                b'H' | b'V' => {
                    let coordinate = self.number()?;
                    let to = if absolute == b'H' {
                        Point::new(origin.x + coordinate, current.y)
                    } else {
                        Point::new(current.x, origin.y + coordinate)
                    };
                    path.line_to(to);
                    to
                }
                b'C' | b'S' => {
                    let c1 = if absolute == b'C' {
                        let point = self.point(origin)?;
                        self.separator();
                        point
                    } else if let Some(Control::Cubic(point)) = previous {
                        current + (current - point)
                    } else {
                        current
                    };
                    let c2 = self.point(origin)?;
                    let to = self.next_point(origin)?;
                    path.curve_to(c1, c2, to);
                    control = Some(Control::Cubic(c2));
                    to
                }
                b'Q' | b'T' => {
                    let c = if absolute == b'Q' {
                        let point = self.point(origin)?;
                        self.separator();
                        point
                    } else if let Some(Control::Quadratic(point)) = previous {
                        current + (current - point)
                    } else {
                        current
                    };
                    let to = self.point(origin)?;
                    path.quad_to(c, to);
                    control = Some(Control::Quadratic(c));
                    to
                }
                b'A' => self.arc(path, current, origin)?,
                b'Z' => {
                    if !matches!(path.last(), Some(Command::Close)) {
                        path.close();
                    }
                    repeat = None;
                    start
                }
                _ => return None,
            };
            self.whitespace();
        }
        Some(())
    }

    fn arc(&mut self, path: &mut Vec<Command>, from: Point, origin: Point) -> Option<Point> {
        let rx = self.radius()?;
        self.separator();
        let ry = self.radius()?;
        self.separator();
        let rotation = self.number()?;
        if !self.separator() {
            return None;
        }
        let size = match self.flag()? {
            false => ArcSize::Small,
            true => ArcSize::Large,
        };
        self.separator();
        let sweep = match self.flag()? {
            false => ArcSweep::Negative,
            true => ArcSweep::Positive,
        };
        let to = self.next_point(origin)?;
        if from == to {
            return Some(to);
        }
        if rx == 0.0 || ry == 0.0 {
            path.line_to(to);
        } else {
            let first = path.len();
            path.arc_to(
                rx,
                ry,
                Angle::from_degrees(rotation % 360.0),
                size,
                sweep,
                to,
            );
            // Use the authored endpoint as the start point of the next segment.
            let [.., Command::CurveTo(_, _, endpoint)] = &mut path[first..] else {
                return None;
            };
            *endpoint = to;
        }
        Some(to)
    }

    fn point(&mut self, origin: Point) -> Option<Point> {
        let x = self.number()?;
        self.separator();
        let y = self.number()?;
        Some(origin + Point::new(x, y))
    }

    fn next_point(&mut self, origin: Point) -> Option<Point> {
        self.separator();
        self.point(origin)
    }

    fn radius(&mut self) -> Option<f32> {
        // The SVG 1.1 radius production permits unsigned numbers only.
        match self.peek()? {
            b'+' | b'-' => None,
            _ => self.number(),
        }
    }

    fn flag(&mut self) -> Option<bool> {
        let flag = match self.peek()? {
            b'0' => false,
            b'1' => true,
            _ => return None,
        };
        self.0 = &self.0[1..];
        Some(flag)
    }

    fn number(&mut self) -> Option<f32> {
        let input = self.0;
        self.sign();
        let integer = self.digits();
        let fractional = self.eat(b'.') && self.digits();
        if !integer && !fractional {
            return None;
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.0 = &self.0[1..];
            self.sign();
            if !self.digits() {
                return None;
            }
        }
        input[..input.len() - self.0.len()]
            .parse::<f32>()
            .ok()
            .filter(|number| number.is_finite())
    }

    fn digits(&mut self) -> bool {
        let count = self.0.bytes().take_while(u8::is_ascii_digit).count();
        self.0 = &self.0[count..];
        count > 0
    }

    fn sign(&mut self) {
        if !self.eat(b'-') {
            self.eat(b'+');
        }
    }

    fn separator(&mut self) -> bool {
        let whitespace = self.whitespace();
        if self.eat(b',') {
            self.whitespace();
            true
        } else {
            whitespace
        }
    }

    fn whitespace(&mut self) -> bool {
        let rest = self.0.trim_start_matches([' ', '\t', '\n', '\r']);
        let consumed = rest.len() < self.0.len();
        self.0 = rest;
        consumed
    }

    fn peek(&self) -> Option<u8> {
        self.0.as_bytes().first().copied()
    }

    fn eat(&mut self, byte: u8) -> bool {
        if self.peek() == Some(byte) {
            self.0 = &self.0[1..];
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use swash::zeno::{Command::*, Point};

    fn parse_path(data: &str) -> Vec<Command> {
        let mut path = Vec::new();
        parse(data, &mut path).unwrap_or_else(|| panic!("rejected {data:?}"));
        path
    }

    #[test]
    fn scientific_notation_and_compact_relative_coordinates() {
        assert_eq!(
            parse_path("\t m1e-4,-.5 +2.1e1.5 h-4E+0v2. z l-1 1\r\n"),
            [
                MoveTo((0.0001, -0.5).into()),
                LineTo((21.0001, 0.0).into()),
                LineTo((17.0001, 0.0).into()),
                LineTo((17.0001, 2.0).into()),
                Close,
                MoveTo((0.0001, -0.5).into()),
                LineTo((-0.9999, 0.5).into()),
            ]
        );
    }

    #[test]
    fn smooth_controls_reflect_only_the_previous_curve_of_the_same_kind() {
        assert_eq!(
            parse_path(
                "M0 0 C1 0 2 2 3 2 s2 2 3 0 2-2 3 0 L12 2 S14 4 15 2 t3 0 q2 2 3 0 T24 2 H25 t2 0"
            ),
            [
                MoveTo(Point::ZERO),
                CurveTo((1., 0.).into(), (2., 2.).into(), (3., 2.).into()),
                CurveTo((4., 2.).into(), (5., 4.).into(), (6., 2.).into()),
                CurveTo((7., 0.).into(), (8., 0.).into(), (9., 2.).into()),
                LineTo((12., 2.).into()),
                CurveTo((12., 2.).into(), (14., 4.).into(), (15., 2.).into()),
                QuadTo((15., 2.).into(), (18., 2.).into()),
                QuadTo((20., 4.).into(), (21., 2.).into()),
                QuadTo((22., 0.).into(), (24., 2.).into()),
                LineTo((25., 2.).into()),
                QuadTo((25., 2.).into(), (27., 2.).into()),
            ]
        );
    }

    #[test]
    fn absolute_and_relative_smooth_controls_restart_at_the_current_point() {
        let current = Point::new(7.0, 9.0);
        let endpoint = Point::new(13.0, 17.0);
        let cubic = CurveTo(current, Point::new(11.0, 14.0), endpoint);
        let quadratic = QuadTo(current, endpoint);
        for (start, end, reset) in [
            ("M1 2", "5 6", "M7 9"),
            ("M1 2", "5 6", "L7 9"),
            ("M1 2", "5 9", "H7"),
            ("M1 2", "7 6", "V9"),
            ("M7 9", "5 6", "Z"),
        ] {
            for (curve, smooth, expected) in [
                ("C2 3 3 4", "S11 14 13 17", cubic),
                ("C2 3 3 4", "s4 5 6 8", cubic),
                ("Q3 4", "T13 17", quadratic),
                ("Q3 4", "t6 8", quadratic),
            ] {
                let data = format!("{start} {curve} {end} {reset} {smooth}");
                let path = parse_path(&data);
                assert_eq!(path.last(), Some(&expected), "{data}");
                if reset == "Z" {
                    assert!(
                        path.ends_with(&[Close, MoveTo(current), expected]),
                        "{data}"
                    );
                }
            }
        }
    }

    #[test]
    fn arcs_accept_compact_flags_and_handle_degenerate_radii() {
        assert_eq!(
            parse_path("M2 3 A0 5 0 0 1 9 3 a5 0 0 1 0 3 4 A2 3 0 0 1 12 7 t3 0"),
            [
                MoveTo((2., 3.).into()),
                LineTo((9., 3.).into()),
                LineTo((12., 7.).into()),
                QuadTo((12., 7.).into(), (15., 7.).into()),
            ]
        );

        let path = parse_path("M2 3 A8 7 45 0112-7 l2 1");
        let (last, arc) = path[1..].split_last().unwrap();
        assert!(!arc.is_empty());
        assert!(arc.iter().all(|command| matches!(command, CurveTo(..))));
        assert!(matches!(arc.last(), Some(CurveTo(_, _, to)) if *to == Point::new(12., -7.)));
        assert_eq!(*last, LineTo((14., -6.).into()));
    }

    #[test]
    fn rejects_the_whole_path_after_an_invalid_or_truncated_command() {
        assert!(parse_path(" \t\n\r").is_empty());
        let mut path = Vec::new();
        for data in [
            "L0 0",
            "M",
            "M,0 0",
            "M0,,0",
            "M0 0, L1 1",
            "M0 0 L1 1,",
            "M0 0 L",
            "M0 0 L1 1 2",
            "M0 0 L1 1 H",
            "M0 0 L1 1 V",
            "M0 0 C1 1 2 2 3",
            "M0 0 C1 1 2 2 3 3 S4 5 6",
            "M0 0 Q1 1 2",
            "M0 0 Q1 1 2 2 T3",
            "M0 0 Z 1 1",
            "M0 0 L1e- 2",
            "M0 0 L1e999 2",
            "M0 0 L. 2",
            "M0 0 L1 1\0",
            "M0 0\x0cL1 1",
            "M0 0 A2 3 0 2 1 8 9",
            "M0 0 A2 3 0 0.0 1 8 9",
            "M0 0 A-2 3 0 0 1 8 9",
            "M0 0 A2 3 0 0 1 8",
            "M0 0 R1 1",
        ] {
            assert!(parse(data, &mut path).is_none(), "accepted {data:?}");
            assert!(path.is_empty(), "kept a partial path for {data:?}");
        }
    }
}
