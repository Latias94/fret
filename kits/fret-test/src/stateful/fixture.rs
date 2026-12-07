use fret_base::CONTROL_TAGS;
use fret_core::{
    FocusMode, InputEvent, KeyCode, KeyStroke, NodeId, NodeKind, NodeStyle,
    input::{DragKindId, DragPayload},
    layout::Length,
};
use fret_data::{DataStore, PathId, parse_blueprint};

use crate::FretTester;

pub(super) const FIXTURE: &str = r#"@fret(1)

extern amount: Number
extern readonly caption: String
action rename(Object)
template Oracle {
    box &surface {
        key: "surface"
        width: 100%
        height: 100%
        flex-direction: "column"
        drag_number &number {
            key: "number"
            value <=> amount
            min: 0
            max: 100
            step: 1
            flex-direction: "row"
            text_input &editor @part(input) {
                key: "editor"
                width: 100px
                height: 24px
                aria-label: "Amount"
            }
            box &grip @part(handle) {
                key: "grip"
                width: 48px
                height: 24px
            }
        }
        tree_view &outline {
            key: "outline"
            row-height: 20
            on rename(request) => emit rename(request)
            width: 164px
            height: 60px
            scroll_view &outline_scroll {
                key: "outline_scroll"
                width: 164px
                height: 60px
                scroll-axis: "vertical"
                host_slot &outline_content @part(content) {
                    key: "outline_content"
                    width: 164px
                }
            }
        }
        scroll_view &list {
            key: "list"
            width: 164px
            height: 55px
            scroll-axis: "vertical"
            host_slot &list_content { key: "list_content" }
        }
        box &panel {
            key: "panel"
            width: 70%
            flex-direction: "row"
            align-items: "baseline"
            text &caption {
                key: "caption"
                text: caption
                width: 65%
                font-size: 14px
            }
            text &unit {
                key: "unit"
                value: "units"
                font-size: 10px
            }
        }
        box &churn {
            key: "churn"
            width: 164px
            height: 24px
        }
    }
}
"#;

pub(super) fn mount() -> (FretTester, PathId) {
    let mut store = DataStore::new();
    let amount = store.path("amount");
    let caption = store.path("caption");
    let _ = store.set(amount, 10.0.into());
    let _ = store.set(caption, "Retained layout".into());
    let mut ui = FretTester::mount_with_store(
        parse_blueprint(FIXTURE).unwrap(),
        "Oracle",
        (240.0, 215.0),
        CONTROL_TAGS,
        store,
    )
    .unwrap();
    ui.layout();
    (ui, amount)
}

pub(super) fn node(ui: &FretTester, key: &str) -> NodeId {
    ui.tree.find_by_key(ui.root(), key).expect(key)
}

pub(super) fn key(key: KeyCode) -> InputEvent {
    InputEvent::KeyDown {
        stroke: KeyStroke::logical(key, Default::default()),
        repeat: false,
    }
}

pub(super) fn spawn_drag_handle(ui: &mut FretTester) -> NodeId {
    let parent = node(ui, "churn");
    let id = ui
        .tree
        .spawn_child(
            parent,
            NodeKind::Text("Drag".into()),
            NodeStyle::default().with(|style| {
                style.width = Length::Px(32.0);
                style.height = Length::Px(20.0);
                style.focus_mode = FocusMode::All;
            }),
        )
        .unwrap();
    ui.tree.set_drag_source(
        id,
        Some(DragPayload {
            kind: DragKindId(1),
            handles: [1].into_iter().collect(),
            effect: Default::default(),
            text: None,
        }),
    );
    id
}
