use std::path::PathBuf;

use fret_base::BaseRuntime;
use fret_core::input::{DragKindId, DropTarget};
use fret_core::text::TextLayoutCache;
use fret_core::{
    InputEvent, InputResponse, NodeId, NodeKind, NodeStyle, PseudoState, UiAction, UiTree,
    layout::Length,
};
use fret_data::DataStore;
use winit::{data_transfer::DataTransferId, dpi::PhysicalPosition, event_loop::AsyncRequestSerial};

use super::FileDrag;
use crate::SurfaceId;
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
    let id = DataTransferId::from_raw(1);
    let request = AsyncRequestSerial::get();
    files.begin(id, request, Some(PhysicalPosition::new(240.0, 60.0)));
    files.received(id, request, || Ok(paths.to_vec()));
    let point = metrics.logical(files.cursor().unwrap().into());
    let hover = files.drain(Some(point)).unwrap();
    assert_eq!(
        hover,
        InputEvent::ExternalFileHover {
            paths: paths.to_vec(),
            point: [80.0, 20.0]
        }
    );
    assert_ne!(
        dispatch(&mut ui, &mut text, metrics, hover).target,
        Some(zone)
    );
    assert!(files.drain(Some(point)).is_none());

    files.position(id, PhysicalPosition::new(60.0, 90.0));
    files.drop_offer(id);
    let point = metrics.logical(files.cursor().unwrap().into());
    let event = files.drain(Some(point)).unwrap();
    assert_eq!(point, [20.0, 30.0]);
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
fn native_file_leave_clears_the_hover_without_dropping() {
    let (mut ui, zone) = file_drop_surface();
    let mut text = TextLayoutCache::new();
    let metrics = SurfaceCoordinates::new([270, 180], 2.0, 1.5);
    let paths = [PathBuf::from("outline.fret"), PathBuf::from("花.png")];
    let mut files = FileDrag::default();
    let id = DataTransferId::from_raw(1);
    let request = AsyncRequestSerial::get();
    files.begin(id, request, Some(PhysicalPosition::new(36.0, 54.0)));
    files.received(id, request, || Ok(paths.to_vec()));
    let hover = files.drain(Some([12.0, 18.0])).unwrap();
    assert_eq!(
        dispatch(&mut ui, &mut text, metrics, hover).target,
        Some(zone)
    );
    assert!(ui.tree.pseudo_state(zone).contains(PseudoState::DRAG_OVER));

    files.leave_offer(id);
    let leave = files.drain(None).unwrap();
    assert_eq!(leave, InputEvent::ExternalFileLeave);
    let _ = dispatch(&mut ui, &mut text, metrics, leave);
    assert!(!ui.tree.pseudo_state(zone).contains(PseudoState::DRAG_OVER));

    files.drop_offer(id);
    files.received(id, request, || {
        panic!("a retired transfer must not read its payload")
    });
    assert!(files.drain(Some([12.0, 18.0])).is_none());
    assert!(ui.tree.drain_actions().next().is_none());
    assert!(!files.pending());
}

#[test]
fn native_file_drop_waits_for_its_matching_async_result() {
    let mut files = FileDrag::default();
    let old = DataTransferId::from_raw(1);
    let current = DataTransferId::from_raw(2);
    let stale = AsyncRequestSerial::get();
    let request = AsyncRequestSerial::get();
    files.begin(old, stale, None);
    files.leave_offer(old);
    files.begin(current, request, None);
    let position = PhysicalPosition::new(20.0, 30.0);
    files.position(current, position);
    files.drop_offer(current);
    files.leave_offer(current);
    files.received(old, request, || panic!("wrong transfer"));
    files.received(current, stale, || panic!("wrong request"));
    files.received(current, request, || {
        Err(std::io::ErrorKind::WouldBlock.into())
    });
    assert!(files.drain(Some([20.0, 30.0])).is_none());
    assert_eq!(files.cursor(), Some(position));

    let paths = vec![PathBuf::from("outline.fret")];
    files.received(current, request, || Ok(paths.clone()));
    files.received(current, request, || panic!("duplicate payload"));
    assert_eq!(
        files.drain(Some([20.0, 30.0])),
        Some(InputEvent::ExternalFileDrop {
            paths,
            point: [20.0, 30.0]
        })
    );
    assert!(!files.pending());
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
