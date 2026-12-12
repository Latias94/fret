#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::{
    expr::{LENGTH_PERCENT, length_bits, length_parts, scalar, text},
    types::base,
    *,
};
use crate::semver_check::ExportedTokenAbi;

type SchemaKey = (usize, u32);

pub(crate) const TEXT_STYLE_TAG: u8 = 12;
pub(crate) const IMPORTED_SCHEMA_ID: u16 = 2;

// RawTokenTables theme flags.
const DIFF_PAINT: u8 = 1;
const DIFF_METRICS: u8 = 2;
const DIFF_LAYOUT: u8 = 4;

#[derive(Debug, Default)]
pub(crate) struct TokenTables {
    pub(crate) definitions: BTreeMap<SchemaKey, TokenSchema>,
    pub(crate) imports: Vec<TokenImport>,
    pub(crate) themes: Vec<ThemeTable>,
    pub(crate) exported: BTreeMap<String, ExportedTokenAbi>,
    import_ids: BTreeMap<(SchemaKey, String), u16>,
    next_schema: u16,
}

impl TokenTables {
    pub(crate) fn import_id(&self, schema: SchemaKey, slot: &str) -> Option<u16> {
        self.import_ids.get(&(schema, slot.to_owned())).copied()
    }
}

#[derive(Debug)]
pub(crate) struct TokenSchema {
    pub(crate) id: Option<u16>,
    pub(crate) module: usize,
    pub(crate) name: String,
    pub(crate) exported: bool,
    pub(crate) fields: BTreeMap<String, TokenSlot>,
}

#[derive(Debug)]
pub(crate) struct TokenSlot {
    pub(crate) id: u16,
    pub(crate) abi: ExportedTokenAbi,
    pub(crate) ty: Ty,
    pub(crate) expr: ast::Expr,
    pub(crate) value: Option<Expr>,
}

#[derive(Debug)]
pub(crate) struct TokenImport {
    pub(crate) path: String,
    pub(crate) abi: ExportedTokenAbi,
    pub(crate) ty: Ty,
}

#[derive(Debug)]
pub(crate) struct ThemeTable {
    pub(crate) name: String,
    pub(crate) schema: SchemaKey,
    pub(crate) exported: bool,
    pub(crate) diff_mask: u8,
    pub(crate) values: BTreeMap<String, Expr>,
}

#[derive(Default)]
pub(super) struct TokenEval {
    overlay: Option<(SchemaKey, ThemeFields)>,
    values: BTreeMap<(SchemaKey, String), EvaluatedToken>,
    affected: Vec<bool>,
}

#[derive(Clone)]
struct EvaluatedToken {
    value: Expr,
    affected: bool,
}

type ThemeFields = BTreeMap<String, (usize, ast::Expr)>;

impl Checker<'_> {
    pub(super) fn collect_tokens(&mut self) {
        self.checked.tokens.next_schema =
            IMPORTED_SCHEMA_ID + u16::from(self.role == PackageRole::Mod);
        let mut themes = Vec::new();
        for module in self.active_modules.clone() {
            let Some(m) = self.program.modules.get(module) else {
                continue;
            };
            for item in m.ast.items() {
                let node = item.syntax().clone();
                if let Some(tokens) = ast::Tokens::cast(node.clone()) {
                    self.register_schema(module, &tokens, true);
                } else if let Some(theme) = ast::Theme::cast(node) {
                    themes.push((module, theme));
                }
            }
        }
        let definitions = self
            .checked
            .tokens
            .definitions
            .iter()
            .map(|(&schema, value)| (schema, value.fields.keys().cloned().collect::<Vec<_>>()))
            .collect::<Vec<_>>();
        self.token_eval = Some(TokenEval::default());
        for (schema, fields) in definitions {
            for key in fields {
                if let Some(value) = self.evaluate_token(schema, &key)
                    && let Some(schema) = self.checked.tokens.definitions.get_mut(&schema)
                    && let Some(slot) = schema.fields.get_mut(&key)
                {
                    slot.value = Some(value.value);
                }
            }
        }
        self.token_eval = None;
        for (module, theme) in themes {
            self.compile_theme(module, &theme);
        }
    }

    fn register_schema(
        &mut self,
        module: usize,
        decl: &ast::Tokens,
        owned: bool,
    ) -> Option<SchemaKey> {
        let index = (module, decl.syntax().range().start);
        if self.checked.tokens.definitions.contains_key(&index) {
            return Some(index);
        }
        let site = Site {
            module,
            scope: Scope::Token,
            owner: 0,
            pseudo: false,
        };
        let n = decl_name(decl.syntax());
        let alias = decl.alias().map(|a| name(&a));
        if matches!(n.as_str(), "view" | "env") || matches!(alias.as_deref(), Some("view" | "env"))
        {
            self.error(
                site,
                decl.syntax(),
                "E409",
                "the view and env schemas are reserved",
            );
        }
        let id = if owned {
            let id = self.checked.tokens.next_schema;
            if id > u16::from(u8::MAX) {
                self.error(
                    site,
                    decl.syntax(),
                    "W603",
                    "bundle token schema capacity exceeded",
                );
                return None;
            }
            self.checked.tokens.next_schema += 1;
            Some(id)
        } else {
            None
        };
        let public = decl.visibility().is_some_and(|v| !v.is_package());
        let mut fields = BTreeMap::new();
        walk_token_fields(
            decl.syntax(),
            "",
            &mut fields,
            &mut self.diagnostics,
            self.program.modules.get(module)?.path.as_str(),
        );
        let mut next = 0u16;
        let mut slots = BTreeMap::new();
        for (path, (type_ast, expr)) in fields {
            let Some(ty) = self.ty(site, &type_ast, &Env::default()) else {
                continue;
            };
            let text_style = type_ast.name().is_some_and(|n| name(&n) == "TextStyle");
            let Some(tag) = type_tag(&self.checked.types, ty, text_style) else {
                self.error(
                    site,
                    type_ast.syntax(),
                    "E413",
                    "token slot type is not in the frozen allowlist",
                );
                continue;
            };
            let abi = ExportedTokenAbi {
                slot_type_tag: tag,
                type_abi_hash: if tag == SLOT_TYPE_TAG_DISCRETE_ENUM {
                    let nominal = self.checked.types.get(ty)?;
                    discrete_enum_abi_hash(
                        &nominal.name,
                        nominal.members.iter().map(|(name, _)| name.as_str()),
                    )?
                } else {
                    0
                },
            };
            if public && owned && self.role == PackageRole::App {
                self.checked
                    .tokens
                    .exported
                    .insert(format!("{n}{path}"), abi);
            }
            slots.insert(
                path,
                TokenSlot {
                    id: next,
                    abi,
                    ty,
                    expr,
                    value: None,
                },
            );
            let Some(value) = next.checked_add(if text_style { 4 } else { 1 }) else {
                self.error(
                    site,
                    decl.syntax(),
                    "W603",
                    "schema exceeds 65535 physical slots",
                );
                return None;
            };
            next = value;
        }
        self.checked.tokens.definitions.insert(
            index,
            TokenSchema {
                id,
                module,
                name: n,
                exported: public,
                fields: slots,
            },
        );
        Some(index)
    }

    pub(super) fn token_query(&mut self, site: Site, ast: &ast::Query) -> Option<Expr> {
        let path = ast.path()?;
        let n = path
            .head()
            .map(|t| t.text().to_owned())
            .collect::<Vec<_>>()
            .join("::");
        let key = path
            .segments()
            .filter_map(|s| match s {
                ast::TokenSegment::Field(k) => Some(segment(&super::key(&k))),
                ast::TokenSegment::StringIndex(t) => string(t).map(|s| segment(&s)),
            })
            .collect::<String>();
        if matches!(n.as_str(), "view" | "env") {
            let mod_hdr = self.role == PackageRole::Mod
                && self.profile.allow_mod_hdr_headroom
                && matches!(site.scope, Scope::Skin | Scope::Override)
                && n == "env"
                && matches!(key.as_str(), ".hdr_headroom" | ".sdr_white_scale");
            if !site.host_allowed() && !mod_hdr {
                self.error(
                    site,
                    ast.syntax(),
                    self.static_error(site),
                    "host token is unavailable in this scope",
                );
                return None;
            }
            let (binding, slots): (u16, &[(&str, Ty)]) = if n == "view" {
                (
                    0,
                    &[
                        (".w", TY_LENGTH_ID),
                        (".h", TY_LENGTH_ID),
                        (".safe_top", TY_LENGTH_ID),
                        (".safe_bottom", TY_LENGTH_ID),
                        (".safe_start", TY_LENGTH_ID),
                        (".safe_end", TY_LENGTH_ID),
                        (".hud_scale", TY_NUMBER_ID),
                        (".text_a11y_scale", TY_NUMBER_ID),
                        (".is_rtl", TY_BOOL_ID),
                    ],
                )
            } else {
                (
                    1,
                    &[
                        (".hdr_headroom", TY_NUMBER_ID),
                        (".sdr_white_scale", TY_NUMBER_ID),
                        (".prefers_reduced_motion", TY_BOOL_ID),
                        (".prefers_high_contrast", TY_BOOL_ID),
                        (".pointer_coarse", TY_BOOL_ID),
                        (".keyboard_inset_bottom", TY_LENGTH_ID),
                    ],
                )
            };
            let Some((slot, (_, ty))) =
                slots.iter().enumerate().find(|(_, (name, _))| *name == key)
            else {
                self.error(site, ast.syntax(), "E413", "unknown built-in token slot");
                return None;
            };
            return Some(load(*ty, OP_LOAD_TOKEN, binding, u16::try_from(slot).ok()?));
        }
        let schema = self.resolve_schema(site, &n, ast.syntax())?;
        if self.token_eval.is_some() {
            let Some(token) = self.evaluate_token(schema, &key) else {
                self.error(
                    site,
                    ast.syntax(),
                    "E413",
                    format!("failed to evaluate token `${n}{key}`"),
                );
                return None;
            };
            if let Some(affected) = self.token_eval.as_mut()?.affected.last_mut() {
                *affected |= token.affected;
            }
            return Some(token.value);
        }
        let slot = self
            .checked
            .tokens
            .definitions
            .get(&schema)
            .and_then(|s| s.fields.get(&key));
        let Some(slot) = slot else {
            self.error(
                site,
                ast.syntax(),
                "E413",
                format!("unknown token slot `${n}{key}`"),
            );
            return None;
        };
        let ty = slot.ty;
        let (schema_id, slot_id) = self.token_operand(site, ast.syntax(), schema, &key)?;
        Some(load(ty, OP_LOAD_TOKEN, schema_id, slot_id))
    }

    fn resolve_schema(&mut self, site: Site, n: &str, node: &SyntaxNode) -> Option<SchemaKey> {
        let Some((module, schema)) = self
            .program
            .resolve(site.module, n)
            .and_then(|symbol| ast::Tokens::cast(symbol.node.clone()).map(|t| (symbol.module, t)))
        else {
            self.error(site, node, "E413", format!("unknown token schema `{n}`"));
            return None;
        };
        self.register_schema(module, &schema, self.active_modules.contains(&module))
    }

    fn token_operand(
        &mut self,
        site: Site,
        node: &SyntaxNode,
        schema: SchemaKey,
        key: &str,
    ) -> Option<(u16, u16)> {
        let source = self.checked.tokens.definitions.get(&schema)?;
        let slot = source.fields.get(key)?;
        if let Some(id) = source.id {
            return Some((id, slot.id));
        }
        if self.role != PackageRole::Mod || slot.abi.slot_type_tag == TEXT_STYLE_TAG {
            self.error(
                site,
                node,
                "E612",
                "this token type cannot be imported into the bundle",
            );
            return None;
        }
        let id = (schema, key.to_owned());
        if let Some(&id) = self.checked.tokens.import_ids.get(&id) {
            return Some((IMPORTED_SCHEMA_ID, id));
        }
        let index = u16::try_from(self.checked.tokens.imports.len()).ok()?;
        self.checked.tokens.imports.push(TokenImport {
            path: format!("{}{key}", source.name),
            abi: slot.abi,
            ty: slot.ty,
        });
        self.checked.tokens.import_ids.insert(id, index);
        Some((IMPORTED_SCHEMA_ID, index))
    }

    fn evaluate_token(&mut self, schema: SchemaKey, key: &str) -> Option<EvaluatedToken> {
        let cache_key = (schema, key.to_owned());
        if let Some(cached) = self.token_eval.as_ref()?.values.get(&cache_key) {
            return Some(cached.clone());
        }
        let slot = self
            .checked
            .tokens
            .definitions
            .get(&schema)?
            .fields
            .get(key)?;
        let expected = slot.ty;
        let typographic = slot.abi.slot_type_tag == TEXT_STYLE_TAG;
        let override_ = self
            .token_eval
            .as_ref()?
            .overlay
            .as_ref()
            .filter(|(s, _)| *s == schema)
            .and_then(|(_, fields)| fields.get(key))
            .cloned();
        let affected = override_.is_some();
        let (module, expr) = override_.unwrap_or_else(|| (schema.0, slot.expr.clone()));
        let site = Site {
            module,
            owner: 0,
            scope: Scope::Token,
            pseudo: false,
        };
        if self.token_active.len() >= 128
            || !self
                .token_active
                .insert((schema.0, schema.1, key.to_owned()))
        {
            self.error(
                site,
                expr.syntax(),
                "E409",
                "cyclic token expression dependency",
            );
            return None;
        }
        let syntax = expr.syntax().clone();
        self.token_eval.as_mut()?.affected.push(affected);
        let value = if typographic && let ast::Expr::Record(record) = &expr {
            self.record(site, &Env::default(), record, Some(expected), true)
        } else {
            self.expr(site, &Env::default(), expr, Some(expected))
        };
        let affected = self.token_eval.as_mut()?.affected.pop()?;
        self.token_active
            .remove(&(schema.0, schema.1, key.to_owned()));
        let value = value?;
        if !self.public(site, &syntax, &value, "a token slot", true) {
            return None;
        }
        let value = fold(value);
        if expected == TY_LENGTH_ID
            && scalar(&value).is_some_and(|b| length_parts(b).0 == LENGTH_PERCENT)
        {
            self.error(
                site,
                &syntax,
                "E413",
                "length tokens cannot use parent-relative percent units",
            );
            return None;
        }
        if !static_token_value(&value) {
            self.error(
                site,
                &syntax,
                "E413",
                "token expression requires an offline value",
            );
            return None;
        }
        let token = EvaluatedToken { value, affected };
        self.token_eval
            .as_mut()?
            .values
            .insert(cache_key, token.clone());
        Some(token)
    }

    fn compile_theme(&mut self, module: usize, theme: &ast::Theme) -> Option<()> {
        let site = Site {
            module,
            scope: Scope::Token,
            owner: 0,
            pseudo: false,
        };
        let schema_name = theme.schema().map(|name_node| name(&name_node))?;
        if matches!(schema_name.as_str(), "view" | "env") {
            self.error(
                site,
                theme.syntax(),
                "E409",
                "built-in host schemas cannot be themed",
            );
            return None;
        }
        let schema_id = self.resolve_schema(site, &schema_name, theme.syntax())?;
        let mut chain = vec![(module, theme.clone())];
        let mut seen = BTreeSet::from([(module, theme.syntax().range().start)]);
        while let Some((module, base)) =
            chain.last().and_then(|(m, t)| Some((*m, name(&t.base()?))))
        {
            let Some((m, t)) = self
                .program
                .resolve(module, &base)
                .and_then(|s| ast::Theme::cast(s.node.clone()).map(|t| (s.module, t)))
            else {
                self.error(
                    site,
                    theme.syntax(),
                    "E409",
                    format!("unknown base theme `{base}`"),
                );
                return None;
            };
            if !seen.insert((m, t.syntax().range().start)) {
                self.error(site, theme.syntax(), "E409", "cyclic theme inheritance");
                return None;
            }
            let ancestor_schema =
                self.resolve_schema(Site { module: m, ..site }, &name(&t.schema()?), t.syntax())?;
            if ancestor_schema != schema_id {
                self.error(
                    site,
                    t.syntax(),
                    "E409",
                    "theme inheritance requires the same schema",
                );
                return None;
            }
            chain.push((m, t));
        }
        let exported = theme.visibility().is_some_and(|v| !v.is_package());
        if self.role == PackageRole::Mod
            && self
                .checked
                .tokens
                .definitions
                .get(&schema_id)?
                .id
                .is_none()
            && !exported
        {
            self.error(
                site,
                theme.syntax(),
                "E507",
                "themes for host schemas must be explicitly exported by the Mod",
            );
            return None;
        }
        let keys = self
            .checked
            .tokens
            .definitions
            .get(&schema_id)?
            .fields
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        let mut overlay = BTreeMap::new();
        for (scope, t) in chain.into_iter().rev() {
            let mut fields = BTreeMap::new();
            walk_theme_fields(
                t.syntax(),
                "",
                &mut fields,
                &mut self.diagnostics,
                self.program.modules.get(scope)?.path.as_str(),
            );
            for (name, expr) in fields {
                if !keys.contains(&name) {
                    self.error(
                        Site {
                            module: scope,
                            ..site
                        },
                        expr.syntax(),
                        "E413",
                        format!("theme overrides unknown token `{name}`"),
                    );
                }
                overlay.insert(name, (scope, expr));
            }
        }
        let imported = self
            .checked
            .tokens
            .definitions
            .get(&schema_id)?
            .id
            .is_none();
        let override_keys: BTreeSet<_> = overlay.keys().cloned().collect();
        self.token_eval = Some(TokenEval {
            overlay: Some((schema_id, overlay)),
            ..TokenEval::default()
        });
        let mut values = BTreeMap::new();
        let mut diff_mask = 0;
        for key in keys {
            if imported && !override_keys.contains(&key) {
                continue;
            }
            if let Some(EvaluatedToken { value, affected }) = self.evaluate_token(schema_id, &key) {
                if imported {
                    self.token_operand(site, theme.syntax(), schema_id, &key);
                }
                let slot = self
                    .checked
                    .tokens
                    .definitions
                    .get(&schema_id)?
                    .fields
                    .get(&key)?;
                // A theme stack must replace each affected slot, even at its schema baseline.
                if affected || slot.value.as_ref() != Some(&value) {
                    diff_mask |= slot_diff_mask(slot);
                    values.insert(key, value);
                }
            }
        }
        self.token_eval = None;
        self.checked.tokens.themes.push(ThemeTable {
            name: decl_name(theme.syntax()),
            schema: schema_id,
            exported,
            diff_mask,
            values,
        });
        Some(())
    }
}

fn slot_diff_mask(slot: &TokenSlot) -> u8 {
    if slot.abi.slot_type_tag == TEXT_STYLE_TAG {
        return DIFF_PAINT | DIFF_METRICS | DIFF_LAYOUT;
    }
    match slot.ty {
        TY_SIZE_SPEC_ID | TY_TRACK_SIZE_ID => DIFF_LAYOUT,
        TY_LENGTH_ID | TY_RATIO_SCALE_ID | TY_ASSET_FONT_ID => DIFF_LAYOUT | DIFF_METRICS,
        // Scalars can reach paint, geometry (e.g. a viewport multiplier),
        // and typography (e.g. a font family or a formatted text run).
        TY_NUMBER_ID | TY_INT_ID | TY_RATIO_ID | TY_STRING_ID => {
            DIFF_PAINT | DIFF_METRICS | DIFF_LAYOUT
        }
        _ => DIFF_PAINT,
    }
}

fn type_tag(types: &Types, ty: Ty, text_style: bool) -> Option<u8> {
    Some(match ty {
        TY_COLOR_ID => 0,
        TY_LENGTH_ID => 1,
        TY_NUMBER_ID => 2,
        TY_INT_ID => 3,
        TY_RATIO_ID => 4,
        TY_RATIO_SCALE_ID => 5,
        TY_ANGLE_ID => 6,
        TY_DURATION_ID => 7,
        TY_BOOL_ID => 8,
        TY_STRING_ID => 9,
        TY_ASSET_ICON_ID | TY_ASSET_IMAGE_ID | TY_ASSET_CUE_ID | TY_ASSET_FONT_ID
        | TY_ASSET_CURSOR_ID => 10,
        _ if text_style => TEXT_STYLE_TAG,
        _ if base(ty) == ty
            && types.get(ty).is_some_and(|n| {
                n.kind == NominalTypeKind::Enum && n.members.len() == n.units.len()
            }) =>
        {
            SLOT_TYPE_TAG_DISCRETE_ENUM
        }
        _ => return None,
    })
}

fn segment(key: &str) -> String {
    if !key.is_empty()
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        format!(".{key}")
    } else {
        format!("[{key:?}]")
    }
}

fn token_key(key: ast::TokenKey) -> Option<String> {
    let t = key.spelling()?;
    if matches!(t.kind(), K::String | K::Raw) {
        string(t)
    } else {
        Some(t.text().to_owned())
    }
}

fn walk_token_fields(
    node: &SyntaxNode,
    prefix: &str,
    out: &mut BTreeMap<String, (ast::TypeExpr, ast::Expr)>,
    diagnostics: &mut Vec<CompilerDiagnostic>,
    path: &str,
) {
    for child in node.children() {
        if let Some(field) = ast::TokenField::cast(child.clone())
            && let (Some(key), Some(ty), Some(value)) = (
                field.key().and_then(token_key),
                field.type_expr(),
                field.value(),
            )
        {
            if key.is_empty()
                || out
                    .insert(format!("{prefix}{}", segment(&key)), (ty, value))
                    .is_some()
            {
                diagnostics.push(CompilerDiagnostic::error(
                    "E413",
                    path,
                    span(&child),
                    "empty or duplicate normalized token key",
                ));
            }
        } else if let Some(group) = ast::TokenGroup::cast(child)
            && let Some(key) = group.key().and_then(token_key)
        {
            if key.is_empty() {
                diagnostics.push(CompilerDiagnostic::error(
                    "E413",
                    path,
                    span(group.syntax()),
                    "empty token group key",
                ));
            }
            walk_token_fields(
                group.syntax(),
                &format!("{prefix}{}", segment(&key)),
                out,
                diagnostics,
                path,
            );
        }
    }
}

fn walk_theme_fields(
    node: &SyntaxNode,
    prefix: &str,
    out: &mut BTreeMap<String, ast::Expr>,
    diagnostics: &mut Vec<CompilerDiagnostic>,
    path: &str,
) {
    for child in node.children() {
        if let Some(field) = ast::ThemeField::cast(child.clone())
            && let (Some(key), Some(value)) = (field.key().and_then(token_key), field.value())
        {
            if key.is_empty()
                || out
                    .insert(format!("{prefix}{}", segment(&key)), value)
                    .is_some()
            {
                diagnostics.push(CompilerDiagnostic::error(
                    "E413",
                    path,
                    span(&child),
                    "empty or duplicate normalized theme key",
                ));
            }
        } else if let Some(group) = ast::ThemeGroup::cast(child)
            && let Some(key) = group.key().and_then(token_key)
        {
            if key.is_empty() {
                diagnostics.push(CompilerDiagnostic::error(
                    "E413",
                    path,
                    span(group.syntax()),
                    "empty theme group key",
                ));
            }
            walk_theme_fields(
                group.syntax(),
                &format!("{prefix}{}", segment(&key)),
                out,
                diagnostics,
                path,
            );
        }
    }
}

fn static_token_value(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Constant(_) | ExprKind::Enum { payload: None, .. } => true,
        ExprKind::Composite { slots } => slots.iter().all(|(_, e)| static_token_value(e)),
        _ => false,
    }
}

pub(crate) fn fold(mut value: Expr) -> Expr {
    match &mut value.kind {
        ExprKind::Composite { slots } => slots
            .iter_mut()
            .for_each(|(_, expr)| *expr = fold(expr.clone())),
        ExprKind::Branch { condition, yes, no } => {
            if let Some(condition) = scalar(&fold(*condition.clone())) {
                return fold(*if condition != 0 {
                    yes.clone()
                } else {
                    no.clone()
                });
            }
        }
        ExprKind::Coalesce { left, right } => {
            let left = fold(*left.clone());
            if left.ty == TY_NULL_LITERAL {
                return fold(*right.clone());
            }
            if scalar(&left).is_some() || text(&left).is_some() {
                return left;
            }
        }
        ExprKind::Binary {
            opcode,
            mode,
            left,
            right,
        } => {
            **left = fold(*left.clone());
            **right = fold(*right.clone());
            if let Some(bits) = fold_binary(value.ty, *opcode, *mode, left, right) {
                return constant(value.ty, bits);
            }
        }
        ExprKind::Apply { opcode, mode, args } => {
            args.iter_mut().for_each(|expr| *expr = fold(expr.clone()));
            if let Some(evaluated) = fold_apply(value.ty, *opcode, *mode, args) {
                return evaluated;
            }
        }
        _ => {}
    }
    value
}

pub(super) fn fold_unary(mode: u16, value: &Expr) -> Option<u64> {
    use crate::emit::dag::*;

    let bits = scalar(value)?;
    Some(match (mode, value.ty) {
        (ARITH_NOT, TY_BOOL_ID) => u64::from(bits == 0),
        (ARITH_NEG, TY_INT_ID) => (bits as i64).checked_neg()? as u64,
        (ARITH_NEG, TY_LENGTH_ID) => {
            let (tag, bits) = length_parts(bits);
            length_bits(tag, -f32::from_bits(bits))
        }
        (ARITH_NEG, TY_NUMBER_ID | TY_ANGLE_ID | TY_DURATION_ID) => {
            (-f64::from_bits(bits)).to_bits()
        }
        (ARITH_NUMBER, TY_INT_ID) => (bits as i64 as f64).to_bits(),
        (ARITH_NUMBER, TY_RATIO_ID) => bits,
        (ARITH_LENGTH_TO_SIZE | ARITH_LENGTH_TO_TRACK, TY_LENGTH_ID) => bits,
        _ => return None,
    })
}

pub(super) fn fold_apply(ty: Ty, opcode: u8, mode: u16, args: &[Expr]) -> Option<Expr> {
    use crate::emit::dag::*;

    let number = |expr: &Expr| {
        let bits = scalar(expr)?;
        match expr.ty {
            TY_INT_ID => Some(bits as i64 as f64),
            TY_NUMBER_ID | TY_RATIO_ID | TY_RATIO_SCALE_ID | TY_ANGLE_ID | TY_DURATION_ID => {
                Some(f64::from_bits(bits))
            }
            _ => None,
        }
    };
    let numeric = match (opcode, mode, args) {
        (OP_PURE_COLOR_OP, _, _) => return fold_color(mode, args, number),
        (OP_PURE_CLAMP, _, [lo, v, hi]) if ty == TY_INT_ID => {
            let result = (scalar(v)? as i64)
                .min(scalar(hi)? as i64)
                .max(scalar(lo)? as i64);
            return Some(constant(ty, result as u64));
        }
        (OP_PURE_CLAMP, _, [lo, v, hi]) => number(v)?.min(number(hi)?).max(number(lo)?),
        (OP_PURE_ARITH, ARITH_MIN | ARITH_MAX, [a, b]) if ty == TY_INT_ID => {
            let (a, b) = (scalar(a)? as i64, scalar(b)? as i64);
            return Some(constant(
                ty,
                if mode == ARITH_MIN {
                    a.min(b)
                } else {
                    a.max(b)
                } as u64,
            ));
        }
        (OP_PURE_ARITH, ARITH_MIN, [a, b]) => number(a)?.min(number(b)?),
        (OP_PURE_ARITH, ARITH_MAX, [a, b]) => number(a)?.max(number(b)?),
        (OP_PURE_ARITH, ARITH_ABS, [v]) if ty == TY_INT_ID => {
            return Some(constant(ty, (scalar(v)? as i64).checked_abs()? as u64));
        }
        (OP_PURE_ARITH, ARITH_ABS, [v]) => number(v)?.abs(),
        (OP_PURE_ARITH, ARITH_ROUND | ARITH_FLOOR | ARITH_CEIL, [v]) if ty == TY_INT_ID => {
            return Some(v.clone());
        }
        (OP_PURE_ARITH, ARITH_ROUND, [v]) => number(v)?.round(),
        (OP_PURE_ARITH, ARITH_FLOOR, [v]) => number(v)?.floor(),
        (OP_PURE_ARITH, ARITH_CEIL, [v]) => number(v)?.ceil(),
        (OP_PURE_ARITH, ARITH_RATIO, [v]) => number(v)?.clamp(0.0, 1.0),
        (OP_PURE_ARITH, ARITH_SIN, [v]) => number(v)?.sin(),
        (OP_PURE_ARITH, ARITH_COS, [v]) => number(v)?.cos(),
        (OP_PURE_ARITH, ARITH_ATAN2, [y, x]) => number(y)?.atan2(number(x)?),
        _ => return None,
    };
    numeric.is_finite().then(|| constant(ty, numeric.to_bits()))
}

fn fold_color(mode: u16, args: &[Expr], number: impl Fn(&Expr) -> Option<f64>) -> Option<Expr> {
    use crate::emit::dag::{
        COLOR_LINEAR_RGBA, COLOR_MIX, COLOR_OKLCH, COLOR_SRGBA, COLOR_WITH_ALPHA,
    };

    let rgba = |value: &Expr| match &value.kind {
        ExprKind::Constant(Constant::Color(bits)) => Some(bits.map(f32::from_bits)),
        _ => None,
    };
    let srgb = |c: f32| {
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    let lanes: [f32; 4] = match (mode, args) {
        (COLOR_LINEAR_RGBA | COLOR_SRGBA, [rgb, alpha]) => {
            let ExprKind::Composite { slots } = &rgb.kind else {
                return None;
            };
            let [(0, r), (1, g), (2, b)] = slots.as_slice() else {
                return None;
            };
            let alpha = number(alpha)?.clamp(0.0, 1.0) as f32;
            let convert = |x: f64| {
                let x = x as f32;
                if mode == COLOR_SRGBA {
                    srgb(x.clamp(0.0, 1.0))
                } else {
                    x.max(0.0)
                }
            };
            [
                convert(number(r)?) * alpha,
                convert(number(g)?) * alpha,
                convert(number(b)?) * alpha,
                alpha,
            ]
        }
        (COLOR_WITH_ALPHA, [color, alpha]) => {
            let [r, g, b, old_alpha] = rgba(color)?;
            let alpha = number(alpha)?.clamp(0.0, 1.0) as f32;
            if old_alpha > 0.0 {
                let unpremul = |c: f32| if old_alpha == 1.0 { c } else { c / old_alpha };
                [
                    unpremul(r) * alpha,
                    unpremul(g) * alpha,
                    unpremul(b) * alpha,
                    alpha,
                ]
            } else {
                [0.0, 0.0, 0.0, alpha]
            }
        }
        (COLOR_MIX, [a, b, t]) => {
            let t = number(t)?.clamp(0.0, 1.0);
            let [ar, ag, ab, aa] = rgba(a)?.map(f64::from);
            let [br, bg, bb, ba] = rgba(b)?.map(f64::from);
            let mix = |a, b| (a + (b - a) * t) as f32;
            [mix(ar, br), mix(ag, bg), mix(ab, bb), mix(aa, ba)]
        }
        (COLOR_OKLCH, [lightness, chroma, hue]) => {
            let (l, c, h) = (number(lightness)?, number(chroma)?, number(hue)?);
            let (a, b) = (c * h.cos(), c * h.sin());
            let lms_l = (l + 0.3963377774 * a + 0.2158037573 * b).powi(3);
            let lms_m = (l - 0.1055613458 * a - 0.0638541728 * b).powi(3);
            let lms_s = (l - 0.0894841775 * a - 1.2914855480 * b).powi(3);
            [
                (4.0767416621 * lms_l - 3.3077115913 * lms_m + 0.2309699292 * lms_s).max(0.0)
                    as f32,
                (-1.2684380046 * lms_l + 2.6097574011 * lms_m - 0.3413193965 * lms_s).max(0.0)
                    as f32,
                (-0.0041960863 * lms_l - 0.7034186147 * lms_m + 1.7076147010 * lms_s).max(0.0)
                    as f32,
                1.0,
            ]
        }
        _ => return None,
    };
    lanes.into_iter().all(f32::is_finite).then(|| Expr {
        ty: TY_COLOR_ID,
        kind: ExprKind::Constant(Constant::Color(lanes.map(f32::to_bits))),
    })
}

pub(super) fn fold_binary(
    out: Ty,
    opcode: u8,
    mode: u16,
    left: &Expr,
    right: &Expr,
) -> Option<u64> {
    use crate::emit::dag::{
        ARITH_ADD, ARITH_DIV, ARITH_GE, ARITH_GT, ARITH_LE, ARITH_LT, ARITH_MUL, ARITH_REM,
        ARITH_SUB,
    };

    let (a, b) = (scalar(left)?, scalar(right)?);
    if opcode == OP_EQ_NE_CMP {
        return Some(u64::from((a == b) != (mode == 1)));
    }
    if opcode != OP_PURE_ARITH {
        return None;
    }
    if out == TY_INT_ID && left.ty == TY_INT_ID && right.ty == TY_INT_ID {
        return Some(match mode {
            ARITH_ADD => (a as i64).checked_add(b as i64)?,
            ARITH_SUB => (a as i64).checked_sub(b as i64)?,
            ARITH_MUL => (a as i64).checked_mul(b as i64)?,
            ARITH_REM => (a as i64).checked_rem(b as i64)?,
            _ => return None,
        } as u64);
    }
    if left.ty == TY_U64_ID && right.ty == TY_U64_ID {
        return Some(match mode {
            ARITH_ADD => a.checked_add(b)?,
            ARITH_SUB => a.checked_sub(b)?,
            ARITH_MUL => a.checked_mul(b)?,
            ARITH_DIV => a.checked_div(b)?,
            ARITH_REM => a.checked_rem(b)?,
            ARITH_LT => u64::from(a < b),
            ARITH_LE => u64::from(a <= b),
            ARITH_GT => u64::from(a > b),
            ARITH_GE => u64::from(a >= b),
            _ => return None,
        });
    }
    if out == TY_BOOL_ID && left.ty == TY_INT_ID && right.ty == TY_INT_ID {
        let (a, b) = (a as i64, b as i64);
        return Some(u64::from(match mode {
            ARITH_LT => a < b,
            ARITH_LE => a <= b,
            ARITH_GT => a > b,
            ARITH_GE => a >= b,
            _ => return None,
        }));
    }
    let (ax, bx) = if matches!(left.ty, TY_LENGTH_ID) && matches!(right.ty, TY_LENGTH_ID) {
        let (atag, ax) = length_parts(a);
        let (btag, bx) = length_parts(b);
        if atag != btag {
            return None;
        }
        let (x, y) = (f32::from_bits(ax), f32::from_bits(bx));
        if out == TY_LENGTH_ID && matches!(mode, ARITH_ADD | ARITH_SUB) {
            let value = if mode == ARITH_ADD { x + y } else { x - y };
            return value.is_finite().then(|| length_bits(atag, value));
        }
        (f64::from(x), f64::from(y))
    } else if out == TY_LENGTH_ID {
        let (len, number, tag) = if left.ty == TY_LENGTH_ID {
            (a, b, right.ty)
        } else {
            (b, a, left.ty)
        };
        let (unit, size) = length_parts(len);
        let num = if tag == TY_INT_ID {
            number as i64 as f64
        } else {
            f64::from_bits(number)
        };
        let size = f32::from_bits(size);
        let v = match mode {
            ARITH_MUL => size * num as f32,
            ARITH_DIV if left.ty == TY_LENGTH_ID => size / num as f32,
            _ => return None,
        };
        return v.is_finite().then(|| length_bits(unit, v));
    } else {
        (
            if left.ty == TY_INT_ID {
                a as i64 as f64
            } else {
                f64::from_bits(a)
            },
            if right.ty == TY_INT_ID {
                b as i64 as f64
            } else {
                f64::from_bits(b)
            },
        )
    };
    if out == TY_BOOL_ID {
        return Some(u64::from(match mode {
            ARITH_LT => ax < bx,
            ARITH_LE => ax <= bx,
            ARITH_GT => ax > bx,
            ARITH_GE => ax >= bx,
            _ => return None,
        }));
    }
    let val = match mode {
        ARITH_ADD => ax + bx,
        ARITH_SUB => ax - bx,
        ARITH_MUL => ax * bx,
        ARITH_DIV => ax / bx,
        ARITH_REM => ax % bx,
        _ => return None,
    };
    val.is_finite().then(|| val.to_bits())
}
