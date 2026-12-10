use std::{
    borrow::Cow,
    cell::OnceCell,
    collections::{HashMap, HashSet},
};

use fret_data::asset::AssetUri;
use fret_syntax::{
    SyntaxElement, SyntaxKind as K, SyntaxNode, SyntaxToken, TextRange,
    ast::{self, AstNode, Expr},
};

use crate::{
    SourceDiagnostic,
    diagnostics::SourceDiagnosticCode as Code,
    machine_fix::lint_edits::mark_unused,
    semantic::{
        DocumentIndex, Projection, bytes,
        index::{child, name},
    },
};

pub(crate) fn check(
    projection: &Projection<'_>,
    documents: &[Projection<'_>],
) -> Vec<SourceDiagnostic> {
    let index = projection.index;
    let root = index.parse().root();
    let visible = VisibleIndex::new(projection, documents);
    let reachable = reachable_types(index, &root, &visible);
    let mut diagnostics = Vec::new();
    for declaration in root.children() {
        check_declaration(
            index,
            &declaration,
            reachable.contains(&declaration.range()),
            &mut diagnostics,
        );
    }

    let mut locals = BindingUses {
        index,
        visible: &visible,
        scopes: vec![HashMap::new()],
        bindings: Vec::new(),
    };
    locals.visit(&root);
    diagnostics.extend(locals.bindings.into_iter().filter_map(|binding| {
        if binding.used {
            return None;
        }
        let local = text_at(index.source(), binding.range);
        let hint = match binding.form {
            BindingForm::Local => {
                format!("Prefix it with `_` (`_{local}`) or discard with `_` if intentionally unused.")
            }
            BindingForm::EventShorthand => {
                format!("For a named field, write `{local}: _{local}`. For a positional payload, discard with `_`.")
            }
        };
        let mut issue = SourceDiagnostic::warning(index, Code::UnusedBinding, binding.range, format!("Unused binding `{local}`. {hint}"))?;
        issue.fixes.extend(mark_unused(index, &root, binding.range, local, matches!(binding.form, BindingForm::EventShorthand)));
        Some(issue)
    }));
    diagnostics
}

fn check_declaration(
    index: &DocumentIndex,
    node: &SyntaxNode,
    reachable: bool,
    diagnostics: &mut Vec<SourceDiagnostic>,
) {
    let rust_api = reachable || is_api(node);
    if let Some(params) = child(node, K::TypeParams) {
        for token in identifiers(&params) {
            diagnostics.extend(acronym(index, &token));
            if rust_api {
                diagnostics.extend(keyword(index, &token));
            }
        }
    }
    let declared_name = declaration_name(node);
    if let Some(token) = declared_name.as_ref()
        && matches!(
            node.kind(),
            K::Component | K::Skin | K::Tokens | K::Struct | K::Enum | K::TypeAlias | K::Keymap
        )
    {
        diagnostics.extend(acronym(index, token));
    }
    if rust_api {
        diagnostics.extend(declared_name.and_then(|token| keyword(index, &token)));
    }
    let member_container =
        |member: &SyntaxNode| matches!(member.kind(), K::CompParams | K::ComponentBody);
    let members = node.children().flat_map(|member| {
        if member_container(&member) {
            member.children().collect::<Vec<_>>()
        } else {
            vec![member]
        }
    });
    for member in members {
        match member.kind() {
            K::EnumCase => {
                if let Some(token) = declaration_name(&member) {
                    diagnostics.extend(acronym(index, &token));
                    // Bindgen capitalizes each word. Only a single word can become `Self`.
                    if rust_api
                        && matches!(
                            token
                                .text()
                                .trim_matches(|ch: char| !ch.is_ascii_alphanumeric()),
                            "Self" | "self"
                        )
                    {
                        diagnostics.extend(keyword_collision(index, &token, "Self"));
                    }
                }
                if rust_api {
                    check_payload_fields(index, &member, diagnostics);
                }
            }
            K::Field if rust_api => {
                diagnostics.extend(surface_key(&member).and_then(|token| keyword(index, &token)));
            }
            K::Param | K::Event | K::Out if rust_api => {
                diagnostics
                    .extend(declaration_name(&member).and_then(|token| keyword(index, &token)));
                if member.kind() == K::Event {
                    check_payload_fields(index, &member, diagnostics);
                }
            }
            _ => {}
        }
    }
    if node.kind() == K::Action {
        check_payload_fields(index, node, diagnostics);
    }
}

fn check_payload_fields(
    index: &DocumentIndex,
    node: &SyntaxNode,
    diagnostics: &mut Vec<SourceDiagnostic>,
) {
    diagnostics.extend(
        ast::child::<ast::PayloadDecl>(node)
            .iter()
            .flat_map(ast::PayloadDecl::fields)
            .filter_map(|field| keyword(index, &surface_key(field.syntax())?)),
    );
}

fn reachable_types(
    index: &DocumentIndex,
    root: &SyntaxNode,
    visible: &VisibleIndex<'_>,
) -> HashSet<TextRange> {
    let mut pending: Vec<_> = root.children().filter(is_api).collect();
    let mut seen = HashSet::new();
    while let Some(declaration) = pending.pop() {
        if is_named_type(&declaration) && !seen.insert(declaration.range()) {
            continue;
        }
        let generics = child(&declaration, K::TypeParams).map(|params| {
            identifiers(&params)
                .map(|token| text_at(index.source(), token.range()))
                .collect::<HashSet<_>>()
        });
        let mut signature = vec![declaration];
        while let Some(site) = signature.pop() {
            for part in site.children() {
                match part.kind() {
                    K::TypeExpr => {
                        for ty in part.descendants().filter(|ty| ty.kind() == K::TypeExpr) {
                            if let Some(name) = name(&ty)
                                && !generics
                                    .as_ref()
                                    .is_some_and(|params| params.contains(name.as_str()))
                                && let Some(target) = visible.resolve(index.uri(), &name)
                                && target.index.uri() == index.uri()
                            {
                                pending.push(target.node.clone());
                            }
                        }
                    }
                    K::Field
                    | K::EnumCase
                    | K::PayloadDecl
                    | K::PayloadField
                    | K::Param
                    | K::Out
                    | K::Event
                    | K::FnParams
                    | K::CompParams
                    | K::ComponentBody
                    | K::FnParam => signature.push(part),
                    _ => {}
                }
            }
        }
    }
    seen
}

fn declaration_name(node: &SyntaxNode) -> Option<SyntaxToken> {
    identifiers(&child(node, K::Name)?).next()
}

fn surface_key(node: &SyntaxNode) -> Option<SyntaxToken> {
    identifiers(&child(node, K::SurfaceKey)?).next()
}

fn is_exported(node: &SyntaxNode) -> bool {
    child(node, K::PackageVisibility).is_some()
}

fn is_api(node: &SyntaxNode) -> bool {
    is_exported(node) || matches!(node.kind(), K::Extern | K::Action)
}

fn is_named_type(node: &SyntaxNode) -> bool {
    matches!(node.kind(), K::Struct | K::Enum | K::TypeAlias)
}

fn acronym(index: &DocumentIndex, token: &SyntaxToken) -> Option<SourceDiagnostic> {
    let name = token.text();
    let bytes = name.as_bytes();
    if !bytes.first().is_some_and(u8::is_ascii_uppercase) {
        return None;
    }
    let mut suggestion = String::with_capacity(name.len());
    for (i, ch) in name.char_indices() {
        let follows_uppercase = i > 0 && bytes[i - 1].is_ascii_uppercase();
        let starts_next_word = bytes.get(i + 1).is_some_and(u8::is_ascii_lowercase);
        if ch.is_ascii_uppercase() && follows_uppercase && !starts_next_word {
            suggestion.push(ch.to_ascii_lowercase());
        } else {
            suggestion.push(ch);
        }
    }
    if suggestion == name {
        return None;
    }
    SourceDiagnostic::warning(
        index,
        Code::NonStandardAcronym,
        token.range(),
        format!(
            "`{name}` uses an uppercase acronym. Use `{suggestion}` for Rust-style PascalCase."
        ),
    )
}

const RUST_2024_KEYWORDS: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern",
    "false", "fn", "for", "gen", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut",
    "pub", "ref", "return", "self", "Self", "static", "struct", "super", "trait", "true", "type",
    "unsafe", "use", "where", "while", "abstract", "become", "box", "do", "final", "macro",
    "override", "priv", "try", "typeof", "unsized", "virtual", "yield",
];

fn keyword(index: &DocumentIndex, token: &SyntaxToken) -> Option<SourceDiagnostic> {
    let name = token.text();
    RUST_2024_KEYWORDS
        .contains(&name)
        .then(|| keyword_collision(index, token, name))?
}

fn keyword_collision(
    index: &DocumentIndex,
    token: &SyntaxToken,
    name: &str,
) -> Option<SourceDiagnostic> {
    let hint = if matches!(name, "crate" | "self" | "Self" | "super") {
        "Choose a different name for Rust bindings.".into()
    } else {
        format!("Rename it to avoid `r#{name}` escaping in Rust bindings.")
    };
    SourceDiagnostic::warning(
        index,
        Code::RustKeywordCollision,
        token.range(),
        format!("`{name}` collides with a Rust 2024 keyword. {hint}"),
    )
}

pub(crate) fn filename_warning(index: &DocumentIndex) -> Option<SourceDiagnostic> {
    let filename = module_filename(index.uri())?;
    let stem = filename.strip_suffix(".fret")?;
    if stem.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && stem.split('_').all(|word| {
            !word.is_empty()
                && word
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
    {
        return None;
    }
    let mut suggestion = format!("{}.fret", snake_case(stem));
    if AssetUri::new(&suggestion).is_err() {
        suggestion.insert_str(0, "module_");
    }
    SourceDiagnostic::warning(
        index,
        Code::NonSnakeModuleFilename,
        TextRange::default(),
        format!("Module filename `{filename}` should be snake_case. Rename it to `{suggestion}`."),
    )
}

fn module_filename(uri: &str) -> Option<Cow<'_, str>> {
    if let [drive, b':', ..] = uri.as_bytes()
        && drive.is_ascii_alphabetic()
    {
        return uri[2..].rsplit(['/', '\\']).next().map(Cow::Borrowed);
    }
    let Some((scheme, tail)) = uri.split_once(':').filter(|(scheme, _)| {
        scheme
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphabetic)
            && scheme
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'.' | b'-'))
    }) else {
        return uri.rsplit(['/', '\\']).next().map(Cow::Borrowed);
    };
    let path = tail.split(['?', '#']).next()?;
    let path = if let Some(address) = path.strip_prefix("//") {
        if scheme.eq_ignore_ascii_case("asset") {
            address
        } else {
            address.split_once('/')?.1
        }
    } else {
        path.strip_prefix('/')?
    };
    decode_uri_segment(path.rsplit('/').next()?)
}

fn decode_uri_segment(segment: &str) -> Option<Cow<'_, str>> {
    if !segment.contains('%') {
        return Some(Cow::Borrowed(segment));
    }
    let mut decoded = Vec::with_capacity(segment.len());
    let mut bytes = segment.as_bytes().iter().copied();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let high = char::from(bytes.next()?).to_digit(16)?;
            let low = char::from(bytes.next()?).to_digit(16)?;
            decoded.push((high * 16 + low) as u8);
        } else {
            decoded.push(byte);
        }
    }
    let decoded = String::from_utf8(decoded).ok()?;
    (!decoded.contains(['/', '\\'])).then_some(Cow::Owned(decoded))
}

fn snake_case(stem: &str) -> String {
    let mut name = String::new();
    let bytes = stem.as_bytes();
    for (i, &byte) in bytes.iter().enumerate() {
        if !byte.is_ascii_alphanumeric() {
            continue;
        }
        let previous = i.checked_sub(1).map(|i| bytes[i]);
        if name.is_empty() && byte.is_ascii_digit() {
            name.push_str("module_");
        } else if !name.is_empty()
            && previous.is_some_and(|previous| {
                !previous.is_ascii_alphanumeric()
                    || byte.is_ascii_uppercase()
                        && (!previous.is_ascii_uppercase()
                            || bytes.get(i + 1).is_some_and(u8::is_ascii_lowercase))
            })
        {
            name.push('_');
        }
        name.push(char::from(byte.to_ascii_lowercase()));
    }
    if name.is_empty() {
        name.push_str("module");
    }
    name
}

#[derive(Clone, Copy)]
struct Declaration<'a> {
    index: &'a DocumentIndex,
    node: &'a SyntaxNode,
}

#[derive(Clone, Copy)]
struct ValueType<'a> {
    declaration: Declaration<'a>,
    list_depth: usize,
}

impl<'a> ValueType<'a> {
    fn nominal(self) -> Option<Declaration<'a>> {
        (self.list_depth == 0).then_some(self.declaration)
    }

    fn list_item(mut self) -> Option<Self> {
        self.list_depth = self.list_depth.checked_sub(1)?;
        Some(self)
    }
}

struct Module<'a> {
    index: &'a DocumentIndex,
    types: HashMap<&'a str, SyntaxNode>,
    imports: Vec<ModuleImport<'a>>,
}

impl<'a> Module<'a> {
    fn new(projection: &'a Projection<'a>) -> Self {
        let index = projection.index;
        let mut module = Self {
            index,
            types: HashMap::new(),
            imports: Vec::new(),
        };
        for node in index.parse().root().children() {
            let declarations = match node.kind() {
                K::Import | K::Reexport => {
                    module.imports.extend(ModuleImport::new(projection, &node));
                    continue;
                }
                _ if is_named_type(&node) => &mut module.types,
                _ => continue,
            };
            if let Some(token) = declaration_name(&node) {
                let name = text_at(index.source(), token.range());
                declarations.entry(name).or_insert(node);
            }
        }
        module
    }
}

struct ModuleImport<'a> {
    target: &'a str,
    exported: bool,
    selection: ImportSelection<'a>,
}

enum ImportSelection<'a> {
    Module(Option<&'a str>),
    Items(HashMap<&'a str, &'a str>),
}

impl<'a> ModuleImport<'a> {
    fn new(projection: &'a Projection<'a>, node: &SyntaxNode) -> Option<Self> {
        let path = tokens(node).find(|token| matches!(token.kind(), K::String | K::Raw))?;
        let path = fret_syntax::decode_string_literal(path.text())?;
        let target = projection.imports.get(&path)?;
        let token_text = |token: SyntaxToken| text_at(projection.index.source(), token.range());
        let selection = if let Some(list) = child(node, K::ImportList) {
            ImportSelection::Items(
                list.children()
                    .filter(|item| item.kind() == K::ImportItem)
                    .filter_map(|item| {
                        let mut names = identifiers(&item).map(token_text);
                        let original = names.next()?;
                        let alias = names.nth(1).unwrap_or(original);
                        Some((alias, original))
                    })
                    .collect(),
            )
        } else {
            ImportSelection::Module(
                identifiers(node)
                    .skip_while(|token| token.text() != "as")
                    .nth(1)
                    .map(token_text),
            )
        };
        Some(Self {
            target,
            exported: is_exported(node),
            selection,
        })
    }

    fn original_name<'n>(&'n self, visible: &'n str) -> Option<&'n str> {
        match &self.selection {
            ImportSelection::Module(None) => Some(visible),
            ImportSelection::Module(Some(prefix)) => {
                visible.strip_prefix(prefix)?.strip_prefix("::")
            }
            ImportSelection::Items(items) => items.get(visible).copied(),
        }
    }
}

struct VisibleIndex<'a> {
    modules: HashMap<&'a str, (&'a Projection<'a>, OnceCell<Module<'a>>)>,
}

impl<'a> VisibleIndex<'a> {
    fn new(projection: &'a Projection<'a>, documents: &'a [Projection<'a>]) -> Self {
        Self {
            modules: documents
                .iter()
                .chain([projection])
                .map(|doc| (doc.index.uri(), (doc, OnceCell::new())))
                .collect(),
        }
    }

    fn resolve(&self, uri: &str, name: &str) -> Option<Declaration<'_>> {
        let mut pending = vec![(uri, name, 0)];
        let mut seen = HashSet::new();
        let mut found: Option<Declaration<'_>> = None;
        while let Some((uri, name, depth)) = pending.pop() {
            // Use the asset loader's import graph bounds for editor projections as well.
            if depth == 32 || !seen.insert((uri, name)) {
                continue;
            }
            if seen.len() > 512 {
                return None;
            }
            let Some((projection, module)) = self.modules.get(uri) else {
                continue;
            };
            if !projection.index.parse().is_ok() {
                continue;
            }
            let module = module.get_or_init(|| Module::new(projection));
            if let Some(node) = module.types.get(name)
                && (depth == 0 || is_exported(node))
            {
                let declaration = Declaration {
                    index: module.index,
                    node,
                };
                if depth == 0 {
                    return Some(declaration);
                }
                if found.is_some_and(|earlier| {
                    earlier.index.uri() != uri || earlier.node.range() != node.range()
                }) {
                    return None;
                }
                found = Some(declaration);
                continue;
            }
            pending.extend(module.imports.iter().filter_map(|edge| {
                if depth > 0 && !edge.exported {
                    return None;
                }
                Some((edge.target, edge.original_name(name)?, depth + 1))
            }));
        }
        found
    }

    fn value_type(&self, uri: &str, ty: &SyntaxNode) -> Option<ValueType<'_>> {
        let index = self.modules.get(uri)?.0.index;
        let params = std::iter::successors(ty.parent(), |owner| owner.parent())
            .find_map(|owner| child(owner, K::TypeParams));
        let arguments: Vec<_> = params
            .iter()
            .flat_map(identifiers)
            .map(|token| (text_at(index.source(), token.range()), None))
            .collect();
        self.resolve_type(uri, ty, &arguments, &mut HashSet::new(), &mut 512)
    }

    fn resolve_type<'b>(
        &'b self,
        uri: &str,
        ty: &SyntaxNode,
        arguments: &[(&str, Option<ValueType<'b>>)],
        aliases: &mut HashSet<(&'b str, TextRange)>,
        budget: &mut usize,
    ) -> Option<ValueType<'b>> {
        *budget = budget.checked_sub(1)?;
        let name = name(ty)?;
        if let Some((_, ty)) = arguments.iter().find(|(parameter, _)| *parameter == name) {
            return *ty;
        }
        if name == "List" {
            let mut item =
                self.resolve_type(uri, &child(ty, K::TypeExpr)?, arguments, aliases, budget)?;
            item.list_depth += 1;
            return Some(item);
        }
        let declaration = self.resolve(uri, &name)?;
        match declaration.node.kind() {
            K::Enum | K::Struct => Some(ValueType {
                declaration,
                list_depth: 0,
            }),
            K::TypeAlias => {
                let expansion = child(declaration.node, K::TypeExpr)?;
                let mut instantiated = Vec::new();
                if let Some(params) = child(declaration.node, K::TypeParams) {
                    let mut types = ty.children().filter(|arg| arg.kind() == K::TypeExpr);
                    instantiated.extend(identifiers(&params).map(|param| {
                        let name = text_at(declaration.index.source(), param.range());
                        let argument = types
                            .next()
                            .and_then(|ty| self.resolve_type(uri, &ty, arguments, aliases, budget));
                        (name, argument)
                    }));
                }
                let owner = declaration.index.uri();
                let alias = (owner, declaration.node.range());
                if !aliases.insert(alias) {
                    return None;
                }
                let result = self.resolve_type(owner, &expansion, &instantiated, aliases, budget);
                aliases.remove(&alias);
                result
            }
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Local<'a> {
    binding: Option<usize>,
    ty: Option<ValueType<'a>>,
}

struct Binding {
    range: TextRange,
    used: bool,
    form: BindingForm,
}

enum BindingForm {
    Local,
    EventShorthand,
}

struct BindingUses<'a> {
    index: &'a DocumentIndex,
    visible: &'a VisibleIndex<'a>,
    scopes: Vec<HashMap<&'a str, Local<'a>>>,
    bindings: Vec<Binding>,
}

impl<'a> BindingUses<'a> {
    fn visit(&mut self, node: &SyntaxNode) {
        let opens_scope = matches!(
            node.kind(),
            K::Component
                | K::Node
                | K::IfNode
                | K::IfHandler
                | K::ElseNode
                | K::ElseHandler
                | K::ForNode
                | K::On
                | K::Handler
                | K::FnDecl
                | K::PureBlock
                | K::MatchNode
                | K::NodeArm
                | K::ValueArm
                | K::HandlerArm
                | K::Slot
                | K::FillSlot
        );
        if opens_scope {
            self.scopes.push(HashMap::new());
        }
        match node.kind() {
            K::ForNode => self.visit_loop(node),
            K::IfNode | K::IfHandler => self.visit_if(node),
            K::NodeArm | K::ValueArm | K::HandlerArm => self.visit_arm(node),
            K::Slot => self.visit_slot_declaration(node),
            K::CallExpr
                if unqualified_name(node).is_some_and(|token| token.text() == "input_prompt") =>
            {
                self.visit_input_prompt(node);
            }
            K::RecordField
                if node
                    .parent()
                    .is_some_and(|parent| parent.kind() == K::RecordExpr) =>
            {
                if let Some(token) = only_identifier(node) {
                    self.read(&token);
                }
                self.visit_children(node);
            }
            K::NameExpr => {
                if let Some(token) = unqualified_name(node) {
                    self.read(&token);
                }
            }
            K::Writable => {
                if let Some(token) = unqualified_name(node) {
                    self.read(&token);
                }
                self.visit_children(node);
            }
            K::DirectivePayload => {}
            _ => self.visit_children(node),
        }
        // A value declaration's initializer reads the environment before its binding.
        match node.kind() {
            K::Let => {
                if let Some(pattern) = ast::child::<ast::LetPattern>(node) {
                    self.bind_let(&pattern, self.binding_type(node));
                }
            }
            K::FnParam | K::BindField | K::FillArg => {
                if let Some(token) =
                    ast::child::<ast::LocalBind>(node).and_then(|binder| binder.identifier())
                {
                    let form = if node.kind() == K::BindField && surface_key(node).is_none() {
                        BindingForm::EventShorthand
                    } else {
                        BindingForm::Local
                    };
                    self.bind(&token, self.binding_type(node), form);
                }
            }
            K::Param | K::State | K::Computed | K::Out | K::ConstDecl | K::Extern => {
                if let Some(token) = declaration_name(node) {
                    self.define(
                        &token,
                        Local {
                            ty: self.binding_type(node),
                            binding: None,
                        },
                    );
                }
            }
            K::Consume => {
                if let Some(token) = ast::Consume::cast(node.clone())
                    .and_then(|item| item.local_name())
                    .and_then(|name| name.segments().next())
                {
                    self.define(
                        &token,
                        Local {
                            ty: self.binding_type(node),
                            binding: None,
                        },
                    );
                }
            }
            _ => {}
        }
        if opens_scope {
            self.scopes.pop();
        }
    }

    fn visit_children(&mut self, node: &SyntaxNode) {
        for child in node.children() {
            self.visit(&child);
        }
    }

    fn visit_input_prompt(&mut self, node: &SyntaxNode) {
        let mut action = false;
        for arg in node.children().filter(|arg| arg.kind() != K::Name) {
            if arg.kind() == K::RecordField {
                if !identifiers(&arg)
                    .next()
                    .is_some_and(|token| token.text() == "seat")
                {
                    self.visit(&arg);
                }
            } else if std::mem::replace(&mut action, true) {
                self.visit(&arg);
            }
        }
    }

    fn visit_if(&mut self, node: &SyntaxNode) {
        for item in node.children() {
            if let Some(condition) = ast::IfCond::cast(item.clone())
                && let Some(let_condition) = condition.let_condition()
            {
                let mut ty = None;
                if let Some(value) = let_condition.expression() {
                    self.visit(value.syntax());
                    ty = self.expression_type(value.syntax());
                }
                if let Some(pattern) = let_condition.pattern() {
                    self.bind_pattern(&pattern, ty, &mut HashSet::new());
                }
            } else {
                if matches!(item.kind(), K::ElseNode | K::ElseHandler) {
                    self.scopes.last_mut().expect("if scope").clear();
                }
                self.visit(&item);
            }
        }
    }

    fn visit_loop(&mut self, node: &SyntaxNode) {
        let Some(loop_) = ast::ForNode::cast(node.clone()) else {
            return;
        };
        let source = loop_.source();
        let item_type = source
            .as_ref()
            .and_then(ast::ForSource::iterable)
            .and_then(|input| {
                self.visit(input.syntax());
                self.expression_type(input.syntax())
                    .and_then(ValueType::list_item)
            });
        for (index, pattern) in loop_.patterns().enumerate() {
            self.bind_let(&pattern, if index == 0 { item_type } else { None });
        }
        if let Some(source) = source {
            if let Some(virtualization) = source.virtualization() {
                self.visit(virtualization.syntax());
            }
            if let Some(key) = source.key_expression() {
                self.visit(key.syntax());
            }
        }
        for directive in loop_.directives() {
            self.visit(directive.syntax());
        }
        if let Some(body) = loop_.body() {
            self.visit(body.syntax());
        }
    }

    fn bind_let(&mut self, pattern: &ast::LetPattern, ty: Option<ValueType<'a>>) {
        if let Some(token) = pattern.binder().and_then(|binder| binder.identifier()) {
            self.bind(&token, ty, BindingForm::Local);
        }
        for element in pattern.elements() {
            self.bind_let(&element, None);
        }
    }

    fn visit_arm(&mut self, node: &SyntaxNode) {
        let ty = node
            .parent()
            .and_then(ast::child::<Expr>)
            .and_then(|value| self.expression_type(value.syntax()));
        for child in node.children() {
            if let Some(pattern) = ast::Pattern::cast(child.clone()) {
                self.bind_pattern(&pattern, ty, &mut HashSet::new());
            } else {
                self.visit(&child);
            }
        }
    }

    fn bind_pattern(
        &mut self,
        pattern: &ast::Pattern,
        ty: Option<ValueType<'a>>,
        names: &mut HashSet<&'a str>,
    ) {
        for case in pattern.cases() {
            if let Some(binder) = case.binder().and_then(|binder| binder.identifier()) {
                if names.insert(text_at(self.index.source(), binder.range())) {
                    self.bind(&binder, ty, BindingForm::Local);
                }
            } else if let Some(tuple) = case.tuple() {
                for element in tuple.elements() {
                    self.bind_pattern(&element, None, names);
                }
            } else if let Some(dot) = case.dot_case() {
                let nominal = ty.and_then(ValueType::nominal);
                let variant = dot
                    .member()
                    .and_then(|member| enum_case(nominal, member.text()));
                self.bind_payload(dot.arguments(), nominal, variant, names);
            } else if let Some(variant) = case.variant() {
                let spelling = variant.syntax().text();
                if let Some((qualifier, label)) = spelling.rsplit_once("::") {
                    let nominal = self.visible.resolve(self.index.uri(), qualifier.trim());
                    let variant = enum_case(nominal, label.trim());
                    self.bind_payload(case.arguments(), nominal, variant, names);
                }
            }
        }
    }

    fn bind_payload(
        &mut self,
        args: impl Iterator<Item = ast::PatArg>,
        nominal: Option<Declaration<'a>>,
        variant: Option<SyntaxNode>,
        names: &mut HashSet<&'a str>,
    ) {
        let payload = variant.as_ref().and_then(ast::child::<ast::PayloadDecl>);
        for arg in args {
            let Some(pattern) = arg.pattern() else {
                continue;
            };
            let arg_type = payload.as_ref().and_then(|payload| {
                let ty = if let Some(key) = surface_key(arg.syntax()) {
                    payload
                        .fields()
                        .find(|field| {
                            surface_key(field.syntax())
                                .is_some_and(|field| field.text() == key.text())
                        })?
                        .type_expr()?
                } else {
                    payload.positional()?
                };
                self.visible.value_type(nominal?.index.uri(), ty.syntax())
            });
            self.bind_pattern(&pattern, arg_type, names);
        }
    }

    fn expression_type(&self, node: &SyntaxNode) -> Option<ValueType<'a>> {
        match node.kind() {
            K::NameExpr => {
                let token = unqualified_name(node)?;
                self.lookup(token.text())?.ty
            }
            K::ParenExpr => self.expression_type(&node.children().next()?),
            K::PostfixIndex => self.expression_type(&node.children().next()?)?.list_item(),
            K::PostfixField => {
                let owner = self.expression_type(&node.children().next()?)?.nominal()?;
                let key = identifiers(node).next()?;
                let field = owner.node.children().find(|node| {
                    node.kind() == K::Field
                        && identifiers(node)
                            .next()
                            .is_some_and(|field| field.text() == key.text())
                })?;
                self.visible
                    .value_type(owner.index.uri(), &child(&field, K::TypeExpr)?)
            }
            _ => None,
        }
    }

    fn visit_slot_declaration(&mut self, node: &SyntaxNode) {
        let Some(slot) = ast::Slot::cast(node.clone()) else {
            return;
        };
        for arg in slot.arguments().iter().flat_map(|args| args.arguments()) {
            if let Some(value) = arg.expression() {
                self.visit(value.syntax());
                if let Some(key) = arg.parameter().and_then(|name| name.segments().next()) {
                    self.define(
                        &key,
                        Local {
                            binding: None,
                            ty: self.expression_type(value.syntax()),
                        },
                    );
                }
            }
        }
        if let Some(body) = slot.body() {
            self.visit(body.syntax());
        }
    }

    fn binding_type(&self, node: &SyntaxNode) -> Option<ValueType<'a>> {
        if let Some(ty) = child(node, K::TypeExpr) {
            return self.visible.value_type(self.index.uri(), &ty);
        }
        self.expression_type(ast::child::<Expr>(node)?.syntax())
    }

    fn bind(&mut self, token: &SyntaxToken, ty: Option<ValueType<'a>>, form: BindingForm) {
        if token.text() == "_" {
            return;
        }
        let binding = if token.text().starts_with('_') {
            None
        } else {
            let binding = self.bindings.len();
            self.bindings.push(Binding {
                range: token.range(),
                used: false,
                form,
            });
            Some(binding)
        };
        self.define(token, Local { binding, ty });
    }

    fn define(&mut self, token: &SyntaxToken, local: Local<'a>) {
        let name = text_at(self.index.source(), token.range());
        self.scopes
            .last_mut()
            .expect("active lexical scope")
            .insert(name, local);
    }

    fn lookup(&self, name: &str) -> Option<Local<'a>> {
        self.scopes
            .iter()
            .rev()
            .find_map(|scope| scope.get(name).copied())
    }

    fn read(&mut self, token: &SyntaxToken) {
        if let Some(binding) = self.lookup(token.text()).and_then(|local| local.binding) {
            self.bindings[binding].used = true;
        }
    }
}

fn enum_case(nominal: Option<Declaration<'_>>, label: &str) -> Option<SyntaxNode> {
    let nominal = nominal?;
    nominal.node.children().find(|node| {
        node.kind() == K::EnumCase
            && declaration_name(node).is_some_and(|token| token.text() == label)
    })
}

fn text_at(source: &str, range: TextRange) -> &str {
    let span = bytes(range);
    &source[span.start..span.end]
}

fn tokens(node: &SyntaxNode) -> impl Iterator<Item = SyntaxToken> + '_ {
    node.children_with_tokens()
        .filter_map(|element| match element {
            SyntaxElement::Token(token) if !token.kind().is_trivia() => Some(token),
            _ => None,
        })
}

fn identifiers(node: &SyntaxNode) -> impl Iterator<Item = SyntaxToken> + '_ {
    tokens(node).filter(|token| token.kind() == K::Ident)
}

fn only_identifier(node: &SyntaxNode) -> Option<SyntaxToken> {
    let mut tokens = tokens(node);
    let first = tokens.next()?;
    (first.kind() == K::Ident && tokens.next().is_none()).then_some(first)
}

fn unqualified_name(node: &SyntaxNode) -> Option<SyntaxToken> {
    only_identifier(&child(node, K::Name)?)
}
