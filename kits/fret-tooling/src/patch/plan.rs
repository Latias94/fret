use std::collections::BTreeSet;

use fret_syntax::{Parse, SyntaxKind as K, SyntaxNode, TextRange, ast};

use super::address::{self, *};
use super::*;

pub fn patch_declaration_digest(node: &SyntaxNode) -> String {
    sha256(node.text().as_bytes())
}

pub fn plan_patch(
    snapshot: &PatchSnapshot,
    batch: &PatchBatch,
    validate: Option<&mut SemanticValidator<'_>>,
) -> Result<PatchPlan> {
    if batch.protocol != 2 {
        return Err(conflict("expected PatchOp protocol 2"));
    }
    let baseline = snapshot.baseline();
    if batch.baseline != baseline {
        return Err(PatchError::Stale);
    }
    if !snapshot.sources.contains_key(&snapshot.entry) {
        return Err(conflict("entry source is not pinned"));
    }
    let mut planner = Planner {
        snapshot,
        documents: BTreeMap::new(),
        writes: BTreeMap::new(),
        creations: Vec::new(),
        handles: BTreeMap::new(),
        slots: BTreeSet::new(),
        anchors: Vec::new(),
        removed: Vec::new(),
    };
    for (uri, source) in &snapshot.sources {
        if uri != source.uri() {
            return Err(conflict("source URI does not match its physical key"));
        }
        planner
            .documents
            .insert(uri.clone(), strict(source.text())?);
    }
    for op in &batch.ops {
        planner.operation(op)?;
    }
    let structural: BTreeSet<_> = planner
        .removed
        .iter()
        .chain(&planner.anchors)
        .map(|item| planner.document(&item.input).to_owned())
        .collect();
    let baseline_addresses = structural
        .iter()
        .map(|uri| Ok((uri, address::ambiguities(planner.documents[uri].root())?)))
        .collect::<Result<BTreeMap<_, _>>>()?;
    let edits = planner.finish()?;
    let mut drafts = BTreeMap::new();
    for (uri, edits) in &edits {
        let source = &snapshot.sources[uri];
        let draft = source
            .apply(source.version(), edits)
            .map_err(|error| conflict(error.to_string()))?;
        let parsed = strict(draft.text())?;
        slots::validate_candidate_slots(snapshot, uri, &parsed)?;
        if let Some(baseline) = baseline_addresses.get(uri)
            && let Some(new) = address::ambiguities(parsed.root())?
                .difference(baseline)
                .next()
        {
            return Err(PatchError::Ambiguous(format!("{uri}: {new:?}")));
        }
        drafts.insert(uri.clone(), draft);
    }
    let approval = if let Some(validate) = validate {
        let candidate = snapshot
            .sources
            .iter()
            .map(|(uri, source)| {
                (
                    uri.clone(),
                    drafts.get(uri).unwrap_or(source).text().to_owned(),
                )
            })
            .collect();
        let reads = validate(&candidate).map_err(conflict)?;
        Some(patch_approval(
            batch,
            &sha256(
                &serde_json::to_vec(&(candidate, reads))
                    .expect("candidate sources are JSON serializable"),
            ),
        ))
    } else {
        None
    };
    Ok(PatchPlan {
        baseline,
        approval,
        edits,
        drafts,
    })
}

pub fn patch_approval(batch: &PatchBatch, candidate_digest: &str) -> String {
    sha256(
        &serde_json::to_vec(&(batch, candidate_digest))
            .expect("approval inputs are JSON serializable"),
    )
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Input {
    Physical(String),
    Created(usize),
}

#[derive(Clone)]
struct Resolved {
    input: Input,
    node: SyntaxNode,
}

struct Creation {
    anchor: Resolved,
    owner: String,
    fragment: Fragment,
}

struct Fragment {
    parsed: Parse,
    node: SyntaxNode,
    range: TextRange,
}

struct Write {
    range: TextRange,
    edits: Vec<TextEdit>,
}

struct Planner<'a> {
    snapshot: &'a PatchSnapshot,
    documents: BTreeMap<String, Parse>,
    writes: BTreeMap<Input, Vec<Write>>,
    creations: Vec<Creation>,
    handles: BTreeMap<String, usize>,
    slots: BTreeSet<(Input, u32, u32, SlotFamily, String)>,
    anchors: Vec<Resolved>,
    removed: Vec<Resolved>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum SlotFamily {
    Property,
    State,
    Default,
    Computed,
    Endpoint,
}

impl Planner<'_> {
    fn source(&self, input: &Input) -> &str {
        match input {
            Input::Physical(uri) => self.documents[uri].source(),
            Input::Created(index) => self.creations[*index].fragment.parsed.source(),
        }
    }

    fn document<'a>(&'a self, input: &'a Input) -> &'a str {
        match input {
            Input::Physical(uri) => uri,
            Input::Created(index) => self.document(&self.creations[*index].anchor.input),
        }
    }

    fn resolve(&self, target: &PatchTarget) -> Result<Resolved> {
        if let Some(handle) = &target.batch_handle {
            if !target.site.is_empty()
                || target.path.is_some()
                || target.projection.is_some()
                || target.edit_scope.is_some()
            {
                return Err(conflict("batch handle cannot have another locator"));
            }
            let index = *self
                .handles
                .get(handle)
                .ok_or_else(|| conflict("missing batch handle"))?;
            let creation = &self.creations[index];
            if target.document != self.document(&creation.anchor.input)
                || target.owner != creation.owner
                || !target.kind.matches(&creation.fragment.node)
            {
                return Err(conflict("batch target document, owner, or role differs"));
            }
            return Ok(Resolved {
                input: Input::Created(index),
                node: creation.fragment.node.clone(),
            });
        }
        let doc = self
            .documents
            .get(&target.document)
            .ok_or_else(|| conflict("missing physical document"))?;
        let node = address::resolve(doc.root(), target)?;
        verify_projection(&node, target, &self.snapshot.context.ordered_projections)?;
        Ok(Resolved {
            input: Input::Physical(target.document.clone()),
            node,
        })
    }

    fn operation(&mut self, op: &PatchOp) -> Result<()> {
        match op {
            PatchOp::SetProperty {
                target,
                slot,
                expect,
                replacement,
            } => {
                let target = self.resolve(target)?;
                self.property(&target, slot, expect, replacement)
            }
            PatchOp::UpdateState {
                target,
                name,
                expect,
                replacement,
            } => self.value(target, SlotFamily::State, name, expect, replacement),
            PatchOp::UpdateDefault {
                target,
                name,
                expect,
                replacement,
            } => self.value(target, SlotFamily::Default, name, expect, replacement),
            PatchOp::UpdateComputed {
                target,
                name,
                expect,
                replacement,
            } => self.value(target, SlotFamily::Computed, name, expect, replacement),
            PatchOp::AddEndpoint {
                target,
                endpoint,
                expect,
                replacement,
            } => self.endpoint(target, endpoint, expect, replacement),
            PatchOp::InsertBefore {
                expect,
                replacement,
                handle,
            } => {
                let anchor = self.before(expect)?;
                let parent = anchor
                    .node
                    .parent()
                    .ok_or_else(|| conflict("anchor has no parent"))?;
                let fragment = Fragment::in_parent(parent, &anchor.node, false, replacement)?;
                if is_rich_text_inline_list(parent) {
                    require_inline_entry(parent, &fragment.node)?;
                }
                let index = self.creations.len();
                if let Some(handle) = handle
                    && (handle.is_empty() || self.handles.insert(handle.clone(), index).is_some())
                {
                    return Err(conflict("empty or duplicate creation handle"));
                }
                self.creations.push(Creation {
                    anchor,
                    owner: expect.parent.owner.clone(),
                    fragment,
                });
                Ok(())
            }
            PatchOp::Move {
                target,
                expect,
                destination,
            } => {
                let target = self.resolve(target)?;
                self.check_neighbors(&target, expect)?;
                let anchor = self.before(destination)?;
                if target.input == anchor.input
                    && ancestors(&anchor.node).any(|node| same(node, &target.node))
                {
                    return Err(conflict("move destination is the source or its descendant"));
                }
                self.ensure_structural(&target)?;
                let owned = owned_item_range(&target.node);
                if syntax::comma_list(&target.node) || syntax::comma_list(&anchor.node) {
                    let list = anchor
                        .node
                        .parent()
                        .ok_or_else(|| conflict("anchor has no parent"))?;
                    if !syntax::comma_list(&target.node)
                        || !syntax::comma_list(&anchor.node)
                        || !target
                            .node
                            .parent()
                            .is_some_and(|parent| parent.kind() == list.kind())
                    {
                        return Err(conflict("move requires matching comma-separated lists"));
                    }
                    if is_rich_text_inline_list(list) {
                        require_inline_entry(list, &target.node)?;
                    }
                    let source = self.source(&target.input);
                    let end = syntax::declaration_range(&target.node).end;
                    let (range, entry, trailing_comment) =
                        match syntax::inline_delimiter(&target.node) {
                            Some(delimiter) => {
                                let range = TextRange::new(owned.start, delimiter.end);
                                let comment =
                                    owned.end > end || delimiter.end > delimiter.start + 1;
                                (range, slice(source, range).to_owned(), comment)
                            }
                            None => {
                                let text = slice(source, owned);
                                let (entry, trailing) = text.split_at((end - owned.start) as usize);
                                (owned, format!("{entry},{trailing}"), !trailing.is_empty())
                            }
                        };
                    self.insert_inline_before(&anchor, &entry, trailing_comment)?;
                    return self.remove(&target, range);
                }
                let moved = slice(self.source(&target.input), owned).to_owned();
                self.insert_before(&anchor, &moved)?;
                self.remove(&target, owned)
            }
            PatchOp::Remove { target, expect } => {
                let target = self.resolve(target)?;
                self.node_expect(&target, expect)?;
                if syntax::comma_list(&target.node) {
                    let owned = owned_item_range(&target.node);
                    let end =
                        syntax::inline_delimiter(&target.node).map_or(owned.end, |comma| comma.end);
                    return self.remove(&target, TextRange::new(owned.start, end));
                }
                let range = match target.node.kind() {
                    K::DirectiveAttachment | K::DeclSuffix | K::PartSpec => {
                        syntax::declaration_range(&target.node)
                    }
                    _ => owned_item_range(&target.node),
                };
                self.remove(&target, range)
            }
            PatchOp::Replace {
                target,
                expect,
                replacement,
            } => {
                let target = self.resolve(target)?;
                self.node_expect(&target, expect)?;
                let parent = target
                    .node
                    .parent()
                    .ok_or_else(|| conflict("cannot replace the module"))?;
                let fragment = match target.node.kind() {
                    K::DirectiveAttachment => Fragment::attachment(parent.kind(), replacement)?,
                    K::DeclSuffix => Fragment::suffix(parent.kind(), replacement)?,
                    K::PartSpec => Fragment::part_spec(replacement)?,
                    _ => Fragment::in_parent(parent, &target.node, true, replacement)?,
                };
                if is_rich_text_inline_list(parent) {
                    require_inline_entry(parent, &fragment.node)?;
                }
                fragment.reject_outer_comments()?;
                self.removed.push(target.clone());
                self.replace_syntax(&target.input, &target.node, &fragment.node)
            }
        }
    }

    fn node_expect(&self, target: &Resolved, expect: &PatchNodeExpect) -> Result<()> {
        self.ensure_structural(target)?;
        if !expect.kind.matches(&target.node)
            || patch_declaration_digest(&target.node) != expect.digest
        {
            return Err(conflict("old CST role or digest differs"));
        }
        Ok(())
    }

    fn ensure_structural(&self, target: &Resolved) -> Result<()> {
        if matches!(target.input, Input::Created(_))
            || !(is_list_item(&target.node)
                || matches!(
                    target.node.kind(),
                    K::DirectiveAttachment | K::DeclSuffix | K::PartSpec
                ))
        {
            return Err(conflict("expected a baseline declaration or attachment"));
        }
        Ok(())
    }

    fn before(&mut self, expect: &PatchBefore) -> Result<Resolved> {
        let anchor = self.resolve(&expect.anchor)?;
        if matches!(anchor.input, Input::Created(_)) {
            return Err(conflict(
                "destination anchor must belong to the original baseline",
            ));
        }
        let (previous, _) = self.neighbors(&anchor, &expect.parent)?;
        self.check_neighbor(&anchor.input, previous.as_ref(), expect.previous.as_ref())?;
        self.anchors.push(anchor.clone());
        Ok(anchor)
    }

    fn check_neighbors(&self, target: &Resolved, expect: &PatchNeighbors) -> Result<()> {
        let (previous, next) = self.neighbors(target, &expect.parent)?;
        self.check_neighbor(&target.input, previous.as_ref(), expect.previous.as_ref())?;
        self.check_neighbor(&target.input, next.as_ref(), expect.next.as_ref())
    }

    fn neighbors(
        &self,
        target: &Resolved,
        expected_parent: &PatchTarget,
    ) -> Result<(Option<SyntaxNode>, Option<SyntaxNode>)> {
        let parent = self.resolve(expected_parent)?;
        let actual_parent = target
            .node
            .parent()
            .ok_or_else(|| conflict("missing physical parent"))?;
        let accepts_parent = same(actual_parent, &parent.node)
            || matches!(
                actual_parent.kind(),
                K::ComponentBody
                    | K::NodeBody
                    | K::SkinBody
                    | K::SkinLeafBody
                    | K::ModBody
                    | K::ModPartBody
                    | K::Body
                    | K::CompParams
                    | K::Actuals
            ) && actual_parent
                .parent()
                .is_some_and(|owner| same(owner, &parent.node));
        if parent.input != target.input || !accepts_parent || !is_list_item(&target.node) {
            return Err(conflict("parent or declaration-list membership differs"));
        }
        let mut siblings = Vec::new();
        let mut found = false;
        for element in actual_parent.children_with_tokens() {
            match element {
                fret_syntax::SyntaxElement::Token(token)
                    if matches!(token.kind(), K::LBrace | K::RBrace) =>
                {
                    if found {
                        break;
                    }
                    siblings.clear();
                }
                fret_syntax::SyntaxElement::Node(node) if is_list_item(&node) => {
                    found |= same(&node, &target.node);
                    siblings.push(node);
                }
                _ => {}
            }
        }
        let index = siblings
            .iter()
            .position(|node| same(node, &target.node))
            .ok_or_else(|| conflict("not a sibling"))?;
        Ok((
            index.checked_sub(1).map(|prev| siblings[prev].clone()),
            siblings.get(index + 1).cloned(),
        ))
    }

    fn check_neighbor(
        &self,
        input: &Input,
        node: Option<&SyntaxNode>,
        expected: Option<&PatchTarget>,
    ) -> Result<()> {
        match (node, expected) {
            (None, None) => Ok(()),
            (Some(node), Some(expected)) => {
                let expected = self.resolve(expected)?;
                if *input == expected.input && same(node, &expected.node) {
                    Ok(())
                } else {
                    Err(conflict("adjacent sibling differs"))
                }
            }
            _ => Err(conflict("adjacent sibling presence differs")),
        }
    }

    fn insert_before(&mut self, anchor: &Resolved, text: &str) -> Result<()> {
        let source = self.source(&anchor.input);
        let start = owned_item_range(&anchor.node).start;
        let (pos, prefix, suffix) = insertion_layout(source, start, "");
        self.write(
            &anchor.input,
            TextRange::new(pos, pos),
            format!("{prefix}{text}{suffix}"),
        )
    }

    fn remove(&mut self, target: &Resolved, range: TextRange) -> Result<()> {
        self.removed.push(target.clone());
        self.write(&target.input, range, String::new())
    }

    fn insert_inline_before(
        &mut self,
        anchor: &Resolved,
        entry: &str,
        trailing_comment: bool,
    ) -> Result<()> {
        let source = self.source(&anchor.input);
        let start = owned_item_range(&anchor.node).start;
        let (pos, prefix, suffix) = insertion_layout(source, start, "");
        let replacement =
            if pos == start && !entry.contains('\n') && !trailing_comment && !prefix.is_empty() {
                format!("{entry} ")
            } else {
                format!("{prefix}{entry}{suffix}")
            };
        self.write(&anchor.input, TextRange::new(pos, pos), replacement)
    }

    fn write(&mut self, input: &Input, range: TextRange, replacement: String) -> Result<()> {
        self.record(
            input,
            range,
            vec![TextEdit {
                start: range.start as usize,
                end: range.end as usize,
                replacement,
            }],
        )
    }

    fn record(&mut self, input: &Input, range: TextRange, edits: Vec<TextEdit>) -> Result<()> {
        let writes = self.writes.entry(input.clone()).or_default();
        if writes.iter().any(|write| intersects(write.range, range)) {
            return Err(conflict(
                "overlapping writes or multiple writes at one insertion site",
            ));
        }
        writes.push(Write { range, edits });
        Ok(())
    }

    fn claim_slot(&mut self, target: &Resolved, family: SlotFamily, name: &str) -> Result<()> {
        let range = target.node.range();
        if self.slots.insert((
            target.input.clone(),
            range.start,
            range.end,
            family,
            name.into(),
        )) {
            Ok(())
        } else {
            Err(conflict(format!("duplicate canonical slot {name}")))
        }
    }

    fn finish(mut self) -> Result<BTreeMap<String, Vec<TextEdit>>> {
        if self.anchors.iter().any(|anchor| {
            self.removed.iter().any(|removed| {
                anchor.input == removed.input
                    && ancestors(&anchor.node).any(|ancestor| same(ancestor, &removed.node))
            })
        }) {
            return Err(conflict(
                "destination anchor or ancestor is being removed, replaced, or moved",
            ));
        }
        if self.removed.iter().any(|removed| {
            let range = removed.node.range();
            self.slots.iter().any(|(input, start, end, _, _)| {
                removed.input == *input && range.start <= *start && range.end >= *end
            })
        }) {
            return Err(conflict(
                "a removed or moved declaration contains an edited slot",
            ));
        }
        while let Some(creation) = self.creations.pop() {
            let input = Input::Created(self.creations.len());
            let mut text =
                slice(creation.fragment.parsed.source(), creation.fragment.range).to_owned();
            let offset = creation.fragment.range.start as usize;
            let mut end = syntax::declaration_range(&creation.fragment.node).end as usize - offset;
            for edit in drain_edits(self.writes.remove(&input)).into_iter().rev() {
                if edit.start < offset || edit.end > creation.fragment.range.end as usize {
                    return Err(conflict("batch-local edit escaped its declaration"));
                }
                let start = edit.start - offset;
                let old_end = edit.end - offset;
                if old_end <= end {
                    end = end - (old_end - start) + edit.replacement.len();
                }
                text.replace_range(start..old_end, &edit.replacement);
            }
            if syntax::comma_list(&creation.anchor.node) {
                let (entry, trailing) = text.split_at(end);
                let trailing = trailing.strip_prefix(',').unwrap_or(trailing);
                self.insert_inline_before(
                    &creation.anchor,
                    &format!("{entry},{trailing}"),
                    !trailing.trim().is_empty(),
                )?;
            } else {
                self.insert_before(&creation.anchor, &text)?;
            }
        }
        Ok(self
            .writes
            .into_iter()
            .filter_map(|(input, writes)| {
                let Input::Physical(uri) = input else {
                    return None;
                };
                let edits = drain_edits(Some(writes));
                (!edits.is_empty()).then_some((uri, edits))
            })
            .collect())
    }
}

fn require_inline_entry(list: &SyntaxNode, entry: &SyntaxNode) -> Result<()> {
    if syntax::accepts_inline(list, entry) {
        Ok(())
    } else {
        Err(conflict(
            "destination requires a rich text inline entry permitted by its argument",
        ))
    }
}

fn intersects(left: TextRange, right: TextRange) -> bool {
    left.start == right.start || left.start < right.end && right.start < left.end
}

fn drain_edits(writes: Option<Vec<Write>>) -> Vec<TextEdit> {
    let mut edits: Vec<_> = writes
        .into_iter()
        .flatten()
        .flat_map(|write| write.edits)
        .collect();
    edits.sort_unstable_by_key(|edit| (edit.start, edit.end));
    edits
}

pub(super) fn strict(source: &str) -> Result<Parse> {
    check_parse(fret_syntax::parse(source))
}

pub(super) fn check_parse(parsed: Parse) -> Result<Parse> {
    if let Some(diagnostic) = parsed.diagnostics().first() {
        return Err(conflict(format!(
            "{:?} at byte {}: {}",
            diagnostic.code, diagnostic.range.start, diagnostic.message
        )));
    }
    Ok(parsed)
}

pub(super) fn slice(source: &str, range: TextRange) -> &str {
    &source[range.start as usize..range.end as usize]
}

fn insertion_layout(source: &str, byte: u32, indent: &str) -> (u32, String, String) {
    let line = source[..byte as usize]
        .rsplit_once('\n')
        .map_or(0, |(before, _)| before.len() + 1);
    let prefix = &source[line..byte as usize];
    let newline = line_ending(source);
    if prefix.bytes().all(|byte| matches!(byte, b' ' | b'\t')) {
        (line as u32, format!("{prefix}{indent}"), newline.into())
    } else {
        let base = &prefix[..prefix.len() - prefix.trim_start_matches([' ', '\t']).len()];
        (
            byte,
            format!("{newline}{base}{indent}"),
            format!("{newline}{base}"),
        )
    }
}

pub(super) fn line_ending(source: &str) -> &'static str {
    if source
        .find('\n')
        .is_some_and(|index| index > 0 && source.as_bytes()[index - 1] == b'\r')
    {
        "\r\n"
    } else {
        "\n"
    }
}

mod slots;
mod syntax;
use syntax::{declaration, is_list_item, owned_item_range};
pub(crate) use syntax::{is_rich_text_inline, is_rich_text_inline_list};
