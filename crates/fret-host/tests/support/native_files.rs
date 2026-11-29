use std::path::PathBuf;

use fret_core::input::{DragKindId, DropTarget};
use fret_core::{InputEvent, NodeKind, NodeStyle, PseudoState, UiAction, UiTree, layout::Length};
use fret_data::DataStore;
use fret_widgets::Widgets;

use super::FileDrag;
use crate::session::input::{refresh_input_layout, surface_input};
use crate::session::{HostedSurface, SurfaceCoordinates};

#[test]
fn native_file_batch_drops_every_path_at_the_release_point_in_logical_pixels() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(90.0);
            style.height = Length::Px(60.0);
        }),
    );
    let zone = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(40.0);
                style.height = Length::Px(40.0);
            }),
        )
        .unwrap();
    tree.set_drop_target(
        zone,
        Some(DropTarget {
            accepts: [DragKindId::EXTERNAL_FILES].into_iter().collect(),
            vertical_zones: false,
        }),
    );
    let mut ui = HostedSurface::new(tree, DataStore::new(), Widgets::default(), root);
    let metrics = SurfaceCoordinates::new([270, 180], 2.0, 1.5);
    let dispatch = |ui: &mut HostedSurface, event| {
        refresh_input_layout(ui, &event, None, |ui| ui.layout(metrics.surface())).unwrap();
        surface_input(ui, &event, |_| {
            panic!("a file drag must never use the clipboard")
        })
    };
    let mut files = FileDrag::default();
    let paths = [PathBuf::from("outline.fret"), PathBuf::from("花.png")];
    for path in &paths {
        files.hover(path.clone());
    }
    let point = metrics.logical([60.0, 90.0]);
    let hover = files.drain(Some(point)).unwrap();
    assert_eq!(
        hover,
        InputEvent::ExternalFileHover {
            paths: paths.to_vec(),
            x: 20.0,
            y: 30.0
        }
    );
    assert_eq!(dispatch(&mut ui, hover).target, Some(zone));
    assert!(ui.tree.pseudo_state(zone).contains(PseudoState::DRAG_OVER));
    assert!(files.drain(Some(point)).is_none());

    files.leave();
    assert!(dispatch(&mut ui, files.drain(None).unwrap()).consumed);
    assert!(!ui.tree.pseudo_state(zone).contains(PseudoState::DRAG_OVER));
    files.drop_file(paths[0].clone(), Some(point));
    files.drop_file(paths[1].clone(), Some([80.0, 20.0]));
    let event = files.drain(Some([80.0, 20.0])).unwrap();
    assert_eq!(dispatch(&mut ui, event).target, Some(zone));
    assert!(!files.pending());
    let actions = ui.tree.take_actions();
    assert_eq!(
        actions,
        [UiAction::ExternalFileDrop {
            target: zone,
            paths: paths.to_vec()
        }]
    );
    let json = serde_json::to_string(&actions).unwrap();
    assert_eq!(
        serde_json::from_str::<Vec<UiAction>>(&json).unwrap(),
        actions
    );
}

#[cfg(unix)]
#[test]
fn file_action_round_trips_non_unicode_unix_paths() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let action = UiAction::ExternalFileDrop {
        target: Default::default(),
        paths: vec![PathBuf::from(OsString::from_vec(
            b"invalid-\xff.txt".to_vec(),
        ))],
    };
    let encoded = serde_json::to_string(&action).unwrap();
    assert_eq!(serde_json::from_str::<UiAction>(&encoded).unwrap(), action);
}

#[cfg(windows)]
#[test]
fn file_action_round_trips_unpaired_windows_surrogates() {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;

    let action = UiAction::ExternalFileDrop {
        target: Default::default(),
        paths: vec![PathBuf::from(OsString::from_wide(&[
            0xd800,
            u16::from(b'x'),
        ]))],
    };
    let encoded = serde_json::to_string(&action).unwrap();
    assert_eq!(serde_json::from_str::<UiAction>(&encoded).unwrap(), action);
}
