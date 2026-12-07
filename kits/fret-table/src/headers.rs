use std::{
    collections::{HashMap, HashSet},
    ops::Range,
};

use crate::{ColumnKey, ColumnPin, RowKey, TableError};

/// A tree of header labels over the table's keyed leaf columns. Presentation order,
/// visibility, and pinning remain properties of the leaf columns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnGroup {
    pub key: RowKey,
    pub label: RowKey,
    pub children: Vec<ColumnGroupChild>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ColumnGroupChild {
    Leaf(ColumnKey),
    Group(ColumnGroup),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeaderKind {
    Group {
        key: RowKey,
        label: RowKey,
    },
    Leaf(ColumnKey),
    /// A logical slot already covered by a leaf's row span. Skip it when painting.
    Placeholder(ColumnKey),
}

/// One span in a header row. Its logical span includes virtualized leaves, while
/// its geometry is expressed in viewport-local logical pixels. Clip to the pin region.
#[derive(Debug, Clone, PartialEq)]
pub struct HeaderCell {
    pub kind: HeaderKind,
    pub pin: ColumnPin,
    pub first_column: usize,
    pub col_span: usize,
    pub row_span: usize,
    pub x: f64,
    pub width: f64,
    pub visible: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HeaderRow {
    pub depth: usize,
    pub cells: Vec<HeaderCell>,
}

#[derive(Debug, Clone)]
pub(crate) struct HeaderSpan {
    pub kind: HeaderKind,
    pub pin: ColumnPin,
    pub columns: Range<usize>,
    pub row_span: usize,
}

pub(crate) fn group_paths(
    groups: &[ColumnGroup],
    exists: impl Fn(&str) -> bool,
) -> Result<HashMap<&str, Vec<&ColumnGroup>>, TableError> {
    fn visit<'a>(
        group: &'a ColumnGroup,
        exists: &impl Fn(&str) -> bool,
        group_keys: &mut HashSet<&'a str>,
        paths: &mut HashMap<&'a str, Vec<&'a ColumnGroup>>,
        path: &mut Vec<&'a ColumnGroup>,
    ) -> Result<(), TableError> {
        if !group_keys.insert(group.key.as_str()) {
            return Err(TableError::DuplicateColumnGroup(group.key.clone()));
        }
        path.push(group);
        for child in &group.children {
            match child {
                ColumnGroupChild::Leaf(key) => {
                    if !exists(key) {
                        return Err(TableError::UnknownGroupLeaf(key.clone()));
                    }
                    if paths.insert(key.as_str(), path.clone()).is_some() {
                        return Err(TableError::RepeatedGroupLeaf(key.clone()));
                    }
                }
                ColumnGroupChild::Group(child) => visit(child, exists, group_keys, paths, path)?,
            }
        }
        path.pop();
        Ok(())
    }
    let mut paths = HashMap::new();
    let mut keys = HashSet::new();
    let mut path = Vec::new();
    for group in groups {
        visit(group, &exists, &mut keys, &mut paths, &mut path)?;
    }
    Ok(paths)
}

pub(crate) fn retain_leaves(groups: &mut Vec<ColumnGroup>, exists: &impl Fn(&str) -> bool) {
    groups.retain_mut(|group| retain_group(group, exists));
}

fn retain_group(group: &mut ColumnGroup, exists: &impl Fn(&str) -> bool) -> bool {
    group.children.retain_mut(|child| match child {
        ColumnGroupChild::Leaf(key) => exists(key),
        ColumnGroupChild::Group(group) => retain_group(group, exists),
    });
    !group.children.is_empty()
}

/// Rebuilt on topology changes only. A group spanning disjoint runs or pin regions
/// gets one span per run. Shallow leaves span all remaining header rows.
pub(crate) fn header_spans<'a>(
    leaves: impl Iterator<Item = (&'a ColumnKey, ColumnPin)> + Clone,
    paths: &HashMap<&str, Vec<&ColumnGroup>>,
) -> Vec<Vec<HeaderSpan>> {
    let depth = leaves
        .clone()
        .map(|(key, _)| paths.get(key.as_str()).map_or(1, |path| path.len() + 1))
        .max()
        .unwrap_or(0);
    let mut rows = vec![Vec::<HeaderSpan>::new(); depth];
    for (index, (key, pin)) in leaves.enumerate() {
        let path = paths.get(key.as_str()).map_or(&[][..], Vec::as_slice);
        for (level, spans) in rows.iter_mut().enumerate() {
            let (kind, row_span) = if let Some(group) = path.get(level) {
                (
                    HeaderKind::Group {
                        key: group.key.clone(),
                        label: group.label.clone(),
                    },
                    1,
                )
            } else if level == path.len() {
                (HeaderKind::Leaf(key.clone()), depth - level)
            } else {
                (HeaderKind::Placeholder(key.clone()), 0)
            };
            if let Some(last) = spans.last_mut()
                && last.pin == pin
                && last.kind == kind
                && matches!(&kind, HeaderKind::Group { .. })
            {
                last.columns.end += 1;
            } else {
                spans.push(HeaderSpan {
                    kind,
                    pin,
                    columns: index..index + 1,
                    row_span,
                });
            }
        }
    }
    rows
}
