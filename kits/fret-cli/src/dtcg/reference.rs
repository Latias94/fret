use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
    rc::Rc,
};

use super::json::{self, Value};

use super::value::{self, Kind, ReferenceKinds};
use super::{Document, Error, invalid, join, validate_name, validate_path};

#[derive(Debug)]
pub(super) enum Reference {
    Token(String),
    Pointer(Pointer),
}

impl Reference {
    pub(super) fn read(value: &Value, path: &str) -> Result<Option<Self>, Error> {
        if let Some(target) = value.as_str().and_then(curly_path) {
            validate_path(target, false)?;
            return Ok(Some(Self::Token(target.to_owned())));
        }
        let Some(fields) = value
            .as_object()
            .filter(|fields| fields.contains_key("$ref"))
        else {
            return Ok(None);
        };
        let pointer = fields["$ref"]
            .as_str()
            .filter(|_| fields.len() == 1)
            .ok_or_else(|| invalid(path, "expected a single local JSON Pointer in $ref"))?;
        Pointer::parse(pointer, path).map(Self::Pointer).map(Some)
    }
}

pub(super) fn curly_path(text: &str) -> Option<&str> {
    text.strip_prefix('{')?
        .strip_suffix('}')
        .filter(|path| !path.contains(['{', '}']))
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Pointer(Vec<String>);

impl Pointer {
    pub(super) fn parse(text: &str, path: &str) -> Result<Self, Error> {
        let fragment = text
            .strip_prefix('#')
            .ok_or_else(|| invalid(path, "expected a local JSON Pointer"))?;
        let decoded = decode_fragment(fragment)
            .ok_or_else(|| invalid(path, "invalid JSON Pointer fragment encoding"))?;
        if decoded.is_empty() {
            return Ok(Self(Vec::new()));
        }
        let pointer = decoded
            .strip_prefix('/')
            .ok_or_else(|| invalid(path, "invalid JSON Pointer"))?;
        let segments = pointer
            .split('/')
            .map(|part| {
                let mut rest = part;
                while let Some((_, tail)) = rest.split_once('~') {
                    rest = tail
                        .strip_prefix(['0', '1'])
                        .ok_or_else(|| invalid(path, "invalid JSON Pointer escape"))?;
                }
                Ok(part.replace("~1", "/").replace("~0", "~"))
            })
            .collect::<Result<_, Error>>()?;
        Ok(Self(segments))
    }

    pub(super) fn get<'a>(&self, root: &'a Value, path: &str) -> Result<&'a Value, Error> {
        let mut node = root;
        for part in &self.0 {
            node = match node {
                Value::Object(fields) => fields.get(part),
                Value::Array(values) => {
                    let index = array_index(part).ok_or_else(|| {
                        invalid(path, format!("invalid JSON Pointer array index {part:?}"))
                    })?;
                    values.get(index)
                }
                _ => None,
            }
            .ok_or_else(|| invalid(path, format!("JSON Pointer target is missing {part:?}")))?;
        }
        Ok(node)
    }

    pub(super) fn group_path(&self) -> Option<String> {
        if self
            .0
            .iter()
            .any(|part| part.starts_with('$') || validate_name(part, "").is_err())
        {
            return None;
        }
        Some(self.0.join("."))
    }

    pub(super) fn token_path(&self) -> Option<String> {
        let parts = match self.0.split_last() {
            Some((last, rest)) if last == "$value" => rest,
            _ => &self.0,
        };
        let (name, groups) = parts.split_last()?;
        if validate_name(name, "").is_err()
            || groups
                .iter()
                .any(|part| part.starts_with('$') || validate_name(part, "").is_err())
        {
            return None;
        }
        Some(parts.join("."))
    }

    pub(super) fn retarget(&self, path: &str) -> Self {
        let mut parts: Vec<_> = path.split('.').map(str::to_owned).collect();
        if self.0.last().is_some_and(|part| part == "$value") {
            parts.push("$value".to_owned());
        }
        Self(parts)
    }

    pub(super) fn in_namespace(&self, namespace: &str) -> Self {
        Self(
            namespace
                .split("::")
                .map(str::to_owned)
                .chain(self.0.iter().cloned())
                .collect(),
        )
    }

    fn points_into_value(&self) -> bool {
        self.0
            .iter()
            .find(|part| part.starts_with('$') && part.as_str() != "$root")
            .is_some_and(|part| part == "$value")
    }

    pub(super) fn as_value(&self) -> Value {
        let mut pointer = String::from("#");
        for part in &self.0 {
            pointer.push('/');
            for byte in part.bytes() {
                match byte {
                    b'~' => pointer.push_str("~0"),
                    b'/' => pointer.push_str("~1"),
                    b'-' | b'_' | b'.' | b'$' => pointer.push(char::from(byte)),
                    byte if byte.is_ascii_alphanumeric() => pointer.push(char::from(byte)),
                    byte => {
                        let _ = write!(pointer, "%{byte:02X}");
                    }
                }
            }
        }
        json::obj([("$ref", Value::from(pointer))])
    }
}

fn decode_fragment(text: &str) -> Option<String> {
    let mut bytes = text.bytes();
    let mut decoded = Vec::with_capacity(text.len());
    while let Some(byte) = bytes.next() {
        decoded.push(if byte == b'%' {
            let high = char::from(bytes.next()?).to_digit(16)? as u8;
            let low = char::from(bytes.next()?).to_digit(16)? as u8;
            high * 16 + low
        } else {
            byte
        });
    }
    String::from_utf8(decoded).ok()
}

fn array_index(part: &str) -> Option<usize> {
    if part == "0"
        || part.starts_with(|ch| matches!(ch, '1'..='9'))
            && part.bytes().all(|byte| byte.is_ascii_digit())
    {
        part.parse().ok()
    } else {
        None
    }
}

pub(super) const MAX_REFERENCE_DEPTH: usize = 128;

pub(super) struct ResolvedToken<'a> {
    pub kind: Kind,
    pub value: Rc<Value>,
    pub alias: Option<&'a str>,
}

pub(super) fn compile<'a>(
    document: &'a Document,
    raw: &Value,
) -> Result<BTreeMap<&'a str, ResolvedToken<'a>>, Error> {
    let mut resolver = Resolver {
        document,
        raw,
        resolved: BTreeMap::new(),
        tokens: BTreeSet::new(),
        pointers: BTreeSet::new(),
    };
    for path in document.tokens.keys() {
        resolver.compile_token(path, 0)?;
    }
    Ok(resolver.resolved)
}

struct Resolver<'a, 'raw> {
    document: &'a Document,
    raw: &'raw Value,
    resolved: BTreeMap<&'a str, ResolvedToken<'a>>,
    tokens: BTreeSet<&'a str>,
    pointers: BTreeSet<Pointer>,
}

enum Target<'a, 'raw> {
    Token(&'a str),
    Property(&'raw Value),
}

impl<'a, 'raw> Resolver<'a, 'raw> {
    fn target(&self, reference: &Reference, path: &str) -> Result<Target<'a, 'raw>, Error> {
        let token = |name: &str| {
            self.document
                .tokens
                .get_key_value(name)
                .map(|(name, _)| Target::Token(name.as_str()))
        };
        match reference {
            Reference::Token(name) => {
                token(name).ok_or_else(|| invalid(path, format!("unknown token {name:?}")))
            }
            Reference::Pointer(pointer) => {
                // The pointer is checked on the unexpanded document before looking up a token.
                let value = pointer.get(self.raw, path)?;
                Ok(pointer
                    .token_path()
                    .and_then(|name| token(&name))
                    .unwrap_or(Target::Property(value)))
            }
        }
    }

    fn compile_token(&mut self, path: &'a str, depth: usize) -> Result<(), Error> {
        if self.resolved.contains_key(path) {
            return Ok(());
        }
        if !self.tokens.insert(path) {
            return Err(invalid(path, "circular token reference"));
        }
        let token = &self.document.tokens[path];
        let alias = match Reference::read(&token.value, path)?
            .as_ref()
            .map(|reference| self.target(reference, path))
            .transpose()?
        {
            Some(Target::Token(target)) => Some(target),
            _ => None,
        };
        let explicit = Kind::declared(&token.properties, path)?;
        let (kind, value) = if let Some(alias) = alias {
            self.compile_token(alias, next_depth(depth, path)?)?;
            let target = &self.resolved[alias];
            value::check_kind(explicit, target.kind, path)?;
            (target.kind, Rc::clone(&target.value))
        } else {
            let mut types = ReferenceKinds::new();
            let value = self.materialize(&token.value, path, &mut types, depth)?;
            let kind = explicit
                .or(types.get(path).copied())
                .or(self.document.inherited_kind(path)?)
                .ok_or_else(|| {
                    invalid(path, "a literal or component reference requires a $type")
                })?;
            value::validate(kind, &value, path, &types)?;
            (kind, Rc::new(value))
        };
        self.tokens.remove(path);
        self.resolved
            .insert(path, ResolvedToken { kind, value, alias });
        Ok(())
    }

    fn materialize(
        &mut self,
        raw: &Value,
        path: &str,
        types: &mut ReferenceKinds,
        depth: usize,
    ) -> Result<Value, Error> {
        if let Some(reference) = Reference::read(raw, path)? {
            let depth = next_depth(depth, path)?;
            match self.target(&reference, path)? {
                Target::Token(name) => {
                    self.compile_token(name, depth)?;
                    let resolved = &self.resolved[name];
                    types.insert(path.to_owned(), resolved.kind);
                    return Ok((*resolved.value).clone());
                }
                Target::Property(value) => {
                    let Reference::Pointer(pointer) = reference else {
                        unreachable!("curly references only resolve to tokens")
                    };
                    if !pointer.points_into_value() {
                        return Ok(value.clone());
                    }
                    if !self.pointers.insert(pointer.clone()) {
                        return Err(invalid(path, "circular JSON Pointer reference"));
                    }
                    let result = self.materialize(value, path, types, depth);
                    self.pointers.remove(&pointer);
                    return result;
                }
            }
        }
        match raw {
            Value::Object(fields) => {
                let depth = next_depth(depth, path)?;
                fields
                    .iter()
                    .map(|(key, value)| {
                        self.materialize(value, &join(path, key), types, depth)
                            .map(|value| (key.clone(), value))
                    })
                    .collect::<Result<_, _>>()
                    .map(Value::Object)
            }
            Value::Array(values) => {
                let depth = next_depth(depth, path)?;
                values
                    .iter()
                    .enumerate()
                    .map(|(index, value)| {
                        self.materialize(value, &format!("{path}[{index}]"), types, depth)
                    })
                    .collect::<Result<_, _>>()
                    .map(Value::Array)
            }
            _ => Ok(raw.clone()),
        }
    }
}

fn next_depth(depth: usize, path: &str) -> Result<usize, Error> {
    if depth >= MAX_REFERENCE_DEPTH {
        return Err(invalid(
            path,
            format!("reference depth exceeds {MAX_REFERENCE_DEPTH}"),
        ));
    }
    Ok(depth + 1)
}
