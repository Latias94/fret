//! Type hints and runtime value layouts for built-in properties.

use fret_loader::schema::{
    BorderStyleKeyword, border_edge_record, insets_record, split_scope_record, text_shadow_record,
};

use super::*;

#[derive(Clone, Copy)]
enum RecordLayout {
    Insets,
    TextShadow,
    SplitScope,
    Border,
}

impl RecordLayout {
    fn of(property: &str) -> Option<Self> {
        Some(match property {
            "pad" | "padding" | "margin" | "inset" | "hit_slop" => Self::Insets,
            "text_shadow" => Self::TextShadow,
            "split_scope" => Self::SplitScope,
            "border" | "border_start" | "border_end" | "border_top" | "border_bottom" => {
                Self::Border
            }
            _ => return None,
        })
    }

    fn input_fields(self) -> &'static [&'static str] {
        match self {
            Self::Insets => insets_record::ALL_FIELDS,
            Self::TextShadow => text_shadow_record::FIELDS,
            Self::SplitScope => split_scope_record::FIELDS,
            Self::Border => border_edge_record::FIELDS,
        }
    }

    fn hint(self, field: &str) -> Option<Ty> {
        if !self.input_fields().contains(&field)
            || matches!(self, Self::SplitScope)
                && matches!(
                    field,
                    "min_ratio" | "max_ratio" | "tab_min_width" | "tolerance"
                )
        {
            return None;
        }
        Some(match (self, field) {
            (Self::Border, "color") => nullable(TY_COLOR_ID),
            (Self::Border, "style") => nullable(TY_U64_ID),
            (Self::Border, "width") => nullable(TY_LENGTH_ID),
            (Self::TextShadow, "color") => TY_COLOR_ID,
            (Self::SplitScope, "ratio") => TY_RATIO_ID,
            _ => TY_LENGTH_ID,
        })
    }
}

impl Checker<'_> {
    pub(in crate::typecheck) fn ratio_scalar_expr(
        &mut self,
        site: Site,
        env: &Env,
        ast: ast::Expr,
        admits_null: bool,
    ) -> Option<Expr> {
        let ty = if admits_null {
            nullable(TY_NUMBER_ID)
        } else {
            TY_NUMBER_ID
        };
        self.contextual_expr(site, env, ast, Some(ExprHint::RatioScalar(ty)))
    }

    pub(in crate::typecheck) fn property_expr(
        &mut self,
        site: Site,
        env: &Env,
        n: &str,
        ast: ast::Expr,
        hint: Option<Ty>,
        restrict: bool,
    ) -> Option<Expr> {
        let node = ast.syntax().clone();
        let hint = if n == "clip_path" {
            let point = self.checked.types.tuple([TY_LENGTH_ID, TY_LENGTH_ID]);
            let point = self.type_result(point, site, &node)?;
            let polygon = self.checked.types.list(point);
            Some(nullable(self.type_result(polygon, site, &node)?))
        } else if n == "view_box" {
            let rect = self.checked.types.tuple([TY_NUMBER_ID; 4]);
            Some(self.type_result(rect, site, &node)?)
        } else {
            hint.or_else(|| property_type(n))
        };
        // Check the taint of the assembled value as well as its leaves. This
        // includes composite style sinks such as transform and background image.
        let value = match (n, structure::ungroup(ast)?) {
            (_, ast::Expr::Record(record)) if let Some(layout) = RecordLayout::of(n) => {
                self.property_record(site, env, &record, layout, restrict)?
            }
            ("box_shadow", ast::Expr::Record(record)) => {
                let fields = self.record_fields(site, env, &record, restrict, |name| {
                    (name == "inset").then_some(TY_BOOL_ID)
                })?;
                self.finish_record(site, &node, None, None, fields)?
            }
            (_, ast::Expr::Record(record)) => {
                let value = self.record(site, env, &record, hint, restrict)?;
                match hint {
                    Some(ty) => self.assign(site, &node, value, ty)?,
                    None => value,
                }
            }
            ("opacity" | "visible_ratio" | "radial_fill", ast) => self.contextual_expr(
                site,
                env,
                ast,
                Some(ExprHint::RatioScalar(hint.unwrap_or(TY_NUMBER_ID))),
            )?,
            ("pivot", ast::Expr::Tuple(tuple)) => {
                let values = tuple
                    .elements()
                    .map(|item| {
                        self.contextual_expr(
                            site,
                            env,
                            item,
                            Some(ExprHint::RatioScalar(TY_NUMBER_ID)),
                        )
                    })
                    .collect::<Option<Vec<_>>>()?;
                if values.len() != 2 {
                    self.error(site, &node, "E205", "pivot requires two scalar coordinates");
                    return None;
                }
                self.composite(site, &node, NominalTypeKind::Tuple, values)?
            }
            ("cursor", ast::Expr::Literal(literal)) => {
                let value = self.literal(site, &literal, None)?;
                if let Some(path) = text(&value)
                    && !nodes::builtin_property_keywords(n)?.contains(&path)
                {
                    let id = self.asset(site, &node, path, TY_ASSET_CURSOR_ID)?;
                    constant(TY_ASSET_CURSOR_ID, u64::from(id))
                } else {
                    value
                }
            }
            (_, ast) => self.expr(site, env, ast, hint)?,
        };
        if restrict && !self.public(site, &node, &value, n, true) {
            return None;
        }
        let value = if n == "box_shadow" && value.ty != TY_NULL_LITERAL {
            self.box_shadow(site, &node, value)?
        } else {
            value
        };
        if n == "font_family"
            && let Some(family) = text(&value)
        {
            self.font(site, &node, family)?;
        }
        if n == "lang"
            && let Some(locale) = text(&value)
        {
            self.locale(site, &node, locale)?;
        }
        if matches!(n, "aspect_ratio" | "max_lines")
            && unpack_number(&value).is_some_and(|x| x <= 0.0)
        {
            self.error(
                site,
                &node,
                "E205",
                format!("{n} requires a positive number"),
            );
        }
        let integer_range = match n {
            "caret_blink_ms" => Some(0..=i64::from(u32::MAX)),
            "max_length" => Some(0..=i64::MAX),
            _ => None,
        };
        if let Some(range) = integer_range
            && (value.ty & !NULLABLE_TYPE_BIT == TY_INT_ID)
            && scalar(&value).is_some_and(|bits| !range.contains(&(bits as i64)))
        {
            self.error(
                site,
                &node,
                "E205",
                format!("{n} is outside its integer range"),
            );
        }
        let analysis = self.static_values();
        let invalid_placement = matches!(n, "grid_col" | "grid_row" | "col_span" | "row_span")
            && analysis.origins(&value).flatten().any(|value| {
                base(value.ty) == TY_INT_ID
                    && analysis
                        .scalar_origin(value)
                        .is_some_and(|bits| !(1..=MAX_GRID_TRACKS as i64).contains(&(bits as i64)))
            });
        if invalid_placement {
            self.error(site, &node, "E309", format!("`{n}` must be in 1..=64"));
        }
        if let Some(cases) = nodes::builtin_property_keywords(n) {
            self.property_keyword(
                site,
                &node,
                n,
                &value,
                cases,
                matches!(n, "aria_current" | "pixel_snap") || hint.is_some_and(optional),
            );
        }
        if n == "letter_spacing" {
            self.non_percent_length(site, &node, &value)?;
        }
        if self.role == PackageRole::Mod {
            let folded = tokens::fold(value.clone());
            self.check_mod_property(site, &node, n, &folded);
            if matches!(
                n,
                "backdrop_blur" | "box_shadow" | "isolation" | "blend_mode"
            ) {
                return Some(folded);
            }
        }
        Some(value)
    }

    fn property_keyword(
        &mut self,
        site: Site,
        node: &SyntaxNode,
        n: &str,
        value: &Expr,
        cases: &[&str],
        allows_null: bool,
    ) {
        let allows_string = matches!(
            n,
            "nine_slice_x" | "nine_slice_y" | "visible_chars_mode" | "cursor"
        );
        let allows_bool = matches!(n, "aria_current" | "focusable" | "pixel_snap" | "truncate");
        let valid_type = (allows_null || !optional(value.ty))
            && match base(value.ty) {
                TY_U64_ID => true,
                TY_BOOL_ID => allows_bool,
                TY_STRING_ID => allows_string,
                TY_ASSET_CURSOR_ID => n == "cursor",
                TY_NULL_BASE_ID => allows_null,
                _ => false,
            };
        let analysis = self.static_values();
        let invalid_origin =
            analysis
                .origins(value)
                .flatten()
                .any(|origin| match base(origin.ty) {
                    TY_U64_ID => analysis.scalar_origin(origin).is_some_and(|bits| {
                        !cases.iter().any(|case| bits == blake3_64(case.as_bytes()))
                    }),
                    TY_STRING_ID if allows_string && n != "cursor" => {
                        text(origin).is_some_and(|raw| {
                            let normalized = raw.replace('-', "_");
                            !cases.iter().any(|case| *case == normalized)
                        })
                    }
                    _ => false,
                });
        if !valid_type || invalid_origin {
            let suggestion = std::iter::once(node.clone())
                .chain(node.descendants())
                .filter_map(ast::DotEnum::cast)
                .filter_map(|dot| dot.member())
                .map(|tok| tok.text().to_owned())
                .find(|text| !cases.contains(&text.as_str()))
                .and_then(|bad| closest_keyword(&bad, cases));
            let message = if n == "display" {
                "display expects .auto, .none or .contents".to_owned()
            } else if n == "border_style" {
                "border_style expects .solid or .dashed".to_owned()
            } else if let Some(hint) = suggestion {
                format!("invalid `{n}` value; did you mean `.{hint}`?")
            } else if cases.len() <= 8 {
                let list = cases
                    .iter()
                    .map(|case| format!(".{case}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("`{n}` expects one of {list}")
            } else {
                format!("invalid `{n}` keyword value")
            };
            self.error(site, node, "E205", message);
        }
    }

    fn property_record(
        &mut self,
        site: Site,
        env: &Env,
        record: &ast::RecordExpr,
        layout: RecordLayout,
        restrict: bool,
    ) -> Option<Expr> {
        let node = record.syntax();
        for field in record.items().filter_map(|entry| match entry {
            ast::RecordEntry::Field(field) => field.key(),
            ast::RecordEntry::Spread(_) => None,
        }) {
            let name = key(&field);
            if layout.hint(&name).is_none() {
                self.error(
                    site,
                    field.syntax(),
                    "E205",
                    format!("unknown record field `{name}`"),
                );
                return None;
            }
        }
        let mut fields =
            self.record_fields(site, env, record, restrict, |name| layout.hint(name))?;
        for (name, value) in &mut fields {
            let Some(ty) = layout.hint(name) else {
                self.error(site, node, "E205", format!("unknown record field `{name}`"));
                return None;
            };
            *value = self.assign(site, node, value.clone(), ty)?;
        }
        let zero = || constant(TY_LENGTH_ID, length_bits(LEN_TAG_PX, 0.0));
        let null = || constant(TY_NULL_LITERAL, 0);
        let default_ratio = || constant(TY_RATIO_ID, 0.5_f64.to_bits());
        let slots = match layout {
            RecordLayout::Insets => {
                use insets_record::*;
                let x = fields.remove("x");
                let y = fields.remove("y");
                let mut slots = [("", zero()), ("", zero()), ("", zero()), ("", zero())];
                slots[BOTTOM] = (
                    "bottom",
                    fields
                        .remove("bottom")
                        .or_else(|| y.clone())
                        .unwrap_or_else(zero),
                );
                slots[END] = (
                    "end",
                    fields
                        .remove("end")
                        .or_else(|| fields.remove("right"))
                        .or_else(|| x.clone())
                        .unwrap_or_else(zero),
                );
                slots[START] = (
                    "start",
                    fields
                        .remove("start")
                        .or_else(|| fields.remove("left"))
                        .or(x)
                        .unwrap_or_else(zero),
                );
                slots[TOP] = ("top", fields.remove("top").or(y).unwrap_or_else(zero));
                Vec::from(slots)
            }
            RecordLayout::TextShadow => {
                use text_shadow_record::*;
                let mut slots = [("", zero()), ("", zero()), ("", zero()), ("", zero())];
                let color = fields.remove("color");
                let x = fields.remove("x").or_else(|| fields.remove("offset_x"));
                let y = fields.remove("y").or_else(|| fields.remove("offset_y"));
                let (Some(color), Some(x), Some(y)) = (color, x, y) else {
                    self.error(
                        site,
                        node,
                        "E205",
                        "text_shadow requires color and both offsets",
                    );
                    return None;
                };
                slots[BLUR_4] = ("blur", fields.remove("blur").unwrap_or_else(zero));
                slots[COLOR_4] = ("color", color);
                slots[X_4] = ("x", x);
                slots[Y_4] = ("y", y);
                Vec::from(slots)
            }
            RecordLayout::SplitScope => {
                use split_scope_record::*;
                let mut slots = std::array::from_fn::<_, CANONICAL_LEN, _>(|_| ("", zero()));
                slots[LEAF_MIN] = ("leaf_min", fields.remove("leaf_min").unwrap_or_else(zero));
                slots[MAX_SPLIT] = (
                    "max_split",
                    fields
                        .remove("max_split")
                        .or_else(|| fields.remove("max"))
                        .unwrap_or_else(|| {
                            constant(TY_LENGTH_ID, length_bits(LEN_TAG_PX, f32::MAX))
                        }),
                );
                slots[MIN_FIELD] = ("min_field", fields.remove("min_field").unwrap_or_else(zero));
                slots[MIN_SPLIT] = (
                    "min_split",
                    fields
                        .remove("min_split")
                        .or_else(|| fields.remove("min"))
                        .unwrap_or_else(zero),
                );
                slots[RATIO] = (
                    "ratio",
                    fields.remove("ratio").unwrap_or_else(default_ratio),
                );
                Vec::from(slots)
            }
            RecordLayout::Border => {
                use border_edge_record::*;
                let mut slots = std::array::from_fn::<_, CANONICAL_LEN, _>(|_| ("", null()));
                slots[COLOR] = ("color", fields.remove("color").unwrap_or_else(null));
                let style = fields.remove("style").unwrap_or_else(null);
                self.property_keyword(
                    site,
                    node,
                    "border_style",
                    &style,
                    BorderStyleKeyword::NAMES,
                    true,
                );
                slots[STYLE] = ("style", style);
                slots[WIDTH] = ("width", fields.remove("width").unwrap_or_else(null));
                Vec::from(slots)
            }
        };
        let members = slots
            .iter()
            .map(|(name, _)| Some(((*name).to_owned(), layout.hint(name)?)))
            .collect::<Option<Vec<_>>>()?;
        let ty = self
            .checked
            .types
            .anonymous(NominalTypeKind::Struct, members);
        let ty = self.type_result(ty, site, node)?;
        self.slotted(
            site,
            node,
            ty,
            slots.into_iter().map(|(_, value)| value).collect(),
        )
    }

    fn box_shadow(&mut self, site: Site, node: &SyntaxNode, value: Expr) -> Option<Expr> {
        const FIELDS: [(&str, Ty); 6] = [
            ("blur", TY_LENGTH_ID),
            ("color", TY_COLOR_ID),
            ("inset", TY_BOOL_ID),
            ("offset_x", TY_LENGTH_ID),
            ("offset_y", TY_LENGTH_ID),
            ("spread", TY_LENGTH_ID),
        ];
        let present = if optional(value.ty) {
            unary(base(value.ty), OP_UNWRAP_OPT, 0, value.clone())
        } else {
            value.clone()
        };
        let members = self
            .checked
            .types
            .get(present.ty)
            .filter(|nominal| nominal.kind == NominalTypeKind::Struct)
            .map(|nominal| nominal.members.clone());
        let Some(members) = members else {
            self.error(
                site,
                node,
                "E205",
                "box_shadow expects a shadow record or null",
            );
            return None;
        };
        if let Some((name, _)) = members
            .iter()
            .find(|(name, _)| !FIELDS.iter().any(|(allowed, _)| name == allowed))
        {
            self.error(site, node, "E205", format!("unknown shadow field `{name}`"));
            return None;
        }
        let mut fields = Vec::with_capacity(FIELDS.len());
        for (name, expected) in FIELDS {
            let field = if let Some((index, (_, ty))) = members
                .iter()
                .enumerate()
                .find(|(_, (field, _))| field == name)
            {
                let index = u16::try_from(index).ok()?;
                if let ExprKind::Composite { slots } = &present.kind {
                    slots.iter().find(|(slot, _)| *slot == index)?.1.clone()
                } else {
                    Expr {
                        ty: *ty,
                        kind: ExprKind::Field {
                            receiver: Box::new(present.clone()),
                            index,
                            optional: false,
                        },
                    }
                }
            } else {
                match name {
                    "color" => {
                        self.error(site, node, "E205", "box_shadow requires a color");
                        return None;
                    }
                    "inset" => constant(TY_BOOL_ID, 0),
                    _ => constant(TY_LENGTH_ID, length_bits(LEN_TAG_PX, 0.0)),
                }
            };
            fields.push(self.assign(site, node, field, expected)?);
        }
        let ty = self.checked.types.anonymous(
            NominalTypeKind::Struct,
            FIELDS
                .iter()
                .map(|(name, ty)| ((*name).into(), *ty))
                .collect(),
        );
        let ty = self.type_result(ty, site, node)?;
        let shadow = self.slotted(site, node, ty, fields)?;
        Some(if optional(value.ty) {
            branch(
                nullable(ty),
                unary(TY_BOOL_ID, OP_IS_NULL, 0, value),
                constant(TY_NULL_LITERAL, 0),
                shadow,
            )
        } else {
            shadow
        })
    }
}

fn closest_keyword<'a>(input: &str, cases: &[&'a str]) -> Option<&'a str> {
    if let Some(&suffix_match) = cases.iter().find(|&&case| {
        case.ends_with(input)
            && case
                .strip_suffix(input)
                .is_some_and(|prefix| prefix.ends_with('_'))
    }) {
        return Some(suffix_match);
    }
    let a = input.as_bytes();
    let mut best: Option<(usize, &'a str)> = None;
    for &case in cases {
        let b = case.as_bytes();
        if a.len().abs_diff(b.len()) > 2 {
            continue;
        }
        let mut prev: Vec<usize> = (0..=b.len()).collect();
        let mut curr = vec![0usize; b.len() + 1];
        for (i, &ca) in a.iter().enumerate() {
            curr[0] = i + 1;
            for (j, &cb) in b.iter().enumerate() {
                let cost = usize::from(ca != cb);
                curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
            }
            std::mem::swap(&mut prev, &mut curr);
        }
        let distance = prev[b.len()];
        if distance <= 2 && best.is_none_or(|(best_dist, _)| distance < best_dist) {
            best = Some((distance, case));
        }
    }
    best.map(|(_, case)| case)
}

pub(in crate::typecheck) fn property_type(n: &str) -> Option<Ty> {
    Some(match n {
        "w" | "h" | "size" | "len" => TY_SIZE_SPEC_ID,
        "padding"
        | "pad"
        | "pad_x"
        | "pad_y"
        | "pad_start"
        | "pad_end"
        | "pad_top"
        | "pad_bottom"
        | "gap"
        | "gap_x"
        | "gap_y"
        | "width"
        | "height"
        | "radius"
        | "offset"
        | "offset_x"
        | "offset_y"
        | "spread"
        | "font_size"
        | "letter_spacing"
        | "extent"
        | "min"
        | "max"
        | "blur"
        | "backdrop_blur"
        | "margin"
        | "margin_x"
        | "margin_y"
        | "margin_start"
        | "margin_end"
        | "margin_top"
        | "margin_bottom"
        | "inset"
        | "inset_start"
        | "inset_end"
        | "inset_top"
        | "inset_bottom"
        | "row_gap"
        | "column_gap"
        | "border_width"
        | "border_x_width"
        | "border_y_width"
        | "border_start_width"
        | "border_end_width"
        | "border_left_width"
        | "border_right_width"
        | "border_top_width"
        | "border_bottom_width"
        | "radius_top_start"
        | "radius_top_end"
        | "radius_bottom_start"
        | "radius_bottom_end"
        | "hit_slop"
        | "x"
        | "y" => TY_LENGTH_ID,
        "color" | "border_color" | "tint" | "fill" => TY_COLOR_ID,
        "fallback_color" => nullable(TY_COLOR_ID),
        "font_weight" | "max_lines" | "iterations_count" | "grid_col" | "grid_row" | "col_span"
        | "row_span" | "max_length" => TY_INT_ID,
        "caret_blink_ms" | "visible_chars" => nullable(TY_INT_ID),
        "aspect_ratio" | "visible_ratio" | "radial_fill" | "backdrop_saturation" => {
            nullable(TY_NUMBER_ID)
        }
        "opacity" | "scale" | "scale_x" | "scale_y" | "inset_scale" | "origin_x" | "origin_y" => {
            TY_NUMBER_ID
        }
        "ratio" => TY_RATIO_ID,
        "line_height" => TY_RATIO_SCALE_ID,
        "rotate" | "radial_start_angle" => TY_ANGLE_ID,
        "font_family" => TY_STRING_ID,
        "path" => nullable(TY_STRING_ID),
        "lang" | "text_effect" | "color_matrix" | "filter" => nullable(TY_STRING_ID),
        "duration" | "delay" => TY_DURATION_ID,
        "src" => TY_ASSET_IMAGE_ID,
        "fallback_texture" => nullable(TY_ASSET_IMAGE_ID),
        "wrap"
        | "reverse"
        | "cross_stretch"
        | "selectable"
        | "remember"
        | "select_all_on_focus"
        | "deselect_on_focus_loss"
        | "middle_mouse_paste"
        | "primary_enter_submit"
        | "clear_on_escape"
        | "omit_center"
        | "radial_clockwise"
        | "mirror_rtl" => TY_BOOL_ID,
        "ime_purpose" | "input_mode" | "enter_key_hint" | "a11y" | "role" | "a11y_role"
        | "a11y_live" | "aria_live" | "bg_clip" | "border_style" => TY_U64_ID,
        "a11y_label"
        | "aria_label"
        | "a11y_description"
        | "aria_description"
        | "a11y_keyshortcuts"
        | "aria_keyshortcuts"
        | "aria_roledescription" => nullable(TY_STRING_ID),
        "aria_hidden" | "aria_invalid" | "a11y_invalid" | "aria_busy" => TY_BOOL_ID,
        "aria_expanded" | "aria_required" => nullable(TY_BOOL_ID),
        "aria_errormessage" | "aria_orientation" | "aria_sort" | "forward_focus" | "clear_text" => {
            nullable(TY_U64_ID)
        }
        "touch_action" | "safe_area" | "fill_rule" | "stroke_linecap" | "stroke_linejoin" => {
            TY_U64_ID
        }
        "stroke_width" => TY_LENGTH_ID,
        _ => return None,
    })
}
