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
        index::{child, name, trimmed},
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
        actions: root
            .children()
            .filter(|item| item.kind() == K::Action)
            .filter_map(|item| declaration_name(&item))
            .map(|token| text_at(index.source(), token.range()))
            .collect(),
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
            BindingForm::UnresolvedPattern => {
                format!("If this pattern binds a value, prefix it with `_` (`_{local}`) or discard with `_`.")
            }
            BindingForm::EventShorthand => {
                format!("For a named field, write `{local}: _{local}`. For a positional payload, discard with `_`.")
            }
            BindingForm::NamedPatternField => {
                format!("Write `{local}: _` to discard the binding and keep matching the field.")
            }
        };
        let mut issue = SourceDiagnostic::warning(
            index,
            Code::UnusedBinding,
            binding.range,
            format!("Unused binding `{local}`. {hint}"),
        )?;
        if !matches!(binding.form, BindingForm::UnresolvedPattern) {
            issue.fixes.extend(mark_unused(
                index,
                &root,
                binding.range,
                local,
                !matches!(binding.form, BindingForm::Local),
            ));
        }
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
            K::Template | K::Struct | K::Enum | K::TypeAlias | K::Keymap
        )
    {
        diagnostics.extend(acronym(index, token));
    }
    if rust_api {
        diagnostics.extend(declared_name.and_then(|token| keyword(index, &token)));
    }
    for member in node.children() {
        match member.kind() {
            K::EnumCase => {
                if let Some(token) = identifiers(&member).next() {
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
                diagnostics.extend(
                    identifiers(&member)
                        .next()
                        .and_then(|token| keyword(index, &token)),
                );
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
        node.children()
            .filter(|field| field.kind() == K::PayloadField)
            .filter_map(|field| keyword(index, &identifiers(&field).next()?)),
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
                                && let Some(target) =
                                    visible.resolve(index.uri(), &name, Namespace::Type)
                                && target.index.uri() == index.uri()
                            {
                                pending.push(target.node.clone());
                            }
                        }
                    }
                    K::Field
                    | K::EnumCase
                    | K::PayloadField
                    | K::Param
                    | K::Out
                    | K::Event
                    | K::FnParams
                    | K::FnParam => signature.push(part),
                    _ => {}
                }
            }
        }
    }
    seen
}

fn declaration_name(node: &SyntaxNode) -> Option<SyntaxToken> {
    match node.kind() {
        K::Template | K::Struct | K::Enum | K::TypeAlias => {
            identifiers(&child(node, K::Name)?).next()
        }
        K::ConstDecl
        | K::ContextDecl
        | K::FnDecl
        | K::Theme
        | K::Keymap
        | K::Action
        | K::Extern
        | K::State
        | K::Computed
        | K::Param
        | K::Event
        | K::Out
        | K::Let => identifiers(node)
            .skip(usize::from(is_exported(node)) + 1)
            .find(|token| match node.kind() {
                K::Extern => !matches!(token.text(), "readonly" | "secret"),
                K::Param => token.text() != "inout",
                _ => true,
            }),
        _ => None,
    }
}

fn is_exported(node: &SyntaxNode) -> bool {
    tokens(node)
        .next()
        .is_some_and(|token| token.text() == "export")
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
enum Namespace {
    Template,
    Type,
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
    templates: HashMap<&'a str, SyntaxNode>,
    types: HashMap<&'a str, SyntaxNode>,
    imports: Vec<ModuleImport<'a>>,
}

impl<'a> Module<'a> {
    fn new(projection: &'a Projection<'a>) -> Self {
        let index = projection.index;
        let mut module = Self {
            index,
            templates: HashMap::new(),
            types: HashMap::new(),
            imports: Vec::new(),
        };
        for node in index.parse().root().children() {
            let declarations = match node.kind() {
                K::Import => {
                    module.imports.extend(ModuleImport::new(projection, &node));
                    continue;
                }
                K::Template => &mut module.templates,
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

    fn resolve(&self, uri: &str, name: &str, namespace: Namespace) -> Option<Declaration<'_>> {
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
            let declarations = match namespace {
                Namespace::Template => &module.templates,
                Namespace::Type => &module.types,
            };
            if let Some(node) = declarations.get(name)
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
        let declaration = self.resolve(uri, &name, Namespace::Type)?;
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
    UnresolvedPattern,
    EventShorthand,
    NamedPatternField,
}

struct BindingUses<'a> {
    index: &'a DocumentIndex,
    visible: &'a VisibleIndex<'a>,
    actions: HashSet<&'a str>,
    scopes: Vec<HashMap<&'a str, Local<'a>>>,
    bindings: Vec<Binding>,
}

impl<'a> BindingUses<'a> {
    fn visit(&mut self, node: &SyntaxNode) {
        let opens_scope = matches!(
            node.kind(),
            K::Template
                | K::Node
                | K::IfNode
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
        );
        if opens_scope {
            self.scopes.push(HashMap::new());
        }
        match node.kind() {
            K::Node => self.visit_node(node),
            K::ForNode => self.visit_loop(node),
            K::IfNode => self.visit_if(node),
            K::NodeArm | K::ValueArm | K::HandlerArm => self.visit_arm(node),
            K::Slot => self.visit_slot_declaration(node),
            K::EmitOp => {
                if let Some(token) = unqualified_name(node)
                    && !self.actions.contains(token.text())
                {
                    self.read(&token);
                }
                self.visit_children(node);
            }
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
                if let Some(token) = identifiers(node).next() {
                    self.read(&token);
                }
            }
            K::OpaqueTree => {}
            _ => self.visit_children(node),
        }
        // A value declaration's initializer reads the environment before its binding.
        match node.kind() {
            K::Let | K::FnParam | K::BindField => {
                let binder = match node.kind() {
                    K::Let => declaration_name(node),
                    K::FnParam => identifiers(node).next(),
                    _ => identifiers(node).last(),
                };
                if let Some(token) = binder {
                    let form = if node.kind() == K::BindField
                        && !tokens(node).any(|token| token.kind() == K::Colon)
                    {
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
                if let Some(token) = identifiers(node)
                    .skip_while(|token| token.text() != "as")
                    .nth(1)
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
        // A structural if stores both branch bodies directly on the same CST node.
        for element in node.children_with_tokens() {
            match element {
                SyntaxElement::Node(child) => self.visit(&child),
                SyntaxElement::Token(token)
                    if token.kind() == K::Ident && token.text() == "else" =>
                {
                    self.scopes.last_mut().expect("if scope").clear();
                }
                _ => {}
            }
        }
    }

    fn visit_loop(&mut self, node: &SyntaxNode) {
        let mut header = tokens(node).peekable();
        let item = header.nth(1);
        let index = header
            .next_if(|token| token.kind() == K::Comma)
            .and_then(|_| header.next());
        let mut children = node.children();
        let mut item_type = None;
        if header.next().is_some_and(|token| token.text() == "in")
            && let Some(input) = children.next()
        {
            self.visit(&input);
            item_type = self.expression_type(&input).and_then(ValueType::list_item);
        }
        if let Some(token) = item {
            self.bind(&token, item_type, BindingForm::Local);
        }
        if let Some(token) = index {
            self.bind(&token, None, BindingForm::Local);
        }
        for child in children {
            self.visit(&child);
        }
    }

    fn visit_arm(&mut self, node: &SyntaxNode) {
        let Some(owner) = node.parent() else {
            return;
        };
        // Resolve the scrutinees before any pattern binding can shadow them.
        let types: Vec<_> = owner
            .children()
            .map_while(Expr::cast)
            .map(|expr| self.expression_type(expr.syntax()))
            .collect();
        let mut names = HashSet::new();
        for child in node.children() {
            match child.kind() {
                K::Pattern => {
                    self.bind_pattern(&child, types.first().copied().flatten(), false, &mut names);
                }
                K::TuplePattern => {
                    for (pattern, ty) in child.children().zip(types.iter().copied()) {
                        self.bind_pattern(&pattern, ty, false, &mut names);
                    }
                }
                _ => self.visit(&child),
            }
        }
    }

    fn bind_pattern(
        &mut self,
        pattern: &SyntaxNode,
        ty: Option<ValueType<'a>>,
        field_shorthand: bool,
        names: &mut HashSet<&'a str>,
    ) {
        let nominal = ty.and_then(ValueType::nominal);
        for case in pattern.children().filter(|node| node.kind() == K::Case) {
            if tokens(&case).any(|token| token.kind() == K::LParen) {
                self.bind_payload(&case, nominal, names);
                continue;
            }
            let binder = unqualified_name(&case)
                .filter(|token| token.text().starts_with(|ch: char| ch.is_ascii_lowercase()))
                .or_else(|| only_identifier(&case).filter(|token| token.text().starts_with('_')));
            let Some(token) = binder else {
                continue;
            };
            if token.text() == "_" || !field_shorthand && enum_case(nominal, token.text()).is_some()
            {
                continue;
            }
            let name = text_at(self.index.source(), token.range());
            if names.insert(name) {
                let form = if field_shorthand {
                    BindingForm::NamedPatternField
                } else if ty.is_none() && child(&case, K::Name).is_some() {
                    // A bare lowercase name can be an enum case until the scrutinee is typed.
                    BindingForm::UnresolvedPattern
                } else {
                    BindingForm::Local
                };
                self.bind(&token, ty, form);
            }
        }
    }

    fn bind_payload(
        &mut self,
        case: &SyntaxNode,
        nominal: Option<Declaration<'a>>,
        names: &mut HashSet<&'a str>,
    ) {
        let Some(constructor) = name(case) else {
            return;
        };
        let (nominal, label) = if let Some((qualifier, label)) = constructor.rsplit_once("::") {
            (
                self.visible
                    .resolve(self.index.uri(), qualifier, Namespace::Type),
                label,
            )
        } else {
            (nominal, constructor.as_str())
        };
        let variant = enum_case(nominal, label);
        for arg in case.children().filter(|node| node.kind() == K::PatArg) {
            let Some(pattern) = child(&arg, K::Pattern) else {
                continue;
            };
            let explicit = identifiers(&arg).next();
            let mut cases = pattern.children();
            let shorthand = cases
                .next()
                .filter(|case| {
                    cases.next().is_none() && !tokens(case).any(|token| token.kind() == K::LParen)
                })
                .and_then(|case| unqualified_name(&case));
            let field = explicit.as_ref().or(shorthand.as_ref()).and_then(|key| {
                variant.as_ref()?.children().find(|node| {
                    node.kind() == K::PayloadField
                        && identifiers(node)
                            .next()
                            .is_some_and(|field| field.text() == key.text())
                })
            });
            let is_shorthand = explicit.is_none() && field.is_some();
            let arg_type = field.as_ref().or(variant.as_ref()).and_then(|owner| {
                self.visible
                    .value_type(nominal?.index.uri(), &child(owner, K::TypeExpr)?)
            });
            self.bind_pattern(&pattern, arg_type, is_shorthand, names);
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

    fn visit_node(&mut self, node: &SyntaxNode) {
        let Some(callee) = self.callee(self.index.uri(), node) else {
            self.visit_children(node);
            return;
        };
        let mut projected = Vec::new();
        let mut exports = None;
        for child in node.children() {
            match child.kind() {
                K::Slot => {
                    let slots = exports.get_or_insert_with(|| self.slot_exports(callee));
                    let key = slot_key(self.index, &child);
                    self.visit_slot_projection(&child, key.and_then(|key| slots.get(key)));
                }
                K::Node
                | K::IfNode
                | K::ForNode
                | K::MatchNode
                | K::Let
                | K::Provide
                | K::Consume => {
                    projected.push(child);
                }
                _ => self.visit(&child),
            }
        }
        if !projected.is_empty() {
            let slots = exports.get_or_insert_with(|| self.slot_exports(callee));
            self.scopes.push(
                slots
                    .get("default")
                    .into_iter()
                    .flatten()
                    .map(|&name| (name, Local::default()))
                    .collect(),
            );
            for child in projected {
                self.visit(&child);
            }
            self.scopes.pop();
        }
    }

    fn callee(&self, uri: &str, node: &SyntaxNode) -> Option<Declaration<'a>> {
        let tag = name(node)?;
        let short = tag.rsplit("::").next()?;
        if !short.as_bytes().first().is_some_and(u8::is_ascii_uppercase) {
            return None;
        }
        self.visible.resolve(uri, &tag, Namespace::Template)
    }

    fn slot_exports(&self, callee: Declaration<'a>) -> HashMap<&'a str, HashSet<&'a str>> {
        let mut slots: HashMap<_, HashSet<_>> = HashMap::new();
        for slot in callee
            .node
            .descendants()
            .filter(|node| node.kind() == K::Slot)
        {
            if slot
                .parent()
                .filter(|owner| owner.kind() == K::Node)
                .is_some_and(|owner| self.callee(callee.index.uri(), owner).is_some())
            {
                continue;
            }
            if let Some(key) = slot_key(callee.index, &slot) {
                slots.entry(key).or_default().extend(
                    slot_arguments(&slot)
                        .into_iter()
                        .map(|(token, _)| text_at(callee.index.source(), token.range())),
                );
            }
        }
        slots
    }

    fn visit_slot_projection(&mut self, node: &SyntaxNode, exports: Option<&HashSet<&'a str>>) {
        let aliases: HashMap<_, _> = slot_arguments(node)
            .into_iter()
            .filter_map(|(key, arg)| {
                let alias = unqualified_name(&child(&arg, K::NameExpr)?)?;
                Some((
                    text_at(self.index.source(), key.range()),
                    text_at(self.index.source(), alias.range()),
                ))
            })
            .collect();
        self.scopes.push(
            exports
                .into_iter()
                .flatten()
                .map(|&name| (aliases.get(name).copied().unwrap_or(name), Local::default()))
                .collect(),
        );
        self.visit_slot_body(node);
        self.scopes.pop();
    }

    fn visit_slot_declaration(&mut self, node: &SyntaxNode) {
        let mut exports = Vec::new();
        for (key, arg) in slot_arguments(node) {
            let ty = if let Some(value) = ast::child::<Expr>(&arg) {
                self.visit(value.syntax());
                self.expression_type(value.syntax())
            } else {
                self.read(&key);
                self.lookup(key.text()).and_then(|local| local.ty)
            };
            exports.push((key, ty));
        }
        for (name, ty) in exports {
            self.define(&name, Local { binding: None, ty });
        }
        self.visit_slot_body(node);
    }

    fn visit_slot_body(&mut self, node: &SyntaxNode) {
        for child in node.children().filter(|child| child.kind() != K::SlotArgs) {
            self.visit(&child);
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
            && identifiers(node)
                .next()
                .is_some_and(|token| token.text() == label)
    })
}

fn slot_key<'a>(index: &'a DocumentIndex, node: &SyntaxNode) -> Option<&'a str> {
    let key = child(node, K::SurfaceKey)?;
    Some(text_at(index.source(), trimmed(&key).1))
}

fn slot_arguments(node: &SyntaxNode) -> Vec<(SyntaxToken, SyntaxNode)> {
    let Some(args) = child(node, K::SlotArgs) else {
        return Vec::new();
    };
    args.children()
        .filter_map(|arg| {
            let key = identifiers(&arg).next()?;
            (!matches!(key.text(), "anchor" | "relay" | "part" | "handle")).then_some((key, arg))
        })
        .collect()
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
