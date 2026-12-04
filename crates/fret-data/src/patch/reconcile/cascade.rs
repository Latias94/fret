use std::collections::{BTreeMap, BTreeSet};

use fret_core::behaviors::MotionProperty;
use fret_core::semantics::SemanticsFlags;
use fret_core::{NodeId, PseudoState, UiTree};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use smol_str::{SmolStr, format_smolstr};

use super::MountedBlueprint;
use crate::blueprint::{BlueprintEntry, SourceSpan, invalid};
use crate::motion::Effect;
use crate::patch::semantics::VisualLink;
use crate::patch::style::{shorthand_overrides, valid_edge_length};
use crate::patch::{CompiledModule, Desired, MountedNode, Property, PropertyValue};
use crate::sandbox::{Checked, SandboxLimit};
use crate::schema::edge_targets;
use crate::store::{BindingExpr, DataStore};
use crate::value::{PathId, PathOrigin};

/// Checks the expanded links of a restricted Native candidate before publication.
pub(super) fn validate_visual_subscribers(
    program: &CompiledModule,
    roots: &[Desired],
    source_name: fn(&VisualLink) -> &str,
) -> Checked<()> {
    if !program.source.native || program.sandbox.is_none() {
        return Ok(());
    }

    // LinkIndex resolves a name only when it has one member in the same scope.
    let mut sources = FxHashMap::<_, Option<(&Desired, usize)>>::default();
    let mut targets = Vec::new();
    let mut levels = SmallVec::<[_; 16]>::new();
    levels.push(roots.iter());
    while let Some(level) = levels.last_mut() {
        let Some(candidate) = level.next() else {
            levels.pop();
            continue;
        };
        if let Some(name) = candidate.node.style.selector_id.as_deref() {
            sources
                .entry((candidate.link_scope, name))
                .and_modify(|source| *source = None)
                .or_insert(Some((candidate, 0)));
        }
        if let Some(link) = &candidate.visual {
            targets.push((candidate, source_name(link)));
        }
        if !candidate.children.is_empty() {
            levels.push(candidate.children.iter());
        }
    }

    for (target, name) in targets {
        let Some(Some((source, count))) = sources.get_mut(&(target.link_scope, name)) else {
            continue;
        };
        if std::ptr::eq(*source, target) {
            continue;
        }
        let span = target.node.span;
        *count = count
            .checked_add(1)
            .ok_or_else(|| invalid(span, "visual subscriber count overflow"))?;
        program.check_limit(SandboxLimit::VisualSubscribers, *count, span)?;
    }
    Ok(())
}

/// One property or motion track, with candidate declarations in ascending cascade order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CascadePropertyTrace {
    pub property: SmolStr,
    pub declarations: Vec<CascadeDeclarationTrace>,
    /// Index in `declarations`. Omitted when no declaration applies or a private or pending
    /// edge binding prevents identifying which declaration supplied the published value.
    pub winner: Option<usize>,
}

/// Declaration provenance. Resolved property values and expression text are never exposed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CascadeDeclarationTrace {
    /// Authored canonical property. A shorthand can appear in a longhand's trace.
    pub property: SmolStr,
    /// Omitted for inline and transition values.
    pub selector: Option<SmolStr>,
    pub layer: Option<SmolStr>,
    pub specificity: (usize, usize, usize),
    pub source: Option<SourceSpan>,
    /// Whether the candidate matched the mounted node's last resolved selector state.
    pub matches: bool,
    /// Static token reads in dereference order, including lexical and mount-layer aliases.
    /// An expression can contain more than one token chain.
    pub token_dependencies: Vec<PathId>,
}

impl MountedBlueprint {
    /// Traces the cascade for one live node on demand. Rule matching uses the retained
    /// selector state (including forced pseudo states) from the latest mount update.
    /// Nodes with private selector inputs or secret semantics have no trace.
    pub fn cascade_trace(
        &self,
        tree: &UiTree,
        store: &DataStore,
        node: NodeId,
    ) -> Vec<CascadePropertyTrace> {
        if self.check_owner(tree, store).is_err()
            || self.ensure_mounted(store).is_err()
            || !self.is_live_node(node)
            || tree.kind(node).is_none()
        {
            return Vec::new();
        }
        let Some(mounted) = self.nodes.get(node) else {
            return Vec::new();
        };
        // The candidate list itself can reveal private classes or attribute values.
        if tree.semantic_flags(node).contains(SemanticsFlags::SECRET)
            || private_selector_inputs(self, mounted, store)
        {
            return Vec::new();
        }
        let legacy = if self.program.source.native {
            smallvec::SmallVec::new()
        } else {
            self.program.matching_style_rules(
                &mounted.tag,
                mounted.span.file_id,
                &mounted.style,
                &self.themes,
            )
        };
        let stylesheet = legacy
            .iter()
            .flat_map(|(_, rule, _)| rule.properties.iter().map(move |_| Some(*rule)))
            .chain(std::iter::repeat(None));
        let declarations = mounted
            .rules
            .props
            .iter()
            .zip(stylesheet)
            .enumerate()
            .map(|(index, (property, rule))| {
                let (selector, layer) = mounted.rules.native_provenance(index);
                let provenance = rule.map_or((selector, layer, (0, 0, 0)), |rule| {
                    (
                        Some(&rule.selector_text),
                        rule.layer_name.as_ref(),
                        rule.selector.specificity,
                    )
                });
                (property, provenance, mounted.rules.applies(index))
            })
            .chain(
                mounted
                    .props
                    .iter()
                    .chain(&mounted.active)
                    .filter(|Property(name, ..)| !name.starts_with("@fact:"))
                    .map(|property| (property, (None, None, (0, 0, 0)), true)),
            );
        let shorthands: BTreeSet<_> = declarations
            .clone()
            .map(|(property, _, _)| property.0.as_str())
            .chain(["row-gap", "column-gap"])
            .collect();
        let tokens = TokenTrace {
            mount: self,
            store,
            active: self
                .program
                .active_token_entries(&self.themes)
                .unwrap_or_default(),
        };
        let mut properties = BTreeMap::new();
        for (property @ Property(name, value, source), (selector, layer, specificity), matches) in
            declarations
        {
            let binding = match value {
                PropertyValue::Bound(expr) => Some(expr),
                _ => None,
            };
            let trace = CascadeDeclarationTrace {
                property: name.clone(),
                selector: selector.cloned(),
                layer: layer.cloned(),
                specificity,
                source: *source,
                matches,
                token_dependencies: binding.map_or_else(Vec::new, |expr| tokens.dependencies(expr)),
            };
            let edges = edge_targets(name);
            let takes_edge = if edges.is_none() || name == "border-width" || !matches {
                Some(true)
            } else {
                match value {
                    PropertyValue::Literal(value) => Some(valid_edge_length(value)),
                    PropertyValue::Bound(expr) => store
                        .diagnostic_binding_value(tree.id(), node, expr, mounted.max_string_bytes)
                        .as_ref()
                        .map(valid_edge_length),
                    PropertyValue::Declaration(..) => None,
                }
            };
            let mut takes_property = takes_edge;
            if let Some((_, sides)) = edges {
                for (_, side, _) in sides {
                    let takes_side = if matches
                        && binding.is_some()
                        && store.diagnostic_binding_pending(tree.id(), node, side)
                    {
                        takes_property = None;
                        None
                    } else {
                        takes_edge
                    };
                    if side != name.as_str() {
                        push(
                            &mut properties,
                            PropertyKey::Plain(side),
                            trace.clone(),
                            takes_side,
                        );
                    }
                }
            }
            if matches!(
                name.as_str(),
                "gap" | "box-shadow" | "shadow-offset" | "gradient"
            ) {
                for &other in shorthands
                    .iter()
                    .filter(|&&other| shorthand_overrides(name, other))
                {
                    push(
                        &mut properties,
                        PropertyKey::Plain(other),
                        trace.clone(),
                        Some(true),
                    );
                }
            }
            push(
                &mut properties,
                PropertyKey::of(property),
                trace,
                takes_property,
            );
        }
        properties.into_values().collect()
    }
}

fn private_selector_inputs(
    mount: &MountedBlueprint,
    node: &MountedNode,
    store: &DataStore,
) -> bool {
    let reads_private = |value: &PropertyValue| matches!(value, PropertyValue::Bound(expr) if expr.dependencies().any(|path| store.is_diagnostic_redacted(path)));
    let explicit = node.props.iter().any(|Property(name, value, _)| {
        (matches!(name.as_str(), "class" | "@caller-class" | "part")
            || name.starts_with("class:")
            || name.starts_with("@fact:")
            || mount.program.selector_attrs.contains(name)
            || name == "direction" && mount.program.rtl_rules)
            && reads_private(value)
    });
    let control_states = PseudoState::DISABLED
        | PseudoState::READ_ONLY
        | PseudoState::SELECTED
        | PseudoState::CHECKED
        | PseudoState::INDETERMINATE
        | PseudoState::OPEN
        | PseudoState::EMPTY
        | PseudoState::PLACEHOLDER_SHOWN;
    explicit
        || node.rules.watches(control_states)
            && node.properties().any(|(_, Property(name, value, _))| {
                matches!(
                    name.as_str(),
                    "disabled"
                        | "read-only"
                        | "selected"
                        | "checked"
                        | "indeterminate"
                        | "open"
                        | "value"
                        | "placeholder"
                ) && reads_private(value)
            })
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum PropertyKey<'a> {
    Plain(&'a str),
    Transition(MotionProperty),
    Animation(Option<&'a str>),
}

impl<'a> PropertyKey<'a> {
    fn of(Property(name, value, _): &'a Property) -> Self {
        match value {
            PropertyValue::Declaration(_, Effect::Transition(property, _)) => {
                Self::Transition(*property)
            }
            PropertyValue::Declaration(_, Effect::Animation(track, _)) => {
                Self::Animation(track.as_deref())
            }
            _ => Self::Plain(name),
        }
    }

    fn label(&self, declaration: &CascadeDeclarationTrace) -> SmolStr {
        match self {
            Self::Plain(name) => (*name).into(),
            Self::Transition(property) => format_smolstr!("transition {property:?}"),
            Self::Animation(Some(track)) => format_smolstr!("animation {track}"),
            Self::Animation(None) => declaration.property.clone(),
        }
    }
}

fn push<'a>(
    properties: &mut BTreeMap<PropertyKey<'a>, CascadePropertyTrace>,
    key: PropertyKey<'a>,
    declaration: CascadeDeclarationTrace,
    takes_effect: Option<bool>,
) {
    let property = key.label(&declaration);
    let trace = properties
        .entry(key)
        .or_insert_with(|| CascadePropertyTrace {
            property,
            declarations: Vec::new(),
            winner: None,
        });
    if declaration.matches {
        match takes_effect {
            Some(true) => trace.winner = Some(trace.declarations.len()),
            Some(false) => {}
            None => trace.winner = None,
        }
    }
    trace.declarations.push(declaration);
}

struct TokenTrace<'a> {
    mount: &'a MountedBlueprint,
    store: &'a DataStore,
    active: FxHashMap<&'a str, &'a BlueprintEntry>,
}

impl TokenTrace<'_> {
    fn dependencies(&self, expr: &BindingExpr) -> Vec<PathId> {
        let mut pending: Vec<_> = expr.dependencies().collect();
        pending.reverse();
        let mut visited = FxHashSet::default();
        let mut tokens = Vec::new();
        while let Some(path) = pending.pop() {
            if !visited.insert(path) {
                continue;
            }
            if self.store.origin(path) == Some(PathOrigin::Token) && path != PathId::LOCALE_REV {
                tokens.push(path);
            }
            if let Some(alias) = self.mount_alias_target(path) {
                pending.push(alias);
            }
            let start = pending.len();
            pending.extend(self.store.diagnostic_dependencies(path));
            pending[start..].reverse();
        }
        tokens
    }

    // Mount-wide aliases are flattened when installed; lexical aliases remain in the DAG.
    fn mount_alias_target(&self, path: PathId) -> Option<PathId> {
        let name = self.store.resolve_path(path)?;
        let name = name
            .strip_prefix(self.mount.namespace.0.as_str())?
            .strip_prefix('.')?;
        let entry = self.active.get(name)?;
        let (alias, _) = self
            .mount
            .program
            .token_alias_target(entry, &self.active)
            .ok()??;
        self.store.find_path(&self.mount.namespace.qualify(alias))
    }
}
