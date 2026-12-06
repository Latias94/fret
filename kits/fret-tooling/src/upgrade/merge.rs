use std::collections::{BTreeMap, BTreeSet};

use fret_syntax::SyntaxKind as K;
use serde::{Deserialize, Serialize};

use super::{
    InputSide, SyntaxError,
    syntax::{self, DigestBytes, Document, Layout, ListKind, Site},
};
use crate::ByteSpan;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Add,
    Remove,
    Edit,
    Move,
    Wrap,
    Unwrap,
    Reorder,
}

/// Semantic address and optional source spans for display. Spans never match sites.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticChange {
    pub kind: ChangeKind,
    pub address: Vec<String>,
    pub before: Option<ByteSpan>,
    pub after: Option<ByteSpan>,
    pub from_parent: Option<Vec<String>>,
    pub to_parent: Option<Vec<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictKind {
    EditEdit,
    AddAdd,
    DeleteEdit,
    MoveMove,
    Reorder,
    AmbiguousIdentity,
    InvalidMerge,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpgradeConflict {
    pub address: Vec<String>,
    pub kind: ConflictKind,
    pub base: Option<String>,
    pub local: Option<String>,
    pub upstream: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeResult {
    /// On conflict the exact, unedited local document.
    pub output: String,
    pub local_changes: Vec<SemanticChange>,
    pub upstream_changes: Vec<SemanticChange>,
    pub conflicts: Vec<UpgradeConflict>,
}

/// Semantic changes from one strict Fret document to another.
pub fn diff(base: &str, revised: &str) -> Result<Vec<SemanticChange>, SyntaxError> {
    diff_bytes(
        Some(base.as_bytes()),
        Some(revised.as_bytes()),
        InputSide::Upstream,
    )
}

pub(super) fn diff_bytes(
    base: Option<&[u8]>,
    revised: Option<&[u8]>,
    side: InputSide,
) -> Result<Vec<SemanticChange>, SyntaxError> {
    const EMPTY: &[u8] = b"@fret(1)\n";
    let base = syntax::parse(base.unwrap_or(EMPTY), InputSide::Base)?;
    let revised = syntax::parse(revised.unwrap_or(EMPTY), side)?;
    let alignment = Alignment::new([Document::new(&base), Document::new(&revised)]);
    Ok(alignment.changes(1))
}

/// Merge independently edited semantic sites, preserving local source trivia.
pub fn merge(base: &str, local: &str, upstream: &str) -> Result<MergeResult, SyntaxError> {
    merge_bytes(base.as_bytes(), local.as_bytes(), upstream.as_bytes())
}

pub(super) fn merge_bytes(
    base: &[u8],
    local: &[u8],
    upstream: &[u8],
) -> Result<MergeResult, SyntaxError> {
    let base = syntax::parse(base, InputSide::Base)?;
    let local = syntax::parse(local, InputSide::Local)?;
    let upstream = syntax::parse(upstream, InputSide::Upstream)?;
    let alignment = Alignment::new([
        Document::new(&base),
        Document::new(&local),
        Document::new(&upstream),
    ]);
    let mut result = MergeResult {
        output: local.source().to_owned(),
        local_changes: alignment.changes(LOCAL),
        upstream_changes: alignment.changes(UPSTREAM),
        conflicts: Vec::new(),
    };
    if upstream.source() == base.source() || upstream.source() == local.source() {
        return Ok(result);
    }
    if local.source() == base.source() {
        result.output = upstream.source().to_owned();
        return Ok(result);
    }
    let mut merged = Merged::new(&alignment);
    if merged.conflicts.is_empty() {
        let mut candidate = String::new();
        merged.render(0, &mut candidate);
        match syntax::parse(candidate.as_bytes(), InputSide::Local) {
            Ok(_) => result.output = candidate,
            Err(error) => merged.conflicts.push(UpgradeConflict {
                address: Vec::new(),
                kind: ConflictKind::InvalidMerge,
                base: None,
                local: None,
                upstream: Some(error.to_string()),
            }),
        }
    }
    result.conflicts = merged.conflicts;
    Ok(result)
}

const BASE: usize = 0;
const LOCAL: usize = 1;
const UPSTREAM: usize = 2;
const UNMATCHED: usize = usize::MAX;

struct Alignment<'a, const N: usize> {
    docs: [Document<'a>; N],
    by_site: [Vec<usize>; N],
    by_id: Vec<[Option<usize>; N]>,
    ambiguous: Vec<(usize, String, [Vec<usize>; N])>,
}

impl<'a, const N: usize> Alignment<'a, N> {
    fn new(docs: [Document<'a>; N]) -> Self {
        let by_site = std::array::from_fn(|side| vec![UNMATCHED; docs[side].sites.len()]);
        let mut alignment = Self {
            docs,
            by_site,
            by_id: Vec::new(),
            ambiguous: Vec::new(),
        };
        alignment.record([Some(0); N]);
        alignment.match_movable();
        let mut parent = 0;
        while parent < alignment.by_id.len() {
            alignment.match_children(parent);
            parent += 1;
        }
        alignment
    }

    fn record(&mut self, sites: [Option<usize>; N]) {
        let id = self.by_id.len();
        for (side, index) in sites.iter().enumerate() {
            if let Some(index) = *index {
                self.by_site[side][index] = id;
            }
        }
        self.by_id.push(sites);
    }

    fn match_movable(&mut self) {
        let mut candidates = BTreeMap::<_, [Vec<usize>; N]>::new();
        for (side, doc) in self.docs.iter().enumerate() {
            for (index, site) in doc.sites.iter().enumerate() {
                if let Some(scope) = site.scope.as_deref() {
                    for alias in &site.aliases {
                        candidates
                            .entry((scope, alias.as_str()))
                            .or_insert_with(|| std::array::from_fn(|_| Vec::new()))[side]
                            .push(index);
                    }
                }
            }
        }
        let groups: Vec<_> = candidates.into_values().collect();
        for group in groups {
            if group.iter().any(|sites| sites.len() > 1)
                || group.iter().filter(|sites| !sites.is_empty()).count() < 2
            {
                continue;
            }
            let sites = group.map(|sites| sites.first().copied());
            let mut matched = sites.iter().enumerate().filter_map(|(side, index)| {
                let id = self.by_site[side][(*index)?];
                (id != UNMATCHED).then_some(id)
            });
            let existing = matched.next();
            if let Some(id) = existing {
                if matched.any(|other| other != id)
                    || sites
                        .iter()
                        .zip(&self.by_id[id])
                        .any(|(incoming, existing)| {
                            incoming.is_some() && existing.is_some() && incoming != existing
                        })
                {
                    continue;
                }
                for (side, index) in sites.into_iter().enumerate() {
                    if let Some(index) = index {
                        self.by_site[side][index] = id;
                        self.by_id[id][side] = Some(index);
                    }
                }
            } else {
                self.record(sites);
            }
        }
    }

    fn match_children(&mut self, parent: usize) {
        let mut children = BTreeMap::<_, [Vec<usize>; N]>::new();
        for (side, index) in self.by_id[parent].into_iter().enumerate() {
            if let Some(index) = index {
                let doc = &self.docs[side];
                for &index in &doc.sites[index].children {
                    if self.by_site[side][index] == UNMATCHED {
                        children
                            .entry(doc.sites[index].label.clone())
                            .or_insert_with(|| std::array::from_fn(|_| Vec::new()))[side]
                            .push(index);
                    }
                }
            }
        }
        for (label, group) in children {
            if group.iter().all(|sites| sites.len() <= 1) {
                self.record(group.map(|sites| sites.first().copied()));
                continue;
            }
            let mut exact = BTreeMap::<DigestBytes, [Vec<usize>; N]>::new();
            for (side, sites) in group.iter().enumerate() {
                for &index in sites {
                    let site = &self.docs[side].sites[index];
                    exact
                        .entry(site.tree)
                        .or_insert_with(|| std::array::from_fn(|_| Vec::new()))[side]
                        .push(index);
                }
            }
            for group in exact.into_values() {
                let count = group.iter().map(Vec::len).max().unwrap_or_default();
                for occurrence in 0..count {
                    self.record(std::array::from_fn(|side| {
                        group[side].get(occurrence).copied()
                    }));
                }
            }
            self.ambiguous.push((parent, label, group));
        }
    }

    fn at(&self, id: usize, side: usize) -> Option<&Site> {
        Some(&self.docs[side].sites[self.by_id[id][side]?])
    }

    fn parent(&self, id: usize, side: usize) -> Option<usize> {
        self.at(id, side)?
            .parent
            .map(|index| self.by_site[side][index])
    }

    fn children(&self, id: usize, side: usize) -> impl Iterator<Item = usize> + '_ {
        self.at(id, side).into_iter().flat_map(move |site| {
            site.children
                .iter()
                .map(move |&index| self.by_site[side][index])
        })
    }

    fn address(&self, mut id: usize, side: usize) -> Vec<String> {
        let mut path = Vec::new();
        while let Some(site) = self.at(id, side) {
            if !site.list() {
                path.push(site.label.clone());
            } else if site.label == "$body1" || site.label == "$else-if" {
                path.push("else".into());
            }
            let Some(parent) = self.parent(id, side) else {
                break;
            };
            id = parent;
        }
        path.reverse();
        path
    }

    fn text(&self, id: usize, side: usize) -> Option<String> {
        Some(self.docs[side].text[self.at(id, side)?.core.clone()].to_owned())
    }

    fn change(&self, id: usize, side: usize, kind: ChangeKind) -> SemanticChange {
        let span = |side| {
            self.at(id, side).map(|site| ByteSpan {
                start: site.core.start,
                end: site.core.end,
            })
        };
        let address_side = if self.at(id, side).is_some() {
            side
        } else {
            BASE
        };
        SemanticChange {
            kind,
            address: self.address(id, address_side),
            before: span(BASE),
            after: span(side),
            from_parent: self
                .parent(id, BASE)
                .map(|parent| self.address(parent, BASE)),
            to_parent: self
                .parent(id, side)
                .map(|parent| self.address(parent, side)),
        }
    }

    fn changes(&self, side: usize) -> Vec<SemanticChange> {
        let mut changes = Vec::new();
        for id in 0..self.by_id.len() {
            let before = self.at(id, BASE);
            let after = self.at(id, side);
            match (before, after) {
                (Some(site), None) if !site.list() => {
                    changes.push(self.change(id, side, ChangeKind::Remove))
                }
                (None, Some(site)) if !site.list() => {
                    changes.push(self.change(id, side, ChangeKind::Add))
                }
                (Some(before), Some(after)) if !before.list() => {
                    if before.own != after.own {
                        changes.push(self.change(id, side, ChangeKind::Edit));
                    }
                    if self.parent(id, BASE) != self.parent(id, side) {
                        changes.push(self.change(id, side, self.move_kind(id, side)));
                    }
                }
                (Some(_), Some(_)) => {
                    let ordered = |side| {
                        self.children(id, side)
                            .filter(|&child| {
                                self.at(child, side).is_some_and(Site::order_sensitive)
                            })
                            .collect::<Vec<_>>()
                    };
                    let base = ordered(BASE);
                    let revised = ordered(side);
                    if !same_relative_order(&base, &revised) {
                        changes.push(self.change(id, side, ChangeKind::Reorder));
                    }
                }
                _ => {}
            }
        }
        changes.sort_by(|left, right| {
            (&left.address, left.kind, left.before, left.after).cmp(&(
                &right.address,
                right.kind,
                right.before,
                right.after,
            ))
        });
        changes
    }

    fn move_kind(&self, id: usize, side: usize) -> ChangeKind {
        let old = self.parent(id, BASE);
        let new = self.parent(id, side);
        let owner = |group, side| self.parent(group, side).unwrap_or(group);
        if let (Some(old), Some(new)) = (old, new) {
            let old = owner(old, BASE);
            let new = owner(new, side);
            let ancestor = |mut current, target, side| {
                while let Some(parent) = self.parent(current, side) {
                    if parent == target {
                        return true;
                    }
                    current = parent;
                }
                false
            };
            if self.at(new, BASE).is_none() && ancestor(new, old, side) {
                return ChangeKind::Wrap;
            }
            if self.at(old, side).is_none() && ancestor(old, new, BASE) {
                return ChangeKind::Unwrap;
            }
        }
        ChangeKind::Move
    }
}

fn common_order(left: &[usize], right: &[usize]) -> Vec<usize> {
    let right: BTreeSet<_> = right.iter().copied().collect();
    left.iter()
        .copied()
        .filter(|id| right.contains(id))
        .collect()
}

fn same_relative_order(left: &[usize], right: &[usize]) -> bool {
    common_order(left, right) == common_order(right, left)
}

#[derive(Clone, Copy)]
struct Selection {
    content: usize,
    parent: Option<usize>,
}

struct Merged<'a, 'b> {
    alignment: &'a Alignment<'b, 3>,
    selected: Vec<Option<Selection>>,
    order: BTreeMap<usize, Vec<usize>>,
    conflicts: Vec<UpgradeConflict>,
}

impl<'a, 'b> Merged<'a, 'b> {
    fn new(alignment: &'a Alignment<'b, 3>) -> Self {
        let count = alignment.by_id.len();
        let mut output = Self {
            alignment,
            selected: vec![None; count],
            order: BTreeMap::new(),
            conflicts: Vec::new(),
        };
        for (parent, label, sites) in &alignment.ambiguous {
            let trees = |side: usize| {
                sites[side]
                    .iter()
                    .map(|&index| alignment.docs[side].sites[index].tree)
                    .collect::<Vec<_>>()
            };
            let base = trees(BASE);
            let local = trees(LOCAL);
            let upstream = trees(UPSTREAM);
            if base != local && base != upstream && local != upstream {
                let mut conflict = output.conflict(*parent, ConflictKind::AmbiguousIdentity);
                conflict.address.push(label.clone());
                output.conflicts.push(conflict);
            }
        }
        for id in 0..count {
            output.selected[id] = output.select(id);
        }
        let mut attached = vec![Vec::new(); count];
        for id in 1..count {
            let Some(selection) = output.selected[id] else {
                continue;
            };
            if let Some(parent) = selection
                .parent
                .filter(|&parent| output.selected[parent].is_some())
            {
                attached[parent].push(id);
            } else {
                output.push_conflict(id, ConflictKind::DeleteEdit);
            }
        }
        if output.conflicts.is_empty()
            && let Some(kind) = structure_error(&output.selected)
        {
            output.push_conflict(0, kind);
        }
        for (id, children) in attached.into_iter().enumerate() {
            if let Some(selection) = output.selected[id]
                && let Some(site) = alignment.at(id, selection.content)
            {
                match site.layout {
                    Layout::List { present, .. } => {
                        if !present && !children.is_empty() {
                            output.push_conflict(id, ConflictKind::DeleteEdit);
                        }
                        let order = output.list_order(id, &children);
                        output.order.insert(id, order);
                    }
                    Layout::Item => {
                        if alignment
                            .children(id, selection.content)
                            .filter(|&child| output.selected[child].is_some())
                            .count()
                            != children.len()
                        {
                            output.push_conflict(id, ConflictKind::EditEdit);
                        }
                    }
                }
            }
        }
        output.check_property_slots();
        output
    }

    fn conflict(&self, id: usize, kind: ConflictKind) -> UpgradeConflict {
        let input = [LOCAL, UPSTREAM, BASE]
            .into_iter()
            .find(|&side| self.alignment.at(id, side).is_some())
            .unwrap_or(BASE);
        UpgradeConflict {
            address: self.alignment.address(id, input),
            kind,
            base: self.alignment.text(id, BASE),
            local: self.alignment.text(id, LOCAL),
            upstream: self.alignment.text(id, UPSTREAM),
        }
    }

    fn push_conflict(&mut self, id: usize, kind: ConflictKind) {
        self.conflicts.push(self.conflict(id, kind));
    }

    fn select(&mut self, id: usize) -> Option<Selection> {
        let align = self.alignment;
        let base = align.at(id, BASE);
        let local = align.at(id, LOCAL);
        let upstream = align.at(id, UPSTREAM);
        let keep = |content| {
            Some(Selection {
                content,
                parent: align.parent(id, content),
            })
        };
        match (base, local, upstream) {
            (_, None, None) => None,
            (None, Some(_), None) => keep(LOCAL),
            (None, None, Some(_)) => keep(UPSTREAM),
            (Some(base), Some(survivor), None) | (Some(base), None, Some(survivor)) => {
                let side = if local.is_some() { LOCAL } else { UPSTREAM };
                if survivor.own != base.own
                    || survivor.comments != base.comments
                    || align.parent(id, side) != align.parent(id, BASE)
                {
                    self.push_conflict(id, ConflictKind::DeleteEdit);
                }
                None
            }
            (base, Some(local), Some(upstream)) => {
                let kind = if base.is_some() {
                    ConflictKind::EditEdit
                } else {
                    ConflictKind::AddAdd
                };
                let content = if local.own == upstream.own
                    || base.is_some_and(|base| base.own == upstream.own)
                {
                    LOCAL
                } else if base.is_some_and(|base| base.own == local.own) {
                    UPSTREAM
                } else {
                    self.push_conflict(id, kind);
                    LOCAL
                };
                let old = align.parent(id, BASE);
                let local = align.parent(id, LOCAL);
                let upstream = align.parent(id, UPSTREAM);
                let parent = if local == upstream || base.is_some() && upstream == old {
                    local
                } else if base.is_some() && local == old {
                    upstream
                } else {
                    self.push_conflict(id, ConflictKind::MoveMove);
                    local
                };
                Some(Selection { content, parent })
            }
        }
    }

    fn list_order(&mut self, parent: usize, children: &[usize]) -> Vec<usize> {
        let align = self.alignment;
        let children: BTreeSet<_> = children.iter().copied().collect();
        let current = |side| {
            align
                .children(parent, side)
                .filter(|id| children.contains(id))
                .collect::<Vec<_>>()
        };
        let base = current(BASE);
        let local = current(LOCAL);
        let upstream = current(UPSTREAM);
        let shared: BTreeSet<_> = common_order(&common_order(&base, &local), &upstream)
            .into_iter()
            .collect();
        let comparable = |order: &[usize]| {
            order
                .iter()
                .copied()
                .filter(|id| shared.contains(id))
                .collect::<Vec<_>>()
        };
        let base_common = comparable(&base);
        let local_common = comparable(&local);
        let upstream_common = comparable(&upstream);
        if base_common != local_common
            && base_common != upstream_common
            && local_common != upstream_common
        {
            self.push_conflict(parent, ConflictKind::Reorder);
        }
        let (primary, secondary) = if base_common == local_common && base_common != upstream_common
        {
            (upstream, local)
        } else {
            (local, upstream)
        };
        weave(primary, secondary)
    }

    fn check_property_slots(&mut self) {
        let mut conflicts = Vec::new();
        for id in 0..self.selected.len() {
            let Some(selection) = self.selected[id] else {
                continue;
            };
            if !self
                .alignment
                .at(id, selection.content)
                .is_some_and(|site| site.role == K::Node)
            {
                continue;
            }
            let mut names = BTreeMap::new();
            for child in self
                .alignment
                .children(id, selection.content)
                .flat_map(|group| self.order.get(&group).into_iter().flatten())
            {
                let Some(value) = self.selected[*child] else {
                    continue;
                };
                let Some(site) = self.alignment.at(*child, value.content) else {
                    continue;
                };
                if !matches!(site.role, K::Property | K::Actual) || site.label.starts_with('$') {
                    continue;
                }
                if let Some(other) = names.insert(&site.label, *child) {
                    let text = |side| {
                        self.alignment
                            .text(*child, side)
                            .or_else(|| self.alignment.text(other, side))
                    };
                    let base = text(BASE);
                    conflicts.push(UpgradeConflict {
                        address: self
                            .alignment
                            .address(id, selection.content)
                            .into_iter()
                            .chain([site.label.clone()])
                            .collect(),
                        kind: if base.is_some() {
                            ConflictKind::EditEdit
                        } else {
                            ConflictKind::AddAdd
                        },
                        base,
                        local: text(LOCAL),
                        upstream: text(UPSTREAM),
                    });
                }
            }
        }
        self.conflicts.extend(conflicts);
    }

    fn render(&self, id: usize, output: &mut String) {
        let Some(selection) = self.selected[id] else {
            return;
        };
        let side = selection.content;
        let align = self.alignment;
        let doc = &align.docs[side];
        let site = align.at(id, side).expect("selected CST site");
        if site.list() {
            self.render_list(id, side, output);
            return;
        }
        let format_side = if align.at(id, LOCAL).is_some() {
            LOCAL
        } else {
            side
        };
        let layout_doc = &align.docs[format_side];
        let layout = align.at(id, format_side).expect("formatting CST site");
        output.push_str(&layout_doc.text[layout.span.start..layout.core.start]);
        if side != format_side && site.children.is_empty() && layout.children.is_empty() {
            layout_doc.replace_core(layout.core.clone(), doc, site.core.clone(), output);
        } else {
            let mut start = site.core.start;
            for (&index, child) in site.children.iter().zip(align.children(id, side)) {
                let group = &doc.sites[index];
                let chosen =
                    self.selected[child].and_then(|selection| align.at(child, selection.content));
                let prefix = &doc.text[start..group.span.start];
                if group.present_list() && !chosen.is_some_and(Site::present_list) {
                    output.push_str(prefix.trim_end_matches([' ', '\t']));
                } else {
                    output.push_str(prefix);
                }
                if group.span.is_empty()
                    && chosen.is_some_and(|site| {
                        matches!(
                            site.layout,
                            Layout::List {
                                kind: ListKind::Hard | ListKind::Attachments,
                                present: true,
                                ..
                            }
                        )
                    })
                    && !output.ends_with(|character: char| character.is_ascii_whitespace())
                {
                    output.push(' ');
                }
                self.render(child, output);
                start = group.span.end;
            }
            output.push_str(&doc.text[start..site.core.end]);
        }
        output.push_str(&layout_doc.text[layout.core.end..layout.span.end]);
    }

    fn layout_side(&self, id: usize) -> usize {
        if self.alignment.at(id, LOCAL).is_some() {
            LOCAL
        } else {
            self.selected[id].expect("merged site").content
        }
    }

    fn line_comment_suffix_len(&self, id: usize) -> Option<usize> {
        let side = self.layout_side(id);
        let site = self.alignment.at(id, side)?;
        self.alignment.docs[side]
            .ends_line_comment(site)
            .then_some(site.span.end - site.core.end)
    }

    fn needs_hard_separator(&self, id: usize) -> bool {
        let align = self.alignment;
        let format_side = self.layout_side(id);
        let layout = align.at(id, format_side).expect("formatting CST site");
        if align.docs[format_side].has_terminator(layout) {
            return false;
        }
        let side = self.selected[id].expect("merged site").content;
        let site = align.at(id, side).expect("selected CST site");
        match site.role {
            K::Node | K::Slot => !align.children(id, side).any(|child| {
                self.selected[child].is_some_and(|selection| {
                    align
                        .at(child, selection.content)
                        .is_some_and(|site| site.label == "$body0" && site.present_list())
                })
            }),
            K::On | K::StandaloneBlock => !align.docs[side].text[site.core.clone()].ends_with('}'),
            _ => !site
                .children
                .iter()
                .any(|&index| align.docs[side].sites[index].label.starts_with("$body")),
        }
    }

    fn render_list(&self, id: usize, side: usize, output: &mut String) {
        let align = self.alignment;
        let site_at = |side| align.at(id, side);
        let present = |side| site_at(side).is_some_and(Site::present_list);
        if !present(side) {
            return;
        }
        let side = if present(LOCAL) { LOCAL } else { side };
        let doc = &align.docs[side];
        let site = site_at(side).expect("selected CST list");
        let Layout::List { kind, inner, .. } = &site.layout else {
            return;
        };
        let order = &self.order[&id];
        let physical: BTreeMap<_, _> = align
            .children(id, side)
            .enumerate()
            .map(|(index, id)| (id, index))
            .collect();
        let physical_site = |index: usize| &doc.sites[site.children[index]];
        let first = site.children.first().map(|&index| &doc.sites[index]);
        let last = site.children.last().map(|&index| &doc.sites[index]);
        let indent = first
            .and_then(|first| doc.indent(first.span.start))
            .map(str::to_owned)
            .unwrap_or_else(|| {
                if id == 0 {
                    return String::new();
                }
                let outer = site
                    .parent
                    .and_then(|parent| doc.indent(doc.sites[parent].span.start))
                    .unwrap_or("");
                format!("{outer}    ")
            });
        let multiline = id == 0 || doc.text[inner.clone()].contains('\n');
        output.push_str(&doc.text[site.span.start..inner.start]);
        if order.is_empty() && first.is_none() {
            output.push_str(&doc.text[inner.clone()]);
        } else {
            let tail = last.map_or(inner.end, |last| last.span.end);
            let head = first.map_or(inner.end, |first| first.span.start);
            output.push_str(&doc.text[inner.start..head]);
            if !order.is_empty() && first.is_none() && *kind == ListKind::Hard {
                if id == 0 || multiline {
                    if !output.ends_with('\n') {
                        output.push_str(doc.newline());
                    }
                    output.push_str(&indent);
                } else if head == inner.start {
                    output.push(' ');
                }
            }
            let retained: BTreeSet<_> = order.iter().copied().collect();
            let mut detached = BTreeMap::<Option<usize>, Vec<_>>::new();
            let mut next = None;
            for (position, child) in align
                .children(id, side)
                .enumerate()
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
            {
                if retained.contains(&child) {
                    next = Some(child);
                } else if position > 0 {
                    let gap =
                        physical_site(position - 1).span.end..physical_site(position).span.start;
                    if doc.has_comment(gap.clone()) {
                        detached.entry(next).or_default().push(gap);
                    }
                }
            }
            let mut previous = None;
            let mut previous_child = None;
            let mut anchors = order
                .iter()
                .filter_map(|child| physical.get(child).copied())
                .peekable();
            let mut copied_gap = None;
            for &child in order {
                let position = physical.get(&child).copied();
                let anchor = anchors.peek().copied();
                if position.is_some() {
                    anchors.next();
                }
                let gap = anchor
                    .filter(|&anchor| anchor > 0 && copied_gap != Some(anchor))
                    .and_then(|anchor| {
                        let gap =
                            physical_site(anchor - 1).span.end..physical_site(anchor).span.start;
                        (previous
                            .zip(position)
                            .is_some_and(|(previous, position)| previous + 1 == position)
                            || doc.has_comment(gap.clone()))
                        .then_some((anchor, gap))
                    });
                let before_gap = output.len();
                let comment = previous_child.and_then(|id| self.line_comment_suffix_len(id));
                if let Some(gaps) = detached.remove(&Some(child)) {
                    for gap in gaps.into_iter().rev() {
                        doc.copy_gap(gap, true, output);
                    }
                }
                let destination = match gap {
                    Some((anchor, gap)) => {
                        copied_gap = Some(anchor);
                        let target = doc.indent(physical_site(anchor).span.start);
                        let raw = &doc.text[gap.clone()];
                        if *kind == ListKind::Hard
                            && (comment.is_some()
                                || previous_child.is_some_and(|id| self.needs_hard_separator(id)))
                            && !raw.contains('\n')
                        {
                            output.push_str(doc.newline());
                            output.push_str(target.unwrap_or(&indent));
                            if doc.has_comment(gap.clone()) {
                                output.push_str(raw);
                            }
                            target.or(Some(indent.as_str()))
                        } else {
                            doc.copy_gap(
                                gap,
                                *kind == ListKind::Comma && previous_child.is_none(),
                                output,
                            );
                            target
                        }
                    }
                    None if previous_child.is_none() => first
                        .and_then(|first| doc.indent(first.span.start))
                        .or_else(|| multiline.then_some(indent.as_str())),
                    None => {
                        let anchors = position
                            .and_then(|position| doc.indent(physical_site(position).span.start));
                        match kind {
                            ListKind::Hard => {
                                output.push_str(doc.newline());
                                output.push_str(anchors.unwrap_or(&indent));
                            }
                            ListKind::Comma if multiline || comment.is_some() => {
                                if let Some(suffix) = comment {
                                    output.insert(before_gap - suffix, ',');
                                } else {
                                    output.push(',');
                                }
                                output.push_str(doc.newline());
                                output.push_str(anchors.unwrap_or(&indent));
                            }
                            ListKind::Comma => output.push_str(", "),
                            ListKind::Attachments | ListKind::Group => output.push(' '),
                        }
                        anchors.or_else(|| {
                            (*kind == ListKind::Hard || multiline || comment.is_some())
                                .then_some(indent.as_str())
                        })
                    }
                };
                let child_layout = self.layout_side(child);
                let origin = align
                    .at(child, child_layout)
                    .and_then(|site| align.docs[child_layout].indent(site.span.start));
                if let Some((from, to)) = origin.zip(destination).filter(|(from, to)| from != to) {
                    let mut fragment = String::new();
                    self.render(child, &mut fragment);
                    syntax::reindent(&fragment, from, to, output);
                } else {
                    self.render(child, output);
                }
                previous = position;
                previous_child = Some(child);
            }
            if !order.is_empty() && first.is_none() && *kind == ListKind::Hard && id != 0 {
                if multiline {
                    output.push_str(doc.newline());
                    if let Some(outer) = site
                        .parent
                        .and_then(|parent| doc.indent(doc.sites[parent].span.start))
                    {
                        output.push_str(outer);
                    }
                } else {
                    output.push(' ');
                }
            }
            if let Some(gaps) = detached.remove(&None) {
                for gap in gaps.into_iter().rev() {
                    doc.copy_gap(gap, true, output);
                }
            }
            if previous_child
                .and_then(|id| self.line_comment_suffix_len(id))
                .is_some()
                && !doc.text[tail..inner.end].contains('\n')
            {
                output.push_str(doc.newline());
            }
            doc.copy_gap(
                tail..inner.end,
                order.is_empty() && *kind == ListKind::Comma,
                output,
            );
        }
        output.push_str(&doc.text[inner.end..site.span.end]);
    }
}

fn structure_error(selected: &[Option<Selection>]) -> Option<ConflictKind> {
    let mut depths = vec![0; selected.len()];
    let mut visiting = vec![UNMATCHED; selected.len()];
    let maximum = fret_syntax::ParseLimits::default().max_depth * 2;
    let mut path = Vec::new();
    for start in 0..selected.len() {
        let mut pending = Some(start);
        let mut depth = 0;
        while let Some(id) = pending {
            if visiting[id] == start {
                return Some(ConflictKind::MoveMove);
            }
            if depths[id] != 0 {
                depth = depths[id];
                break;
            }
            visiting[id] = start;
            path.push(id);
            pending = selected[id].and_then(|selection| selection.parent);
        }
        if depth + path.len() > maximum {
            return Some(ConflictKind::InvalidMerge);
        }
        while let Some(id) = path.pop() {
            depth += 1;
            depths[id] = depth;
        }
    }
    None
}

fn weave(primary: Vec<usize>, secondary: Vec<usize>) -> Vec<usize> {
    let existing: BTreeSet<_> = primary.iter().copied().collect();
    let mut added = BTreeMap::<Option<usize>, Vec<usize>>::new();
    let mut pending = Vec::new();
    for id in secondary {
        if existing.contains(&id) {
            added.insert(Some(id), std::mem::take(&mut pending));
        } else {
            pending.push(id);
        }
    }
    added.insert(None, pending);
    let mut order = Vec::new();
    for id in primary {
        order.extend(added.remove(&Some(id)).into_iter().flatten());
        order.push(id);
    }
    order.extend(added.remove(&None).into_iter().flatten());
    order
}
