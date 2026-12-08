use fret_base::CONTROL_TAGS;
use fret_core::{
    NodeId, UiTree,
    paint::{PaintOverlay, PaintOverlayContext},
};
use fret_data::{BlueprintError, parse_blueprint};
use fret_devtools::{DevToolsParts, DevToolsSkin, OverlayDescriptor};
use fret_render::{BorderWidths, ClipShape, Color, DrawCmd, DrawList, QuadPaint, Rect};

pub(crate) fn skin() -> Result<DevToolsSkin, BlueprintError> {
    let tags = [DevToolsParts::TAGS, CONTROL_TAGS].concat();
    let module = parse_blueprint(include_str!("../session/devtools.fret"))?.compile(&tags)?;
    Ok(DevToolsSkin::new(
        module,
        "HostDevTools",
        "HostDevToolsRow",
        24.0,
        32,
    ))
}

pub(crate) struct DiagnosticOverlay<'a> {
    pub root: NodeId,
    pub marks: &'a [OverlayDescriptor],
    pub app: Option<&'a mut dyn PaintOverlay>,
}

impl PaintOverlay for DiagnosticOverlay<'_> {
    fn bounds(&self, node: NodeId, bounds: Rect) -> Option<Rect> {
        let app = self.app.as_ref().and_then(|app| app.bounds(node, bounds));
        if node == self.root && !self.marks.is_empty() {
            Some(
                app.and_then(|app| bounds.bounding_union(app))
                    .unwrap_or(bounds),
            )
        } else {
            app
        }
    }

    fn paint(&mut self, tree: &UiTree, context: PaintOverlayContext, out: &mut DrawList) {
        if let Some(app) = &mut self.app
            && app.bounds(context.node, context.bounds).is_some()
        {
            app.paint(tree, context, out);
        }
        if context.node == self.root && !self.marks.is_empty() {
            out.push(DrawCmd::PushClip(ClipShape::rect(context.bounds)));
            for mark in self.marks {
                if let Some(color) = mark.color {
                    out.push_quad(
                        mark.rect,
                        Color::TRANSPARENT,
                        BorderWidths::all(1.0),
                        context.opacity,
                        QuadPaint {
                            border_color: color,
                            ..QuadPaint::default()
                        },
                    );
                }
            }
            out.push(DrawCmd::PopClip);
        }
    }
}
