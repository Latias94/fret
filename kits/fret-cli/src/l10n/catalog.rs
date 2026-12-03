use std::{
    collections::{BTreeMap, BTreeSet},
    fmt, fs,
    path::Path,
};

use fluent_syntax::{ast, parser};

use crate::{CliResult, files::asset_files};

#[derive(PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct PatternKey {
    name: String,
    attribute: Option<String>,
}

impl PatternKey {
    pub(super) fn new(name: &str, attribute: Option<&str>) -> Self {
        Self {
            name: name.to_owned(),
            attribute: attribute.map(str::to_owned),
        }
    }

    fn is_term(&self) -> bool {
        self.name.starts_with('-')
    }
}

impl fmt::Display for PatternKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.name)?;
        if let Some(attribute) = &self.attribute {
            write!(f, ".{attribute}")?;
        }
        Ok(())
    }
}

#[derive(Default)]
struct Dependencies {
    parameters: BTreeSet<String>,
    // A reference can occur both unconditionally and inside a select variant.
    references: BTreeMap<PatternKey, bool>,
}

struct Pattern {
    location: String,
    dependencies: Dependencies,
}

pub(super) struct Catalog {
    patterns: BTreeMap<PatternKey, Pattern>,
}

impl Catalog {
    pub(super) fn read(path: &Path) -> CliResult<Self> {
        let paths = if path.is_dir() {
            asset_files(path, "ftl")?
        } else if path.extension().is_some_and(|ext| ext == "ftl") {
            vec![path.to_owned()]
        } else {
            return Err(format!("{}: expected a .ftl file or directory", path.display()).into());
        };
        let mut entries = BTreeSet::new();
        let mut patterns = BTreeMap::new();
        for file in paths {
            let source = fs::read_to_string(&file)
                .map_err(|error| format!("{}: {error}", file.display()))?;
            let newlines: Vec<_> = source.match_indices('\n').map(|(byte, _)| byte).collect();
            let line_at = |byte| newlines.partition_point(|&newline| newline < byte) + 1;
            let name_line = |name: &str| line_at(name.as_ptr().addr() - source.as_ptr().addr());
            let resource = parser::parse_runtime(source.as_str()).map_err(|(_, errors)| {
                errors
                    .iter()
                    .map(|error| {
                        let byte = error
                            .slice
                            .as_ref()
                            .map_or(error.pos.start, |slice| slice.start);
                        let line = line_at(byte);
                        format!("{}:{line}: invalid Fluent: {error}", file.display())
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })?;
            for entry in resource.body {
                let (name, term, value, attributes) = match entry {
                    ast::Entry::Message(message) => {
                        (message.id.name, false, message.value, message.attributes)
                    }
                    ast::Entry::Term(term) => {
                        (term.id.name, true, Some(term.value), term.attributes)
                    }
                    _ => continue,
                };
                let line = name_line(name);
                let name = if term {
                    format!("-{name}")
                } else {
                    name.to_owned()
                };
                if !entries.insert(name.trim_start_matches('-').to_owned()) {
                    return Err(format!(
                        "{}:{line}: duplicate Fluent entry `{name}`",
                        file.display()
                    )
                    .into());
                }
                for (attribute, value) in value.into_iter().map(|value| (None, value)).chain(
                    attributes
                        .into_iter()
                        .map(|attribute| (Some(attribute.id.name), attribute.value)),
                ) {
                    let line = attribute.map_or(line, name_line);
                    let location = format!("{}:{line}", file.display());
                    let key = PatternKey::new(&name, attribute);
                    let mut dependencies = Dependencies::default();
                    dependencies.pattern(&value, true);
                    if patterns
                        .insert(
                            key,
                            Pattern {
                                location,
                                dependencies,
                            },
                        )
                        .is_some()
                    {
                        return Err(format!(
                            "{}:{line}: duplicate Fluent attribute in `{name}`",
                            file.display()
                        )
                        .into());
                    }
                }
            }
        }
        Ok(Self { patterns })
    }

    pub(super) fn parameters<'a>(
        &'a self,
        key: &PatternKey,
        used: &mut BTreeSet<&'a PatternKey>,
    ) -> Option<BTreeSet<&'a str>> {
        let (key, _) = self.patterns.get_key_value(key)?;
        if key.is_term() {
            return None;
        }
        let mut parameters = BTreeSet::new();
        let mut seen = BTreeSet::new();
        let mut pending = vec![(key, true)];
        while let Some((key, caller_scope)) = pending.pop() {
            if !seen.insert((key, caller_scope)) {
                continue;
            }
            let Some(pattern) = self.patterns.get(key) else {
                continue;
            };
            used.insert(key);
            if caller_scope {
                parameters.extend(pattern.dependencies.parameters.iter().map(String::as_str));
            }
            // Fluent gives terms their own argument scope. Message references inherit their caller's scope.
            pending.extend(
                pattern
                    .dependencies
                    .references
                    .keys()
                    .map(|reference| (reference, caller_scope && !reference.is_term())),
            );
        }
        Some(parameters)
    }

    pub(super) fn unused<'a>(
        &'a self,
        used: &'a BTreeSet<&PatternKey>,
    ) -> impl Iterator<Item = (&'a PatternKey, &'a str)> {
        self.patterns.iter().filter_map(move |(key, pattern)| {
            (!key.is_term() && !used.contains(key)).then_some((key, pattern.location.as_str()))
        })
    }

    pub(super) fn missing_references<'a>(
        &'a self,
        used: &'a BTreeSet<&PatternKey>,
    ) -> impl Iterator<Item = (&'a str, &'a PatternKey)> {
        used.iter()
            .filter_map(move |&key| self.patterns.get(key))
            .flat_map(move |pattern| {
                pattern
                    .dependencies
                    .references
                    .keys()
                    .filter_map(move |key| {
                        (!self.patterns.contains_key(key))
                            .then_some((pattern.location.as_str(), key))
                    })
            })
    }

    pub(super) fn check_reference_cycles(
        &self,
        used: &BTreeSet<&PatternKey>,
        errors: &mut Vec<String>,
    ) {
        let mut in_stack = BTreeMap::new();
        let mut visited = BTreeSet::new();
        let mut stack = Vec::new();
        for &root in used {
            if visited.contains(root) {
                continue;
            }
            in_stack.insert(root, 0);
            stack.push((
                root,
                self.patterns[root].dependencies.unconditional_references(),
            ));
            while let Some((key, references)) = stack.last_mut() {
                let Some(reference) = references.next() else {
                    in_stack.remove(*key);
                    visited.insert(*key);
                    stack.pop();
                    continue;
                };
                if let Some(&start) = in_stack.get(reference) {
                    let location = &self.patterns[*key].location;
                    let cycle = stack[start..]
                        .iter()
                        .map(|(key, _)| key.to_string())
                        .chain(std::iter::once(reference.to_string()))
                        .collect::<Vec<_>>()
                        .join(" -> ");
                    errors.push(format!("{location}: cyclic Fluent reference: {cycle}"));
                } else if !visited.contains(reference)
                    && let Some(pattern) = self.patterns.get(reference)
                {
                    in_stack.insert(reference, stack.len());
                    stack.push((reference, pattern.dependencies.unconditional_references()));
                }
            }
        }
    }
}

impl Dependencies {
    fn unconditional_references(&self) -> impl Iterator<Item = &PatternKey> {
        self.references
            .iter()
            .filter_map(|(key, &unconditional)| unconditional.then_some(key))
    }

    fn reference(&mut self, key: PatternKey, unconditional: bool) {
        *self.references.entry(key).or_default() |= unconditional;
    }

    fn pattern(&mut self, pattern: &ast::Pattern<&str>, unconditional: bool) {
        for element in &pattern.elements {
            if let ast::PatternElement::Placeable { expression } = element {
                self.expression(expression, unconditional);
            }
        }
    }

    fn expression(&mut self, expression: &ast::Expression<&str>, unconditional: bool) {
        match expression {
            ast::Expression::Inline(inline) => self.inline(inline, unconditional),
            ast::Expression::Select { selector, variants } => {
                self.inline(selector, unconditional);
                for variant in variants {
                    self.pattern(&variant.value, false);
                }
            }
        }
    }

    fn inline(&mut self, inline: &ast::InlineExpression<&str>, unconditional: bool) {
        use ast::InlineExpression::*;
        match inline {
            VariableReference { id } => {
                self.parameters.insert(id.name.to_owned());
            }
            MessageReference { id, attribute } => {
                self.reference(
                    PatternKey::new(id.name, attribute.as_ref().map(|attr| attr.name)),
                    unconditional,
                );
            }
            TermReference {
                id,
                attribute,
                arguments,
            } => {
                self.reference(
                    PatternKey::new(
                        &format!("-{}", id.name),
                        attribute.as_ref().map(|attr| attr.name),
                    ),
                    unconditional,
                );
                if let Some(arguments) = arguments {
                    self.arguments(arguments, unconditional);
                }
            }
            FunctionReference { arguments, .. } => self.arguments(arguments, unconditional),
            Placeable { expression } => self.expression(expression, unconditional),
            StringLiteral { .. } | NumberLiteral { .. } => {}
        }
    }

    fn arguments(&mut self, arguments: &ast::CallArguments<&str>, unconditional: bool) {
        for value in arguments
            .positional
            .iter()
            .chain(arguments.named.iter().map(|argument| &argument.value))
        {
            self.inline(value, unconditional);
        }
    }
}
