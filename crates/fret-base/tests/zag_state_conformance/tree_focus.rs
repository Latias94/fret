use fret_base::{TreeRow, TreeViewSkin};
use fret_core::{InputEvent, KeyCode, NavDirection, PseudoState};

use super::Scene;

const TREE: &str = r#"@fret(1)
template Main {
    col {
        tree_view { key: "outline"; row-height: 24; default-value: "a"; flex-direction: "column"
            scroll_view { scroll-axis: "vertical"; width: 160px; height: 80px
                host_slot @part(content) { key: "rows" }
            }
            button { key: "inside"; width: 120px; height: 24px }
        }
        button { key: "outside"; width: 120px; height: 24px }
    }
}
template Entry {
    state row_key: String = ""
    state label: String = ""
    box @part(item) { width: 160px; height: 24px
        text { text: label }
        button { key: "extra"; width: 40px; height: 24px }
    }
}
"#;

#[test]
fn tree_view_rows_project_tree_focus_for_root_and_live_descendants() {
    let mut scene = Scene::new(TREE, &[]);
    let id = scene.control("outline");
    let skin = TreeViewSkin::new(scene.mount.module().clone(), "Entry", 4);
    scene
        .base
        .set_tree_view_skin(&mut scene.tree, &mut scene.store, &scene.mount, id, skin)
        .unwrap();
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
