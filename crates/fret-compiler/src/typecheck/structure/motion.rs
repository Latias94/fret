//! Static keyframe contracts and motion track bounds.

use super::*;
use crate::typecheck::expr::PSEUDO_STATES;

pub(super) fn split_numeric(text: &str) -> Option<(&str, &str)> {
    let unit_start = text
        .find(|c: char| !c.is_ascii_digit() && !matches!(c, '.' | '_'))
        .unwrap_or(text.len());
    Some((text.get(..unit_start)?, text.get(unit_start..)?))
}

pub(in crate::typecheck) fn measure(
    source: Source<'_>,
    expr: &Expr,
) -> Option<(f64, &'static str)> {
    // Limit constant expansion even for malformed or highly shared definition graphs.
    measure_expr(source, expr.clone(), &mut 1024, 0)
}

fn measure_expr(
    source: Source<'_>,
    expr: Expr,
    budget: &mut usize,
    depth: usize,
) -> Option<(f64, &'static str)> {
    *budget = budget.checked_sub(1)?;
    if depth >= 64 {
        return None;
    }
    let mut evaluate = |expr: Expr| measure_expr(source, expr, budget, depth + 1);
    let result = match ungroup(expr)? {
        Expr::Literal(value) => {
            let token = value
                .value()
                .filter(|token| token.kind() == K::NumCandidate)?;
            let (number, unit) = split_numeric(token.text())?;
            let number: f64 = number.replace('_', "").parse().ok()?;
            match unit {
                "s" => (number * 1000.0, "ms"),
                "" => (number, ""),
                "ms" => (number, "ms"),
                "dp" => (number, "dp"),
                "px" => (number, "px"),
                "rem" => (number, "rem"),
                "fr" => (number, "fr"),
                "%" => (number, "%"),
                "vw" => (number, "vw"),
                "vh" => (number, "vh"),
                "vmin" => (number, "vmin"),
                "vmax" => (number, "vmax"),
                _ => return None,
            }
        }
        Expr::Name(value) => {
            let (definition_source, definition) = source.resolve(&name(value.name()?))?;
            if !matches!(definition.kind(), K::ConstDecl | K::PureAlias) {
                return None;
            }
            return measure_expr(
                definition_source,
                ast::child(definition)?,
                budget,
                depth + 1,
            );
        }
        Expr::Prefix(value) if value.operator()?.kind() == K::Minus => {
            let (number, unit) = evaluate(value.operand()?)?;
            (-number, unit)
        }
        Expr::Binary(value) => {
            let mut operands = value.operands();
            let (a, ua) = evaluate(operands.next()?)?;
            let (b, ub) = evaluate(operands.next()?)?;
            match value.operator()?.kind() {
                K::Plus | K::Minus
                    if ua == ub || (ua.is_empty() && a == 0.0) || (ub.is_empty() && b == 0.0) =>
                {
                    let unit = if ua.is_empty() { ub } else { ua };
                    (
                        if value.operator()?.kind() == K::Plus {
                            a + b
                        } else {
                            a - b
                        },
                        unit,
                    )
                }
                K::Star if ua.is_empty() => (a * b, ub),
                K::Star if ub.is_empty() => (a * b, ua),
                K::Slash if b != 0.0 && ua == ub => (a / b, ""),
                K::Slash if b != 0.0 && ub.is_empty() => (a / b, ua),
                _ => return None,
            }
        }
        Expr::Call(call) => {
            let function = name(call.name()?);
            if source.resolve(&function).is_some() {
                return None;
            }
            let mut args = call.arguments().filter_map(|arg| arg.value());
            let (a, unit) = evaluate(args.next()?)?;
            match function.as_str() {
                "abs" => (a.abs(), unit),
                "fr" if unit.is_empty() => (a.max(0.0), "fr"),
                "pct" if unit.is_empty() => (a, "%"),
                "ratio" if unit.is_empty() => (a.clamp(0.0, 1.0), ""),
                "min" | "max" | "clamp" => {
                    let (b, other) = evaluate(args.next()?)?;
                    if other != unit {
                        return None;
                    }
                    let number = match function.as_str() {
                        "min" => a.min(b),
                        "max" => a.max(b),
                        _ => {
                            let (c, high_unit) = evaluate(args.next()?)?;
                            if high_unit != unit {
                                return None;
                            }
                            a.max(b.min(c))
                        }
                    };
                    (number, unit)
                }
                _ => return None,
            }
        }
        _ => return None,
    };
    result.0.is_finite().then_some(result)
}

pub(in crate::typecheck) fn milliseconds(source: Source<'_>, expression: &Expr) -> Option<f64> {
    let (value, unit) = measure(source, expression)?;
    (unit == "ms" || (unit.is_empty() && value == 0.0)).then_some(value)
}

#[derive(Clone, Copy, Default)]
pub(super) struct FrameInfo {
    pub(super) emits: bool,
    pub(super) caps: u8,
}

pub(super) type Frames = BTreeMap<Site, FrameInfo>;

fn animatable(property: &str) -> bool {
    fret_loader::schema::AnimProp::from_name(property).is_some()
}

fn static_emit_arg(source: Source<'_>, expr: Expr) -> bool {
    // Host reads through an alias must fail the same check as direct reads.
    let mut pending = vec![(source, expr.syntax().clone())];
    let mut visited = BTreeSet::new();
    while let Some((source, expression)) = pending.pop() {
        for node in expression.descendants() {
            match node.kind() {
                K::Query | K::Ref => return false,
                K::NameExpr | K::CallExpr => {
                    let Some(n) = ast::child::<ast::Name>(&node).map(name) else {
                        continue;
                    };
                    if matches!(
                        n.as_str(),
                        "t" | "input_prompt" | "is_provided" | "container"
                    ) {
                        return false;
                    }
                    if let Some((origin, definition)) = source.resolve(&n) {
                        match definition.kind() {
                            K::ConstDecl | K::PureAlias => {
                                if visited.insert(origin.at(definition)) {
                                    pending.push((origin, definition.clone()));
                                }
                            }
                            K::Enum => {}
                            _ => return false,
                        }
                    }
                }
                _ => {}
            }
        }
    }
    true
}

pub(super) fn collect_frames(
    program: &LinkedProgram,
    diagnostics: &mut Vec<CompilerDiagnostic>,
) -> Frames {
    let mut result = Frames::new();
    for (module, linked) in program.modules.iter().enumerate() {
        let source = Source { program, module };
        for item in linked
            .ast
            .items()
            .filter_map(|item| ast::Keyframes::cast(item.syntax().clone()))
        {
            let mut info = FrameInfo::default();
            for frame in item.frames() {
                for property in frame.properties() {
                    let Some(key) = key(property.key()) else {
                        continue;
                    };
                    if !animatable(&key) {
                        source.error(
                            diagnostics,
                            "E212",
                            property.syntax(),
                            format!("`{key}` is not animatable"),
                        );
                    }
                    info.caps |= property_caps(&key, property.value().as_ref());
                }
                for emission in frame.emissions() {
                    info.emits = true;
                    let mod_scope = source.role() == Some(PackageRole::Mod);
                    if mod_scope
                        || emission
                            .action()
                            .map(name)
                            .and_then(|n| source.resolve(&n))
                            .is_none_or(|(_, action)| action.kind() != K::Action)
                        || emission
                            .arguments()
                            .filter_map(|arg| arg.value())
                            .any(|expr| !static_emit_arg(source, expr))
                    {
                        source.error(
                            diagnostics,
                            "E504",
                            emission.syntax(),
                            if mod_scope {
                                "Mod keyframes cannot emit actions"
                            } else {
                                "keyframe emit requires a top-level action and constant arguments"
                            },
                        );
                    }
                }
            }
            result.insert(source.at(item.syntax()), info);
        }
    }
    result
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct MotionTiming {
    pub(crate) duration_ms: f32,
    pub(crate) delay_ms: f32,
    pub(crate) iterations: f32,
    pub(crate) exit: bool,
    pub(crate) infinite: bool,
    pub(crate) keep_reduced_motion: bool,
}

pub(crate) fn motion_timing(
    program: &LinkedProgram,
    module: usize,
    directive: &ast::DirectiveAttachment,
) -> Option<MotionTiming> {
    let source = Source { program, module };
    let duration = milliseconds(source, &named_argument(directive, "duration")?)?;
    let delay = match named_argument(directive, "delay") {
        Some(delay) => milliseconds(source, &delay)?,
        None => 0.0,
    };
    let iteration_arg = named_argument(directive, "iterations");
    let infinite = iteration_arg.as_ref().and_then(dot).as_deref() == Some("infinite");
    let iterations = match iteration_arg {
        Some(expr) if !infinite => {
            let (value, unit) = measure(source, &expr)?;
            if !unit.is_empty() {
                return None;
            }
            value
        }
        _ => 1.0,
    };
    let is = |argument, variant| -> Option<bool> {
        match named_argument(directive, argument) {
            Some(expr) => Some(dot(&expr)?.as_str() == variant),
            None => Some(false),
        }
    };
    Some(MotionTiming {
        duration_ms: duration as f32,
        delay_ms: delay as f32,
        iterations: iterations as f32,
        exit: is("phase", "exit")?,
        infinite,
        keep_reduced_motion: is("reduced_motion", "keep")?,
    })
}

pub(super) fn directive_caps(
    source: Source<'_>,
    directive: &ast::DirectiveAttachment,
    frames: &Frames,
    skin: bool,
    a_mod: bool,
    diagnostics: &mut Vec<CompilerDiagnostic>,
) -> u8 {
    use BuiltinDirective::{Animation, Material, Transition};
    let kind = directive.builtin();
    if a_mod && matches!(kind, Some(Animation | Transition)) {
        match motion_timing(source.program, source.module, directive) {
            Some(timing)
                if fret_loader::verify_mod_motion_timing(
                    timing.duration_ms,
                    timing.delay_ms,
                    timing.iterations,
                    timing.exit,
                    timing.infinite,
                    timing.keep_reduced_motion,
                )
                .is_ok() => {}
            _ => source.error(
                diagnostics,
                "E613",
                directive.syntax(),
                "Mod motion timing must be static and within the loader limits",
            ),
        }
    }
    match kind {
        Some(Material) => CAP_COMPOSITE,
        Some(Transition) => {
            let prop = named_argument(directive, "prop").as_ref().and_then(dot);
            if prop.as_deref().is_none_or(|p| !animatable(p)) {
                source.error(
                    diagnostics,
                    "E212",
                    directive.syntax(),
                    "transition requires an animatable property",
                );
            }
            CAP_MOTION | prop.as_deref().map_or(0, |name| property_caps(name, None))
        }
        Some(Animation) => {
            if a_mod && motion_track_name(source.program, source.module, directive).is_none() {
                source.error(
                    diagnostics,
                    "E613",
                    directive.syntax(),
                    "a Mod animation requires a nonempty constant track name",
                );
            }
            let info = named_argument(directive, "frames")
                .as_ref()
                .and_then(expr_name)
                .and_then(|name| source.resolve(&name))
                .and_then(|(origin, node)| frames.get(&origin.at(node)));
            if skin && info.is_some_and(|frame| frame.emits) {
                source.error(
                    diagnostics,
                    "E504",
                    directive.syntax(),
                    "skin or Mod animation cannot reference keyframes that emit actions",
                );
            } else if info.is_none() {
                source.error(
                    diagnostics,
                    "E212",
                    directive.syntax(),
                    "animation frames must resolve to a keyframes declaration",
                );
            }
            let caps = info.map_or(0, |frame| frame.caps);
            let variant = |name| named_argument(directive, name).as_ref().and_then(dot);
            if named_argument(directive, "restart").is_some()
                && (variant("phase").as_deref() == Some("exit")
                    || variant("iterations").as_deref() == Some("infinite"))
            {
                source.error(
                    diagnostics,
                    "E212",
                    directive.syntax(),
                    "animation restart requires finite non-exit playback",
                );
            }
            if named_argument(directive, "phase")
                .as_ref()
                .and_then(dot)
                .as_deref()
                == Some("exit")
                && caps & CAP_LAYOUT != 0
            {
                source.error(
                    diagnostics,
                    "E212",
                    directive.syntax(),
                    "exit animations cannot change layout",
                );
            }
            CAP_MOTION | caps
        }
        _ if skin => {
            source.error(diagnostics, "E505", directive.syntax(), "only transition, animation, and material directives are allowed in static style bodies");
            0
        }
        _ => 0,
    }
}

pub(crate) fn motion_track_name(
    program: &LinkedProgram,
    module: usize,
    directive: &ast::DirectiveAttachment,
) -> Option<String> {
    match directive.builtin()? {
        BuiltinDirective::Animation => track_name_bound(
            Source { program, module },
            named_argument(directive, "track")?,
            64,
        ),
        BuiltinDirective::Transition => {
            dot(&named_argument(directive, "prop")?).map(|prop| format!(".{prop}"))
        }
        _ => None,
    }
}

fn track_name_bound(source: Source<'_>, expr: Expr, depth: usize) -> Option<String> {
    if let Some(token) = literal(&expr) {
        return fret_syntax::decode_string_literal(token.text()).filter(|name| !name.is_empty());
    }
    let (origin, node) = source.resolve(&expr_name(&expr)?)?;
    if !matches!(node.kind(), K::ConstDecl | K::PureAlias) {
        return None;
    }
    track_name_bound(origin, ast::child(node)?, depth.checked_sub(1)?)
}

fn pseudo_bit(value: &ast::DotEnum) -> Option<u16> {
    let member = value.member()?;
    let bit = PSEUDO_STATES
        .iter()
        .position(|name| *name == member.text())?;
    1u16.checked_shl(u32::try_from(bit).ok()?)
}

fn possible_when(condition: Expr, bucket: u16) -> Option<bool> {
    match ungroup(condition)? {
        Expr::Literal(value) => match value.value()?.text() {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        },
        Expr::DotEnum(value) => Some(bucket & pseudo_bit(&value)? != 0),
        Expr::Prefix(value) if value.operator()?.kind() == K::Bang => {
            Some(!possible_when(value.operand()?, bucket)?)
        }
        Expr::Binary(value) => {
            let mut operands = value.operands();
            let left = possible_when(operands.next()?, bucket);
            let right = possible_when(operands.next()?, bucket);
            match value.operator()?.kind() {
                K::And if left == Some(false) || right == Some(false) => Some(false),
                K::Or if left == Some(true) || right == Some(true) => Some(true),
                K::And => Some(left? && right?),
                K::Or => Some(left? || right?),
                K::EqEq => Some(left? == right?),
                K::NotEq => Some(left? != right?),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Peak distinct tracks for a Mod part, saturated at one above the per-part limit.
pub(crate) fn mod_track_peak(program: &LinkedProgram, module: usize, body: &SyntaxNode) -> u8 {
    track_peak(Source { program, module }, body, body.descendants())
}

const MOD_TRACK_LIMIT: u8 = 4;

pub(super) fn track_peak(
    source: Source<'_>,
    body: &SyntaxNode,
    nodes: impl Iterator<Item = SyntaxNode>,
) -> u8 {
    let mut tracks = BTreeMap::<(bool, String), Vec<Vec<Expr>>>::new();
    for directive in nodes.filter_map(ast::DirectiveAttachment::cast) {
        let Some(name) = motion_track_name(source.program, source.module, &directive) else {
            continue;
        };
        let conditions = std::iter::successors(directive.syntax().parent(), |node| node.parent())
            .take_while(|node| node.range() != body.range())
            .filter_map(|node| ast::WhenBlock::cast(node.clone()))
            .filter_map(|when| when.condition())
            .collect();
        let animation = directive.builtin() == Some(BuiltinDirective::Animation);
        tracks
            .entry((animation, name))
            .or_default()
            .push(conditions);
    }
    let mask = tracks
        .values()
        .flatten()
        .flatten()
        .flat_map(|condition| condition.syntax().descendants())
        .filter_map(ast::DotEnum::cast)
        .filter_map(|value| pseudo_bit(&value))
        .fold(0, |mask, bit| mask | bit);
    let buckets = std::iter::successors(Some(mask), |&bucket| {
        (bucket != 0).then(|| (bucket - 1) & mask)
    });
    let mut peak = 0;
    for bucket in buckets {
        let active = tracks
            .values()
            .filter(|sites| {
                sites.iter().any(|conditions| {
                    conditions
                        .iter()
                        .all(|condition| possible_when(condition.clone(), bucket) != Some(false))
                })
            })
            .take(usize::from(MOD_TRACK_LIMIT) + 1)
            .count();
        peak = peak.max(u8::try_from(active).unwrap_or(MOD_TRACK_LIMIT + 1));
        if peak > MOD_TRACK_LIMIT || active == tracks.len() {
            break;
        }
    }
    peak
}

pub(super) fn check_track_limit(
    source: Source<'_>,
    body: &SyntaxNode,
    peak: u8,
    diagnostics: &mut Vec<CompilerDiagnostic>,
) {
    if peak > MOD_TRACK_LIMIT {
        source.error(
            diagnostics,
            "E613",
            body,
            "Mod styles allow at most four concurrent motion tracks per part",
        );
    }
}
