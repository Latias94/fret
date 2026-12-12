//! Typecheck directive arguments and emit their runtime bindings.

use fret_loader::schema::*;

use super::*;

const ANIMATION_DIRECTIONS: &[&str] = &["normal", "reverse", "alternate", "alternate_reverse"];

fn keyword_domain(directive: &str, key: &str) -> Option<&'static [&'static str]> {
    Some(match (directive, key) {
        ("container", "axis") => ContainerAxisKeyword::NAMES,
        ("portal_host", "space") => PortalSpaceKeyword::NAMES,
        ("portal_host", "clip") => PortalClipKeyword::NAMES,
        ("portal_host", "modal") => PortalModalKeyword::NAMES,
        ("anchor_to", "placement") => AnchorPlacementKeyword::NAMES,
        ("anchor_to", "collision") => AnchorCollisionKeyword::NAMES,
        ("anchor_to", "behind") => AnchorBehindKeyword::NAMES,
        ("anchor_to", "offscreen") => AnchorOffscreenKeyword::NAMES,
        ("focus", "scope") => FocusScopeKeyword::NAMES,
        ("focus", "unavailable") => FocusUnavailableKeyword::NAMES,
        ("animation", "phase") => AnimPhaseKeyword::NAMES,
        ("animation", "fill") => AnimFillKeyword::NAMES,
        ("animation", "reduced_motion") => AnimReducedMotionKeyword::NAMES,
        ("animation", "direction") => ANIMATION_DIRECTIONS,
        _ => return None,
    })
}

fn keyword_aliases(directive: &str, key: &str) -> &'static [&'static str] {
    // These spellings are used by existing v1 sources and runtime projections.
    match (directive, key) {
        ("portal_host", "clip") => &["surface"],
        ("portal_host", "modal") => &["surface", "none"],
        ("focus", "scope") => &["roving"],
        ("focus", "unavailable") => &["auto", "block"],
        ("shortcut", "route") => &["focus", "hover_then_focus"],
        ("anchor_to", "offscreen") => &["visible", "clamp_rect", "clamp_ellipse"],
        _ => &[],
    }
}

impl Checker<'_> {
    pub(super) fn directive(
        &mut self,
        site: Site,
        env: &Env,
        directive: &ast::DirectiveAttachment,
    ) -> Option<()> {
        let payload = directive.payload()?;
        let d = directive.key().map(|k| key(&k)).unwrap_or_default();
        if d == "shortcut" {
            return self.shortcut(site, env, directive, payload.arguments());
        }
        let mut layout = Vec::new();
        for (ordinal, a) in payload.arguments().enumerate() {
            let k = a.key().map(|k| key(&k)).unwrap_or_default();
            let ast = a.value()?;
            let needs_handle = matches!(
                (d.as_str(), k.as_str()),
                ("portal", "to") | ("anchor_to" | "attach_to", "target")
            ) || matches!(d.as_str(), "visual_from" | "anchor_to" | "attach_to")
                && ordinal == 0;
            let focus_link = d == "focus" && matches!(k.as_str(), "up" | "down" | "left" | "right");
            if needs_handle && !matches!(&ast, ast::Expr::Handle(_))
                || focus_link && !matches!(&ast, ast::Expr::Handle(_) | ast::Expr::DotEnum(_))
            {
                self.error(
                    site,
                    a.syntax(),
                    if matches!(d.as_str(), "portal" | "anchor_to") {
                        "E310"
                    } else {
                        "E205"
                    },
                    "directive requires a lexical NodeRef",
                );
                continue;
            }
            let value = match (d.as_str(), k.as_str()) {
                ("input_seat", "" | "seat") => match ast {
                    ast::Expr::DotEnum(role) if role.arguments().next().is_none() => {
                        Some(string_expr(role.member()?.text().to_owned()))
                    }
                    _ => {
                        self.error(
                            site,
                            a.syntax(),
                            "E205",
                            "input_seat requires a named seat role",
                        );
                        None
                    }
                },
                ("focus", "request") => self
                    .expr(site, env, ast, Some(TY_INT_ID))
                    .filter(|value| self.public(site, a.syntax(), value, "focus request", false)),
                ("animation", "restart") => {
                    let value = self.expr(site, env, ast, None)?;
                    if !self.public(site, a.syntax(), &value, "animation restart", false) {
                        return None;
                    }
                    let ty = base(value.ty);
                    let discrete = matches!(ty, TY_BOOL_ID | TY_INT_ID | TY_U64_ID | TY_STRING_ID)
                        || self
                            .checked
                            .types
                            .get(ty)
                            .is_some_and(|ty| ty.kind == NominalTypeKind::Enum);
                    if !discrete {
                        self.error(
                            site,
                            a.syntax(),
                            "E205",
                            "animation restart requires a discrete value",
                        );
                        None
                    } else {
                        Some(value)
                    }
                }
                ("animation" | "transition", "curve")
                    if matches!(&ast, ast::Expr::DotEnum(curve)
                        if curve.arguments().next().is_none()
                            && curve.member().is_some_and(|name| matches!(name.text(), "steps" | "spring" | "cubic_bezier"))) =>
                {
                    self.error(
                        site,
                        a.syntax(),
                        "E205",
                        "this timing curve requires arguments",
                    );
                    None
                }
                (directive, key) if let Some(cases) = keyword_domain(directive, key) => {
                    self.directive_keyword(site, ast, directive, key, cases)
                }
                _ => self.property(site, env, &k, ast, None, true),
            };
            if let Some(v) = value {
                if d == "material" {
                    if k == "params" {
                        layout.push(("params".to_owned(), v.ty));
                    } else if k.is_empty()
                        && let Some(name) = expr::text(&v)
                    {
                        layout.push((name.to_owned(), TY_STRING_ID));
                    }
                }
                self.emit_value(site, a.syntax(), &format!("@{d}:{k}"), v, None);
            }
        }
        if d == "material"
            && let Some((name, _)) = layout.iter().find(|(n, _)| n != "params")
        {
            let params = layout
                .iter()
                .find_map(|(n, ty)| (n == "params").then_some(*ty));
            let size = if let Some(ty) = params {
                wire_layout(&self.checked.types, ty, 0)
                    .and_then(|(n, _)| n.checked_next_multiple_of(16))
                    .unwrap_or(u32::MAX)
            } else {
                0
            };
            if size > MAX_MATERIAL_PARAM_BYTES {
                self.error(
                    site,
                    directive.syntax(),
                    "E613",
                    "material reflection exceeds 64 bytes",
                );
            } else {
                self.checked.bus.materials.insert(
                    name.clone(),
                    MaterialParamLayout {
                        material_name_hash: 0,
                        param_schema_hash: params.map_or(0, |t| self.checked.types.abi_hash(t)),
                        byte_size: size,
                        flags: 0,
                    },
                );
            }
        }
        for option in payload.virtual_options() {
            let k = option.key().map(|k| key(&k)).unwrap_or_default();
            if let Some(e) = option.value() {
                let v = if k == "when" {
                    self.condition(site, env, e)
                } else {
                    let expected = match k.as_str() {
                        "rows" | "cols" | "capacity" | "overscan" | "frozen_rows"
                        | "frozen_cols" => Some(TY_INT_ID),
                        "extent" | "row_extent" | "col_extent" => Some(TY_LENGTH_ID),
                        "fill" if d == "animation" => Some(TY_U64_ID),
                        _ => property_type(&k),
                    };
                    self.property(site, env, &k, e, expected, true)
                };
                if let Some(v) = v.map(tokens::fold) {
                    if matches!(
                        k.as_str(),
                        "rows" | "cols" | "capacity" | "overscan" | "frozen_rows" | "frozen_cols"
                    ) && scalar(&v).is_none_or(|bits| {
                        (bits as i64)
                            < i64::from(matches!(k.as_str(), "rows" | "cols" | "capacity"))
                    }) {
                        self.error(
                            site,
                            option.syntax(),
                            "E205",
                            "virtual window budgets require a static integer in range",
                        );
                        continue;
                    }
                    if matches!(k.as_str(), "extent" | "row_extent" | "col_extent")
                        && (v.ty != TY_LENGTH_ID
                            || scalar(&v).is_none_or(|bits| {
                                let (unit, size) = expr::length_parts(bits);
                                let size = f32::from_bits(size);
                                unit == expr::LENGTH_PERCENT || !size.is_finite() || size <= 0.0
                            }))
                    {
                        self.error(
                            site,
                            option.syntax(),
                            "E205",
                            "virtual extent requires a static positive non-percent length",
                        );
                        continue;
                    }
                    self.emit_value(site, option.syntax(), &format!("@{d}:{k}"), v, None);
                }
            }
        }
        Some(())
    }

    fn directive_keyword(
        &mut self,
        site: Site,
        ast: ast::Expr,
        directive: &str,
        key: &str,
        cases: &[&str],
    ) -> Option<Expr> {
        let node = ast.syntax().clone();
        let aliases = keyword_aliases(directive, key);
        if let ast::Expr::DotEnum(choice) = structure::ungroup(ast)?
            && choice.arguments().next().is_none()
            && let Some(member) = choice.member()
        {
            let name = member.text();
            if cases.contains(&name) || aliases.contains(&name) {
                let name = match (directive, key, name) {
                    ("container", "axis", "size") => "both",
                    ("portal_host", "clip", "host") => "panel",
                    ("portal_host", "modal", "host") => "local",
                    ("portal_host", "clip" | "modal", "surface") => "viewport",
                    ("anchor_to", "offscreen", "clamp") => "clamp_rect",
                    ("anchor_to", "offscreen", "keep") => "visible",
                    (_, _, name) => name,
                };
                return Some(constant(TY_U64_ID, blake3_64(name.as_bytes())));
            }
        }
        let expected = cases
            .iter()
            .chain(aliases)
            .map(|name| format!(".{name}"))
            .collect::<Vec<_>>()
            .join(", ");
        self.error(
            site,
            &node,
            "E205",
            format!("@{directive} {key} expects one of {expected}"),
        );
        None
    }

    fn shortcut(
        &mut self,
        site: Site,
        env: &Env,
        directive: &ast::DirectiveAttachment,
        mut args: impl Iterator<Item = ast::Arg>,
    ) -> Option<()> {
        let chord = args.next()?;
        let chord = self.expr(site, env, chord.value()?, Some(TY_STRING_ID))?;
        let target = args.next()?;
        let expr = target.value()?;
        let (name, values) = match expr {
            ast::Expr::Name(path) => (name(&path.name()?), Vec::new()),
            ast::Expr::Call(call) => (name(&call.name()?), call.arguments().collect::<Vec<_>>()),
            _ => {
                self.error(site, target.syntax(), "E205", "shortcut requires an action");
                return None;
            }
        };
        let Some((module, action)) = self
            .program
            .resolve(site.module, &name)
            .and_then(|symbol| Some((symbol.module, ast::Action::cast(symbol.node.clone())?)))
        else {
            self.error(
                site,
                target.syntax(),
                "E202",
                "shortcut action is undeclared",
            );
            return None;
        };
        let fields =
            self.payload_arguments(Site { module, ..site }, &Env::default(), action.payload())?;
        let host = action
            .host_name()
            .and_then(string)
            .unwrap_or_else(|| decl_name(action.syntax()));
        let syntax = directive.syntax();
        self.emit_value(site, syntax, "chord", chord, None);
        self.emit_value(site, syntax, "action", string_expr(host), None);
        let mut written = BTreeSet::new();
        for (ordinal, arg) in values.into_iter().enumerate() {
            let Some((index, ty)) = port_argument(&fields, arg.key(), ordinal)
                .filter(|(index, _)| written.insert(*index))
            else {
                self.error(
                    site,
                    arg.syntax(),
                    "E205",
                    "invalid shortcut action argument",
                );
                return None;
            };
            let name = fields.get(index)?.0.as_deref().map_or_else(
                || "positional".to_owned(),
                |name| format!("argument:{name}"),
            );
            let value = self.expr(site, env, arg.value()?, Some(ty))?;
            if self.public(site, arg.syntax(), &value, "shortcut payload", false) {
                self.emit_value(site, syntax, &name, value, None);
            }
        }
        if written.len() != fields.len() {
            self.error(
                site,
                target.syntax(),
                "E205",
                "missing shortcut action arguments",
            );
        }
        for arg in args {
            let name = key(&arg.key()?);
            let ast = arg.value()?;
            let value = match name.as_str() {
                "route" => self.directive_keyword(
                    site,
                    ast,
                    "shortcut",
                    &name,
                    ShortcutRouteKeyword::NAMES,
                ),
                "allow_in_text_input" => self.expr(site, env, ast, Some(TY_BOOL_ID)),
                _ => {
                    self.error(site, arg.syntax(), "E205", "unknown shortcut option");
                    continue;
                }
            };
            let Some(value) = value else {
                continue;
            };
            self.emit_value(site, syntax, &name, value, None);
        }
        Some(())
    }
}
