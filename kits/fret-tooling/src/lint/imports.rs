use std::collections::{HashMap, HashSet};

use fret_data::{
    SourceSpan, UiBlueprint,
    asset::{AssetDependency, SymbolKind, Visibility},
    patch::CustomTagSpec,
};

use crate::{
    catalog::authoring_descriptor,
    semantic::{DocumentIndex, ReferenceKind as R},
};

use super::{SkinLint, cascade::StyleIndex, literal_bool, text};

impl SkinLint<'_> {
    pub(super) fn unused_imports(&mut self, tags: &[CustomTagSpec], styles: &StyleIndex<'_>) {
        let blueprint = self.blueprint;
        let dependencies = &blueprint.dependencies;
        if dependencies
            .iter()
            .all(|module| module.projection.imports.is_empty())
        {
            return;
        }
        let implicit = implicit_modules(blueprint);
        let sheets: HashSet<_> = blueprint
            .declarations
            .iter()
            .filter(|node| match node.tag.as_str() {
                "style" => node.exported,
                "tokens" => node
                    .children
                    .iter()
                    .any(|token| token.exported || token.prop("@token-override").is_some()),
                _ => false,
            })
            .map(|node| node.span.file_id)
            .collect();
        let descriptors: HashMap<_, _> = tags
            .iter()
            .map(|tag| (tag.tag, authoring_descriptor(tag)))
            .collect();
        let mut private_classes = HashMap::<_, HashSet<_>>::new();
        for (owner, name) in styles.private_class_heads() {
            private_classes.entry(owner).or_default().insert(name);
        }
        let mut class_uses = HashMap::<_, HashSet<_>>::new();
        let mut template_names = HashMap::<_, HashSet<_>>::new();
        let mut dynamic_templates = HashSet::new();
        for node in styles.nodes() {
            let classes = text(node.prop("class"))
                .into_iter()
                .flat_map(str::split_whitespace);
            let toggles = node.entries.iter().filter_map(|entry| {
                if literal_bool(Some(entry), false) {
                    return None;
                }
                entry.name.as_deref()?.strip_prefix("class:")
            });
            let mut classes = classes.chain(toggles).peekable();
            if classes.peek().is_some() {
                class_uses
                    .entry(node.span.file_id)
                    .or_default()
                    .extend(classes);
            }
            let tag = node.tag.rsplit("::").next().unwrap_or(&node.tag);
            for entry in descriptors
                .get(tag)
                .into_iter()
                .flat_map(|descriptor| &descriptor.template_ref_props)
                .filter_map(|name| node.prop(name))
            {
                if let Some(name) = text(Some(entry)) {
                    template_names
                        .entry(entry.span.file_id)
                        .or_default()
                        .insert(name);
                } else {
                    dynamic_templates.insert(entry.span.file_id);
                }
            }
        }
        for origin in dependencies {
            let mut imports = origin
                .projection
                .imports
                .iter()
                .filter(|edge| {
                    edge.visibility == Visibility::Private
                        && dependencies
                            .get(edge.target as usize)
                            .is_some_and(|target| target.projection.activation.is_none())
                })
                .peekable();
            if imports.peek().is_none() {
                continue;
            }
            let Some(source) = blueprint.source_snapshot(origin.file_id) else {
                continue;
            };
            let Ok(source) = std::str::from_utf8(source.bytes()) else {
                continue;
            };
            let index = DocumentIndex::new(origin.uri.as_str(), source);
            let mut names: HashSet<_> = index
                .references()
                .iter()
                .filter(|reference| {
                    !matches!(
                        reference.kind,
                        R::ImportItem | R::Param | R::PublicPart | R::PartExport | R::Handle
                    )
                })
                .map(|reference| match &reference.qualifier {
                    Some(scope) => format!("{scope}::{}", reference.name),
                    None => reference.name.clone(),
                })
                .collect();
            names.extend(
                template_names
                    .get(&origin.file_id)
                    .into_iter()
                    .flatten()
                    .map(|name| (*name).to_owned()),
            );
            let bare_tags: HashSet<_> = index
                .references()
                .iter()
                .filter(|reference| {
                    matches!(reference.kind, R::Node | R::Selector) && reference.qualifier.is_none()
                })
                .map(|reference| reference.name.as_str())
                .collect();
            let bindings = blueprint.visible_bindings(origin.file_id);
            for edge in imports {
                if implicit.contains(&edge.target) {
                    continue;
                }
                let files = reexported_files(dependencies, edge.target);
                // Imported sheets and palettes can participate without a local symbol reference.
                if !files.is_disjoint(&sheets) {
                    continue;
                }
                // An explicit class shared with an imported private sheet may be an
                // intended styling dependency that needs a visibility fix.
                if class_uses.get(&origin.file_id).is_some_and(|used| {
                    files.iter().any(|file| {
                        private_classes
                            .get(file)
                            .is_some_and(|declared| !declared.is_disjoint(used))
                    })
                }) {
                    continue;
                }
                if edge.alias.as_ref().is_some_and(|alias| {
                    names.iter().any(|name| {
                        name.strip_prefix(alias.as_str())
                            .is_some_and(|tail| tail.starts_with("::"))
                    })
                }) {
                    continue;
                }
                if edge.alias.is_none()
                    && dependencies[edge.target as usize]
                        .uri
                        .package_id()
                        .is_some_and(|package| {
                            descriptors.iter().any(|(tag, descriptor)| {
                                bare_tags.contains(tag) && descriptor.package == package
                            })
                        })
                {
                    continue;
                }
                if bindings.iter().any(|binding| {
                    let name = binding.spelling.trim_start_matches('$');
                    files.contains(&binding.declaration.file_id)
                        && edge.selection.as_ref().is_none_or(|items| {
                            items
                                .iter()
                                .any(|item| item.alias.as_deref().unwrap_or(&item.name) == name)
                        })
                        && edge.alias.as_deref().is_none_or(|alias| {
                            name.strip_prefix(alias)
                                .is_some_and(|tail| tail.starts_with("::"))
                        })
                        && (names.contains(name)
                            || binding.kind == SymbolKind::Template
                                && dynamic_templates.contains(&origin.file_id))
                }) {
                    continue;
                }
                let Some(import) = index.imports().iter().find(|import| {
                    edge.directive.start <= import.span.bytes.start
                        && import.span.bytes.end <= edge.directive.start + edge.directive.len
                }) else {
                    continue;
                };
                self.warn_once(self.warning(
                    SourceSpan {
                        file_id: origin.file_id,
                        start: import.span.bytes.start,
                        len: import.span.bytes.end - import.span.bytes.start,
                    },
                    "W134_UNUSED_IMPORT",
                    format!("unused import `{}`", import.path),
                    "remove the import if the module no longer needs it",
                ));
            }
        }
    }
}

fn implicit_modules(blueprint: &UiBlueprint) -> HashSet<u32> {
    let mut pending: Vec<_> = blueprint
        .declarations
        .iter()
        .filter(|node| match node.tag.as_str() {
            "state" | "computed" | "extern" | "action" | "keymap" | "key-context" => true,
            "theme" => {
                node.exported
                    || node.prop("color-scheme").is_some()
                    || node.prop("high-contrast").is_some()
            }
            _ => false,
        })
        .map(|node| node.span.file_id)
        .collect();
    if pending.is_empty() {
        return HashSet::new();
    }

    // Global declarations register through ordinary imports, including private edges.
    let mut importers = vec![Vec::new(); blueprint.dependencies.len()];
    for module in &blueprint.dependencies {
        for edge in &module.projection.imports {
            importers[edge.target as usize].push(module.file_id);
        }
    }
    let mut files = HashSet::new();
    while let Some(file) = pending.pop() {
        if files.insert(file) {
            pending.extend(&importers[file as usize]);
        }
    }
    files
}

fn reexported_files(dependencies: &[AssetDependency], target: u32) -> HashSet<u32> {
    let mut pending = vec![target];
    let mut files = HashSet::new();
    while let Some(file) = pending.pop() {
        if files.insert(file)
            && let Some(dependency) = dependencies.get(file as usize)
        {
            pending.extend(
                dependency
                    .projection
                    .imports
                    .iter()
                    .filter(|edge| edge.visibility != Visibility::Private)
                    .map(|edge| edge.target),
            );
        }
    }
    files
}
