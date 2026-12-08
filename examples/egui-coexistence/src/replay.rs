use egui::{Context, Event, FullOutput, Pos2, RawInput, Rect};
use fret_core::{InputEvent, NodeId, PointerButton, PointerId, UiTree, input::PointerPhase};

use crate::LOGICAL;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PointerVerdict {
    PassThrough,
    HoverPassive,
    CapturedInteractive,
}

const PRIMARY: PointerButton = PointerButton::Primary;
const MOUSE: PointerId = PointerId::Mouse;

fn route(
    tree: &mut UiTree,
    root: NodeId,
    field: NodeId,
    egui: &Context,
    owner: &mut Option<PointerVerdict>,
    event: Event,
) -> Option<Event> {
    use PointerPhase::{Down, Move, Up};
    use PointerVerdict::*;

    let (pos, phase) = match event {
        Event::PointerMoved(pos) => (pos, Move([0.0; 2])),
        Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            ..
        } => (pos, if pressed { Down(PRIMARY) } else { Up(PRIMARY) }),
        Event::Text(text) if tree.wants_keyboard(root) => {
            let commit = InputEvent::TextCommit(text.into());
            let _ = tree.dispatch(root, commit, Default::default());
            return None;
        }
        other => return Some(other),
    };
    let point = [pos.x, pos.y];
    let verdict = match (*owner, phase) {
        (Some(owner), _) => owner,
        (None, Down(_)) if tree.hit_test(root, point) == Some(field) => CapturedInteractive,
        (None, Move(_)) if tree.hit_test(root, point).is_some() => HoverPassive,
        _ => PassThrough,
    };
    match phase {
        Down(_) => {
            *owner = Some(verdict);
            if verdict == CapturedInteractive {
                egui.memory_mut(|memory| {
                    if let Some(focused) = memory.focused() {
                        memory.surrender_focus(focused);
                    }
                });
            } else {
                tree.set_focus(None);
            }
        }
        Up(_) => *owner = None,
        _ => {}
    }
    let fret_event = if verdict == PassThrough {
        InputEvent::PointerLeave { id: MOUSE }
    } else {
        phase.at(MOUSE, point)
    };
    let _ = tree.dispatch(root, fret_event, Default::default());
    Some(if verdict == CapturedInteractive {
        Event::PointerGone
    } else {
        event
    })
}

pub(super) fn run(tree: &mut UiTree, root: NodeId, field: NodeId, egui: &Context) -> FullOutput {
    let mut inspector = String::new();
    let mut frame = |event: Option<Event>| {
        let mut egui_field = Pos2::ZERO;
        let output = egui.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, LOGICAL.into())),
                events: event.into_iter().collect(),
                ..Default::default()
            },
            |ui| {
                egui::Panel::right("inspector")
                    .exact_size(192.0)
                    .resizable(false)
                    .show(ui, |ui| {
                        ui.label("egui Inspector");
                        egui_field = ui.text_edit_singleline(&mut inspector).rect.center();
                    });
            },
        );
        (output, egui_field)
    };
    let (mut output, egui_field) = frame(None);
    let fret_bounds = tree.bounds(field).expect("Fret layout");
    let fret_field = egui::pos2(fret_bounds.x + 8.0, fret_bounds.y + 12.0);
    let passive = egui::pos2(4.0, 4.0);
    let button = |pos, pressed| Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    let mut owner = None;
    let mut send = |tree: &mut UiTree, event| {
        let event = route(tree, root, field, egui, &mut owner, event);
        output.append(frame(event).0);
    };
    send(tree, Event::PointerMoved(passive));
    assert_eq!(tree.pointer_hit_in(root, MOUSE), Some(root));
    send(tree, button(passive, true));
    send(tree, Event::PointerMoved(fret_field));
    assert_eq!(tree.pointer_hit_in(root, MOUSE), None);
    send(tree, button(fret_field, false));
    for event in [
        button(fret_field, true),
        Event::PointerMoved(egui_field),
        button(egui_field, false),
        Event::Text("Fret HUD".into()),
    ] {
        send(tree, event);
    }
    assert_eq!(tree.focused(), Some(field));
    let draft = tree.text_edit(field).map(|edit| edit.draft());
    assert_eq!(draft, Some("Fret HUD"));
    for event in [
        button(egui_field, true),
        button(egui_field, false),
        Event::Text("egui".into()),
        Event::PointerMoved(passive),
    ] {
        send(tree, event);
    }
    assert_eq!(tree.focused(), None);
    assert!(egui.memory(|memory| memory.focused().is_some()));
    send(tree, button(fret_field, true));
    send(tree, button(fret_field, false));
    assert_eq!(tree.focused(), Some(field));
    assert!(egui.memory(|memory| memory.focused().is_none()));
    assert_eq!(inspector, "egui");
    output
}

#[test]
fn pointer_sequence_and_keyboard_focus() -> anyhow::Result<()> {
    let (mut tree, root, field) = crate::hud()?;
    crate::layout(
        &mut tree,
        root,
        &mut fret_core::text::TextLayoutCache::with_bundled_fonts(),
    );
    run(&mut tree, root, field, &Context::default()).drop_without_applying_deltas();
    Ok(())
}
