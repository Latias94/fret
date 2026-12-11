use fret_base::TreeRow;
use fret_core::{InputEvent, KeyCode, NavDirection, PseudoState};

use super::Scene;

const TREE: &str = r#"@fret(1)
export component Main() {
    col {
        tree_view(key: "outline", row_height: 24, row_template: "Entry", row_capacity: 4, default_value: "a") {
            scroll_view(w: 160px, h: 80px, axis: .y) {
                host_slot(key: "rows") as export part content
            }
            button(key: "inside", w: 120px, h: 24px)
        }
        button(key: "outside", w: 120px, h: 24px)
    }
}
export component Entry() {
    state row_key: String = ""
    state label: String = ""
    row(w: 160px, h: 24px) as export part item {
        text(label)
        button(key: "extra", w: 40px, h: 24px)
    }
}
"#;

#[test]
fn tree_view_rows_project_tree_focus_for_root_and_live_descendants() {
    let mut scene = Scene::new(TREE, &[]);
    let id = scene.control("outline");
    scene
        .base
        .set_tree_view_rows(
            &mut scene.tree,
            &mut scene.store,
            id,
            [TreeRow::new("a", "Aster"), TreeRow::new("b", "Birch")],
        )
        .unwrap();
    scene.layout();
    let view = scene.base.tree_view(id).unwrap();
    let rows = [view.row_node("a").unwrap(), view.row_node("b").unwrap()];
    let root = scene.node("outline");
    let attr = |scene: &Scene, focused| {
        for row in rows {
            assert_eq!(scene.tree.state_attr(row, "data-tree-focused"), focused);
        }
    };
    attr(&scene, None);
    scene.click("inside");
    assert_eq!(scene.tree.focused(), Some(scene.node("inside")));
    attr(&scene, Some("true"));

    scene.focus("outline");
    scene.layout();
    assert_eq!(scene.tree.focused(), Some(root));
    assert!(
        scene
            .tree
            .pseudo_state(rows[0])
            .contains(PseudoState::SELECTED)
    );
    assert_eq!(
        scene.tree.semantic_node(root).unwrap().active_descendant,
        Some(rows[0])
    );
    attr(&scene, Some("true"));
    assert!(scene.key(KeyCode::Arrow(NavDirection::Down)).consumed);
    scene.flush();
    assert_eq!(
        scene.tree.semantic_node(root).unwrap().active_descendant,
        Some(rows[1])
    );
    assert_eq!(scene.tree.focused(), Some(root));
    attr(&scene, Some("true"));

    let extra = scene.tree.find_by_key(rows[0], "extra").unwrap();
    assert!(scene.tree.set_focus_in(scene.mount.root(), extra));
    scene.layout();
    attr(&scene, Some("true"));
    scene.click("outside");
    attr(&scene, None);

    scene.focus("outline");
    scene.layout();
    attr(&scene, Some("true"));
    scene.send(InputEvent::WindowFocus(false));
    attr(&scene, None);
    scene.send(InputEvent::WindowFocus(true));
    attr(&scene, Some("true"));
}
