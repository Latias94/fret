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
