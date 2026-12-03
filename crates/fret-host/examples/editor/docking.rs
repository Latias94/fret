use std::{collections::HashMap, iter::successors, sync::Arc};

use fret_core::{
    InputEvent, InputResponse, NodeId, PointerButton, PointerId, UiAction, UiTree, UiValue,
    paint::{PaintOverlay, PaintOverlayContext},
};
use fret_data::{DataStore, patch::MountedBlueprint};
use fret_host::{
    dock::{
        DockEdge, DockPlacement, DockRect, DropTarget, HostWindowId, PointerClearance,
        SavedPaneLayout, SavedWindowLayout, SavedWorkspaceLayout, SurfaceId,
        WORKSPACE_LAYOUT_SCHEMA_VERSION, WindowGeometry, WindowMode, WorkspaceLayout,
        resolve_drop_target,
    },
    session::{HostCommand, HostedSurface},
};
use fret_render::{Color, DrawList, Rect};

use super::{CONSOLE, FLOAT_SIZE, PREVIEW, PRIMARY, SCENE, SIZE, config, set_value, token_color};

const PANELS: [(SurfaceId, &str, &str); 3] = [
    (SCENE, "scene", "Scene"),
    (CONSOLE, "console", "Console"),
    (PREVIEW, "preview", "Preview"),
];
const EDGES: [DockEdge; 4] = [
    DockEdge::Left,
    DockEdge::Right,
    DockEdge::Top,
    DockEdge::Bottom,
];

pub(super) fn panel_id(key: &str) -> Option<SurfaceId> {
    PANELS
        .iter()
        .find_map(|&(id, name, _)| (name == key).then_some(id))
}

pub(super) fn panel_key(id: SurfaceId) -> Option<&'static str> {
    PANELS
        .iter()
        .find_map(|&(key, name, _)| (key == id).then_some(name))
}

pub(super) fn initial_layout() -> SavedWorkspaceLayout {
    SavedWorkspaceLayout {
        schema_version: WORKSPACE_LAYOUT_SCHEMA_VERSION,
        windows: vec![SavedWindowLayout {
            layout: SavedPaneLayout::Tabs {
                panels: PANELS.map(|(_, key, _)| key.to_owned()).into(),
                active: Some("scene".to_owned()),
            },
            active: Some("scene".to_owned()),
            geometry: WindowGeometry {
                mode: WindowMode::Windowed,
                size: SIZE,
                position: None,
            },
        }],
    }
}

pub(super) struct DockChrome {
    layouts: HashMap<HostWindowId, WorkspaceLayout>,
    drag: Option<TabDrag>,
    suppress_selection: bool,
    pub paint: DockPaint,
}

impl Default for DockChrome {
    fn default() -> Self {
        Self {
            layouts: HashMap::from([(
                PRIMARY,
                WorkspaceLayout::Tabs {
                    surfaces: PANELS.map(|(id, _, _)| id).into(),
                    active: Some(SCENE),
                },
            )]),
            drag: None,
            suppress_selection: false,
            paint: DockPaint::default(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct TabDrag {
    presentation: SurfaceId,
    surface: SurfaceId,
    pointer: PointerId,
    start: [f32; 2],
    active: bool,
    guides: Option<Guides>,
}

impl DockChrome {
    pub fn seed(store: &mut DataStore, active: SurfaceId) {
        Self::default().publish(store, active, false);
    }

    pub fn update(&mut self, window: HostWindowId, layout: &WorkspaceLayout) {
        self.layouts.insert(window, layout.clone());
    }

    fn window(&self, surface: SurfaceId) -> Option<HostWindowId> {
        self.layouts.iter().find_map(|(&window, layout)| {
            layout.surfaces().any(|id| id == surface).then_some(window)
        })
    }

    pub fn prepare(
        &mut self,
        ui: &mut HostedSurface,
        mount: &MountedBlueprint,
        active: SurfaceId,
        dirty: bool,
    ) {
        self.publish(&mut ui.store, active, dirty);
        if self.window(active).is_some_and(|window| window != PRIMARY)
            && let Some(bar) = ui.tree.find_by_key(ui.root, "dock-line")
            && let Some(strip) = ui.tree.find_by_key(bar, "strip")
            && let Some(tab) = ui
                .tree
                .children(strip)
                .iter()
                .copied()
                .find(|&tab| header_surface(&ui.tree, tab) == Some(active))
        {
            ui.set_dock_drag_handle(tab, active);
        }
        if let (Ok(fill), Ok(border)) = (
            token_color(&ui.store, mount, "$studio::accent.subtle"),
            token_color(&ui.store, mount, "$studio::border.focus"),
        ) {
            self.paint.color = fill;
            self.paint.border = border;
        }
        self.paint.root = Some(ui.root);
        self.paint.guides = ui
            .native_dock_preview()
            .map(|preview| Guides {
                target: preview.target,
                container: preview.container,
                pane: preview.pane.map_or(preview.container, |pane| pane.bounds),
                preview: preview.bounds,
            })
            .or_else(|| {
                self.drag
                    .filter(|drag| drag.presentation == active)
                    .and_then(|drag| drag.guides)
            });
    }

    fn publish(&self, store: &mut DataStore, active: SurfaceId, dirty: bool) {
        let window = self.window(active).unwrap_or(PRIMARY);
        let rows = self
            .layouts
            .get(&window)
            .into_iter()
            .flat_map(WorkspaceLayout::surfaces)
            .filter_map(|id| {
                PANELS
                    .iter()
                    .copied()
                    .find(|&(surface, _, _)| id == surface)
            })
            .map(|(id, key, name)| {
                UiValue::Object(Arc::new(
                    [
                        ("id".into(), key.into()),
                        ("label".into(), name.into()),
                        ("closable".into(), UiValue::Bool(id != SCENE)),
                        (
                            "dirty".into(),
                            UiValue::Bool(dirty && matches!(id, SCENE | PREVIEW)),
                        ),
                    ]
                    .into_iter()
                    .collect(),
                ))
            });
        set_value(store, "editor.dock_tabs", UiValue::List(rows.collect()));
        set_value(
            store,
            "editor.dock_active",
            panel_key(active).unwrap_or("scene").into(),
        );
    }

    pub fn handle_action(
        &self,
        ui: &HostedSurface,
        action: &UiAction,
        active: SurfaceId,
    ) -> Option<HostCommand> {
        match action {
            UiAction::SetPath {
                path,
                phase: fret_core::EditPhase::Commit,
                mode: fret_core::EditMode::Absolute(value),
                ..
            } if !self.suppress_selection
                && Some(*path) == ui.store.find_path("editor.dock_active") =>
            {
                let id = panel_id(value.as_str()?)?;
                (id != active && self.window(id).is_some()).then_some(HostCommand::Show(id))
            }
            UiAction::Trigger {
                action, payload, ..
            } if ui.store.action_interner().resolve(*action) == Some("editor.close_tab") => {
                let id = panel_id(payload.as_ref()?.as_str()?)?;
                (id != SCENE && self.window(id).is_some()).then_some(HostCommand::CloseTab(id))
            }
            _ => None,
        }
    }

    pub fn input(
        &mut self,
        active: SurfaceId,
        ui: &mut HostedSurface,
        event: &InputEvent,
        response: &mut InputResponse,
    ) -> Option<HostCommand> {
        self.suppress_selection = false;
        let window = self.window(active)?;
        let bounds = ui.tree.bounds(ui.root)?;
        let container = DockRect::new([0.0; 2], [bounds.width, bounds.height]);
        if let InputEvent::PointerUp {
            button: PointerButton::Middle,
            point,
            ..
        } = *event
        {
            let hit = ui.tree.hit_test(ui.root, point)?;
            let surface = tab_surface(&ui.tree, hit)?;
            if surface != SCENE {
                response.consumed = true;
                return Some(HostCommand::CloseTab(surface));
            }
        }
        if let InputEvent::PointerDown {
            id,
            button: PointerButton::Primary,
            point,
        } = *event
        {
            if window == PRIMARY
                && let Some(target) = response.target
                && let Some(surface) = tab_surface(&ui.tree, target)
                && surface != SCENE
            {
                self.drag = Some(TabDrag {
                    presentation: active,
                    surface,
                    pointer: id,
                    start: point,
                    active: false,
                    guides: None,
                });
            }
            return None;
        }
        let drag = self
            .drag
            .as_mut()
            .filter(|drag| drag.presentation == active)?;
        match *event {
            InputEvent::PointerMove { id, point, .. } if id == drag.pointer => {
                let distance = (point[0] - drag.start[0]).hypot(point[1] - drag.start[1]);
                drag.active |= distance >= ui.tree.gesture_slop(id);
                if !drag.active {
                    return None;
                }
                drag.guides = self.layouts.get(&window).and_then(|layout| {
                    guide_at(
                        layout,
                        container,
                        active,
                        drag.surface,
                        point,
                        ui.tree.input_modifiers().alt,
                        drag.guides.map(|guide| guide.target),
                    )
                    .map(|(guides, _)| guides)
                });
                ui.tree.mark_dirty(ui.root, fret_core::DirtyFlags::PAINT);
                response.consumed = true;
                None
            }
            InputEvent::PointerUp {
                id,
                point,
                button: PointerButton::Primary,
            } if id == drag.pointer => {
                let drag = self.drag.take()?;
                ui.tree.mark_dirty(ui.root, fret_core::DirtyFlags::PAINT);
                if !drag.active {
                    return None;
                }
                self.suppress_selection = true;
                response.consumed = true;
                if !bounds.contains(point[0], point[1]) {
                    return Some(tear_out(drag.surface));
                }
                let (_, placement) = guide_at(
                    self.layouts.get(&window)?,
                    container,
                    active,
                    drag.surface,
                    point,
                    ui.tree.input_modifiers().alt,
                    drag.guides.map(|guide| guide.target),
                )?;
                Some(HostCommand::Dock {
                    surface: drag.surface,
                    window,
                    placement,
                })
            }
            InputEvent::PointerLeave { id } if id == drag.pointer => {
                let drag = self.drag.take()?;
                ui.tree.mark_dirty(ui.root, fret_core::DirtyFlags::PAINT);
                drag.active.then(|| tear_out(drag.surface))
            }
            InputEvent::PointerCancel { .. }
            | InputEvent::WindowFocus(false)
            | InputEvent::Cancel { .. }
            | InputEvent::KeyDown {
                stroke:
                    fret_core::KeyStroke {
                        key: fret_core::KeyCode::Escape,
                        ..
                    },
                ..
            } => {
                self.drag = None;
                ui.tree.mark_dirty(ui.root, fret_core::DirtyFlags::PAINT);
                None
            }
            _ => None,
        }
    }
}

fn header_surface(tree: &UiTree, tab: NodeId) -> Option<SurfaceId> {
    let label = tree.semantic_node(tab)?.label?;
    PANELS
        .iter()
        .find_map(|&(id, _, name)| (name == label).then_some(id))
}

fn tab_surface(tree: &UiTree, hit: NodeId) -> Option<SurfaceId> {
    for node in successors(Some(hit), |&node| tree.parent(node)) {
        match tree.key(node) {
            Some("close") => return None,
            Some("tab") => return header_surface(tree, node),
            _ => {}
        }
    }
    None
}

pub(super) fn tear_out(surface: SurfaceId) -> HostCommand {
    let (title, size) = if surface == CONSOLE {
        ("Fret Editor · Log Console", FLOAT_SIZE)
    } else {
        ("Fret Editor · Preview", [432, 400])
    };
    HostCommand::TearOut {
        surface,
        config: config(title, size),
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Guides {
    pub target: DropTarget,
    container: DockRect,
    pane: DockRect,
    preview: DockRect,
}

pub(super) fn guide_at(
    layout: &WorkspaceLayout,
    container: DockRect,
    active: SurfaceId,
    moving: SurfaceId,
    point: [f32; 2],
    float: bool,
    previous: Option<DropTarget>,
) -> Option<(Guides, DockPlacement)> {
    let hit = layout.pane_hit(container, point);
    let pane = hit.map_or(container, |hit| hit.bounds);
    let anchor = hit
        .map(|hit| hit.anchor)
        .filter(|&id| id != moving)
        .or_else(|| {
            (active != moving)
                .then_some(active)
                .or_else(|| layout.surfaces().find(|&id| id != moving))
        });
    let target = if float && rect(container).contains(point[0], point[1]) {
        DropTarget::Float
    } else if let Some((direction, _)) = compass_at(pane)
        .into_iter()
        .find(|(_, bounds)| bounds.contains(point[0], point[1]))
    {
        direction
    } else {
        resolve_drop_target(
            point,
            container,
            hit.map(|hit| hit.bounds),
            PointerClearance::Unobstructed,
            previous,
        )?
    };
    let (placement, preview) = match target {
        DropTarget::CenterTab => (DockPlacement::CenterTab { anchor: anchor? }, pane),
        DropTarget::Split(edge) => (
            DockPlacement::Split {
                anchor: anchor?,
                edge,
                ratio: 0.5,
            },
            slice(pane, edge, 0.5),
        ),
        DropTarget::OuterEdge(edge) => (
            DockPlacement::OuterEdge { edge, ratio: 0.25 },
            slice(container, edge, 0.25),
        ),
        DropTarget::Float => {
            let bounds = DockRect::new([point[0] - 150.0, point[1] - 100.0], [360.0, 260.0])
                .clamped(container)?;
            (
                DockPlacement::ContainedFloating { bounds, container },
                bounds,
            )
        }
    };
    Some((
        Guides {
            target,
            container,
            pane,
            preview,
        },
        placement,
    ))
}

fn compass_at(pane: DockRect) -> [(DropTarget, Rect); 5] {
    let center = [
        pane.origin[0] + pane.size[0] * 0.5,
        pane.origin[1] + pane.size[1] * 0.5,
    ];
    let icon_rect = |dx, dy| Rect::new(center[0] + dx - 10.0, center[1] + dy - 10.0, 20.0, 20.0);
    [
        (DropTarget::CenterTab, icon_rect(0.0, 0.0)),
        (DropTarget::Split(DockEdge::Left), icon_rect(-24.0, 0.0)),
        (DropTarget::Split(DockEdge::Right), icon_rect(24.0, 0.0)),
        (DropTarget::Split(DockEdge::Top), icon_rect(0.0, -24.0)),
        (DropTarget::Split(DockEdge::Bottom), icon_rect(0.0, 24.0)),
    ]
}

fn slice(mut bounds: DockRect, edge: DockEdge, ratio: f32) -> DockRect {
    let axis = usize::from(matches!(edge, DockEdge::Top | DockEdge::Bottom));
    let extent = (bounds.size[axis] * ratio).max(1.0);
    if matches!(edge, DockEdge::Bottom | DockEdge::Right) {
        bounds.origin[axis] += bounds.size[axis] - extent;
    }
    bounds.size[axis] = extent;
    bounds
}

fn rect(bounds: DockRect) -> Rect {
    Rect::new(
        bounds.origin[0],
        bounds.origin[1],
        bounds.size[0],
        bounds.size[1],
    )
}

#[derive(Default)]
pub(super) struct DockPaint {
    root: Option<NodeId>,
    guides: Option<Guides>,
    color: Color,
    border: Color,
}

impl PaintOverlay for DockPaint {
    fn bounds(&self, node: NodeId, bounds: Rect) -> Option<Rect> {
        (self.root == Some(node) && self.guides.is_some()).then_some(bounds)
    }

    fn paint(&mut self, _tree: &UiTree, context: PaintOverlayContext, out: &mut DrawList) {
        let Some(guides) = self.guides else { return };
        let draw = |out: &mut DrawList, bounds: Rect, color: Color, opacity: f32| {
            out.push_quad(
                bounds,
                color,
                Default::default(),
                opacity * context.opacity,
                Default::default(),
            );
        };
        draw(out, rect(guides.preview), self.color, 0.55);
        for edge in EDGES {
            let axis = usize::from(matches!(edge, DockEdge::Top | DockEdge::Bottom));
            let width = guides.container.size[axis];
            let bounds = slice(guides.container, edge, 2.0 / width);
            draw(
                out,
                rect(bounds),
                self.border,
                if guides.target == DropTarget::OuterEdge(edge) {
                    1.0
                } else {
                    0.35
                },
            );
        }
        for (target, bounds) in compass_at(guides.pane) {
            draw(out, bounds, self.border, 1.0);
            draw(
                out,
                Rect::new(
                    bounds.x + 1.0,
                    bounds.y + 1.0,
                    bounds.width - 2.0,
                    bounds.height - 2.0,
                ),
                self.color,
                1.0,
            );
            let [offset_x, offset_y] = match target {
                DropTarget::Split(DockEdge::Left) => [-3.0, 0.0],
                DropTarget::Split(DockEdge::Right) => [3.0, 0.0],
                DropTarget::Split(DockEdge::Top) => [0.0, -3.0],
                DropTarget::Split(DockEdge::Bottom) => [0.0, 3.0],
                _ => [0.0; 2],
            };
            let center = Rect::new(
                bounds.x + 7.0 + offset_x,
                bounds.y + 7.0 + offset_y,
                6.0,
                6.0,
            );
            draw(
                out,
                center,
                self.border,
                if target == guides.target { 1.0 } else { 0.6 },
            );
        }
    }
}
