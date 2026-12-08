use std::collections::{BTreeMap, BTreeSet, HashMap};

use fret_data::{
    BlueprintNode, SourceSpan, SymbolKind, UiBlueprint, VisibleBinding,
    schema::{Members, Type, TypeGraph, TypeId},
};

use super::{authored_type, child_named};
use crate::{paths::span_key, type_identifier};

pub(super) struct Definition<'a> {
    pub node: &'a BlueprintNode,
    pub names: Vec<&'a str>,
    pub ident: String,
    pub rust: String,
    pub parameters: Vec<&'a str>,
    pub linked: Option<TypeId>,
}

#[derive(Clone)]
pub(super) enum TypeRef<'a> {
    Parameter(&'a str),
    Definition(usize, Vec<Self>),
    Builtin(&'a str, Vec<Self>),
    Nullable(Box<Self>),
}

impl<'a> TypeRef<'a> {
    pub fn collect_parameters(&self, parameters: &mut BTreeSet<&'a str>) {
        match self {
            Self::Parameter(name) => {
                parameters.insert(name);
            }
            Self::Definition(_, args) | Self::Builtin(_, args) => {
                for argument in args {
                    argument.collect_parameters(parameters);
                }
            }
            Self::Nullable(inner) => inner.collect_parameters(parameters),
        }
    }
}

pub(super) type Arguments<'a> = BTreeMap<&'a str, TypeRef<'a>>;

pub(super) struct Definitions<'a> {
    pub items: Vec<Definition<'a>>,
    pub nominals: HashMap<TypeId, usize>,
    pub instances: HashMap<TypeId, TypeRef<'a>>,
    scopes: HashMap<(u32, &'a str), usize>,
    nullable_parameters: HashMap<usize, BTreeSet<&'a str>>,
}

impl<'a> Definitions<'a> {
    pub fn new(
        blueprint: &'a UiBlueprint,
        graph: &TypeGraph,
        root: &[(VisibleBinding<'a>, &'a BlueprintNode)],
    ) -> Self {
        let mut items = Vec::new();
        let mut nominals = HashMap::new();
        let mut physical = HashMap::new();
        let mut by_span = HashMap::new();
        for node in blueprint
            .declarations
            .iter()
            .filter(|node| matches!(node.tag.as_str(), "@enum" | "@struct" | "@alias"))
        {
            let span = node.span;
            let linked = (node.tag != "@alias")
                .then(|| graph.declaration_type(span))
                .flatten();
            let Some(name) = node.arg(0).and_then(|entry| entry.as_str()) else {
                continue;
            };
            let uri = blueprint
                .dependencies
                .get(span.file_id as usize)
                .map(|source| &source.uri);
            let identity = (uri, uri.is_none().then_some(span.file_id), name);
            let index = *physical.entry(identity).or_insert_with(|| {
                let index = items.len();
                let ident = format!("FretType{index}{}", type_identifier(name));
                items.push(Definition {
                    node,
                    names: Vec::new(),
                    rust: format!("__fret_types::{ident}"),
                    ident,
                    parameters: node
                        .prop("@type-params")
                        .and_then(|entry| entry.as_str())
                        .into_iter()
                        .flat_map(|params| params.trim_matches(['<', '>']).split(','))
                        .filter(|param| !param.is_empty())
                        .collect(),
                    linked,
                });
                index
            });
            by_span.insert(span_key(span), index);
            if let Some(id) = linked {
                nominals.insert(id, index);
            }
        }
        for (binding, node) in root {
            if binding.kind == SymbolKind::Type && node.exported {
                let item = &mut items[by_span[&span_key(node.span)]];
                if item.names.is_empty() {
                    item.ident = type_identifier(binding.spelling);
                    item.rust = item.ident.clone();
                }
                item.names.push(binding.spelling);
            }
        }
        let scopes = (0..blueprint.dependencies.len().max(1) as u32)
            .flat_map(|file| {
                blueprint
                    .visible_bindings(file)
                    .into_iter()
                    .filter_map(move |binding| {
                        (binding.kind == SymbolKind::Type).then_some((file, binding))
                    })
            })
            .filter_map(|(file, binding)| {
                Some((
                    (file, binding.spelling),
                    *by_span.get(&span_key(binding.declaration))?,
                ))
            })
            .collect();
        let mut definitions = Self {
            items,
            nominals,
            scopes,
            instances: HashMap::new(),
            nullable_parameters: HashMap::new(),
        };
        for node in &blueprint.declarations {
            definitions.index_annotations(graph, node);
        }
        definitions
    }

    pub fn annotation(
        &self,
        node: &'a BlueprintNode,
        arguments: &Arguments<'a>,
    ) -> Option<TypeRef<'a>> {
        self.resolve(authored_type(Some(node))?, node.span, arguments)
    }

    pub fn member_reference(
        &self,
        node: &'a BlueprintNode,
        arguments: &Arguments<'a>,
    ) -> Option<TypeRef<'a>> {
        // As in the linker, apply nullability after substituting the argument.
        self.annotation(node, arguments)
            .map(|reference| self.expand_aliases(reference))
    }

    pub fn declaration_references(
        &self,
        index: usize,
        formals: &Arguments<'a>,
    ) -> Vec<TypeRef<'a>> {
        let mut nodes = vec![self.items[index].node];
        let mut references = Vec::new();
        while let Some(node) = nodes.pop() {
            references.extend(self.member_reference(node, formals));
            nodes.extend(&node.children);
        }
        references
    }

    pub fn nullable_parameters(&mut self, index: usize) -> BTreeSet<&'a str> {
        if let Some(parameters) = self.nullable_parameters.get(&index) {
            return parameters.clone();
        }
        let formals = self.items[index]
            .parameters
            .iter()
            .map(|&parameter| (parameter, TypeRef::Parameter(parameter)))
            .collect();
        let mut required = BTreeSet::new();
        for reference in self.declaration_references(index, &formals) {
            self.collect_nullable_parameters(&reference, &mut required);
        }
        self.nullable_parameters.insert(index, required.clone());
        required
    }

    fn collect_nullable_parameters(
        &mut self,
        reference: &TypeRef<'a>,
        required: &mut BTreeSet<&'a str>,
    ) {
        match reference {
            TypeRef::Nullable(inner) => {
                if let TypeRef::Parameter(name) = inner.as_ref() {
                    required.insert(name);
                }
                self.collect_nullable_parameters(inner, required);
            }
            TypeRef::Definition(index, args) => {
                if !args.is_empty() {
                    let parameters = self.nullable_parameters(*index);
                    for (parameter, argument) in self.items[*index].parameters.iter().zip(args) {
                        if parameters.contains(parameter) {
                            argument.collect_parameters(required);
                        }
                    }
                }
                for argument in args {
                    self.collect_nullable_parameters(argument, required);
                }
            }
            TypeRef::Builtin(_, args) => {
                for argument in args {
                    self.collect_nullable_parameters(argument, required);
                }
            }
            TypeRef::Parameter(_) => {}
        }
    }

    fn resolve(
        &self,
        spelling: &'a str,
        span: SourceSpan,
        arguments: &Arguments<'a>,
    ) -> Option<TypeRef<'a>> {
        if let Some(inner) = spelling.strip_suffix('?') {
            return Some(TypeRef::Nullable(Box::new(
                self.resolve(inner, span, arguments)?,
            )));
        }
        // Lowering already validated the TypeExpr and removed its trivia.
        if spelling.starts_with('"') || spelling.starts_with("r\"") || spelling.starts_with("r#") {
            return Some(TypeRef::Builtin("String", Vec::new()));
        }
        let (name, actual) = if let Some((name, tail)) = spelling.split_once('<') {
            let actual = type_arguments(tail.strip_suffix('>')?)
                .into_iter()
                .map(|arg| self.resolve(arg, span, arguments))
                .collect::<Option<Vec<_>>>()?;
            (name, actual)
        } else {
            (spelling, Vec::new())
        };
        Some(if let Some(parameter) = arguments.get(name) {
            parameter.clone()
        } else if let Some(&index) = self.scopes.get(&(span.file_id, name)) {
            TypeRef::Definition(index, actual)
        } else {
            TypeRef::Builtin(name, actual)
        })
    }

    pub fn substitute(&self, index: usize, args: Vec<TypeRef<'a>>) -> Arguments<'a> {
        self.items[index]
            .parameters
            .iter()
            .copied()
            .zip(args)
            .collect()
    }

    fn expand_aliases(&self, reference: TypeRef<'a>) -> TypeRef<'a> {
        match reference {
            TypeRef::Definition(index, args) if self.items[index].node.tag == "@alias" => self
                .annotation(self.items[index].node, &self.substitute(index, args))
                .map(|reference| self.expand_aliases(reference))
                .expect("linked type alias has a target"),
            TypeRef::Definition(index, args) => {
                TypeRef::Definition(index, self.expand_arguments(args))
            }
            TypeRef::Builtin(name, args) => TypeRef::Builtin(name, self.expand_arguments(args)),
            TypeRef::Nullable(inner) => match self.expand_aliases(*inner) {
                inner @ (TypeRef::Nullable(_) | TypeRef::Builtin("Null", _)) => inner,
                inner => TypeRef::Nullable(Box::new(inner)),
            },
            parameter @ TypeRef::Parameter(_) => parameter,
        }
    }

    fn expand_arguments(&self, arguments: Vec<TypeRef<'a>>) -> Vec<TypeRef<'a>> {
        arguments
            .into_iter()
            .map(|arg| self.expand_aliases(arg))
            .collect()
    }

    fn index_annotations(&mut self, graph: &TypeGraph, node: &'a BlueprintNode) {
        if node.prop("@type-params").is_some() {
            return;
        }
        if let Some(id) = graph.declaration_type(node.span) {
            self.index_payload(graph, id, node, &Arguments::new());
        }
        for child in &node.children {
            self.index_annotations(graph, child);
        }
    }

    fn index_payload(
        &mut self,
        graph: &TypeGraph,
        id: TypeId,
        node: &'a BlueprintNode,
        arguments: &Arguments<'a>,
    ) {
        if let Some(Type::PayloadFields(fields)) = graph.get_type(id) {
            for (name, ty) in fields {
                if let Some(field) = child_named(Some(node), name) {
                    self.index_payload(graph, *ty, field, arguments);
                }
            }
        } else if let Some(reference) = self.member_reference(node, arguments) {
            self.index_instance(graph, id, reference);
        }
    }

    fn index_instance(&mut self, graph: &TypeGraph, id: TypeId, reference: TypeRef<'a>) {
        match (graph.get_type(id), reference) {
            (Some(Type::Nullable(inner)), TypeRef::Nullable(reference)) => {
                self.index_instance(graph, *inner, *reference);
            }
            (
                Some(
                    Type::List(inner)
                    | Type::Map(inner)
                    | Type::Consensus(inner)
                    | Type::Action(Some(inner)),
                ),
                TypeRef::Builtin(_, mut args),
            ) => {
                if let Some(reference) = args.pop() {
                    self.index_instance(graph, *inner, reference);
                }
            }
            (Some(Type::Nominal(_)), TypeRef::Builtin("VirtualCell", mut args)) => {
                if let Some(inner) = virtual_cell_value(graph, id)
                    && let Some(reference) = args.pop()
                {
                    self.index_instance(graph, inner, reference);
                }
            }
            (Some(Type::Nominal(_)), TypeRef::Definition(index, args)) if !args.is_empty() => {
                if self.instances.contains_key(&id) {
                    return;
                }
                self.instances
                    .insert(id, TypeRef::Definition(index, args.clone()));
                let arguments = self.substitute(index, args);
                let node = self.items[index].node;
                match graph.nominal_type(id).map(|(_, members)| members) {
                    Some(Members::Struct(fields)) => {
                        for (name, ty, _) in fields {
                            if let Some(field) = child_named(Some(node), name) {
                                self.index_payload(graph, *ty, field, &arguments);
                            }
                        }
                    }
                    Some(Members::Enum(cases)) => {
                        for (name, ty) in cases {
                            if let Some(ty) = *ty
                                && let Some(case) = child_named(Some(node), name)
                            {
                                self.index_payload(graph, ty, case, &arguments);
                            }
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

pub(super) fn virtual_cell_value(graph: &TypeGraph, id: TypeId) -> Option<TypeId> {
    let ("VirtualCell", Members::Struct(fields)) = graph.nominal_type(id)? else {
        return None;
    };
    fields
        .iter()
        .find_map(|(name, ty, _)| (name == "value").then_some(*ty))
}

fn type_arguments(text: &str) -> Vec<&str> {
    let mut arguments = Vec::new();
    let mut depth = 0;
    let mut start = 0;
    let mut bytes = text.bytes().enumerate().peekable();
    while let Some((index, byte)) = bytes.next() {
        match byte {
            b'"' => {
                while let Some((_, byte)) = bytes.next() {
                    match byte {
                        b'\\' => {
                            bytes.next();
                        }
                        b'"' => break,
                        _ => {}
                    }
                }
            }
            b'r' if bytes
                .peek()
                .is_some_and(|(_, byte)| matches!(byte, b'"' | b'#')) =>
            {
                let hashes =
                    std::iter::from_fn(|| bytes.next_if(|(_, byte)| *byte == b'#')).count();
                bytes.next(); // opening quote
                while let Some((index, byte)) = bytes.next() {
                    if byte == b'"'
                        && text.as_bytes()[index + 1..]
                            .iter()
                            .take(hashes)
                            .filter(|&&byte| byte == b'#')
                            .count()
                            == hashes
                    {
                        for _ in 0..hashes {
                            bytes.next();
                        }
                        break;
                    }
                }
            }
            b'<' => depth += 1,
            b'>' => depth -= 1,
            b',' if depth == 0 => {
                arguments.push(&text[start..index]);
                start = index + 1;
            }
            _ => {}
        }
    }
    if start < text.len() {
        arguments.push(&text[start..]);
    }
    arguments
}
