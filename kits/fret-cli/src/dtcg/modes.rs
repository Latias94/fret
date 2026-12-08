use std::collections::BTreeMap;

use super::{Error, Object, group, group_at, invalid, join, json::Value, object, validate_name};

const FRET: &str = "fret";
const FIGMA: &str = "com.figma";
const STUDIO: &str = "studio.tokens";

pub(super) struct Documents {
    pub(super) base: Value,
    pub(super) modes: BTreeMap<String, Value>,
}

pub(super) fn read(raw: Value) -> Result<Documents, Error> {
    let Value::Object(mut base) = raw else {
        return Err(invalid("", "expected a DTCG group object"));
    };
    if let Some(themes) = base.get("$themes").and_then(Value::as_array)
        && themes
            .iter()
            .any(|theme| theme.get("selectedTokenSets").is_some())
    {
        return studio_sets(&base, themes);
    }

    let mut overlays = BTreeMap::new();
    for (name, overlay) in take_modes(&mut base, "")? {
        overlays.insert(
            name.clone(),
            object(&overlay, &name, "expected a mode document")?.clone(),
        );
    }
    collect_token_modes(&mut base, "", &mut overlays)?;
    let modes = overlays
        .into_iter()
        .map(|(name, overlay)| {
            group::merge(base.clone(), overlay, None).map(|mode| (name, Value::Object(mode)))
        })
        .collect::<Result<_, _>>()?;
    Ok(Documents {
        base: Value::Object(base),
        modes,
    })
}

fn take_modes(group: &mut Object, path: &str) -> Result<Object, Error> {
    let mut modes = Object::new();
    let mut add = |value: Value| {
        let Value::Object(entries) = value else {
            return Err(invalid(path, "modes must map names to values"));
        };
        for (name, value) in entries {
            if name.trim().is_empty() {
                return Err(invalid(path, "expected a nonempty mode name"));
            }
            if modes.insert(name.clone(), value).is_some() {
                return Err(invalid(path, format!("duplicate mode {name:?}")));
            }
        }
        Ok(())
    };
    // On a token, a bare modes field is unambiguous. At the root it can be a token group.
    if !path.is_empty()
        && let Some(value) = group.remove("modes")
    {
        add(value)?;
    }
    if let Some(extensions) = group.get_mut("$extensions").and_then(Value::as_object_mut) {
        if let Some(value) = extensions.remove("modes") {
            add(value)?;
        }
        for vendor in [FIGMA, STUDIO, FRET] {
            if let Some(fields) = extensions.get_mut(vendor).and_then(Value::as_object_mut)
                && let Some(value) = fields.remove("modes")
            {
                add(value)?;
                if fields.is_empty() {
                    extensions.remove(vendor);
                }
            }
        }
        if extensions.is_empty() && !modes.is_empty() {
            group.remove("$extensions");
        }
    }
    Ok(modes)
}

fn collect_token_modes(
    group: &mut Object,
    path: &str,
    overlays: &mut BTreeMap<String, Object>,
) -> Result<(), Error> {
    for (name, value) in group {
        if name.starts_with('$') && name != "$root" {
            continue;
        }
        let Some(fields) = value.as_object_mut() else {
            continue;
        };
        let location = join(path, name);
        if !fields.contains_key("$value") && !fields.contains_key("$ref") {
            collect_token_modes(fields, &location, overlays)?;
            continue;
        }
        let modes = take_modes(fields, &location)?;
        if modes.is_empty() {
            continue;
        }
        validate_name(name, &location)?;
        for (mode, value) in modes {
            let mut token = fields.clone();
            token.remove("$ref");
            token.insert("$value".into(), value);
            let parent = group_at(overlays.entry(mode.clone()).or_default(), path)?;
            if parent.insert(name.clone(), Value::Object(token)).is_some() {
                return Err(invalid(
                    &location,
                    format!("duplicate value for mode {mode:?}"),
                ));
            }
        }
    }
    Ok(())
}

fn studio_sets(root: &Object, themes: &[Value]) -> Result<Documents, Error> {
    let mut order: Vec<_> = root.keys().filter(|key| !key.starts_with('$')).collect();
    if let Some(ids) = root
        .get("$metadata")
        .and_then(|metadata| metadata.get("tokenSetOrder"))
    {
        let ids = ids.as_array().ok_or_else(|| {
            invalid(
                "$metadata.tokenSetOrder",
                "expected an array of token set names",
            )
        })?;
        let positions = ids
            .iter()
            .enumerate()
            .map(|(index, id)| {
                id.as_str()
                    .map(|id| (id, index))
                    .ok_or_else(|| invalid("$metadata.tokenSetOrder", "expected a token set name"))
            })
            .collect::<Result<BTreeMap<_, _>, _>>()?;
        order.sort_by_key(|key| positions.get(key.as_str()).copied().unwrap_or(usize::MAX));
    }
    let mut modes = BTreeMap::new();
    for theme in themes {
        let name = theme
            .get("name")
            .and_then(Value::as_str)
            .filter(|name| !name.trim().is_empty())
            .ok_or_else(|| invalid("$themes", "expected a nonempty theme name"))?;
        let selected = theme
            .get("selectedTokenSets")
            .and_then(Value::as_object)
            .ok_or_else(|| invalid(name, "expected a selectedTokenSets object"))?;
        for (set, status) in selected {
            match status.as_str() {
                Some("disabled") => {}
                Some("source" | "enabled") if root.contains_key(set) && !set.starts_with('$') => {}
                Some("source" | "enabled") => {
                    return Err(invalid(name, format!("unknown token set {set:?}")));
                }
                _ => {
                    return Err(invalid(
                        name,
                        format!("unknown status for token set {set:?}"),
                    ));
                }
            }
        }
        let mut document = Object::new();
        // Source sets supply alias targets. Enabled sets take precedence over them.
        for status in ["source", "enabled"] {
            for &set in &order {
                if selected.get(set).and_then(Value::as_str) == Some(status) {
                    let tokens = object(&root[set], set, "expected a token set object")?;
                    document = group::merge(document, tokens.clone(), None)?;
                }
            }
        }
        if modes
            .insert(name.to_owned(), Value::Object(document))
            .is_some()
        {
            return Err(invalid("$themes", format!("duplicate theme name {name:?}")));
        }
    }
    // A Tokens Studio document selects sets per theme. There is no shared default selection.
    Ok(Documents {
        base: Value::Object(Object::new()),
        modes,
    })
}

pub(super) fn attach(base: &mut Value, modes: Object) -> Result<(), Error> {
    if modes.is_empty() {
        return Ok(());
    }
    let base = base.as_object_mut().expect("DTCG root object");
    let extensions = base
        .entry("$extensions".into())
        .or_insert_with(|| Value::Object(Object::new()));
    let fret = extensions
        .as_object_mut()
        .expect("validated extension object")
        .entry(FRET.into())
        .or_insert_with(|| Value::Object(Object::new()));
    let fret = fret
        .as_object_mut()
        .ok_or_else(|| invalid("$extensions.fret", "expected an extension object"))?;
    fret.insert("modes".into(), Value::Object(modes));
    Ok(())
}
