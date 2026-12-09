//! Type strings in host-provided control descriptors.

use super::*;

#[derive(Clone, Debug, PartialEq)]
enum DescriptorType {
    Name(SmolStr),
    Apply(TypeConstructor, Box<DescriptorType>),
    Nullable(Box<DescriptorType>),
    Union(Vec<SmolStr>),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum TypeConstructor {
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

impl Linker {
    fn intern_descriptor_type(
        &mut self,
        span: SourceSpan,
        ty: &DescriptorType,
        depth: usize,
    ) -> Parsed<TypeId> {
        use TypeConstructor::*;
        span.ensure(
            depth <= MAX_WIRE_DEPTH,
            "descriptor type depth limit exceeded",
        )?;
        let ty = match ty {
            DescriptorType::Name(name) => return self.read_named_type(span, name),
            DescriptorType::Apply(constructor, arg) => {
                let arg = self.intern_descriptor_type(span, arg, depth + 1)?;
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
            DescriptorType::Nullable(inner) => {
                let inner = self.intern_descriptor_type(span, inner, depth + 1)?;
                return Ok(self.nullable(inner));
            }
            DescriptorType::Union(values) => {
                let mut sorted = values.clone();
                sorted.sort_unstable();
                span.ensure(
                    !sorted.is_empty() && sorted.windows(2).all(|pair| pair[0] != pair[1]),
                    "invalid descriptor literal union",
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

    /// Reads the type notation used by host descriptor strings.
    pub(super) fn read_metadata(&mut self, span: SourceSpan, text: &str) -> Parsed<TypeId> {
        let ty = need(TypeText::parse(text), span, "invalid type metadata")?;
        self.intern_descriptor_type(span, &ty, 0)
    }
}

struct TypeText<'a>(&'a str);

impl<'a> TypeText<'a> {
    fn parse(text: &'a str) -> Option<DescriptorType> {
        let mut reader = Self(text);
        let ty = reader.one(0)?;
        reader.0.trim().is_empty().then_some(ty)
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

    fn arguments(&mut self, depth: usize) -> Option<Vec<DescriptorType>> {
        self.take("<").then_some(())?;
        let mut arguments = vec![self.one(depth + 1)?];
        while self.take(",") && !self.0.trim_start().starts_with('>') {
            arguments.push(self.one(depth + 1)?);
        }
        self.take(">").then_some(arguments)
    }

    fn one(&mut self, depth: usize) -> Option<DescriptorType> {
        (depth <= MAX_WIRE_DEPTH).then_some(())?;
        self.0 = self.0.trim_start();
        let start = self.0;
        let ty = if start.starts_with('"') {
            let mut values = vec![self.quoted()?];
            while self.take("|") {
                values.push(self.quoted()?);
            }
            DescriptorType::Union(values)
        } else {
            let name = self.name()?;
            if self.0.trim_start().starts_with('<') {
                let args = self.arguments(depth)?;
                if let Some(constructor) = TypeConstructor::named(name) {
                    let [arg]: [DescriptorType; 1] = args.try_into().ok()?;
                    DescriptorType::Apply(constructor, Box::new(arg))
                } else {
                    DescriptorType::Name(start[..start.len() - self.0.len()].into())
                }
            } else {
                DescriptorType::Name(name.into())
            }
        };
        Some(if self.take("?") {
            DescriptorType::Nullable(Box::new(ty))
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
