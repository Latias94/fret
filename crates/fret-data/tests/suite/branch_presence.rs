#![cfg(feature = "source")]

use fret_core::{
    UiTree,
    layout::{LayoutPass, RootSizing, ViewportMetrics},
};
use fret_data::{DataStore, parse_blueprint, patch::mount_blueprint};

#[test]
fn if_and_match_keep_the_wrapper_until_all_descendant_exits_settle() {
    for branch in [
        "if open { BODY }",
        "match open { true => { BODY } false => {} }",
    ] {
        let branch = branch.replace("BODY", r#"
            col &wrapper(w: 80px, pad: 16px) {
                frame &fade(w: 40px, h: 15px, bg: #f80)
                    @animation(frames: leave, track: "fade", duration: 100ms, phase: .exit, curve: .linear)
                frame &slow(w: 40px, h: 15px, bg: #f80)
                    @animation(frames: leave, track: "slow", duration: 180ms, phase: .exit, curve: .linear)
            }
        "#);
        let source = format!(
            r#"@fret(1)
extern readonly open: Bool
keyframes leave {{ from {{ opacity: 1.0 }} to {{ opacity: 0.0 }} }}
export component Main() {{ col(w: 150px, h: 100px) {{ {branch} }} }}
"#
        );
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let open = store.path("open");
        assert!(store.set(open, true.into()));
        let mut mount = mount_blueprint(
            &mut tree,
            &mut store,
            parse_blueprint(&source).unwrap(),
            "Main",
            None,
        )
        .unwrap();
        let [wrapper, fade, slow] =
            ["wrapper", "fade", "slow"].map(|name| mount.named_node(name).unwrap());
        let layout = |tree: &mut UiTree, root| {
            tree.layout(
                LayoutPass::new(ViewportMetrics::new([150.0, 100.0]))
                    .for_root(root, RootSizing::Surface),
            );
        };
        layout(&mut tree, mount.root());
        let bounds = tree.bounds(wrapper).unwrap();
        assert!(store.set(open, false.into()));
        mount.flush(&mut tree, &mut store).unwrap();
        assert!(mount.named_node("wrapper").is_none());
        assert!(tree.is_exiting_snapshot(wrapper));
        assert!(!tree.is_available(fade));
        assert!(tree.animation_running(fade));
        assert!(tree.animation_running(slow));
        layout(&mut tree, mount.root());
        assert_eq!(tree.exit_snapshot_bounds(wrapper), Some(bounds));
        assert!(tree.tick_animations(0.05));
        assert!((tree.style(fade).unwrap().opacity - 0.5).abs() < 0.001);

        assert!(store.set(open, true.into()));
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(
            ["wrapper", "fade", "slow"].map(|name| mount.named_node(name)),
            [Some(wrapper), Some(fade), Some(slow)]
        );
        assert!(!tree.is_exiting_snapshot(fade));
        assert!(!tree.is_exiting_snapshot(slow));
        assert!(tree.is_available(fade));
        layout(&mut tree, mount.root());

        assert!(store.set(open, false.into()));
        mount.flush(&mut tree, &mut store).unwrap();
        assert!(tree.tick_animations(0.12));
        mount.flush(&mut tree, &mut store).unwrap();
        assert!(tree.is_exiting_snapshot(wrapper));
        assert!(!tree.animation_running(fade));
        assert!(tree.animation_running(slow));
        let _ = tree.tick_animations(0.061);
        mount.flush(&mut tree, &mut store).unwrap();
        assert!(tree.kind(wrapper).is_none());
        assert!(tree.kind(fade).is_none());
        assert!(tree.kind(slow).is_none());
    }
}
