//! Host attachment presence across compiled entry templates and their slot projections.

use super::{branches, slots};
use crate::{HostSlotPresence, linker::LinkedProgram, typecheck::Checked};
use fret_syntax::{
    SyntaxKind as K, SyntaxNode,
    ast::{self, AstNode},
};
use std::collections::{BTreeMap, BTreeSet};

type Attachments = BTreeMap<String, HostSlotPresence>;
type Fills = BTreeMap<String, Attachments>;

pub(crate) fn host_slot_contracts(
    program: &LinkedProgram,
    checked: &Checked,
) -> BTreeMap<(String, String), HostSlotPresence> {
    let mut result = BTreeMap::new();
    let Some(entry) = program
        .packages
        .get(program.root)
        .and_then(|package| package.entry)
        .filter(|_| !checked.host_slot_nodes.is_empty())
    else {
        return result;
    };
    let exported: BTreeSet<_> = program
        .module_exports(entry)
        .filter_map(|(name, symbol)| (symbol.node.kind() == K::Component).then_some(name))
        .collect();
    let mut collector = Collector {
        checked,
        templates: BTreeMap::new(),
    };
    for (id, owner) in checked.owners.iter().enumerate() {
        let mut names = owner
            .entry_names
            .iter()
            .filter(|name| exported.contains(name.as_str()))
            .peekable();
        if names.peek().is_none() {
            continue;
        }
        let Ok(id) = u16::try_from(id) else { break };
        let attachments = collector.template(id, Fills::new());
        for entry in names {
            result.extend(
                attachments
                    .iter()
                    .map(|(key, &presence)| ((entry.clone(), key.clone()), presence)),
            );
        }
    }
    result
}

struct Collector<'a> {
    checked: &'a Checked,
    templates: BTreeMap<u16, BTreeMap<Fills, Attachments>>,
}

impl Collector<'_> {
    fn template(&mut self, owner: u16, fills: Fills) -> Attachments {
        if let Some(attachments) = self
            .templates
            .get(&owner)
            .and_then(|calls| calls.get(&fills))
        {
            return attachments.clone();
        }
        let Some(template) = self.checked.owners.get(usize::from(owner)) else {
            return Attachments::new();
        };
        let attachments = self.visit(owner, &template.node, &fills);
        self.templates
            .entry(owner)
            .or_default()
            .insert(fills, attachments.clone());
        attachments
    }

    fn visit(&mut self, owner: u16, node: &SyntaxNode, fills: &Fills) -> Attachments {
        match node.kind() {
            K::Node => {
                let site = (owner, node.range().start);
                if let Some(&callee) = self.checked.component_calls.get(&site)
                    && let Some(call) = ast::Node::cast(node.clone())
                {
                    let supplied = slots::fills(&call)
                        .into_iter()
                        .filter(|fill| fill_supplied(fill, fills))
                        .map(|fill| (fill.name, self.sequence(owner, fill.nodes, fills)))
                        .collect();
                    return self.template(callee, supplied);
                }
                let mut attachments = self.sequence(owner, node.children(), fills);
                if let Some(key) = self.checked.host_slot_nodes.get(&site) {
                    attachments.insert(key.clone(), HostSlotPresence::Unconditional);
                }
                attachments
            }
            K::Slot => {
                let name = ast::Slot::cast(node.clone())
                    .and_then(|slot| super::key(slot.key()))
                    .unwrap_or_default();
                fills
                    .get(&name)
                    .cloned()
                    .unwrap_or_else(|| self.sequence(owner, node.children(), fills))
            }
            K::IfNode | K::MatchNode => {
                let mut arms = branches(node).map(|body| {
                    body.map_or_else(Attachments::new, |body| self.visit(owner, &body, fills))
                });
                let mut attachments = arms.next().unwrap_or_default();
                for arm in arms {
                    for (key, presence) in &mut attachments {
                        *presence = (*presence).min(
                            arm.get(key)
                                .copied()
                                .unwrap_or(HostSlotPresence::Conditional),
                        );
                    }
                    for key in arm.into_keys() {
                        attachments
                            .entry(key)
                            .or_insert(HostSlotPresence::Conditional);
                    }
                }
                attachments
            }
            K::ForNode => {
                let mut attachments = self.sequence(owner, node.children(), fills);
                attachments
                    .values_mut()
                    .for_each(|presence| *presence = HostSlotPresence::Conditional);
                attachments
            }
            K::Component | K::ComponentBody | K::NodeBody | K::Body => {
                self.sequence(owner, node.children(), fills)
            }
            _ => Attachments::new(),
        }
    }

    fn sequence(
        &mut self,
        owner: u16,
        nodes: impl IntoIterator<Item = SyntaxNode>,
        fills: &Fills,
    ) -> Attachments {
        let mut combined: Attachments = BTreeMap::new();
        for node in nodes {
            for (key, presence) in self.visit(owner, &node, fills) {
                combined
                    .entry(key)
                    .and_modify(|current| *current = (*current).max(presence))
                    .or_insert(presence);
            }
        }
        combined
    }
}

fn fill_supplied(fill: &slots::Fill, upstream: &Fills) -> bool {
    if fill.relay()
        && let [node] = fill.nodes.as_slice()
        && let Some(slot) = ast::Slot::cast(node.clone())
        && slot.body().is_none_or(|body| body.items().next().is_none())
    {
        return upstream.contains_key(&super::key(slot.key()).unwrap_or_default());
    }
    true
}
