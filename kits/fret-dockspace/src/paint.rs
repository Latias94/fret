//! Ordered composition of application panes and upstream docking chrome.

use dockspace::{
    host::{
        OwnedDropGuide, OwnedPopupMenu, OwnedPresentationMenuAnchor, OwnedSplitter,
        OwnedSplitterJunction, OwnedTab, OwnedTabBar, OwnedTabStripControl, OwnedTabs,
        SurfaceDisplayList, SurfaceDisplayStep, SurfaceProgramVisitor,
    },
    model::{DockspaceAxis, SurfaceId},
    runtime::paint::{
        ContainedPaintRecord, DockspaceContainedTransformPreview, DockspaceDragDecoration,
        DockspaceDragPreview, DropAffordanceClusterPaintRecord, DropGuidePaintRecord,
        DropTargetPaintRecord, PanePaintRecord, PresentationMenuAnchorPaintRecord,
        SplitterJunctionPaintRecord, SplitterPaintRecord, SurfacePaintDisposition,
        SurfacePaintProgramRoot, TabBarPaintRecord, TabListMenuBackdropPaintRecord,
        TabListMenuPaintRecord, TabPaintRecord, TabStripControlPaintRecord, TabsPaintRecord,
    },
};

use crate::PanePlacement;

/// Composes a dockspace surface in the order supplied by the core paint program.
/// The caller supplies pane rendering, chrome styling, and the destination.
pub trait DockPainter {
    type Error;

    /// Paints a non-pane step using its upstream logical bounds and clip. Root markers
    /// bracket their children, including roots whose frame chrome is a source gap.
    /// Drop targets and inactive drop guides carry geometry for input, not pixels.
    fn paint_step(
        &mut self,
        surface: SurfaceId,
        step: &SurfaceDisplayStep,
    ) -> Result<(), Self::Error>;

    /// Paints pane-local content at `placement.layout_bounds` with `placement.clip`
    /// in surface coordinates. Preserve each pane's draw resources when composing.
    fn paint_pane(&mut self, placement: PanePlacement) -> Result<(), Self::Error>;
}

/// Paints an owned display list from back to front, stopping on the first painter error.
pub fn paint_display_list<P: DockPainter>(
    display: &SurfaceDisplayList,
    painter: &mut P,
) -> Result<(), P::Error> {
    let surface = display.surface();
    for step in display.steps() {
        if let SurfaceDisplayStep::Pane(pane) = step {
            paint_pane(
                painter,
                PanePlacement::from_owned(surface, pane),
                pane.paint,
            )?;
        } else {
            paint_step(painter, surface, step)?;
        }
    }
    Ok(())
}

fn paint_pane<P: DockPainter>(
    painter: &mut P,
    placement: PanePlacement,
    paint: SurfacePaintDisposition,
) -> Result<(), P::Error> {
    if !paint.is_source_gap()
        && placement
            .layout_bounds
            .intersection(placement.clip)
            .is_some()
    {
        painter.paint_pane(placement)?;
    }
    Ok(())
}

fn paint_step<P: DockPainter>(
    painter: &mut P,
    surface: SurfaceId,
    step: &SurfaceDisplayStep,
) -> Result<(), P::Error> {
    let paint = match step {
        SurfaceDisplayStep::Tabs(record) => record.paint,
        SurfaceDisplayStep::TabBar(record) => record.paint,
        SurfaceDisplayStep::Tab(record) => record.paint,
        SurfaceDisplayStep::Splitter(record) => record.paint,
        SurfaceDisplayStep::SplitterJunction(record) => record.paint,
        SurfaceDisplayStep::TabStripControl(record) => record.paint,
        SurfaceDisplayStep::ContainedControls { paint, .. } => *paint,
        SurfaceDisplayStep::PresentationMenuAnchor(record) => record.paint,
        SurfaceDisplayStep::PopupMenu(record) => record.paint,
        _ => SurfacePaintDisposition::Visible,
    };
    if !paint.is_source_gap() {
        painter.paint_step(surface, step)?;
    }
    Ok(())
}

/// Streams a borrowed paint program into the same callbacks as [`paint_display_list`].
/// Chrome is projected one step at a time; pane rendering borrows caller-owned state.
#[derive(Debug)]
pub struct FretSurfaceVisitor<'a, P> {
    surface: SurfaceId,
    painter: &'a mut P,
}

impl<'a, P: DockPainter> FretSurfaceVisitor<'a, P> {
    pub fn new(surface: SurfaceId, painter: &'a mut P) -> Self {
        Self { surface, painter }
    }

    fn emit(&mut self, step: SurfaceDisplayStep) -> Result<(), P::Error> {
        paint_step(self.painter, self.surface, &step)
    }
}

impl<P: DockPainter> SurfaceProgramVisitor for FretSurfaceVisitor<'_, P> {
    type Error = P::Error;

    fn root_begin(
        &mut self,
        root: SurfacePaintProgramRoot<'_>,
        paint: SurfacePaintDisposition,
    ) -> Result<(), Self::Error> {
        self.emit(SurfaceDisplayStep::RootBegin {
            root: root.into(),
            paint,
        })
    }

    fn pane(
        &mut self,
        _root: SurfacePaintProgramRoot<'_>,
        pane: PanePaintRecord<'_>,
        paint: SurfacePaintDisposition,
    ) -> Result<(), Self::Error> {
        paint_pane(
            self.painter,
            PanePlacement::from_record(self.surface, pane),
            paint,
        )
    }

    fn tabs(
        &mut self,
        _root: SurfacePaintProgramRoot<'_>,
        tabs: TabsPaintRecord<'_>,
        paint: SurfacePaintDisposition,
    ) -> Result<(), Self::Error> {
        self.emit(SurfaceDisplayStep::Tabs(OwnedTabs {
            visual_id: tabs.visual_id(),
            root: tabs.root(),
            bounds: tabs.bounds(),
            content_bounds: tabs.content_bounds(),
            clip: tabs.clip(),
            layer: tabs.layer(),
            paint,
        }))
    }

    fn tab_bar(
        &mut self,
        _root: SurfacePaintProgramRoot<'_>,
        bar: TabBarPaintRecord<'_>,
        paint: SurfacePaintDisposition,
    ) -> Result<(), Self::Error> {
        self.emit(SurfaceDisplayStep::TabBar(OwnedTabBar {
            visual_id: bar.visual_id(),
            group_menu_input_id: bar.group_menu_input_id(),
            tabs_visual_id: bar.tabs_visual_id(),
            root: bar.root(),
            selected: bar.selected(),
            bounds: bar.bounds(),
            viewport: bar.viewport(),
            scroll_offset: bar.scroll_offset(),
            maximum_scroll_offset: bar.maximum_scroll_offset(),
            hidden_tabs: bar.hidden_tabs().to_vec(),
            members: bar.members().map(Into::into).collect(),
            group_grip_bounds: bar.group_grip_bounds(),
            group_menu_bounds: bar.group_menu_bounds(),
            leading_reserved_bounds: bar.leading_reserved_bounds(),
            trailing_reserved_bounds: bar.trailing_reserved_bounds(),
            after_tabs_bounds: bar.after_tabs_bounds(),
            group_drag_regions: bar.group_drag_regions().map(Into::into).collect(),
            interaction: bar.interaction(),
            layer: bar.layer(),
            paint,
        }))
    }

    fn tab(
        &mut self,
        _root: SurfacePaintProgramRoot<'_>,
        tab: TabPaintRecord<'_>,
        paint: SurfacePaintDisposition,
    ) -> Result<(), Self::Error> {
        self.emit(SurfaceDisplayStep::Tab(OwnedTab {
            visual_id: tab.visual_id(),
            input_id: tab.input_id(),
            close_input_id: tab.close_input_id(),
            tab_bar_visual_id: tab.tab_bar_visual_id(),
            root: tab.root(),
            key: tab.key(),
            item: tab.item(),
            label: tab.label().into(),
            full_bounds: tab.full_bounds(),
            visible_bounds: tab.visible_bounds(),
            text_bounds: tab.text_bounds(),
            text_layout_bounds: tab.text_layout_bounds(),
            drag_bounds: tab.drag_bounds(),
            close_visual_bounds: tab.close_visual_bounds(),
            close_bounds: tab.close_bounds(),
            selected: tab.selected(),
            operable: tab.operable(),
            ordinal: tab.ordinal(),
            layer: tab.layer(),
            paint,
        }))
    }

    fn splitter(
        &mut self,
        _root: SurfacePaintProgramRoot<'_>,
        splitter: SplitterPaintRecord<'_>,
        paint: SurfacePaintDisposition,
    ) -> Result<(), Self::Error> {
        self.emit(SurfaceDisplayStep::Splitter(OwnedSplitter {
            visual_id: splitter.visual_id(),
            input_id: splitter.input_id(),
            root: splitter.root(),
            draw_bounds: splitter.draw_bounds(),
            hit_bounds: splitter.hit_bounds(),
            axis: splitter.axis(),
            before_bounds: splitter.before_bounds(),
            after_bounds: splitter.after_bounds(),
            minimum_extents: splitter.minimum_extents(),
            maximum_extents: splitter.maximum_extents(),
            operable: splitter.operable(),
            layer: splitter.layer(),
            paint,
        }))
    }

    fn splitter_junction(
        &mut self,
        _root: SurfacePaintProgramRoot<'_>,
        junction: SplitterJunctionPaintRecord<'_>,
        paint: SurfacePaintDisposition,
    ) -> Result<(), Self::Error> {
        self.emit(SurfaceDisplayStep::SplitterJunction(
            OwnedSplitterJunction {
                visual_id: junction.visual_id(),
                input_id: junction.input_id(),
                root: junction.root(),
                hit_bounds: junction.hit_bounds(),
                arm_count: junction.arm_count(),
                has_horizontal: junction.has_axis(DockspaceAxis::Horizontal),
                has_vertical: junction.has_axis(DockspaceAxis::Vertical),
                layer: junction.layer(),
                paint,
            },
        ))
    }

    fn tab_strip_control(
        &mut self,
        _root: SurfacePaintProgramRoot<'_>,
        control: TabStripControlPaintRecord,
        paint: SurfacePaintDisposition,
    ) -> Result<(), Self::Error> {
        self.emit(SurfaceDisplayStep::TabStripControl(OwnedTabStripControl {
            visual_id: control.visual_id(),
            input_id: control.input_id(),
            tab_bar_visual_id: control.tab_bar_visual_id(),
            root: control.root(),
            kind: control.kind(),
            bounds: control.bounds(),
            hit_bounds: control.hit_bounds(),
            enabled: control.enabled(),
            menu_open: control.menu_open(),
            layer: control.layer(),
            paint,
        }))
    }

    fn contained_controls(
        &mut self,
        _root: SurfacePaintProgramRoot<'_>,
        frame: ContainedPaintRecord<'_>,
        paint: SurfacePaintDisposition,
    ) -> Result<(), Self::Error> {
        self.emit(SurfaceDisplayStep::ContainedControls {
            frame: frame.into(),
            paint,
        })
    }

    fn presentation_menu_anchor(
        &mut self,
        _root: SurfacePaintProgramRoot<'_>,
        anchor: PresentationMenuAnchorPaintRecord<'_>,
        paint: SurfacePaintDisposition,
    ) -> Result<(), Self::Error> {
        self.emit(SurfaceDisplayStep::PresentationMenuAnchor(
            OwnedPresentationMenuAnchor {
                visual_id: anchor.visual_id(),
                input_id: anchor.input_id(),
                root: anchor.root(),
                kind: anchor.kind(),
                host_visual_id: anchor.host_visual_id(),
                bounds: anchor.bounds(),
                reserved_bounds: anchor.reserved_bounds(),
                layer: anchor.layer(),
                operable: anchor.operable(),
                paint,
            },
        ))
    }

    fn root_end(&mut self, root: SurfacePaintProgramRoot<'_>) -> Result<(), Self::Error> {
        self.emit(SurfaceDisplayStep::RootEnd(root.into()))
    }

    fn popup_backdrop(
        &mut self,
        backdrop: TabListMenuBackdropPaintRecord,
    ) -> Result<(), Self::Error> {
        self.emit(SurfaceDisplayStep::PopupBackdrop(backdrop.into()))
    }

    fn popup_menu(
        &mut self,
        menu: TabListMenuPaintRecord<'_>,
        paint: SurfacePaintDisposition,
    ) -> Result<(), Self::Error> {
        self.emit(SurfaceDisplayStep::PopupMenu(OwnedPopupMenu {
            input_id: menu.input_id(),
            opener_input_id: menu.opener_input_id(),
            visual_id: menu.visual_id(),
            tab_bar_visual_id: menu.tab_bar_visual_id(),
            bounds: menu.bounds(),
            viewport: menu.viewport(),
            scroll_offset: menu.scroll_offset(),
            maximum_scroll_offset: menu.maximum_scroll_offset(),
            rows: menu.rows().map(Into::into).collect(),
            layer: menu.layer(),
            backdrop: menu.backdrop().into(),
            paint,
        }))
    }

    fn drag_preview(&mut self, preview: DockspaceDragPreview<'_>) -> Result<(), Self::Error> {
        self.emit(SurfaceDisplayStep::DragPreview(preview.into()))
    }

    fn drop_target(&mut self, target: DropTargetPaintRecord<'_>) -> Result<(), Self::Error> {
        self.emit(SurfaceDisplayStep::DropTarget(target.receiver()))
    }

    fn drop_guide(
        &mut self,
        structural: DropGuidePaintRecord<'_>,
        affordance: Option<DropAffordanceClusterPaintRecord<'_>>,
    ) -> Result<(), Self::Error> {
        self.emit(SurfaceDisplayStep::DropGuide(OwnedDropGuide {
            visual_id: structural.visual_id(),
            root: structural.root(),
            scope: structural.scope(),
            activation_bounds: structural.activation_bounds(),
            layer: structural.layer(),
            targets: structural.targets().map(Into::into).collect(),
            affordance: affordance.map(Into::into),
        }))
    }

    fn contained_transform_preview(
        &mut self,
        preview: DockspaceContainedTransformPreview<'_>,
    ) -> Result<(), Self::Error> {
        self.emit(SurfaceDisplayStep::ContainedTransformPreview(
            preview.into(),
        ))
    }

    fn drag_decoration(
        &mut self,
        decoration: DockspaceDragDecoration<'_>,
    ) -> Result<(), Self::Error> {
        self.emit(SurfaceDisplayStep::DragDecoration(decoration.into()))
    }

    fn interaction_feedback(&mut self) -> Result<(), Self::Error> {
        self.emit(SurfaceDisplayStep::InteractionFeedback)
    }
}
