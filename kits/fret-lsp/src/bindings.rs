use std::path::{Path, PathBuf};

use fret_data::asset::AssetProvider;
use fret_syntax::ast::{Action, AstNode, Extern};
use fret_tooling::{
    ByteSpan, Position, Source,
    semantic::{DocumentIndex, Symbol, SymbolKind},
};
use serde_json::Value;

use crate::{
    files::{Files, canonical_path, is_rust_source, is_source, raw_file_path, read_text},
    syntax::bytes,
};

#[derive(Debug)]
pub(crate) struct Binding {
    fret_uri: String,
    fret_offset: usize,
    symbol: String,
    kind: String,
    rust_path: PathBuf,
    pub(crate) rust_line: usize,
}

pub(crate) fn read_index(root: &Path) -> Vec<Binding> {
    read_text(root, &root.join("target/.fret-index.json"))
        .map_or_else(Vec::new, |text| parse_index(&text))
}

fn parse_index(text: &str) -> Vec<Binding> {
    let Ok(index) = serde_json::from_str::<Value>(text) else {
        return Vec::new();
    };
    if index["version"].as_u64() != Some(1) {
        return Vec::new();
    }
    let Some(entries) = index["entries"].as_array() else {
        return Vec::new();
    };
    entries.iter().filter_map(Binding::from_json).collect()
}

impl Binding {
    fn from_json(entry: &Value) -> Option<Self> {
        let string = |field: &str| {
            let value = entry.get(field)?.as_str()?;
            (!value.is_empty()).then(|| value.to_owned())
        };
        let integer = |field: &str| usize::try_from(entry.get(field)?.as_u64()?).ok();
        Some(Self {
            fret_uri: string("fret_uri")?,
            fret_offset: integer("fret_offset")?,
            symbol: string("symbol")?,
            kind: string("kind")?,
            rust_path: PathBuf::from(string("rust_path")?),
            // The index uses byte offsets in Fret and one-based line numbers in Rust.
            rust_line: integer("rust_line")?.checked_sub(1)?,
        })
    }

    pub(crate) fn fret_path(&self, files: &Files) -> Option<PathBuf> {
        let path = if self.fret_uri.starts_with("file:") {
            canonical_path(&raw_file_path(&self.fret_uri.parse().ok()?)?)?
        } else if Path::new(&self.fret_uri).is_absolute() {
            canonical_path(Path::new(&self.fret_uri))?
        } else {
            let uri = files.package_roots().resolve(&self.fret_uri).ok()?;
            files.source_path(&uri)?
        };
        (path.starts_with(&files.root) && is_source(&path)).then_some(path)
    }

    pub(crate) fn rust_path(&self, root: &Path) -> Option<PathBuf> {
        let path = canonical_path(&root.join(&self.rust_path))?;
        (path.starts_with(root) && is_rust_source(&path)).then_some(path)
    }

    pub(crate) fn fret_symbol<'a>(&self, index: &'a DocumentIndex) -> Option<&'a Symbol> {
        if index.parse().revision() != Some("1")
            || !index.source().is_char_boundary(self.fret_offset)
        {
            return None;
        }
        let mut symbols = index.symbols().iter().filter(|symbol| {
            let name = symbol.span.bytes;
            (self.fret_offset == symbol.declaration.bytes.start
                || (name.start..name.end).contains(&self.fret_offset))
                && self.kind_matches(symbol.kind)
        });
        let symbol = symbols.next()?;
        symbols.next().is_none().then_some(symbol)
    }

    fn kind_matches(&self, kind: SymbolKind) -> bool {
        match self.kind.as_str() {
            "extern" => kind == SymbolKind::Extern,
            "path" => matches!(
                kind,
                SymbolKind::Extern | SymbolKind::State | SymbolKind::Computed | SymbolKind::Token
            ),
            "local" => matches!(kind, SymbolKind::State | SymbolKind::Computed),
            "state" => kind == SymbolKind::State,
            "computed" => kind == SymbolKind::Computed,
            "type" => matches!(
                kind,
                SymbolKind::Record | SymbolKind::Enum | SymbolKind::TypeAlias
            ),
            "struct" | "record" => kind == SymbolKind::Record,
            "enum" => kind == SymbolKind::Enum,
            "enum_case" => kind == SymbolKind::EnumCase,
            "type_alias" => kind == SymbolKind::TypeAlias,
            "constant" | "const" => kind == SymbolKind::Constant,
            "function" | "fn" => kind == SymbolKind::Function,
            "action" => kind == SymbolKind::Action,
            "template" => kind == SymbolKind::Template,
            "context" => kind == SymbolKind::Context,
            "theme" => kind == SymbolKind::Theme,
            "keyframes" => kind == SymbolKind::Keyframes,
            "slot" => kind == SymbolKind::Slot,
            "token" => kind == SymbolKind::Token,
            _ => false,
        }
    }

    pub(crate) fn rust_span(
        &self,
        index: &DocumentIndex,
        symbol: &Symbol,
        rust: &Source,
    ) -> Option<ByteSpan> {
        let start = rust.byte_offset(Position {
            line: self.rust_line,
            character: 0,
        })?;
        let line = rust.text()[start..].split(['\r', '\n']).next()?;
        let (name, column) = rust_declaration(line)?;
        let wire_name = wire_name(index, symbol);
        let indexed_name = self.symbol.rsplit("::").next()?;
        // Bindgen derives identifiers from authored names, or from the wire path for externs.
        // An overridden path constant still carries the source wire name in its initializer.
        let wire_value = wire_name.as_ref().and_then(|_| constant_value(line));
        let same_wire_value = wire_value.is_some() && wire_value == wire_name;
        let derived_name = same_binding_name(name, &symbol.name)
            || wire_name
                .as_deref()
                .is_some_and(|wire| same_binding_name(name, wire));
        let fret_matches = indexed_name == symbol.name
            || wire_name.as_deref() == Some(self.symbol.as_str())
            || indexed_name == name && (derived_name || same_wire_value);
        let rust_matches = wire_value
            .as_ref()
            .map_or(derived_name, |_| same_wire_value);
        (fret_matches && rust_matches).then_some(ByteSpan {
            start: start + column,
            end: start + column + name.len(),
        })
    }
}

fn wire_name(index: &DocumentIndex, symbol: &Symbol) -> Option<String> {
    if !matches!(symbol.kind, SymbolKind::Extern | SymbolKind::Action) {
        return None;
    }
    let declaration = index
        .parse()
        .root()
        .children()
        .find(|node| bytes(node.range()) == symbol.declaration.bytes)?;
    let host_name = match symbol.kind {
        SymbolKind::Extern => Extern::cast(declaration)?.host_name(),
        SymbolKind::Action => Action::cast(declaration)?.host_name(),
        _ => return None,
    };
    host_name.map_or_else(
        || Some(symbol.name.clone()),
        |token| fret_syntax::decode_string_literal(token.text()),
    )
}

fn same_binding_name(left: &str, right: &str) -> bool {
    fn spelling(name: &str) -> impl Iterator<Item = u8> + '_ {
        name.bytes()
            .filter(u8::is_ascii_alphanumeric)
            .map(|byte| byte.to_ascii_lowercase())
    }
    spelling(left).eq(spelling(right))
}

fn constant_value(line: &str) -> Option<String> {
    serde_json::from_str(line.split_once('=')?.1.trim().strip_suffix(';')?.trim()).ok()
}

fn rust_declaration(line: &str) -> Option<(&str, usize)> {
    let head = line.trim_start();
    let (word, rest) = identifier(head)?;
    let (head, public) = if word == "pub" {
        let rest = rest.trim_start();
        let rest = if rest.starts_with('(') {
            rest.split_once(')')?.1.trim_start()
        } else {
            rest
        };
        (rest, true)
    } else {
        (head, false)
    };
    let (name, rest) = identifier(head)?;
    if matches!(
        name,
        "const" | "fn" | "struct" | "enum" | "type" | "static" | "mod"
    ) {
        let declaration = rest.trim_start();
        let (name, _) = identifier(declaration)?;
        return Some((name, line.len() - declaration.len()));
    }
    let rest = rest.trim_start();
    (rest.starts_with([',', '(', '{']) || public && rest.starts_with(':'))
        .then_some((name, line.len() - head.len()))
}

fn identifier(text: &str) -> Option<(&str, &str)> {
    if !text
        .as_bytes()
        .first()
        .is_some_and(|byte| byte.is_ascii_alphabetic() || *byte == b'_')
    {
        return None;
    }
    let end = text
        .find(|character: char| !character.is_ascii_alphanumeric() && character != '_')
        .unwrap_or(text.len());
    Some(text.split_at(end))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_one_anchors_validate_both_source_spans() {
        let fret = include_str!("../tests/fixtures/bindings/hud.fret").replace("\r\n", "\n");
        let rust = include_str!("../tests/fixtures/bindings/hud.rs").replace("\r\n", "\n");
        let entries = parse_index(include_str!("../tests/fixtures/bindings/index.json"));
        let index = DocumentIndex::new("hud.fret", &fret);
        let source = Source::new("hud.rs", &rust);
        assert_eq!(entries.len(), 2);
        for (entry, (fret_name, rust_name)) in
            entries.iter().zip([("hp", "PLAYER_HP"), ("cast", "Cast")])
        {
            let symbol = entry.fret_symbol(&index).unwrap();
            let fret_span = symbol.span.bytes;
            let rust_span = entry.rust_span(&index, symbol, &source).unwrap();
            assert_eq!(&fret[fret_span.start..fret_span.end], fret_name);
            assert_eq!(&rust[rust_span.start..rust_span.end], rust_name);
        }
        let symbol = entries[1].fret_symbol(&index).unwrap();
        let stale = Source::new("hud.rs", format!("\n{rust}"));
        assert!(entries[1].rust_span(&index, symbol, &stale).is_none());

        let renamed = fret.replace("extern hp:", "extern mp:");
        let index = DocumentIndex::new("hud.fret", &renamed);
        let symbol = entries[0].fret_symbol(&index).unwrap();
        assert!(entries[0].rust_span(&index, symbol, &source).is_none());
    }

    #[test]
    fn invalid_index_versions_and_records_are_ignored() {
        assert!(parse_index("{").is_empty());
        assert!(parse_index(r#"{"version":2,"entries":[]}"#).is_empty());
        let mut index: Value =
            serde_json::from_str(include_str!("../tests/fixtures/bindings/index.json")).unwrap();
        index["entries"][0]["rust_line"] = Value::from(0);
        assert_eq!(parse_index(&index.to_string()).len(), 1);
        index["entries"][1]["fret_offset"] = Value::from(-1);
        assert!(parse_index(&index.to_string()).is_empty());
    }
}
