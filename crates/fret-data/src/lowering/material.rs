use fret_core::behaviors::MaterialParam;
use rustc_hash::FxHashSet;

use super::*;
use crate::schema::{UniformDescriptor, material::UniformField};

pub(in crate::lowering) fn link(
    span: SourceSpan,
    uniforms: &[UniformDescriptor],
    entries: &mut Vec<Entry>,
) -> Parsed<()> {
    span.ensure(
        entries
            .iter()
            .filter(|entry| entry.field() == "material")
            .count()
            == 1,
        "duplicate material declaration",
    )?;
    entries.retain(|entry| entry.field() != "@material-directive");
    let mut supplied = FxHashSet::default();
    for entry in entries.iter_mut() {
        let Some(name) = entry.field().strip_prefix("@uniform:") else {
            continue;
        };
        entry.span.ensure(
            supplied.insert(SmolStr::new(name)),
            "duplicate material uniform",
        )?;
        if uniforms.is_empty() {
            let Some((kind, offset)) = name.split_once('_') else {
                return Err(invalid(entry.span, "invalid material field alias"));
            };
            let key = format!("material-param.{kind}.{offset}");
            entry.span.ensure(
                MaterialParam::from_name(&key).is_some(),
                "expected a material parameter type and aligned byte offset in 0..64",
            )?;
            if kind == "vec4"
                && let Some(components) = components(entry)?
            {
                let vector = components
                    .as_slice()
                    .try_into()
                    .map_err(|_| invalid(entry.span, "expected four vector components"))?;
                entry.value = PropExpr::Literal(UiValue::Vec4(vector));
            }
            entry.name = Some(key.into());
            continue;
        }
        let uniform = uniforms
            .iter()
            .find(|uniform| uniform.name == name)
            .ok_or_else(|| invalid(entry.span, format!("unknown material uniform `{name}`")))?;
        let field = UniformField::reflected(uniform);
        if let Some(components) = components(entry)? {
            let value = need(
                field.vector(&components),
                entry.span,
                "invalid material uniform vector",
            )?;
            entry.value = PropExpr::Literal(value);
        }
        if let Some(value) = entry.literal() {
            entry
                .span
                .ensure(field.accepts(&value), "invalid material uniform value")?;
        }
        entry.name = Some(field.key().into());
    }
    for uniform in uniforms
        .iter()
        .filter(|uniform| !supplied.contains(uniform.name.as_str()))
    {
        if uniform.required && uniform.default.is_none() {
            return Err(invalid(
                span,
                format!("missing required material uniform `{}`", uniform.name),
            ));
        }
        let field = UniformField::reflected(uniform);
        let value = need(
            field.initial(uniform.default.as_ref()),
            span,
            "invalid material uniform default",
        )?;
        entries.push(Entry {
            name: Some(field.key().into()),
            value: PropExpr::Literal(value),
            annotation: None,
            span,
        });
    }
    Ok(())
}

fn components(entry: &Entry) -> Parsed<Option<Vec<f32>>> {
    let PropExpr::Expression(text) = &entry.value else {
        return Ok(None);
    };
    if !text.starts_with('[') {
        return Ok(None);
    }
    let parsed = fret_syntax::parse_expr(text);
    let Some(list) = expressions(&parsed.root()).find(|expr| expr.kind() == K::ListExpr) else {
        return Ok(None);
    };
    expressions(&list)
        .map(|component| {
            let value = crate::expr::leaf_literal(&component)
                .map_err(|error| invalid(entry.span, error.to_string()))?;
            let value = value.and_then(|value| match value {
                UiValue::I64(number) => Some(number as f32),
                UiValue::F64(number) => Some(number as f32),
                _ => None,
            });
            need(
                value.filter(|value| value.is_finite()),
                entry.span,
                "expected a finite vector component",
            )
        })
        .collect::<Parsed<Vec<_>>>()
        .map(Some)
}
