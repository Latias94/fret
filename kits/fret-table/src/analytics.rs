use std::{
    cmp::Ordering,
    collections::{BTreeMap, HashMap, HashSet},
    fmt,
    sync::Arc,
};

use fret_core::UiValue;

use crate::{ColumnKey, Row, RowKey, rows::compare_cells};

/// A pure host-supplied row test. Install a new predicate when its inputs change.
#[derive(Clone)]
pub struct RowPredicate(Arc<dyn Fn(&Row) -> bool + Send + Sync>);

impl RowPredicate {
    pub fn new(predicate: impl Fn(&Row) -> bool + Send + Sync + 'static) -> Self {
        Self(Arc::new(predicate))
    }
}

impl fmt::Debug for RowPredicate {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RowPredicate")
            .finish_non_exhaustive()
    }
}

impl PartialEq for RowPredicate {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// All configured filters must match. Missing cells compare as `UiValue::Null`.
#[derive(Debug, Clone, PartialEq)]
pub enum Filter {
    Equals {
        column: ColumnKey,
        value: UiValue,
    },
    Contains {
        column: ColumnKey,
        text: RowKey,
    },
    ContainsInsensitive {
        column: ColumnKey,
        text: RowKey,
    },
    /// Inclusive bounds. `None` leaves a side open. Non-finite bounds match nothing.
    NumberRange {
        column: ColumnKey,
        min: Option<f64>,
        max: Option<f64>,
    },
    OneOf {
        column: ColumnKey,
        values: HashSet<UiValue>,
    },
    /// A column-scoped predicate is omitted from that column's facet. `None` is global.
    Custom {
        column: Option<ColumnKey>,
        predicate: RowPredicate,
    },
}

impl Filter {
    pub(crate) fn column(&self) -> Option<&ColumnKey> {
        match self {
            Self::Equals { column, .. }
            | Self::Contains { column, .. }
            | Self::ContainsInsensitive { column, .. }
            | Self::NumberRange { column, .. }
            | Self::OneOf { column, .. } => Some(column),
            Self::Custom { column, .. } => column.as_ref(),
        }
    }
}

pub(crate) enum PreparedFilter<'a> {
    Plain(&'a Filter),
    ContainsInsensitive { column: &'a ColumnKey, text: String },
}

impl<'a> From<&'a Filter> for PreparedFilter<'a> {
    fn from(filter: &'a Filter) -> Self {
        match filter {
            Filter::ContainsInsensitive { column, text } => Self::ContainsInsensitive {
                column,
                text: text.to_lowercase(),
            },
            _ => Self::Plain(filter),
        }
    }
}

impl PreparedFilter<'_> {
    pub fn matches(&self, row: &Row) -> bool {
        let cell = |column| row.cell(column).unwrap_or(&UiValue::Null);
        match self {
            Self::ContainsInsensitive { column, text } => cell(column)
                .as_str()
                .is_some_and(|value| value.to_lowercase().contains(text.as_str())),
            Self::Plain(filter) => match filter {
                Filter::Equals { column, value } => cell(column) == value,
                Filter::Contains { column, text } => cell(column)
                    .as_str()
                    .is_some_and(|value| value.contains(text.as_str())),
                Filter::NumberRange { column, min, max } => {
                    let value = cell(column);
                    number(value).is_some()
                        && min.is_none_or(|min| {
                            min.is_finite()
                                && compare_cells(value, &UiValue::F64(min)) != Ordering::Less
                        })
                        && max.is_none_or(|max| {
                            max.is_finite()
                                && compare_cells(value, &UiValue::F64(max)) != Ordering::Greater
                        })
                }
                Filter::OneOf { column, values } => values.contains(cell(column)),
                Filter::Custom { predicate, .. } => (predicate.0)(row),
                Filter::ContainsInsensitive { .. } => unreachable!("compiled substring filter"),
            },
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ColumnFacets {
    /// Distinct values and counts in source order of first occurrence.
    pub unique_counts: Vec<(UiValue, usize)>,
    /// Exact typed minimum and maximum among finite numbers.
    pub min_max: Option<[UiValue; 2]>,
}

impl ColumnFacets {
    pub(crate) fn collect<'a>(values: impl Iterator<Item = &'a UiValue>) -> Self {
        let mut indices = HashMap::new();
        let mut unique_counts = Vec::new();
        let mut extent = None;
        for value in values {
            let index = *indices.entry(value).or_insert_with(|| {
                let index = unique_counts.len();
                unique_counts.push((value.clone(), 0));
                index
            });
            unique_counts[index].1 += 1;
            if number(value).is_some() {
                include(&mut extent, value);
            }
        }
        Self {
            unique_counts,
            min_max: extent.map(|bounds| bounds.map(UiValue::clone)),
        }
    }
}

/// `Count` counts matching records. The other operations use finite numeric cells only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Aggregation {
    Sum,
    Avg,
    Min,
    Max,
    Count,
}

pub(crate) fn aggregate<'a>(
    rows: impl IntoIterator<Item = &'a Row>,
    specs: &BTreeMap<ColumnKey, Aggregation>,
) -> BTreeMap<ColumnKey, UiValue> {
    let mut states: Vec<_> = specs
        .iter()
        .map(|(column, &op)| (column, op, AggregateState::default()))
        .collect();
    for row in rows {
        for (column, op, state) in &mut states {
            state.add(*op, row.cell(column));
        }
    }
    states
        .into_iter()
        .map(|(column, op, state)| (column.clone(), state.finish(op)))
        .collect()
}

#[derive(Default)]
struct AggregateState<'a> {
    count: u64,
    total: f64,
    extent: Option<[&'a UiValue; 2]>,
}

impl<'a> AggregateState<'a> {
    fn add(&mut self, op: Aggregation, value: Option<&'a UiValue>) {
        if op == Aggregation::Count {
            self.count += 1;
            return;
        }
        let Some((value, numeric)) = value.and_then(|value| Some((value, number(value)?))) else {
            return;
        };
        self.count += 1;
        match op {
            Aggregation::Sum => self.total += numeric,
            Aggregation::Avg => {
                let count = self.count as f64;
                self.total = if self.total.is_sign_negative() == numeric.is_sign_negative() {
                    self.total + (numeric - self.total) / count
                } else {
                    self.total * ((count - 1.0) / count) + numeric / count
                };
            }
            Aggregation::Min | Aggregation::Max => include(&mut self.extent, value),
            Aggregation::Count => {}
        }
    }

    fn finish(self, op: Aggregation) -> UiValue {
        match op {
            Aggregation::Count => UiValue::U64(self.count),
            Aggregation::Sum => UiValue::F64(self.total),
            Aggregation::Avg if self.count > 0 => UiValue::F64(self.total),
            Aggregation::Min => self.extent.map_or(UiValue::Null, |[min, _]| min.clone()),
            Aggregation::Max => self.extent.map_or(UiValue::Null, |[_, max]| max.clone()),
            Aggregation::Avg => UiValue::Null,
        }
    }
}

fn number(value: &UiValue) -> Option<f64> {
    match *value {
        UiValue::I64(value) => Some(value as f64),
        UiValue::U64(value) => Some(value as f64),
        UiValue::F64(value) if value.is_finite() => Some(value),
        _ => None,
    }
}

fn include<'a>(extent: &mut Option<[&'a UiValue; 2]>, value: &'a UiValue) {
    let [min, max] = extent.get_or_insert([value; 2]);
    if compare_cells(value, min) == Ordering::Less {
        *min = value;
    }
    if compare_cells(value, max) == Ordering::Greater {
        *max = value;
    }
}
