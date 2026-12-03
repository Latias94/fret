use std::path::PathBuf;

use fret_base::BaseRuntime;
use fret_core::input::{DragKindId, DropTarget};
use fret_core::text::TextLayoutCache;
use fret_core::{
    InputEvent, InputResponse, NodeId, NodeKind, NodeStyle, PseudoState, UiAction, UiTree,
    layout::Length,
};
use fret_data::DataStore;

use super::FileDrag;
use crate::dock::SurfaceId;
use crate::session::input::surface_input;
use crate::session::{HostApp, HostedSurface, SurfaceCoordinates, frame_input};

fn file_drop_surface() -> (HostedSurface, NodeId) {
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
            zones: Default::default(),
            allow_ui_descendant: false,
        }),
    );
    (
        HostedSurface::new(tree, DataStore::new(), BaseRuntime::default(), root),
        zone,
    )
}

fn dispatch(
    ui: &mut HostedSurface,
    text: &mut TextLayoutCache,
    metrics: SurfaceCoordinates,
    event: InputEvent,
) -> InputResponse {
    struct App;
    impl HostApp for App {}

    let input = frame_input(ui.root, metrics.surface(), 0.0);
    ui.prepare_input_layout(SurfaceId::ROOT, &event, input, text, &mut App)
        .unwrap();
    surface_input(ui, &event, |_| {
        panic!("a file drag must never use the clipboard")
    })
}

#[test]
fn native_file_batch_drops_every_path_at_the_release_point_in_logical_pixels() {
    let (mut ui, zone) = file_drop_surface();
    let mut text = TextLayoutCache::new();
    let metrics = SurfaceCoordinates::new([270, 180], 2.0, 1.5);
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
            point: [20.0, 30.0]
        }
    );
    assert_eq!(
        dispatch(&mut ui, &mut text, metrics, hover).target,
        Some(zone)
    );
    assert!(ui.tree.pseudo_state(zone).contains(PseudoState::DRAG_OVER));
    assert!(files.drain(Some(point)).is_none());

    files.leave();
    assert!(dispatch(&mut ui, &mut text, metrics, files.drain(None).unwrap()).consumed);
    assert!(!ui.tree.pseudo_state(zone).contains(PseudoState::DRAG_OVER));
    files.drop_file(paths[0].clone(), Some(point));
    files.drop_file(paths[1].clone(), Some([80.0, 20.0]));
    let event = files.drain(Some([80.0, 20.0])).unwrap();
    assert_eq!(
        dispatch(&mut ui, &mut text, metrics, event).target,
        Some(zone)
    );
    assert!(!files.pending());
    let actions = ui.tree.drain_actions().collect::<Vec<_>>();
    assert_eq!(
        actions,
        [UiAction::ExternalFileDrop {
            target: zone,
            paths: paths.to_vec(),
            surface: ui.surface_origin(),
        }]
    );
    let json = serde_json::to_string(&actions).unwrap();
    assert_eq!(
        serde_json::from_str::<Vec<UiAction>>(&json).unwrap(),
        actions
    );
}

#[test]
fn wayland_files_reach_the_drop_zone_after_cursor_left_clears_hover() {
    let (mut ui, zone) = file_drop_surface();
    let mut text = TextLayoutCache::new();
    let metrics = SurfaceCoordinates::new([270, 180], 2.0, 1.5);
    let paths = [PathBuf::from("outline.fret"), PathBuf::from("花.png")];
    let mut files = FileDrag::default();
    for path in &paths {
        files.hover(path.clone());
    }
    let hover = files.drain(Some([12.0, 18.0])).unwrap();
    assert_eq!(
        dispatch(&mut ui, &mut text, metrics, hover).target,
        Some(zone)
    );
    assert!(ui.tree.pseudo_state(zone).contains(PseudoState::DRAG_OVER));

    files.cursor_left(Some(metrics.logical([60.0, 90.0])));
    let leave = files.drain(None).unwrap();
    assert_eq!(leave, InputEvent::ExternalFileLeave);
    let _ = dispatch(&mut ui, &mut text, metrics, leave);
    assert!(!ui.tree.pseudo_state(zone).contains(PseudoState::DRAG_OVER));

    for path in &paths {
        files.drop_file(path.clone(), None);
    }
    let drop = files.drain(None).unwrap();
    assert_eq!(
        drop,
        InputEvent::ExternalFileDrop {
            paths: paths.to_vec(),
            point: [20.0, 30.0]
        }
    );
    assert_eq!(
        dispatch(&mut ui, &mut text, metrics, drop).target,
        Some(zone)
    );
    assert_eq!(
        ui.tree.drain_actions().collect::<Vec<_>>(),
        [UiAction::ExternalFileDrop {
            target: zone,
            paths: paths.to_vec(),
            surface: ui.surface_origin(),
        }]
    );
    assert!(!files.pending());
}

#[test]
fn wayland_cursor_leave_point_expires_on_cancel_reentry_or_idle_batch() {
    for clear in [
        FileDrag::leave,
        FileDrag::cursor_entered,
        |files: &mut FileDrag| {
            assert!(files.drain(None).is_none());
        },
    ] {
        let mut files = FileDrag::default();
        files.cursor_left(Some([20.0, 30.0]));
        assert!(files.pending());
        clear(&mut files);
        files.drop_file(PathBuf::from("unlocated.fret"), None);
        assert_eq!(files.drain(None), Some(InputEvent::ExternalFileLeave));
        assert!(!files.pending());
    }
}

#[cfg(target_os = "linux")]
#[test]
fn x11_file_pointer_evicts_a_disconnected_socket() {
    use std::os::unix::net::UnixStream;

    use x11rb::protocol::xproto::Setup;
    use x11rb::rust_connection::{DefaultStream, RustConnection};

    let (client, server) = UnixStream::pair().unwrap();
    let (stream, _) = DefaultStream::from_unix_stream(client).unwrap();
    let setup = Setup {
        resource_id_base: 0x0010_0000,
        resource_id_mask: 0x000f_ffff,
        maximum_request_length: u16::MAX,
        ..Default::default()
    };
    let connection = RustConnection::for_connected_stream(stream, setup).unwrap();
    let x11 = super::X11::default();
    *x11.0.lock().unwrap() = Some(std::sync::Arc::new((connection, 0)));
    drop(server);

    assert!(x11.query_pointer(42).is_none());
    assert!(x11.get().is_none());
}

#[cfg(unix)]
#[test]
fn file_action_round_trips_non_unicode_unix_paths() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let action = UiAction::ExternalFileDrop {
        target: Default::default(),
        surface: UiTree::new().surface_origin(Default::default()),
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
        surface: UiTree::new().surface_origin(Default::default()),
        paths: vec![PathBuf::from(OsString::from_wide(&[
            0xd800,
            u16::from(b'x'),
        ]))],
    };
    let encoded = serde_json::to_string(&action).unwrap();
    assert_eq!(serde_json::from_str::<UiAction>(&encoded).unwrap(), action);
}
