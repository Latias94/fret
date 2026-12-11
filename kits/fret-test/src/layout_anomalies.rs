use std::sync::Mutex;

use fret_core::{NodeId, text::TextLayoutCache};
use fret_render::FontScope;
use fret_tooling::oracle::{
    LayoutInput, LayoutInspection, LayoutIssueKind, LayoutPolicy, LayoutSource, OracleVerdict,
    inspect_layout,
};

use crate::{FretTester, bundled_text_cache};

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

impl FretTester {
    /// Runs the canonical headless layout Oracle after [`Self::layout`] or [`Self::pump`].
    pub fn inspect_layout_oracle(&self) -> LayoutInspection {
        let mut text = self
            .anomaly_text
            .cache
            .lock()
            .expect("layout anomaly text cache");
        inspect_layout(LayoutInput {
            tree: &self.tree,
            root: self.root(),
            source: self.mounted().map(|mount| LayoutSource {
                store: &self.store,
                mount,
                blueprint: None,
                uri: "",
            }),
            text: text.get_or_insert_with(bundled_text_cache),
            root_font_size: self.viewport.root_font_size,
            scale_factor: self.scale_factor(),
            text_scale: 1.0,
            policy: LayoutPolicy::AllBoxes,
        })
    }

    /// Returns the layout anomalies used by the existing test assertions.
    pub fn check_layout_anomalies(&self) -> Vec<LayoutAnomaly> {
        self.inspect_layout_oracle()
            .issues
            .into_iter()
            .filter(|issue| issue.finding.verdict == OracleVerdict::Fail)
            .filter_map(|issue| {
                let kind = match issue.kind {
                    LayoutIssueKind::ZeroWidth => LayoutAnomalyKind::ZeroWidth,
                    LayoutIssueKind::ZeroHeight => LayoutAnomalyKind::ZeroHeight,
                    LayoutIssueKind::ChildOverflow { container } => {
                        LayoutAnomalyKind::ChildOverflow { container }
                    }
                    LayoutIssueKind::TextTruncation => LayoutAnomalyKind::TextTruncation,
                    LayoutIssueKind::InvalidRect | LayoutIssueKind::ConcentricRadius { .. } => {
                        return None;
                    }
                };
                Some(LayoutAnomaly {
                    node: issue.node,
                    kind,
                })
            })
            .collect()
    }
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

export component Test() {
    col(w: 200px, h: 200px) {
        text("A label", w: 100px)
        button(a11y_label: "Continue", w: 100px)
        frame(w: 0%, h: 8px)
        frame(w: 16px, h: 0px)
        frame(w: 16px, h: 0px, overflow: .clip) {
            frame(w: 12px, h: 10px)
        }
        frame(display: .none) {
            frame(self_align_x: .start)
        }
        frame(opacity: 0) {
            frame(self_align_x: .start)
        }
        row(key: "vertical_reveal", w: 80px, h: 24px, overflow: .clip) {
            frame(self_align_y: .start)
            text("Covered by the reveal", w: 20px, h: 14px, wrap: false)
        }
        frame(key: "horizontal_reveal", w: 80px, h: 24px, overflow: .clip) {
            frame(self_align_x: .start)
        }
    }
}
"#,
            DataStore::new(),
        );
        let vertical = node(&tester, "vertical_reveal");
        let horizontal = node(&tester, "horizontal_reveal");
        tester
            .tree
            .node_mut(vertical)
            .unwrap()
            .edit_style(|style| {
                style.reveal_height = Some(0.0);
            })
            .unwrap();
        tester
            .tree
            .node_mut(horizontal)
            .unwrap()
            .edit_style(|style| {
                style.reveal_width = Some(0.0);
            })
            .unwrap();
        tester.layout();
        assert_eq!(tester.check_layout_anomalies(), []);
    }

    #[test]
    fn reports_each_unexpected_collapsed_axis_on_its_node() {
        let mut tester = mount(
            r#"@fret(1)

export component Test() {
    col(w: 200px, h: 200px) {
        frame &no_width(key: "no_width", h: 20px, self_align_x: .start)
        frame &no_height(key: "no_height", w: 30px)
        frame &only_width_zero(key: "only_width_zero", w: 0px)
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

export component Test() {
    col &clip(key: "clip", w: 100px, h: 100px, border_width: 4px, overflow: .clip) {
        scroll_view &scroller(key: "scroller", w: 92px, h: 32px, axis: .y) {
            frame &scroll_content(key: "scroll_content", w: 80px, h: 160px)
        }
        frame(w: 92px, h: 40px) {
            frame &protrudes(key: "protrudes", w: 94px, h: 20px)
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
        assert!(store.set(policy, true.into()));
        let mut tester = mount(
            r#"@fret(1)

skin ClippedSkin {
    overflow: .clip
}

extern readonly policy: Bool

export component Test() {
    col(w: 200px, h: 200px) {
        text &long("A label", key: "long", w: 100px, h: 24px, pad_x: 42px, wrap: false)
        text &lines("Top\nBottom", key: "lines", w: 100px, h: 56px, max_lines: 1)
        text &short("Tall", key: "short", w: 100px, h: 6px, wrap: false)
        text("A long unwrapped label", w: 32px, h: 24px, wrap: false, skin: ClippedSkin)
        text("A long unwrapped label", truncate: true, w: 32px, h: 24px, wrap: false)
        text("A long unwrapped label", key: "middle_ellipsis", w: 32px, h: 24px, wrap: false)
        text &reactive(
            "A long unwrapped label",
            key: "reactive",
            overflow: policy ? .clip : .visible,
            w: 32px,
            h: 24px,
            wrap: false,
        )
    }
}
"#,
            store,
        );
        let middle = node(&tester, "middle_ellipsis");
        assert!(
            tester
                .tree
                .node_mut(middle)
                .unwrap()
                .apply_property("text-overflow", &UiValue::from("middle-ellipsis"),)
        );
        tester.pump(Duration::ZERO).unwrap();
        let expected = ["long", "lines", "short"].map(|key| LayoutAnomaly {
            node: node(&tester, key),
            kind: TextTruncation,
        });
        assert_eq!(tester.check_layout_anomalies(), expected);

        assert!(tester.store.set(policy, false.into()));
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
