use crate::RustEdition;

pub(super) fn is_keyword(name: &str, edition: RustEdition) -> bool {
    matches!(
        name,
        "as" | "break"
            | "const"
            | "continue"
            | "crate"
            | "else"
            | "enum"
            | "extern"
            | "false"
            | "fn"
            | "for"
            | "if"
            | "impl"
            | "in"
            | "let"
            | "loop"
            | "match"
            | "mod"
            | "move"
            | "mut"
            | "pub"
            | "ref"
            | "return"
            | "self"
            | "Self"
            | "static"
            | "struct"
            | "super"
            | "trait"
            | "true"
            | "type"
            | "unsafe"
            | "use"
            | "where"
            | "while"
            | "abstract"
            | "become"
            | "box"
            | "do"
            | "final"
            | "macro"
            | "override"
            | "priv"
            | "typeof"
            | "unsized"
            | "virtual"
            | "yield"
    ) || edition >= RustEdition::E2018 && matches!(name, "async" | "await" | "dyn" | "try")
        || edition >= RustEdition::E2024 && name == "gen"
}

/// The spellings needed for paths to sealed codecs, including type aliases.
/// The Rust compiler resolves names and checks the actual codec implementation.
pub(super) fn normalize(source: &str, edition: RustEdition) -> Option<String> {
    let mut input = TypeText {
        rest: source,
        edition,
    };
    let ty = input.ty(0)?;
    input.rest.trim().is_empty().then_some(ty)
}

struct TypeText<'a> {
    rest: &'a str,
    edition: RustEdition,
}

impl<'a> TypeText<'a> {
    fn eat(&mut self, token: &str) -> bool {
        self.rest = self.rest.trim_start();
        let Some(rest) = self.rest.strip_prefix(token) else {
            return false;
        };
        self.rest = rest;
        true
    }

    fn word(&mut self) -> Option<&'a str> {
        self.rest = self.rest.trim_start();
        let end = self
            .rest
            .find(|ch: char| ch != '_' && !ch.is_alphanumeric())
            .unwrap_or(self.rest.len());
        (end != 0).then(|| {
            let (word, rest) = self.rest.split_at(end);
            self.rest = rest;
            word
        })
    }

    fn ty(&mut self, depth: usize) -> Option<String> {
        if depth >= 128 {
            return None;
        }
        if self.eat("[") {
            let element = self.ty(depth + 1)?;
            let mut ty = format!("[{element}");
            if self.eat(";") {
                ty.push_str("; ");
                ty.push_str(&self.argument(depth + 1)?);
            }
            return self.eat("]").then(|| format!("{ty}]"));
        }
        if self.eat("(") {
            let mut ty = String::from("(");
            if !self.eat(")") {
                ty.push_str(&self.ty(depth + 1)?);
                while self.eat(",") {
                    ty.push(',');
                    if self.eat(")") {
                        return Some(format!("{ty})"));
                    }
                    ty.push(' ');
                    ty.push_str(&self.ty(depth + 1)?);
                }
                if !self.eat(")") {
                    return None;
                }
            }
            return Some(format!("{ty})"));
        }
        if self.eat("<") {
            let mut ty = self.ty(depth + 1)?;
            if self
                .rest
                .trim_start()
                .strip_prefix("as")
                .is_some_and(|rest| !rest.starts_with(|ch: char| ch == '_' || ch.is_alphanumeric()))
            {
                self.eat("as");
                ty = format!("{ty} as {}", self.path(depth + 1)?);
            }
            return (self.eat(">") && self.eat("::"))
                .then_some(())
                .and_then(|()| Some(format!("<{ty}> :: {}", self.path(depth)?)));
        }
        let absolute = if self.eat("::") { ":: " } else { "" };
        Some(format!("{absolute}{}", self.path(depth)?))
    }

    fn path(&mut self, depth: usize) -> Option<String> {
        let mut path = String::new();
        loop {
            let raw = self.eat("r#");
            let word = self.word()?;
            let segment_ok = word != "_" && !word.starts_with(|ch: char| ch.is_numeric());
            let path_keyword = matches!(word, "self" | "Self" | "super" | "crate");
            let reserved = if raw {
                path_keyword
            } else {
                !path_keyword && is_keyword(word, self.edition)
            };
            if !segment_ok || reserved {
                return None;
            }
            if raw {
                path.push_str("r#");
            }
            path.push_str(word);
            if self.eat("<") {
                path.push('<');
                path.push_str(&self.argument(depth + 1)?);
                while self.eat(",") && !self.rest.trim_start().starts_with('>') {
                    path.push_str(", ");
                    path.push_str(&self.argument(depth + 1)?);
                }
                if !self.eat(">") {
                    return None;
                }
                path.push('>');
            }
            if !self.eat("::") {
                return Some(path);
            }
            path.push_str(" :: ");
        }
    }

    fn argument(&mut self, depth: usize) -> Option<String> {
        if self.eat("'") {
            let name = self.word()?;
            return (!name.starts_with(|ch: char| ch.is_numeric())).then(|| format!("'{name}"));
        }
        if self
            .rest
            .trim_start()
            .starts_with(|ch: char| ch.is_ascii_digit())
        {
            let number = self.word()?;
            let (radix, digits) = [("0x", 16), ("0o", 8), ("0b", 2)]
                .into_iter()
                .find_map(|(prefix, radix)| Some((radix, number.strip_prefix(prefix)?)))
                .unwrap_or((10, number));
            return (digits.chars().any(|ch| ch.is_digit(radix))
                && digits.chars().all(|ch| ch == '_' || ch.is_digit(radix)))
            .then(|| number.to_owned());
        }
        self.ty(depth)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_type_aliases_and_fixed_arrays() {
        for (input, expected) in [
            ("crate::level::Level", "crate :: level :: Level"),
            (
                " ::std::option::Option<::std::sync::Arc<str>>  ",
                ":: std :: option :: Option<:: std :: sync :: Arc<str>>",
            ),
            ("<Source as Codec>::Value", "<Source as Codec> :: Value"),
            ("[ f32 ; 0x3 ]", "[f32; 0x3]"),
            ("r#gen", "r#gen"),
        ] {
            assert_eq!(
                normalize(input, RustEdition::E2024).as_deref(),
                Some(expected)
            );
        }
    }

    #[test]
    fn rejects_surplus_tokens_and_reserved_names() {
        for input in [
            "[",
            "[f32; 0x_]",
            "u8; use crate::Injected",
            "crate::gen",
            "r#self",
            "<Source aspirant>::Value",
        ] {
            assert_eq!(normalize(input, RustEdition::E2024), None, "{input}");
        }
        assert_eq!(
            normalize("crate::gen", RustEdition::E2021).as_deref(),
            Some("crate :: gen")
        );
        assert!(!is_keyword("dyn", RustEdition::E2015));
        assert!(is_keyword("dyn", RustEdition::E2018));
    }
}
