pub(super) const SPACE: [char; 4] = [' ', '\t', '\r', '\n'];

pub(super) struct Numbers<'a>(pub &'a str);

impl Numbers<'_> {
    pub fn whitespace(&mut self) {
        self.0 = self.0.trim_start_matches(SPACE);
    }

    pub fn separator(&mut self) -> bool {
        let len = self.0.len();
        self.whitespace();
        if self.eat(b',') {
            self.whitespace();
        }
        self.0.len() != len
    }

    pub fn point(&mut self) -> Option<[f32; 2]> {
        let x = self.number()?;
        self.separator();
        Some([x, self.number()?])
    }

    pub fn number(&mut self) -> Option<f32> {
        let start = self.0;
        self.sign();
        let integer = self.digits();
        let fraction = self.eat(b'.') && self.digits();
        if !integer && !fraction {
            return None;
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.0 = &self.0[1..];
            self.sign();
            if !self.digits() {
                return None;
            }
        }
        start[..start.len() - self.0.len()]
            .parse::<f32>()
            .ok()
            .filter(|value| value.is_finite())
    }

    fn sign(&mut self) {
        if !self.eat(b'-') {
            self.eat(b'+');
        }
    }

    fn digits(&mut self) -> bool {
        let count = self.0.bytes().take_while(u8::is_ascii_digit).count();
        self.0 = &self.0[count..];
        count > 0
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
