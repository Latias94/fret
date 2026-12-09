//! Links checked executable type records against host registrations.

use super::*;
use std::borrow::Cow;

pub(crate) fn link(
    source: &UiBlueprint,
    tags: &[CustomTagSpec],
    types: FxHashMap<SourceSpan, Arc<WireType>>,
    applications: &FxHashMap<SourceSpan, WireNominal>,
) -> Parsed<Arc<TypeGraph>> {
    let mut linker = Linker {
        wire_types: Some(types),
        ..Linker::default()
    };
    for name in [
        "Null", "Bool", "Int", "u64", "Number", "String", "Length", "Color", "Vec2", "Vec3",
        "Vec4", "Texture", "RowKey",
    ] {
        let ty = linker.read(SourceSpan::default(), name)?;
        linker.nullable(ty);
    }
    let nominals = source
        .declarations
        .iter()
        .filter(|node| matches!(node.tag.as_str(), "@enum" | "@struct"))
        .map(|node| {
            let index = linker.reserve(node.span, node.name()?, node.exported)?;
            let ty = linker.intern(Type::Nominal(index));
            linker.names.insert(
                (
                    node.span.file_id,
                    linker.graph.nominal_qualified[&index].clone(),
                ),
                (ty, node.exported),
            );
            linker.graph.declarations.insert(node.span, ty);
            Ok((index, node))
        })
        .collect::<Parsed<Vec<_>>>()?;
    link_registered_types(&mut linker, tags)?;
    for (index, node) in nominals {
        let name = node.name()?;
        let application = if let Some(ty) = applications.get(&node.span) {
            Some((
                ty.constructor.as_str(),
                Cow::Borrowed(ty.arguments.as_slice()),
            ))
        } else if name.contains('<') {
            let (base, args) = need(
                wire::TypeText::application(name),
                node.span,
                "invalid legacy IR instantiated type",
            )?;
            Some((base, Cow::Owned(args)))
        } else {
            None
        };
        if let Some((base, arguments)) = application {
            let args = arguments
                .iter()
                .map(|arg| linker.read_wire(node.span, arg, 0))
                .collect::<Parsed<Vec<_>>>()?;
            let spelling = args
                .iter()
                .map(|&ty| linker.canonical_argument(ty))
                .collect::<Option<Vec<_>>>();
            node.span.ensure(
                wire::TypeText::is_name(base)
                    && if args.is_empty() {
                        base == name
                    } else {
                        base.contains("::")
                            && spelling
                                .is_some_and(|args| name == format!("{base}<{}>", args.join(",")))
                    },
                "IR instantiated type name must use canonical ground arguments",
            )?;
            linker.graph.nominal_arguments.insert(index, args);
        }
        linker.link_nominal_members(index, node)?;
    }
    linker.graph.type_names.extend(linker.names.clone());
    verify_acyclic(&linker.graph, SourceSpan::default())?;
    let mut context_types = FxHashMap::default();
    linker
        .graph
        .context_defaults
        .resize(source.declarations("@context").count(), None);
    for node in source.declarations("@context") {
        let id = need(context_id(node), node.span, "invalid IR context id")?;
        let entry = need(node.prop("@type"), node.span, "missing IR context type")?;
        let ty = linker.read(entry.span, entry.require_text("invalid IR context type")?)?;
        node.span.ensure(
            !linker.graph.has_capability(ty),
            "IR context requires a wire value type",
        )?;
        node.span.ensure(
            context_types.insert(id, ty).is_none(),
            "duplicate IR context id",
        )?;
        let slot = need(
            linker.graph.context_defaults.get_mut(id.0 as usize),
            node.span,
            "IR context ids must be dense",
        )?;
        if let Some(default) = node.prop("default") {
            let value = need(
                default.literal(),
                default.span,
                "IR context default requires a folded value",
            )?;
            *slot = Some(value.clone());
            linker.check_literal(default.span, ty, &value)?;
        }
        linker.graph.declarations.insert(node.span, ty);
    }
    SourceSpan::default().ensure(
        context_types
            .keys()
            .all(|id| (id.0 as usize) < context_types.len()),
        "IR context ids must be dense",
    )?;
    let mut nodes: Vec<_> = source
        .declarations
        .iter()
        .map(|node| (node, true))
        .collect();
    while let Some((node, top)) = nodes.pop() {
        nodes.extend(node.children.iter().map(|child| (child, false)));
        if let Some(entry) = node.prop("@virtual-adapter") {
            let adapter = need(
                entry.as_str().and_then(|id| linker.adapters.get(id)),
                entry.span,
                "unknown virtual adapter descriptor",
            )?;
            let payload = need(
                adapter.row_type.as_ref().or(adapter.cell_type.as_ref()),
                entry.span,
                "virtual adapter requires a payload type",
            )?
            .clone();
            let ty = linker.read(node.span, &payload)?;
            linker.graph.declarations.insert(node.span, ty);
        }
        if matches!(node.tag.as_str(), "provide" | "consume") {
            let id = need(
                context_id(node),
                node.span,
                "IR context use requires a nominal id",
            )?;
            let ty = *need(context_types.get(&id), node.span, "unknown IR context id")?;
            if let Some(entry) = node.prop("@type") {
                node.span.ensure(
                    linker.read(
                        entry.span,
                        entry.require_text("invalid IR context use type")?,
                    )? == ty,
                    "invalid IR context type annotation",
                )?;
            }
            if node.tag == "consume" {
                let total = if node.flag("inout-required") {
                    node.prop("default").is_none()
                } else {
                    node.prop("default").is_some() || linker.graph.context_default(id).is_some()
                };
                node.span
                    .ensure(total, "IR context consume has no total value or route")?;
                node.span.ensure(
                    !node.flag("inout-required") || node.flag("inout"),
                    "IR required consumer must be writable",
                )?;
                let (kind, nullable) = linker.graph.storage(ty);
                let expected = if nullable {
                    format!("{kind}?")
                } else {
                    kind.into()
                };
                node.span.ensure(
                    node.text("type") == Some(expected.as_str()),
                    "IR consume storage does not match context type",
                )?;
            }
            linker.graph.declarations.insert(node.span, ty);
            continue;
        }
        if !matches!(
            node.tag.as_str(),
            "extern" | "state" | "computed" | "action" | "param" | "out" | "let" | "event"
        ) {
            continue;
        }
        if matches!(node.tag.as_str(), "action" | "event") && !node.children.is_empty() {
            let id = need(
                linker.payload_type(node)?,
                node.span,
                "missing IR action payload",
            )?;
            linker.graph.declarations.insert(node.span, id);
            if node.tag == "action" {
                linker.check_host_type(node, id)?;
            }
            continue;
        }
        let Some(entry) = node.prop("@type") else {
            node.span.ensure(
                matches!(node.tag.as_str(), "action" | "event" | "let"),
                "IR declaration is missing its type",
            )?;
            continue;
        };
        let id = linker.read(entry.span, entry.require_text("invalid IR type")?)?;
        if top && matches!(node.tag.as_str(), "state" | "extern" | "action") {
            linker.check_host_type(node, id)?;
        }
        let (storage, nullable) = linker.graph.storage(id);
        if node.tag == "extern" {
            node.span.ensure(
                node.arg(1).and_then(Entry::as_str) == Some(storage)
                    && node.prop("@nullable").is_some() == nullable,
                "IR extern metadata does not match its type",
            )?;
        } else if matches!(
            node.tag.as_str(),
            "state" | "computed" | "param" | "out" | "let"
        ) {
            let expected = if nullable {
                format!("{storage}?")
            } else {
                storage.to_owned()
            };
            node.span.ensure(
                node.text("type") == Some(&expected),
                "IR state metadata does not match its type",
            )?;
        }
        if let Some(codec) = node.text("@codec") {
            node.span.ensure(
                crate::action_wire::WireCodec::named(codec).is_some(),
                "unknown IR declaration codec",
            )?;
        }
        linker.graph.declarations.insert(node.span, id);
    }
    Ok(Arc::new(linker.graph))
}
