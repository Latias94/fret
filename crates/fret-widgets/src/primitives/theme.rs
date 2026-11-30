use std::sync::Arc;

use fret_core::{NodeId, NodeKind, PathId, UiTree};
use fret_data::{DataStore, MountId, PathOrigin, expr::CompiledExpr};

use super::{Target, WidgetKind, Widgets};

/// Theme paths that supply defaults for retained widget properties.
#[derive(Debug, Clone, Copy, Default)]
pub struct WidgetThemePaths {
    pub surface_input: Option<PathId>,
    pub surface_base: Option<PathId>,
    pub surface_raised: Option<PathId>,
    pub surface_overlay: Option<PathId>,
    pub text_primary: Option<PathId>,
    pub font_ui: Option<PathId>,
    pub font_size_md: Option<PathId>,
    pub border_default: Option<PathId>,
    pub radius_sm: Option<PathId>,
}

impl WidgetThemePaths {
    /// Resolves the semantic token paths from the store used to bind widgets.
    pub fn canonical(store: &mut DataStore, namespace: Option<&MountId>) -> Self {
        let mut path = |token| {
            let scoped = namespace.map(|scope| scope.qualify(token));
            Some(store.path_with_origin(scoped.as_deref().unwrap_or(token), PathOrigin::Token))
        };
        Self {
            surface_input: path("$surface.input"),
            surface_base: path("$surface.base"),
            surface_raised: path("$surface.raised"),
            surface_overlay: path("$surface.overlay"),
            text_primary: path("$text.primary"),
            font_ui: path("$font.ui"),
            font_size_md: path("$font.size-md"),
            border_default: path("$border.default"),
            radius_sm: path("$radius.sm"),
        }
    }
}

impl Widgets {
    /// Adds theme defaults across a widget subtree, preserving its existing property bindings.
    pub fn bind_theme(
        &self,
        tree: &UiTree,
        store: &mut DataStore,
        root: NodeId,
        paths: WidgetThemePaths,
    ) {
        if !self.owns_tree(tree) {
            return;
        }
        let mut nodes = vec![(root, false)];
        while let Some((id, popup)) = nodes.pop() {
            let menu = self.dropdown_layer(id);
            nodes.extend(
                tree.children(id)
                    .iter()
                    .map(|&child| (child, menu == Some(child))),
            );
            let surface = match (self.kind(id), self.targets.get(&id)) {
                (
                    Some(
                        WidgetKind::TextInput
                        | WidgetKind::DragNumber
                        | WidgetKind::Dropdown
                        | WidgetKind::Toggle
                        | WidgetKind::Slider
                        | WidgetKind::ScrollBar,
                    ),
                    _,
                ) => Some(paths.surface_input),
                (Some(WidgetKind::ScrollView | WidgetKind::Viewport | WidgetKind::TreeView), _) => {
                    Some(paths.surface_base)
                }
                (Some(WidgetKind::Button | WidgetKind::Tabs | WidgetKind::SplitPane), _)
                | (_, Some(Target::Option(..) | Target::Tab(..) | Target::MenuTrigger(..))) => {
                    Some(paths.surface_raised)
                }
                _ if popup => Some(paths.surface_overlay),
                _ => None,
            };
            let text = tree.kind(id).and_then(NodeKind::text_content).is_some();
            let [text_color, font, font_size] = if text {
                [paths.text_primary, paths.font_ui, paths.font_size_md]
            } else {
                [None; 3]
            };
            let bindings = [
                ("text-color", text_color),
                ("font-family", font),
                ("font-size", font_size),
                ("background", surface.flatten()),
                ("border-color", surface.and(paths.border_default)),
                ("radius", surface.and(paths.radius_sm)),
            ];
            store.bind_defaults(
                tree,
                id,
                bindings.into_iter().filter_map(|(property, path)| {
                    Some((property.into(), Arc::new(CompiledExpr::Direct(path?)), None))
                }),
            );
        }
    }
}
