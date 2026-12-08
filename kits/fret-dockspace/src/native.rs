//! Geometry and pane identity for adapters consuming the `dockspace` multiview outbox.

use dockspace::{DockSurface, Dockspace, DragSource, ItemId, PhysicalRect, TabKey};

/// The upstream drag source that moves just this visible pane, even in nested tabs.
pub fn native_pane(dock: &Dockspace, item: ItemId) -> Option<DragSource> {
    let location = dock
        .item_location(item)
        .filter(|location| location.visible)?;
    Some(if location.tab_index.is_some() {
        DragSource::Tab {
            tabs: location.node,
            key: TabKey::Item(item),
        }
    } else {
        DragSource::Pane(location.node)
    })
}

/// Resolves the retained item of a standalone pane window.
pub fn standalone_item(dock: &Dockspace, surface: &DockSurface) -> Option<ItemId> {
    if !surface.edge_docks.is_empty() || !surface.floating.is_empty() {
        return None;
    }
    let items = dock.items_in_root(surface.main.as_ref()?.id);
    let &[item] = items.as_slice() else {
        return None;
    };
    dock.item_location(item)?.visible.then_some(item)
}

/// Fits saved desktop bounds to the work area with the greatest overlap, using
/// the nearest area if the saved monitor has gone away. The coordinates use the
/// platform's desktop units, including logical points on AppKit.
pub fn fit_to_monitors(
    bounds: PhysicalRect,
    work_areas: impl IntoIterator<Item = PhysicalRect>,
) -> Option<PhysicalRect> {
    let score = |area: &PhysicalRect| {
        let x = bounds.max().x().min(area.max().x()) - bounds.x().max(area.x());
        let y = bounds.max().y().min(area.max().y()) - bounds.y().max(area.y());
        (x.max(0.0) * y.max(0.0), x.min(0.0).hypot(y.min(0.0)))
    };
    let area = work_areas
        .into_iter()
        .filter(|area| area.width() >= 1.0 && area.height() >= 1.0)
        .min_by(|a, b| {
            let (overlap_a, gap_a) = score(a);
            let (overlap_b, gap_b) = score(b);
            overlap_b
                .total_cmp(&overlap_a)
                .then_with(|| gap_a.total_cmp(&gap_b))
        })?;
    let width = bounds.width().clamp(1.0, area.width());
    let height = bounds.height().clamp(1.0, area.height());
    PhysicalRect::new(
        bounds
            .x()
            .clamp(area.x(), (area.max().x() - width).max(area.x())),
        bounds
            .y()
            .clamp(area.y(), (area.max().y() - height).max(area.y())),
        width,
        height,
    )
    .ok()
}
