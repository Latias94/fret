use std::{
    cmp::Ordering,
    collections::{BTreeMap, HashMap, HashSet},
};

use fret_core::{
    UiValue,
    behaviors::{CollectionTopology, ItemEligibility},
};
use fret_data::ValueKey;

use crate::{ColumnKey, Filter, RowKey, TableError, analytics::PreparedFilter};

/// A record in source order. Parent keys refer to other records in the same dataset.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub key: RowKey,
    pub parent: Option<RowKey>,
    pub cells: BTreeMap<ColumnKey, UiValue>,
}

impl Row {
    pub fn new(key: impl Into<RowKey>) -> Self {
        Self {
            key: key.into(),
            parent: None,
            cells: BTreeMap::new(),
        }
    }

    pub fn cell(&self, column: &str) -> Option<&UiValue> {
        self.cells.get(column)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortDirection {
    Ascending,
    Descending,
}

/// Earlier entries have higher priority. Ties preserve source order among siblings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SortColumn {
    pub column: ColumnKey,
    pub direction: SortDirection,
}

/// Stable group identity. Values supported by Fret's selector keys use `Key`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum GroupValue {
    Key(ValueKey),
    /// IEEE 754 bits for finite floats that do not fit an integer selector key.
    Float(u64),
}

impl GroupValue {
    pub(crate) fn of(value: &UiValue) -> Self {
        match ValueKey::try_from(value) {
            Ok(key) => Self::Key(key),
            Err(_) => match value {
                UiValue::F64(value) if value.is_finite() => Self::Float(value.to_bits()),
                _ => Self::Key(ValueKey::Null),
            },
        }
    }
}

/// A synthetic group header has a separate identity from every application row.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TableRowKey {
    Data(RowKey),
    Group {
        column: ColumnKey,
        value: GroupValue,
    },
}

/// A row in the filtered, sorted, and expanded order before virtualization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableRow {
    pub key: TableRowKey,
    pub depth: usize,
    pub has_children: bool,
    pub expanded: bool,
}

#[derive(Debug, Default)]
pub(crate) struct RawRows {
    rows: Vec<Row>,
    keys: HashMap<RowKey, usize>,
    parents: Vec<Option<usize>>,
    parent_first: Vec<usize>,
}

impl RawRows {
    pub fn new(rows: Vec<Row>) -> Result<Self, TableError> {
        let mut keys = HashMap::with_capacity(rows.len());
        for (index, row) in rows.iter().enumerate() {
            if keys.insert(row.key.clone(), index).is_some() {
                return Err(TableError::DuplicateRow(row.key.clone()));
            }
        }

        let mut children = vec![Vec::new(); rows.len()];
        let mut parents = Vec::with_capacity(rows.len());
        let mut parent_first = Vec::with_capacity(rows.len());
        for (index, row) in rows.iter().enumerate() {
            let parent = if let Some(parent) = &row.parent {
                let Some(&parent_index) = keys.get(parent) else {
                    return Err(TableError::MissingParent {
                        row: row.key.clone(),
                        parent: parent.clone(),
                    });
                };
                children[parent_index].push(index);
                Some(parent_index)
            } else {
                parent_first.push(index);
                None
            };
            parents.push(parent);
        }
        let mut cursor = 0;
        while let Some(&index) = parent_first.get(cursor) {
            parent_first.extend_from_slice(&children[index]);
            cursor += 1;
        }
        if parent_first.len() != rows.len() {
            return Err(TableError::ParentCycle);
        }
        Ok(Self {
            rows,
            keys,
            parents,
            parent_first,
        })
    }

    pub fn get(&self, key: &str) -> Option<&Row> {
        self.keys.get(key).map(|&index| &self.rows[index])
    }

    pub fn iter(&self) -> impl Iterator<Item = &Row> {
        self.rows.iter()
    }

    pub fn matching<'a>(&'a self, projection: &'a RowProjection) -> impl Iterator<Item = &'a Row> {
        self.rows
            .iter()
            .zip(&projection.matched)
            .filter_map(|(row, &matched)| matched.then_some(row))
    }

    pub fn group_members<'a>(
        &'a self,
        projection: &'a RowProjection,
        key: &TableRowKey,
    ) -> Option<impl Iterator<Item = &'a Row>> {
        let &group = projection.group_by_key.get(key)?;
        let roots = &projection.roots[group].1;
        let mut pending: Vec<_> = roots.iter().rev().copied().collect();
        Some(std::iter::from_fn(move || {
            while let Some(index) = pending.pop() {
                pending.extend(projection.children[index].iter().rev().copied());
                if projection.matched[index] {
                    return Some(&self.rows[index]);
                }
            }
            None
        }))
    }

    pub fn retain_expansion_keys(&self, toggled: &mut HashSet<TableRowKey>) {
        let mut groups = HashMap::<_, HashSet<_>>::new();
        toggled.retain(|key| match key {
            TableRowKey::Data(key) => self.keys.contains_key(key),
            TableRowKey::Group { column, value } => groups
                .entry(column.clone())
                .or_insert_with(|| {
                    self.rows
                        .iter()
                        .filter(|row| row.parent.is_none())
                        .map(|row| GroupValue::of(row.cell(column).unwrap_or(&UiValue::Null)))
                        .collect()
                })
                .contains(value),
        });
    }

    pub fn move_relative(&mut self, source: &str, target: &str, after: bool) -> bool {
        let (Some(&source), Some(&target)) = (self.keys.get(source), self.keys.get(target)) else {
            return false;
        };
        let index = target + usize::from(after) - usize::from(source < target);
        if source == index {
            return false;
        }
        let row = self.rows.remove(source);
        self.rows.insert(index, row);
        *self = Self::new(std::mem::take(&mut self.rows)).expect("source order preserves ancestry");
        true
    }

    pub fn project(
        &self,
        filters: &[Filter],
        sort: &[SortColumn],
        group_by: Option<&ColumnKey>,
    ) -> RowProjection {
        let filters: Vec<_> = filters.iter().map(PreparedFilter::from).collect();
        let matched: Vec<_> = self
            .rows
            .iter()
            .map(|row| filters.iter().all(|filter| filter.matches(row)))
            .collect();
        let mut keep = matched.clone();
        if !filters.is_empty() {
            for &index in self.parent_first.iter().rev() {
                if keep[index]
                    && let Some(parent) = self.parents[index]
                {
                    keep[parent] = true;
                }
            }
        }
        let mut sorted: Vec<_> = (0..self.rows.len()).filter(|&index| keep[index]).collect();
        if !sort.is_empty() {
            sorted.sort_by(|&a, &b| compare_rows(&self.rows[a], &self.rows[b], sort));
        }

        let mut roots = Vec::new();
        let mut children = vec![Vec::new(); self.rows.len()];
        for index in sorted {
            match self.parents[index] {
                Some(parent) => children[parent].push(index),
                None => roots.push(index),
            }
        }

        let mut projected = Vec::new();
        let mut group_by_key = HashMap::new();
        if let Some(column) = group_by {
            let mut groups = Vec::<(_, Vec<_>)>::new();
            let mut lookup = HashMap::new();
            for index in roots {
                let value = self.rows[index].cell(column).unwrap_or(&UiValue::Null);
                let value = GroupValue::of(value);
                let slot = *lookup.entry(value.clone()).or_insert_with(|| {
                    groups.push((value, Vec::new()));
                    groups.len() - 1
                });
                groups[slot].1.push(index);
            }
            for (value, roots) in groups {
                let key = TableRowKey::Group {
                    column: column.clone(),
                    value,
                };
                group_by_key.insert(key.clone(), projected.len());
                projected.push((Some(key), roots));
            }
        } else {
            projected.push((None, roots));
        }
        RowProjection {
            roots: projected,
            children,
            matched,
            group_by_key,
        }
    }

    pub fn flatten(&self, projection: &RowProjection, toggled: &HashSet<TableRowKey>) -> RowOrder {
        let mut order = RowOrder::default();
        let mut pending = Vec::new();
        for (group, roots) in &projection.roots {
            if let Some(key) = group {
                let expanded = !toggled.contains(key);
                order.groups.push(order.rows.len());
                order.group_positions.insert(key.clone(), order.rows.len());
                order.rows.push(TableRow {
                    key: key.clone(),
                    depth: 0,
                    has_children: true,
                    expanded,
                });
                if !expanded {
                    continue;
                }
            }
            pending.extend(
                roots
                    .iter()
                    .rev()
                    .map(|&index| (index, usize::from(group.is_some()))),
            );
            while let Some((index, depth)) = pending.pop() {
                let key = self.rows[index].key.clone();
                order
                    .positions
                    .insert(key.clone(), (order.rows.len(), order.selectable.len()));
                order.selectable.push(key.clone());
                let key = TableRowKey::Data(key);
                let children = &projection.children[index];
                let has_children = !children.is_empty();
                let expanded = has_children && toggled.contains(&key);
                order.rows.push(TableRow {
                    key,
                    depth,
                    has_children,
                    expanded,
                });
                if expanded {
                    pending.extend(children.iter().rev().map(|&child| (child, depth + 1)));
                }
            }
        }
        order
    }
}

#[derive(Debug, Default)]
pub(crate) struct RowProjection {
    roots: Vec<(Option<TableRowKey>, Vec<usize>)>,
    children: Vec<Vec<usize>>,
    matched: Vec<bool>,
    group_by_key: HashMap<TableRowKey, usize>,
}

#[derive(Debug, Default)]
pub(crate) struct RowOrder {
    pub rows: Vec<TableRow>,
    pub groups: Vec<usize>,
    pub selectable: Vec<RowKey>,
    // Projection index followed by the data-only selection index.
    pub positions: HashMap<RowKey, (usize, usize)>,
    group_positions: HashMap<TableRowKey, usize>,
}

impl RowOrder {
    pub fn index(&self, key: &TableRowKey) -> Option<usize> {
        match key {
            TableRowKey::Data(key) => self.positions.get(key).map(|&(index, _)| index),
            TableRowKey::Group { .. } => self.group_positions.get(key).copied(),
        }
    }

    pub fn selection<'a, F: Fn(&RowKey) -> bool + 'a>(
        &'a self,
        raw: &'a RawRows,
        eligible: F,
    ) -> impl CollectionTopology<RowKey> + 'a {
        RowSelection {
            order: self,
            raw,
            eligible,
        }
    }
}

struct RowSelection<'a, F> {
    order: &'a RowOrder,
    raw: &'a RawRows,
    eligible: F,
}

impl<F: Fn(&RowKey) -> bool> CollectionTopology<RowKey> for RowSelection<'_, F> {
    fn eligibility(&self, key: &RowKey) -> ItemEligibility {
        use ItemEligibility as E;
        if self.order.positions.contains_key(key) {
            let mut flags = E::EXISTS | E::VISIBLE;
            flags.set(E::SELECTABLE | E::FOCUSABLE, (self.eligible)(key));
            flags
        } else if self.raw.get(key).is_some() {
            E::EXISTS
        } else {
            E::empty()
        }
    }

    fn presentation_order<'a>(&'a self) -> impl DoubleEndedIterator<Item = &'a RowKey>
    where
        RowKey: 'a,
    {
        self.order.selectable.iter()
    }

    fn presentation_index(&self, key: &RowKey) -> Option<usize> {
        self.order.positions.get(key).map(|&(_, index)| index)
    }

    fn range<'a>(&'a self, anchor: &RowKey, head: &RowKey) -> impl Iterator<Item = &'a RowKey>
    where
        RowKey: Eq + 'a,
    {
        let range = self
            .presentation_index(anchor)
            .zip(self.presentation_index(head));
        range
            .into_iter()
            .flat_map(|(a, b)| self.order.selectable[a.min(b)..=a.max(b)].iter())
    }
}

fn compare_rows(a: &Row, b: &Row, sort: &[SortColumn]) -> Ordering {
    for spec in sort {
        let a = a.cell(&spec.column).and_then(sortable);
        let b = b.cell(&spec.column).and_then(sortable);
        let order = match (a, b) {
            (Some(a), Some(b)) => match spec.direction {
                SortDirection::Ascending => compare_cells(a, b),
                SortDirection::Descending => compare_cells(b, a),
            },
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        };
        if order != Ordering::Equal {
            return order;
        }
    }
    Ordering::Equal
}

fn sortable(value: &UiValue) -> Option<&UiValue> {
    match value {
        UiValue::Bool(_) | UiValue::I64(_) | UiValue::U64(_) | UiValue::Str(_) => Some(value),
        UiValue::F64(n) if n.is_finite() => Some(value),
        _ => None,
    }
}

pub(crate) fn compare_cells(a: &UiValue, b: &UiValue) -> Ordering {
    use UiValue::{Bool, F64, I64, Str, U64};
    match (a, b) {
        (Bool(a), Bool(b)) => a.cmp(b),
        (I64(a), I64(b)) => a.cmp(b),
        (U64(a), U64(b)) => a.cmp(b),
        (I64(a), U64(b)) => compare_i64_u64(*a, *b),
        (U64(a), I64(b)) => compare_i64_u64(*b, *a).reverse(),
        (F64(a), F64(b)) => a.partial_cmp(b).unwrap_or(Ordering::Equal),
        (I64(a), F64(b)) => compare_int_float(*a, *b),
        (F64(a), I64(b)) => compare_int_float(*b, *a).reverse(),
        (U64(a), F64(b)) => compare_uint_float(*a, *b),
        (F64(a), U64(b)) => compare_uint_float(*b, *a).reverse(),
        (Str(a), Str(b)) => a.cmp(b),
        (Bool(_), _) | (_, Str(_)) => Ordering::Less,
        _ => Ordering::Greater,
    }
}

fn compare_i64_u64(a: i64, b: u64) -> Ordering {
    if a < 0 {
        Ordering::Less
    } else {
        (a as u64).cmp(&b)
    }
}

fn compare_int_float(a: i64, b: f64) -> Ordering {
    // Resolve rounded equality in integer space, including the exclusive upper bound.
    match (a as f64).partial_cmp(&b) {
        Some(Ordering::Equal) if b >= -(i64::MIN as f64) => Ordering::Less,
        Some(Ordering::Equal) => a.cmp(&(b as i64)),
        order => order.unwrap_or(Ordering::Equal),
    }
}

fn compare_uint_float(a: u64, b: f64) -> Ordering {
    if b < 0.0 {
        return Ordering::Greater;
    }
    if b >= u64::MAX as f64 {
        return Ordering::Less;
    }
    match (a as f64).partial_cmp(&b) {
        Some(Ordering::Equal) => a.cmp(&(b as u64)),
        order => order.unwrap_or(Ordering::Equal),
    }
}
