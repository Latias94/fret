use std::sync::Mutex;

use fret_core::{
    NodeId,
    layout::{AvailableSpace, Direction, Display, LayoutDirection, Length, ViewportMetrics},
    semantics::{SemanticsFlags, SemanticsRole},
    text::{TextBoxTrim, TextContent, TextLayoutCache, TextOverflow, TextStyle},
};
use fret_render::{FontScope, Rect};

use crate::{FretTester, bundled_text_cache};

const GEOMETRY_TOLERANCE: f32 = 0.01;

/// One issue in the settled layout of a Fret surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayoutAnomaly {
    pub node: NodeId,
    pub kind: LayoutAnomalyKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutAnomalyKind {
    ZeroWidth,
    ZeroHeight,
    /// A non-scrolling clip cuts into the node's border box.
    ChildOverflow {
        container: NodeId,
    },
    /// The shaped text exceeds its content box or display line limit.
    TextTruncation,
}

#[derive(Debug)]
pub(super) struct AnomalyText {
    font_scope: FontScope,
    cache: Mutex<Option<TextLayoutCache>>,
}

impl AnomalyText {
    pub(super) fn new(font_scope: FontScope) -> Self {
        Self {
            font_scope,
            cache: Mutex::new(None),
        }
    }

    pub(super) fn sync_fonts(&mut self, text: &mut TextLayoutCache) {
        if self.font_scope != text.font_scope() {
            let mut cache = TextLayoutCache::new();
            *cache.font_collection_mut() = text.font_collection_mut().clone();
            *self.cache.get_mut().expect("layout anomaly text cache") = Some(cache);
            self.font_scope = text.font_scope();
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ClipMode {
    Open,
    Intentional,
    Check,
}

struct AncestorClip {
    node: NodeId,
    spans: [[f32; 2]; 2],
    modes: [ClipMode; 2],
}

#[derive(Clone, Copy)]
struct Visit {
    clip_count: usize,
    zero_axes: [bool; 2],
    direction: Direction,
}

impl FretTester {
    /// Checks the current surface after [`Self::layout`] or [`Self::pump`].
    /// Overflow compares axis-aligned surface boxes. Text checks measure ordinary
    /// display text against its content box and consult the mount for explicit clipping.
    pub fn check_layout_anomalies(&self) -> Vec<LayoutAnomaly> {
        let tree = &self.tree;
        let root_visit = Visit {
            clip_count: 0,
            zero_axes: [false; 2],
            direction: tree.root_direction(),
        };
        let mut pending: Vec<_> = tree
            .surface_layers(self.root())
            .rev()
            .map(|layer| (layer.root, root_visit))
            .collect();
        pending.push((self.root(), root_visit));
        let mut clips = Vec::new();
        let mut anomalies = Vec::new();
        let mut text = self
            .anomaly_text
            .cache
            .lock()
            .expect("layout anomaly text cache");
        while let Some((node, visit)) = pending.pop() {
            clips.truncate(visit.clip_count);
            if !tree.eligibility(node).is_painted() {
                continue;
            }
            let (Some(style), Some(bounds)) = (tree.style(node), tree.local_bounds(node)) else {
                continue;
            };
            let reveal = [style.reveal_width, style.reveal_height];
            if style.opacity <= 0.0 || reveal.contains(&Some(0.0)) {
                continue;
            }
            let direction = match style.direction {
                LayoutDirection::Inherit => visit.direction,
                LayoutDirection::Ltr => Direction::Ltr,
                LayoutDirection::Rtl => Direction::Rtl,
            };
            let mut report = |kind| anomalies.push(LayoutAnomaly { node, kind });
            let collapsed = [bounds.width, bounds.height].map(|extent| extent <= 0.0);
            let dimensions = [style.width, style.height];
            let mut zero_axes = [false; 2];
            if style.display != Display::Contents {
                for (axis, kind) in [LayoutAnomalyKind::ZeroWidth, LayoutAnomalyKind::ZeroHeight]
                    .into_iter()
                    .enumerate()
                {
                    if collapsed[axis] {
                        zero_axes[axis] = visit.zero_axes[axis] || is_zero_length(dimensions[axis]);
                        if !zero_axes[axis] {
                            report(kind);
                        }
                    }
                }
            } else {
                zero_axes = visit.zero_axes;
            }
            if style.display != Display::Contents && !collapsed.contains(&true) {
                if !clips.is_empty()
                    && let Some(bounds) = tree.visual_bounds(node)
                    && let Some(container) = clipped_by(bounds, &clips)
                {
                    report(LayoutAnomalyKind::ChildOverflow { container });
                }
                if !reveal.into_iter().flatten().any(|ratio| ratio < 1.0)
                    && self.text_truncates(node, direction, &mut text)
                {
                    report(LayoutAnomalyKind::TextTruncation);
                }
            }

            let clip_axes = tree.clip_axes(node);
            let scroll_axes = tree.scroll_axes(node);
            let modes = std::array::from_fn(|axis| {
                if !clip_axes[axis] {
                    ClipMode::Open
                } else if scroll_axes[axis] || reveal[axis].is_some() {
                    ClipMode::Intentional
                } else {
                    ClipMode::Check
                }
            });
            if (0..2).any(|axis| zero_axes[axis] && modes[axis] != ClipMode::Open) {
                continue;
            }
            let children = tree.children(node);
            if !children.is_empty()
                && modes != [ClipMode::Open; 2]
                && let Some(boxes) = tree.box_model(node)
            {
                clips.push(AncestorClip {
                    node,
                    spans: spans(boxes.padding),
                    modes,
                });
            }
            let next = Visit {
                clip_count: clips.len(),
                zero_axes,
                direction,
            };
            pending.extend(
                children
                    .iter()
                    .rev()
                    .filter(|&&child| !tree.layers().is_layer_root(child))
                    .map(|&child| (child, next)),
            );
        }
        anomalies
    }

    fn text_truncates(
        &self,
        node: NodeId,
        direction: Direction,
        cache: &mut Option<TextLayoutCache>,
    ) -> bool {
        let tree = &self.tree;
        let Some(content) = tree.kind(node).and_then(|kind| kind.text_content()) else {
            return false;
        };
        let source = match content {
            TextContent::Plain(text) => text,
            TextContent::Rich(rich) => &rich.text,
        };
        let edit = tree.text_edit(node);
        if source.trim().is_empty()
            || edit.is_some_and(|edit| edit.config().is_some() || edit.is_editing())
            || tree.semantic_flags(node).contains(SemanticsFlags::SECRET)
        {
            return false;
        }
        let default = TextStyle::default();
        let style = tree.text_style(node).unwrap_or(&default);
        let authored = self
            .mounted()
            .and_then(|mount| mount.active_prop(&self.store, node, "text-overflow"));
        if style.text_overflow != TextOverflow::Clip
            || matches!(
                authored.as_ref().and_then(|value| value.as_str()),
                Some("clip" | "ellipsis" | "middle-ellipsis")
            )
        {
            return false;
        }
        let Some(bounds) = tree.content_bounds(node) else {
            return false;
        };
        let cache = cache.get_or_insert_with(bundled_text_cache);
        let locale = tree.root_locale().map(Into::into);
        let root_font_size = self.viewport.root_font_size;
        let root_font_size = if root_font_size.is_finite() && root_font_size > 0.0 {
            root_font_size
        } else {
            ViewportMetrics::new(self.viewport.size).root_font_size
        };
        let mut style = style.resolve(direction, locale.as_ref(), root_font_size);
        let max_lines = style.max_lines.take().filter(|_| edit.is_none());
        let optical_button = style.text_box_trim == TextBoxTrim::Auto
            && tree.children(node).is_empty()
            && tree
                .authored_semantics(node)
                .is_some_and(|semantic| semantic.role == SemanticsRole::Button);
        if optical_button || max_lines.is_some() {
            let lines = cache.semantic_lines(tree, node).count();
            if max_lines.is_some_and(|limit| lines > limit.get() as usize) {
                return true;
            }
            if optical_button && lines == 1 {
                style.text_box_trim = TextBoxTrim::CapAlphabetic;
            }
        }
        let (width, height) = cache.measure_intrinsic(
            (tree.id(), node),
            content,
            style,
            AvailableSpace::Definite(bounds.width),
            self.scale_factor(),
        );
        width > bounds.width + GEOMETRY_TOLERANCE || height > bounds.height + GEOMETRY_TOLERANCE
    }
}

fn is_zero_length(length: Length) -> bool {
    match length {
        Length::Px(value)
        | Length::Percent(value)
        | Length::Vw(value)
        | Length::Vh(value)
        | Length::Vmin(value)
        | Length::Vmax(value)
        | Length::Rem(value) => value == 0.0,
        _ => false,
    }
}

fn spans(rect: Rect) -> [[f32; 2]; 2] {
    [
        [rect.x, rect.x + rect.width],
        [rect.y, rect.y + rect.height],
    ]
}

fn clipped_by(bounds: Rect, clips: &[AncestorClip]) -> Option<NodeId> {
    let mut visible = spans(bounds);
    for clip in clips.iter().rev() {
        for ((mode, segment), [start, end]) in
            clip.modes.into_iter().zip(&mut visible).zip(clip.spans)
        {
            if mode == ClipMode::Intentional {
                segment[0] = segment[0].max(start);
                segment[1] = segment[1].min(end);
                if segment[0] >= segment[1] {
                    return None;
                }
            }
        }
        if (0..2).any(|axis| {
            let [start, end] = visible[axis];
            let [clip_start, clip_end] = clip.spans[axis];
            clip.modes[axis] == ClipMode::Check
                && (start < clip_start - GEOMETRY_TOLERANCE || end > clip_end + GEOMETRY_TOLERANCE)
        }) {
            return Some(clip.node);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use fret_core::{UiValue, layout::ScrollMode};
    use fret_data::{DataStore, parse_blueprint};

    use super::*;
    use LayoutAnomalyKind::{ChildOverflow, TextTruncation, ZeroHeight, ZeroWidth};

    fn mount(source: &str, store: DataStore) -> FretTester {
        FretTester::mount_with_store(
            parse_blueprint(source).unwrap(),
            "Test",
            (240.0, 240.0),
            &[],
            store,
        )
        .unwrap()
    }

    fn node(tester: &FretTester, key: &str) -> NodeId {
        tester.tree.find_by_key(tester.root(), key).unwrap()
    }

    #[test]
    fn clean_layout_ignores_hidden_branches_zero_lengths_and_closed_reveals() {
        let mut tester = mount(
            r#"@fret(1)

template Test {
    box {
        width: 200px
        height: 200px
        flex-direction: "column"
        text {
            value: "A label"
            width: 100px
        }
        button {
            label: "Continue"
            width: 100px
        }
        box {
            width: 0%
            height: 8px
        }
        box {
            width: 16px
            height: 0px
        }
        box {
            width: 16px
            height: 0px
            clip-children: true
            box {
                width: 12px
                height: 10px
                flex-shrink: 0
            }
        }
        box {
            display: "none"
            box {
                align-self: "start"
            }
        }
        box {
            opacity: 0
            box {
                align-self: "start"
            }
        }
        box {
            width: 80px
            height: 24px
            reveal-height: 0
            clip-children: true
            box {
                align-self: "start"
            }
            text {
                value: "Covered by the reveal"
                width: 20px
                height: 14px
                wrap: false
            }
        }
        box {
            width: 80px
            height: 24px
            reveal-width: 0
            clip-children: true
            box {
                align-self: "start"
            }
        }
    }
}
"#,
            DataStore::new(),
        );
        tester.layout();
        assert_eq!(tester.check_layout_anomalies(), []);
    }

    #[test]
    fn reports_each_unexpected_collapsed_axis_on_its_node() {
        let mut tester = mount(
            r#"@fret(1)

template Test {
    box {
        width: 200px
        height: 200px
        flex-direction: "column"
        box &no_width {
            key: "no_width"
            height: 20px
            align-self: "start"
        }
        box &no_height {
            key: "no_height"
            width: 30px
        }
        box &only_width_zero {
            key: "only_width_zero"
            width: 0px
        }
    }
}
"#,
            DataStore::new(),
        );
        tester.layout();
        assert_eq!(
            tester.check_layout_anomalies(),
            [
                LayoutAnomaly {
                    node: node(&tester, "no_width"),
                    kind: ZeroWidth
                },
                LayoutAnomaly {
                    node: node(&tester, "no_height"),
                    kind: ZeroHeight
                },
                LayoutAnomaly {
                    node: node(&tester, "only_width_zero"),
                    kind: ZeroHeight
                },
            ]
        );
    }

    #[test]
    fn reports_clipped_descendant_but_not_content_in_a_scrolling_viewport() {
        let mut tester = mount(
            r#"@fret(1)

template Test {
    box &clip {
        key: "clip"
        width: 100px
        height: 100px
        border-width: 4
        clip-children: true
        flex-direction: "column"
        box &scroller {
            key: "scroller"
            width: 92px
            height: 32px
            scroll-axis: "vertical"
            box &scroll_content {
                key: "scroll_content"
                width: 80px
                height: 160px
                flex-shrink: 0
            }
        }
        box {
            width: 92px
            height: 40px
            box &protrudes {
                key: "protrudes"
                width: 94px
                height: 20px
                flex-shrink: 0
            }
        }
    }
}
"#,
            DataStore::new(),
        );
        let scroller = node(&tester, "scroller");
        tester.layout();
        assert!(tester.tree.scroll_limit(scroller)[1] > 0.0);
        let protrudes = LayoutAnomaly {
            node: node(&tester, "protrudes"),
            kind: ChildOverflow {
                container: node(&tester, "clip"),
            },
        };
        assert_eq!(tester.check_layout_anomalies(), [protrudes]);
        assert!(tester.tree.set_scroll_offset(scroller, [0.0, 64.0]));
        assert_eq!(tester.check_layout_anomalies(), [protrudes]);

        tester
            .tree
            .node_mut(scroller)
            .unwrap()
            .edit_style(|style| style.scroll_mode = ScrollMode::Never)
            .unwrap();
        tester.layout();
        assert_eq!(
            tester.check_layout_anomalies(),
            [
                LayoutAnomaly {
                    node: node(&tester, "scroll_content"),
                    kind: ChildOverflow {
                        container: scroller
                    },
                },
                protrudes,
            ]
        );

        tester
            .tree
            .node_mut(scroller)
            .unwrap()
            .edit_style(|style| style.reveal_height = Some(0.5))
            .unwrap();
        tester.layout();
        assert_eq!(tester.check_layout_anomalies(), [protrudes]);
    }

    #[test]
    fn reports_text_loss_only_without_an_active_overflow_policy() {
        let mut store = DataStore::new();
        let policy = store.path("policy");
        assert!(store.set(policy, UiValue::from("clip")));
        let mut tester = mount(
            r#"@fret(1)

style (.clipped) {
    text-overflow: "clip"
}
template Test {
    box {
        width: 200px
        height: 200px
        flex-direction: "column"
        text &long {
            key: "long"
            value: "A label"
            width: 100px
            height: 24px
            padding-x: 42px
            wrap: false
        }
        text &lines {
            key: "lines"
            value: "Top\nBottom"
            width: 100px
            height: 56px
            max-lines: 1
        }
        text &short {
            key: "short"
            value: "Tall"
            width: 100px
            height: 6px
            wrap: false
        }
        text {
            value: "A long unwrapped label"
            class: "clipped"
            width: 32px
            height: 24px
            wrap: false
        }
        text {
            value: "A long unwrapped label"
            text-overflow: "ellipsis"
            width: 32px
            height: 24px
            wrap: false
        }
        text {
            value: "A long unwrapped label"
            text-overflow: "middle-ellipsis"
            width: 32px
            height: 24px
            wrap: false
        }
        text &reactive {
            key: "reactive"
            value: "A long unwrapped label"
            text-overflow: policy
            width: 32px
            height: 24px
            wrap: false
        }
    }
}
"#,
            store,
        );
        tester.pump(Duration::ZERO).unwrap();
        let expected = ["long", "lines", "short"].map(|key| LayoutAnomaly {
            node: node(&tester, key),
            kind: TextTruncation,
        });
        assert_eq!(tester.check_layout_anomalies(), expected);

        assert!(tester.store.set(policy, UiValue::Null));
        tester.pump(Duration::ZERO).unwrap();
        assert_eq!(
            tester.check_layout_anomalies(),
            [
                expected[0],
                expected[1],
                expected[2],
                LayoutAnomaly {
                    node: node(&tester, "reactive"),
                    kind: TextTruncation
                },
            ]
        );
    }
}
