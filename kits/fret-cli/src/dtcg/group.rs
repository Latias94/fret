use std::{
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
};

use super::json::{self, Value};

use super::reference::{MAX_REFERENCE_DEPTH, Pointer, Reference, curly_path};
use super::{Error, Object, invalid, join, object, validate_name, validate_path};

pub(super) fn expand(raw: &Value) -> Result<Rc<Object>, Error> {
    object(raw, "", "expected a DTCG group object")?;
    Groups {
        raw,
        resolved: BTreeMap::new(),
        inherited: BTreeMap::new(),
        visiting: BTreeSet::new(),
        copied: 0,
    }
    .resolve("", 0)
}

struct Groups<'a> {
    raw: &'a Value,
    resolved: BTreeMap<String, Rc<Object>>,
    inherited: BTreeMap<String, Object>,
    visiting: BTreeSet<String>,
    copied: usize,
}

impl Groups<'_> {
    fn resolve(&mut self, path: &str, depth: usize) -> Result<Rc<Object>, Error> {
        if let Some(group) = self.resolved.get(path) {
            return Ok(Rc::clone(group));
        }
        if depth >= MAX_REFERENCE_DEPTH {
            return Err(invalid(path, "group extension depth exceeded"));
        }
        if !self.visiting.insert(path.to_owned()) {
            return Err(invalid(path, "circular group extension"));
        }
        let fields =
            declared_object(self.raw, path).ok_or_else(|| invalid(path, "unknown group"))?;
        if let Some(target) = self.extension(fields, path)? {
            let inherited = self.inherit(&target, depth + 1)?;
            // A child can extend one of the groups inherited by its parent.
            self.inherited.insert(path.to_owned(), inherited);
        } else if fields.contains_key("$ref") {
            return Err(invalid(path, "a group $ref must target a declared group"));
        }
        let mut local = Object::new();
        for (name, value) in fields {
            if name.starts_with('$') && name != "$root" {
                if !matches!(name.as_str(), "$extends" | "$ref") {
                    local.insert(name.clone(), value.clone());
                }
                continue;
            }
            let location = join(path, name);
            validate_name(name, &location)?;
            let child = object(value, &location, "expected a token or group object")?;
            let value = if child.contains_key("$value")
                || child.contains_key("$ref") && self.extension(child, &location)?.is_none()
            {
                Value::Object(child.clone())
            } else {
                if name == "$root" {
                    return Err(invalid(&location, "$root must be a token"));
                }
                let resolved = self.resolve(&location, depth + 1)?;
                Value::Object((*resolved).clone())
            };
            local.insert(name.clone(), value);
        }
        if let Some(inherited) = self.inherited.remove(path) {
            local = merge(inherited, local, None)?;
        }
        let group = Rc::new(local);
        self.visiting.remove(path);
        self.resolved.insert(path.to_owned(), Rc::clone(&group));
        Ok(group)
    }

    fn extension(&self, fields: &Object, path: &str) -> Result<Option<String>, Error> {
        if let Some(value) = fields.get("$extends") {
            if fields.contains_key("$ref") {
                return Err(invalid(path, "a group cannot use both $extends and $ref"));
            }
            let reference = value
                .as_str()
                .ok_or_else(|| invalid(path, "$extends requires a group reference"))?;
            let target = if let Some(target) = curly_path(reference) {
                validate_path(target, true)?;
                if declared_object(self.raw, target).is_some() && !self.is_group(target, path)? {
                    return Err(invalid(
                        path,
                        format!("$extends must target a declared group: {target:?}"),
                    ));
                }
                target.to_owned()
            } else {
                let pointer = Pointer::parse(reference, path)?;
                pointer.get(self.raw, path)?;
                let target = pointer
                    .group_path()
                    .ok_or_else(|| invalid(path, "$extends must target a group"))?;
                if !self.is_group(&target, path)? {
                    return Err(invalid(
                        path,
                        format!("$extends must target a declared group: {target:?}"),
                    ));
                }
                target
            };
            return Ok(Some(target));
        }
        let Some(value) = fields.get("$ref") else {
            return Ok(None);
        };
        let pointer = value
            .as_str()
            .ok_or_else(|| invalid(path, "expected a local JSON Pointer in $ref"))?;
        let Some(target) = Pointer::parse(pointer, path)?.group_path() else {
            return Ok(None);
        };
        if self.is_group(&target, path)? {
            Ok(Some(target))
        } else {
            Ok(None)
        }
    }

    fn is_group(&self, target: &str, path: &str) -> Result<bool, Error> {
        let mut target = target.to_owned();
        let mut visited = BTreeSet::new();
        while visited.insert(target.clone()) {
            let Some(fields) = declared_object(self.raw, &target) else {
                return Ok(false);
            };
            if fields.contains_key("$value") {
                return Ok(false);
            }
            let Some(pointer) = fields.get("$ref") else {
                return Ok(true);
            };
            let pointer = pointer
                .as_str()
                .ok_or_else(|| invalid(path, "expected a local JSON Pointer in $ref"))?;
            let Some(next) = Pointer::parse(pointer, path)?.group_path() else {
                return Ok(false);
            };
            target = next;
        }
        Err(invalid(path, "circular $ref reference"))
    }

    fn parent_type(&self, mut path: &str) -> Option<&Value> {
        while !path.is_empty() {
            path = parent(path);
            if let Some(kind) = self
                .resolved
                .get(path)
                .map(Rc::as_ref)
                .or_else(|| declared_object(self.raw, path))
                .and_then(|group| group.get("$type"))
            {
                return Some(kind);
            }
        }
        None
    }

    fn inherit(&mut self, target: &str, depth: usize) -> Result<Object, Error> {
        if let Some((top, tail)) = target.split_once('.')
            && !self.visiting.contains(top)
            && declared_object(self.raw, top).is_some()
            && !self.inherited.contains_key("")
        {
            let resolved = self.resolve(top, depth)?;
            let parent_type = self.parent_type(top).cloned();
            let (group, kind) = nested_group(&resolved, tail, parent_type.as_ref())
                .ok_or_else(|| invalid(target, "$extends must target a group"))?;
            let kind = kind.cloned();
            return copy_group(&mut self.copied, target, group, kind);
        }
        let declared = declared_object(self.raw, target)
            .map(|_| self.resolve(target, depth))
            .transpose()?;
        let mut effective = None;
        for (ancestor, inherited) in &self.inherited {
            let tail = if ancestor.is_empty() && !target.is_empty() {
                Some(target)
            } else {
                target
                    .strip_prefix(ancestor)
                    .and_then(|tail| tail.strip_prefix('.'))
            };
            if let Some((group, kind)) = tail.and_then(|tail| nested_group(inherited, tail, None)) {
                let group = copy_group(&mut self.copied, target, group, kind.cloned())?;
                effective = Some(merge(effective.unwrap_or_default(), group, None)?);
            }
        }
        if let Some(group) = declared {
            let kind = if effective.is_none() {
                self.parent_type(target).cloned()
            } else {
                None
            };
            let local = copy_group(&mut self.copied, target, &group, kind)?;
            effective = Some(merge(effective.unwrap_or_default(), local, None)?);
        }
        effective.ok_or_else(|| invalid(target, "$extends target group was not found"))
    }
}

fn nested_group<'a>(
    mut group: &'a Object,
    path: &str,
    mut kind: Option<&'a Value>,
) -> Option<(&'a Object, Option<&'a Value>)> {
    for name in path.split('.') {
        kind = group.get("$type").or(kind);
        group = group
            .get(name)?
            .as_object()
            .filter(|fields| !is_token(fields))?;
    }
    Some((group, kind))
}

fn copy_group(
    copied: &mut usize,
    path: &str,
    group: &Object,
    kind: Option<Value>,
) -> Result<Object, Error> {
    // Extension fanout can grow exponentially relative to the source document.
    const MAX_COPIED_ENTRIES: usize = 262_144;
    *copied += group.values().map(count_entries).sum::<usize>();
    if *copied > MAX_COPIED_ENTRIES {
        return Err(invalid(path, "expanded group size limit exceeded"));
    }
    let mut group = group.clone();
    if let Some(kind) = kind {
        group.entry("$type".to_owned()).or_insert(kind);
    }
    Ok(group)
}

fn parent(path: &str) -> &str {
    path.rsplit_once('.').map_or("", |(parent, _)| parent)
}

fn declared_object<'a>(raw: &'a Value, path: &str) -> Option<&'a Object> {
    let mut object = raw.as_object()?;
    if !path.is_empty() {
        for name in path.split('.') {
            if object.contains_key("$value") {
                return None;
            }
            object = object.get(name)?.as_object()?;
        }
    }
    Some(object)
}

fn count_entries(value: &Value) -> usize {
    1 + match value {
        Value::Object(fields) => fields.values().map(count_entries).sum::<usize>(),
        Value::Array(values) => values.iter().map(count_entries).sum::<usize>(),
        _ => 0,
    }
}

pub(super) fn merge(
    mut inherited: Object,
    local: Object,
    parent_type: Option<&Value>,
) -> Result<Object, Error> {
    let declared = inherited.get("$type").cloned();
    let original_type = declared.as_ref().or(parent_type);
    if local
        .get("$type")
        .is_some_and(|kind| Some(kind) != original_type)
    {
        preserve_types(&mut inherited, original_type)?;
    }
    for (name, value) in local {
        let combined = if !name.starts_with('$')
            && let Some(base) = inherited
                .get_mut(&name)
                .and_then(Value::as_object_mut)
                .filter(|fields| !is_token(fields))
            && let Some(additions) = value.as_object().filter(|fields| !is_token(fields))
        {
            Value::Object(merge(
                std::mem::take(base),
                additions.clone(),
                original_type,
            )?)
        } else {
            value
        };
        inherited.insert(name, combined);
    }
    Ok(inherited)
}

fn preserve_types(group: &mut Object, inherited: Option<&Value>) -> Result<(), Error> {
    let declared = group.get("$type").cloned();
    let Some(kind) = declared.as_ref().or(inherited) else {
        return Ok(());
    };
    for (name, value) in group
        .iter_mut()
        .filter(|(name, _)| !name.starts_with('$') || *name == "$root")
    {
        let Some(child) = value.as_object_mut() else {
            continue;
        };
        if child.contains_key("$type") {
            continue;
        }
        if is_token(child) {
            let reference = if let Some(value) = child.get("$value") {
                Reference::read(value, name)?
            } else {
                Reference::read(&json::obj([("$ref", child["$ref"].clone())]), name)?
            };
            if matches!(reference, Some(Reference::Token(_)))
                || matches!(reference, Some(Reference::Pointer(pointer)) if pointer.token_path().is_some())
            {
                continue;
            }
            child
                .entry("$type".to_owned())
                .or_insert_with(|| kind.clone());
        } else {
            preserve_types(child, Some(kind))?;
        }
    }
    Ok(())
}

fn is_token(fields: &Object) -> bool {
    fields.contains_key("$value") || fields.contains_key("$ref")
}
