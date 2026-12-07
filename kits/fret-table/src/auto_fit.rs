use fret_core::{
    NodeId, NodeKind, TreeId, UiTree,
    layout::{AvailableSpace, Direction, LayoutDirection},
    text::{TextLayoutCache, TextStyle},
};

use crate::{ColumnKey, RowKey, Table};

/// Maximum number of evenly spaced projected records sampled in addition to bound cells.
pub const AUTO_FIT_SAMPLE_LIMIT: usize = 64;

/// One divider double-click. Resolve it with the application's retained text cache
/// before requesting the next window. No layout pass is needed to measure it.
#[derive(Debug)]
pub struct AutoFitRequest {
    pub(crate) column: ColumnKey,
    pub(crate) revision: (u64, u64),
    tree: TreeId,
    locale: Option<RowKey>,
    probes: Vec<FitProbe>,
}

#[derive(Debug, Clone)]
pub(crate) struct FitProbe {
    node: NodeId,
    kind: NodeKind,
    style: TextStyle,
    direction: Direction,
    chrome: f32,
}

impl AutoFitRequest {
    pub(crate) fn new(
        tree: &UiTree,
        column: ColumnKey,
        table: &Table,
        probes: Vec<FitProbe>,
    ) -> Self {
        Self {
            column,
            revision: (table.geometry_revision, table.binding_revision),
            tree: tree.id(),
            locale: tree.root_locale().map(RowKey::from),
            probes,
        }
    }

    pub fn column(&self) -> &ColumnKey {
        &self.column
    }

    /// Number of text probes captured for this request.
    pub fn probe_count(&self) -> usize {
        self.probes.len()
    }

    /// Measures once and commits one clamped width update. A model or binding change
    /// since the double-click invalidates the request. The same cache continues to
    /// serve normal layout and painting on the following frame.
    pub fn apply(
        self,
        table: &mut Table,
        cache: &mut TextLayoutCache,
        scale: f32,
        root_font_size: f32,
    ) -> bool {
        if self.revision != (table.geometry_revision, table.binding_revision)
            || self.probes.is_empty()
            || !scale.is_finite()
            || scale <= 0.0
            || !root_font_size.is_finite()
            || root_font_size <= 0.0
        {
            return false;
        }
        let mut width = 0.0_f32;
        for probe in self.probes {
            let Some(content) = probe.kind.text_content() else {
                continue;
            };
            let (measured, _) = cache.measure_intrinsic(
                (self.tree, probe.node),
                content,
                probe
                    .style
                    .resolve(probe.direction, self.locale.as_ref(), root_font_size),
                AvailableSpace::MaxContent,
                scale,
            );
            width = width.max(measured + probe.chrome);
        }
        table.set_column_size(&self.column, f64::from(width.ceil()))
    }
}

impl FitProbe {
    pub(crate) fn fallback(tree: &UiTree, node: NodeId) -> Self {
        Self {
            node,
            kind: NodeKind::Text(RowKey::default()),
            style: tree.text_style(node).cloned().unwrap_or_default(),
            direction: tree.root_direction(),
            chrome: 0.0,
        }
    }

    pub(crate) fn sample(&self, value: &fret_core::UiValue) -> Self {
        let kind = NodeKind::Text(if *value == fret_core::UiValue::Null {
            RowKey::default()
        } else {
            value.to_string().into()
        });
        Self {
            kind,
            ..self.clone()
        }
    }
}

/// Collects text with its authored shaping style and resolved horizontal box extras.
pub(crate) fn text_probes(tree: &UiTree, root: NodeId) -> Vec<FitProbe> {
    let mut pending = vec![(root, 0.0)];
    let mut probes = Vec::new();
    while let Some((node, chrome)) = pending.pop() {
        let Some(kind) = tree.kind(node) else {
            continue;
        };
        let chrome = chrome
            + tree.layout_box_model(node).map_or(0.0, |model| {
                (model.margin.width - model.content.width).max(0.0)
            });
        if kind.text_content().is_some() {
            let direction = std::iter::successors(Some(node), |&id| tree.parent(id))
                .find_map(|id| match tree.authored_layout_direction(id)? {
                    LayoutDirection::Ltr => Some(Direction::Ltr),
                    LayoutDirection::Rtl => Some(Direction::Rtl),
                    LayoutDirection::Inherit => None,
                })
                .unwrap_or_else(|| tree.root_direction());
            probes.push(FitProbe {
                node,
                kind: kind.clone(),
                style: tree.text_style(node).cloned().unwrap_or_default(),
                direction,
                chrome,
            });
        } else {
            pending.extend(
                tree.children(node)
                    .iter()
                    .rev()
                    .map(|&child| (child, chrome)),
            );
        }
    }
    probes
}
