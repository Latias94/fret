//! Ordered back-to-front composition of application panes and `dockspace` v0.3.0 chrome.

use dockspace::{
    SolvedEdgeDock, SolvedFloating, SolvedJunction, SolvedOverlay, SolvedSplitter, SolvedTabs,
    SolvedTree, SurfaceId,
};
use dockspace_chrome::SolvedTabStrip;

use crate::{PanePlacement, SolvedOpenPopup, SolvedSurface};

/// Composes a [`SolvedSurface`] in canonical back-to-front Z-order.
/// The caller supplies pane rendering, chrome styling, and destination draw list.
pub trait DockPainter {
    type Error;

    /// Paints a collapsible edge dock frame or collapsed strip before its inner tree.
    fn paint_edge_dock(
        &mut self,
        _surface: SurfaceId,
        _dock: &SolvedEdgeDock,
    ) -> Result<(), Self::Error> {
        Ok(())
    }

    /// Paints a contained floating frame's background, border, and title bar before its inner tree.
    fn paint_floating_frame(
        &mut self,
        _surface: SurfaceId,
        _floating: &SolvedFloating,
    ) -> Result<(), Self::Error> {
        Ok(())
    }

    /// Paints a `Tabs` container's background and horizontal tab strip header.
    fn paint_tabs_chrome(
        &mut self,
        _surface: SurfaceId,
        _tabs: &SolvedTabs,
        _strip: Option<&SolvedTabStrip>,
    ) -> Result<(), Self::Error> {
        Ok(())
    }

    /// Paints a resizable split or grid divider line.
    fn paint_splitter(
        &mut self,
        _surface: SurfaceId,
        _splitter: &SolvedSplitter,
    ) -> Result<(), Self::Error> {
        Ok(())
    }

    /// Paints a multi-arm splitter junction intersection.
    fn paint_junction(
        &mut self,
        _surface: SurfaceId,
        _junction: &SolvedJunction,
    ) -> Result<(), Self::Error> {
        Ok(())
    }

    /// Paints pane-local content at `placement.layout_bounds` with `placement.clip`
    /// in surface coordinates. Preserve each pane's draw resources when composing.
    fn paint_pane(&mut self, placement: PanePlacement) -> Result<(), Self::Error>;

    /// Paints active drag drop-guides, drop preview, floating outline, and tab-gap indicator.
    fn paint_overlay(
        &mut self,
        _surface: SurfaceId,
        _overlay: &SolvedOverlay,
    ) -> Result<(), Self::Error> {
        Ok(())
    }

    /// Paints an open overflow tab-list popup menu and its backdrop above all panes and overlays.
    fn paint_popup(
        &mut self,
        _surface: SurfaceId,
        _popup: &SolvedOpenPopup,
    ) -> Result<(), Self::Error> {
        Ok(())
    }
}

/// Paints a [`SolvedSurface`] from back to front, stopping on the first painter error.
pub fn paint_surface<P: DockPainter>(
    surface: &SolvedSurface,
    painter: &mut P,
) -> Result<(), P::Error> {
    let sid = surface.surface();
    let layout = surface.layout();

    for edge in &layout.edge_docks {
        painter.paint_edge_dock(sid, edge)?;
        if let Some(tree) = &edge.tree {
            paint_tree(surface, tree, painter)?;
        }
    }

    if let Some(main) = &layout.main {
        paint_tree(surface, main, painter)?;
    }

    for fl in &layout.contained {
        painter.paint_floating_frame(sid, fl)?;
        paint_tree(surface, &fl.tree, painter)?;
    }

    if let Some(overlay) = &layout.overlay {
        painter.paint_overlay(sid, overlay)?;
    }

    if let Some(popup) = surface.popup() {
        painter.paint_popup(sid, popup)?;
    }

    Ok(())
}

fn paint_tree<P: DockPainter>(
    surface: &SolvedSurface,
    tree: &SolvedTree,
    painter: &mut P,
) -> Result<(), P::Error> {
    let sid = surface.surface();
    for tabs in &tree.tabs {
        painter.paint_tabs_chrome(sid, tabs, surface.strip(tabs.node))?;
    }
    for pane in &tree.panes {
        let placement = PanePlacement::from_solved(sid, pane);
        if placement.visible_bounds().is_some() {
            painter.paint_pane(placement)?;
        }
    }
    for splitter in &tree.splitters {
        painter.paint_splitter(sid, splitter)?;
    }
    for junction in &tree.junctions {
        painter.paint_junction(sid, junction)?;
    }
    Ok(())
}
