use fret_base::BaseRuntime;
use fret_core::input::InputDeviceId;
use fret_core::{
    ClipboardIntent, InputEvent, InputOrigin, InputResponse, NodeId, PointerId, UiTree,
};
use fret_data::DataStore;

use super::{NativeScroll, PhysicalPress};

#[derive(Debug)]
pub struct InputTarget<'a> {
    pub tree: &'a mut UiTree,
    pub store: &'a mut DataStore,
    pub controls: &'a mut BaseRuntime,
    pub root: NodeId,
    pub active_touches: &'a mut Vec<PointerId>,
}

/// An input sample with the physical ownership captured by the platform adapter.
#[derive(Debug)]
pub struct DriverInput<'a> {
    pub event: &'a InputEvent,
    pub origin: InputOrigin,
    pub scroll: Option<NativeScroll>,
    pub pointer: (Option<InputDeviceId>, Option<PhysicalPress>),
}

pub fn dispatch_input(
    InputTarget {
        tree,
        store,
        controls,
        root,
        active_touches,
    }: InputTarget<'_>,
    DriverInput {
        event,
        origin,
        scroll,
        pointer,
    }: DriverInput<'_>,
    clipboard: impl FnOnce(Option<&str>) -> Option<String>,
) -> InputResponse {
    match *event {
        InputEvent::PointerDown {
            id: id @ PointerId::Touch(_),
            ..
        } if origin == InputOrigin::Real && !active_touches.contains(&id) => {
            active_touches.push(id)
        }
        InputEvent::PointerUp {
            id: id @ PointerId::Touch(_),
            ..
        }
        | InputEvent::PointerCancel {
            id: id @ PointerId::Touch(_),
        } => {
            active_touches.retain(|&touch| touch != id);
        }
        InputEvent::WindowFocus(false) => active_touches.clear(),
        _ => {}
    }
    let before =
        controls.capture_input_for_device(tree, event, origin, pointer.0.unwrap_or_default());
    let mut response = if let Some(scroll) = scroll {
        let mut handled = false;
        let handle = |tree: &mut fret_core::UiTree, event: &InputEvent| {
            if origin == InputOrigin::TouchEmulated {
                return None;
            }
            let response =
                controls.pre_dispatch(tree, store, root, event, Default::default(), before);
            handled = response.is_some();
            response
        };
        let response = if scroll.state.is_some() {
            tree.dispatch_scroll_sample_with(
                root,
                scroll.sample,
                scroll.modifiers,
                Default::default(),
                handle,
            )
        } else {
            tree.dispatch_discrete_scroll_with(
                root,
                scroll.sample,
                scroll.modifiers,
                Default::default(),
                handle,
            )
        };
        if handled {
            return response;
        }
        response
    } else {
        if origin != InputOrigin::TouchEmulated
            && let Some(response) =
                controls.pre_dispatch(tree, store, root, event, Default::default(), before)
        {
            return response;
        }
        controls.dispatch_core_input_for_pointer(
            tree,
            store,
            root,
            event.clone().with_origin(origin),
            Default::default(),
            pointer,
        )
    };
    if let Some(request) = response.clipboard.take() {
        match request.intent() {
            ClipboardIntent::Paste => {
                if let Some(text) = clipboard(None) {
                    let _ = tree.apply_clipboard_paste(request, &text);
                }
            }
            intent => {
                if tree
                    .clipboard_text(request)
                    .is_some_and(|text| clipboard(Some(text)).is_some())
                    && intent == ClipboardIntent::Cut
                {
                    let _ = tree.confirm_clipboard_cut(request);
                }
            }
        }
    }
    controls.route_host_input(tree, store, root, event, before, &mut response);
    response
}
