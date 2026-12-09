//! Value type operands in executable records. Nominal references are exact symbol names.

use serde::{Deserialize, Serialize};

use super::*;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) enum WireType {
    Name(SmolStr),
    Apply(TypeConstructor, Box<WireType>),
    Nullable(Box<WireType>),
    Union(Vec<SmolStr>),
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) enum TypeConstructor {
    List,
    Map,
    Consensus,
    Action,
    VirtualCell,
}

impl TypeConstructor {
    fn named(name: &str) -> Option<Self> {
        Some(match name {
            "List" => Self::List,
            "Map" => Self::Map,
            "Consensus" => Self::Consensus,
            "Action" => Self::Action,
            "VirtualCell" => Self::VirtualCell,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct WireNominal {
    pub(crate) name: SmolStr,
    pub(crate) constructor: SmolStr,
    pub(crate) arguments: Vec<WireType>,
}

impl WireType {
    pub(crate) fn check(
        &self,
        max_bytes: usize,
        remaining: &mut usize,
        depth: usize,
    ) -> Option<()> {
        (depth <= MAX_WIRE_DEPTH).then_some(())?;
        *remaining = remaining.checked_sub(1)?;
        match self {
            Self::Name(name) => (!name.is_empty() && name.len() <= max_bytes).then_some(()),
            Self::Apply(_, inner) | Self::Nullable(inner) => {
                inner.check(max_bytes, remaining, depth + 1)
            }
            Self::Union(values) => {
                *remaining = remaining.checked_sub(values.len())?;
                values
                    .iter()
                    .all(|value| value.len() <= max_bytes)
                    .then_some(())
            }
        }
    }

    pub(crate) fn blueprint_label(&self) -> &str {
        match self {
            Self::Name(name) => name,
            Self::Nullable(inner) if matches!(inner.as_ref(), Self::Name(name) if name == "RowKey") => {
                "RowKey?"
            }
            _ => "@linked-type",
        }
    }
}

impl TypeGraph {
    pub(crate) fn wire_type(&self, id: TypeId) -> Option<WireType> {
        use TypeConstructor::*;
        let apply = |constructor, inner| {
            Some(WireType::Apply(
                constructor,
                Box::new(self.wire_type(inner)?),
            ))
        };
        match &self.types[id.0] {
            Type::Nullable(inner) => Some(WireType::Nullable(Box::new(self.wire_type(*inner)?))),
            Type::List(inner) => apply(List, *inner),
            Type::Map(inner) => apply(Map, *inner),
            Type::Consensus(inner) => apply(Consensus, *inner),
            Type::Action(Some(inner)) => apply(Action, *inner),
            Type::Nominal(index) if self.nominal[*index].0 == "VirtualCell" => {
                apply(VirtualCell, *self.nominal_arguments.get(index)?.first()?)
            }
            Type::Nominal(index) => Some(WireType::Name(self.nominal_name(*index).clone())),
            Type::Union(values) => Some(WireType::Union(values.clone())),
            _ => self
                .portable_spelling(id)
                .map(|name| WireType::Name(name.into())),
        }
    }

    pub(crate) fn wire_nominal(&self, id: TypeId) -> Option<WireNominal> {
        let Type::Nominal(index) = self.types[id.0] else {
            return None;
        };
        let name = self.nominal_name(index).clone();
        let constructor = name
            .split_once('<')
            .map_or(name.as_str(), |(head, _)| head)
            .into();
        let arguments = self
            .nominal_arguments
            .get(&index)
            .map_or(Some(Vec::new()), |types| {
                types.iter().map(|&ty| self.wire_type(ty)).collect()
            })?;
        Some(WireNominal {
            name,
            constructor,
            arguments,
        })
    }

    fn nominal_name(&self, index: usize) -> &SmolStr {
        self.nominal_qualified
            .get(&index)
            .unwrap_or(&self.nominal[index].0)
    }
}

impl Linker {
    pub(super) fn read_wire(
        &mut self,
        span: SourceSpan,
        ty: &WireType,
        depth: usize,
    ) -> Parsed<TypeId> {
        use TypeConstructor::*;
        span.ensure(depth <= MAX_WIRE_DEPTH, "IR type depth limit exceeded")?;
        let ty = match ty {
            WireType::Name(name) => return self.read_named_type(span, name),
            WireType::Apply(constructor, arg) => {
                let arg = self.read_wire(span, arg, depth + 1)?;
                match constructor {
                    List => Type::List(arg),
                    Map => Type::Map(arg),
                    Consensus => {
                        span.ensure(
                            self.graph.nonnull(arg) == arg,
                            "Consensus does not accept a nullable argument",
                        )?;
                        self.intern(Type::Scalar("String".into(), ValueKind::Str));
                        Type::Consensus(arg)
                    }
                    Action => Type::Action(Some(arg)),
                    VirtualCell => return Ok(self.virtual_cell(arg)),
                }
            }
            WireType::Nullable(inner) => {
                let inner = self.read_wire(span, inner, depth + 1)?;
                return Ok(self.nullable(inner));
            }
            WireType::Union(values) => {
                let mut sorted = values.clone();
                sorted.sort_unstable();
                span.ensure(
                    !sorted.is_empty() && sorted.windows(2).all(|pair| pair[0] != pair[1]),
                    "invalid IR literal union",
                )?;
                Type::Union(sorted)
            }
        };
        Ok(self.intern(ty))
    }

    fn read_named_type(&mut self, span: SourceSpan, name: &str) -> Parsed<TypeId> {
        let ty = match name {
            "VirtualRegion" => return Ok(self.virtual_region()),
            "Value" | "Any" => Type::Value,
            "RowKey" => Type::RowKey,
            "Size" => Type::Size,
            "TrackSize" => Type::TrackSize,
            "NodeRef" => Type::NodeRef,
            "Action" => Type::Action(None),
            _ => {
                return self
                    .scalar_type(name)
                    .or_else(|| self.nominal(span.file_id, name))
                    .ok_or_else(|| invalid(span, format!("unknown type `{name}`")));
            }
        };
        Ok(self.intern(ty))
    }

    /// Reads the type notation used by host descriptor strings and older executable records.
    pub(super) fn read_metadata(&mut self, span: SourceSpan, text: &str) -> Parsed<TypeId> {
        let ty = need(TypeText::parse(text), span, "invalid type metadata")?;
        self.read_wire(span, &ty, 0)
    }
}

pub(super) struct TypeText<'a>(&'a str);

impl<'a> TypeText<'a> {
    pub(super) fn is_name(text: &'a str) -> bool {
        let mut reader = Self(text);
        reader.name() == Some(text)
    }

    fn parse(text: &'a str) -> Option<WireType> {
        let mut reader = Self(text);
        let ty = reader.one(0)?;
        reader.0.trim().is_empty().then_some(ty)
    }

    pub(super) fn application(text: &'a str) -> Option<(&'a str, Vec<WireType>)> {
        let mut reader = Self(text);
        let name = reader.name()?;
        let args = reader.arguments(0)?;
        reader.0.trim().is_empty().then_some((name, args))
    }

    fn take(&mut self, token: &str) -> bool {
        self.0 = self.0.trim_start();
        let Some(rest) = self.0.strip_prefix(token) else {
            return false;
        };
        self.0 = rest;
        true
    }

    fn name(&mut self) -> Option<&'a str> {
        self.0 = self.0.trim_start();
        let end = self
            .0
            .bytes()
            .take_while(|&b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b':'))
            .count();
        let (name, rest) = self.0.split_at(end);
        name.split("::")
            .all(|part| {
                part.as_bytes()
                    .first()
                    .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
                    && !part.contains(':')
            })
            .then_some(())?;
        self.0 = rest;
        Some(name)
    }

    fn arguments(&mut self, depth: usize) -> Option<Vec<WireType>> {
        self.take("<").then_some(())?;
        let mut arguments = vec![self.one(depth + 1)?];
        while self.take(",") && !self.0.trim_start().starts_with('>') {
            arguments.push(self.one(depth + 1)?);
        }
        self.take(">").then_some(arguments)
    }

    fn one(&mut self, depth: usize) -> Option<WireType> {
        (depth <= MAX_WIRE_DEPTH).then_some(())?;
        self.0 = self.0.trim_start();
        let start = self.0;
        let ty = if start.starts_with('"') {
            let mut values = vec![self.quoted()?];
            while self.take("|") {
                values.push(self.quoted()?);
            }
            WireType::Union(values)
        } else {
            let name = self.name()?;
            if self.0.trim_start().starts_with('<') {
                let args = self.arguments(depth)?;
                if let Some(constructor) = TypeConstructor::named(name) {
                    let [arg]: [WireType; 1] = args.try_into().ok()?;
                    WireType::Apply(constructor, Box::new(arg))
                } else {
                    // Legacy records used the full canonical nominal symbol as a type reference.
                    WireType::Name(start[..start.len() - self.0.len()].into())
                }
            } else {
                WireType::Name(name.into())
            }
        };
        Some(if self.take("?") {
            WireType::Nullable(Box::new(ty))
        } else {
            ty
        })
    }

    fn quoted(&mut self) -> Option<SmolStr> {
        self.take("\"").then_some(())?;
        let mut value = String::new();
        loop {
            let ch = self.0.chars().next()?;
            self.0 = &self.0[ch.len_utf8()..];
            value.push(match ch {
                '"' => return Some(value.into()),
                '\\' => {
                    let escaped = *self.0.as_bytes().first()?;
                    (escaped.is_ascii()).then_some(())?;
                    self.0 = &self.0[1..];
                    match escaped {
                        b'"' => '"',
                        b'\\' => '\\',
                        b't' => '\t',
                        b'r' => '\r',
                        b'n' => '\n',
                        b'u' => {
                            let (scalar, rest) = self.0.strip_prefix('{')?.split_once('}')?;
                            (1..=6).contains(&scalar.len()).then_some(())?;
                            self.0 = rest;
                            char::from_u32(u32::from_str_radix(scalar, 16).ok()?)?
                        }
                        _ => return None,
                    }
                }
                ch if !ch.is_control() => ch,
                _ => return None,
            });
        }
    }
}
