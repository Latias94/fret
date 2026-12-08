//! Shared controller state for the native and browser adapters.

use std::collections::{BTreeMap, VecDeque};

use fret_core::behaviors::ControllerGlyphFamily;
use fret_core::{ActiveInputDevice, HapticKind, NavDirection, NodeId, SeatId, UiCue, UiTree};

use super::{Pad, dispatch_pad};

// The browser passes these six bits in the same order as `COMMANDS`.
const COMMANDS: [Pad; 6] = [
    Pad::Move(NavDirection::Up),
    Pad::Move(NavDirection::Down),
    Pad::Move(NavDirection::Left),
    Pad::Move(NavDirection::Right),
    Pad::Confirm,
    Pad::Cancel,
];
pub(super) const RUMBLE_DURATION_MS: u32 = 80;

pub(super) struct Sample {
    pub index: u32,
    pub buttons: u8,
    /// Positive Y points down, as in the browser Gamepad API.
    pub stick: [f32; 2],
}

#[derive(Default)]
struct Controller {
    seat: SeatId,
    held: u8,
    stick: Option<NavDirection>,
    rebaseline: bool,
    glyphs_set: bool,
    haptics: VecDeque<HapticKind>,
    rumbling_until_ms: f64,
}

#[derive(Default)]
pub(super) struct Gamepads {
    controllers: BTreeMap<u32, Controller>,
    last_seat: u32,
}

impl Gamepads {
    pub fn sample(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        sample: Sample,
        focused: bool,
        glyphs: impl FnOnce() -> ControllerGlyphFamily,
    ) -> bool {
        use std::collections::btree_map::Entry;

        let controller = match self.controllers.entry(sample.index) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let Some(seat) = self.last_seat.checked_add(1) else {
                    return false;
                };
                self.last_seat = seat;
                entry.insert(Controller {
                    seat: SeatId(seat),
                    ..Default::default()
                })
            }
        };
        controller.stick = stick_direction(sample.stick, controller.stick);
        let held = sample.buttons | controller.stick.map_or(0, direction_bit);
        let pressed = held & !controller.held;
        controller.held = held;
        if !focused || std::mem::take(&mut controller.rebaseline) {
            controller.rebaseline = !focused;
            return false;
        }
        if pressed == 0 {
            return false;
        }
        let seat = controller.seat;
        if !controller.glyphs_set {
            tree.set_controller_glyph_family_for_seat(seat, glyphs());
            controller.glyphs_set = true;
        }
        let mut consumed = false;
        for (index, command) in COMMANDS.into_iter().enumerate() {
            if pressed & (1 << index) != 0 {
                consumed |= dispatch_pad(tree, root, seat, command, ActiveInputDevice::Gamepad);
            }
        }
        consumed
    }

    pub fn disconnect(&mut self, tree: &mut UiTree, index: u32) {
        if let Some(controller) = self.controllers.remove(&index) {
            tree.disconnect_gamepad_seat(controller.seat);
        }
    }

    pub fn suspend(&mut self, tree: &mut UiTree) {
        for controller in self.controllers.values_mut() {
            controller.rebaseline = true;
            controller.haptics.clear();
            controller.rumbling_until_ms = 0.0;
            tree.set_gamepad_engaged_for_seat(controller.seat, false);
        }
    }

    pub fn queue_haptic(&mut self, cue: &UiCue) {
        if cue.haptic != HapticKind::None
            && let Some(controller) = self
                .controllers
                .values_mut()
                .find(|controller| controller.seat == cue.seat)
        {
            controller.haptics.push_back(cue.haptic);
        }
    }

    pub fn rumbles(&mut self, now_ms: f64) -> impl Iterator<Item = (u32, HapticKind)> + '_ {
        self.controllers
            .iter_mut()
            .filter_map(move |(&index, controller)| {
                if now_ms < controller.rumbling_until_ms {
                    return None;
                }
                let haptic = controller.haptics.pop_front()?;
                controller.rumbling_until_ms = now_ms + f64::from(RUMBLE_DURATION_MS);
                Some((index, haptic))
            })
    }
}

pub(super) fn rumble_strength(haptic: HapticKind) -> f64 {
    match haptic {
        HapticKind::None => 0.0,
        HapticKind::Selection => 0.2,
        HapticKind::Light => 0.3,
        HapticKind::Success => 0.45,
        HapticKind::Medium => 0.55,
        HapticKind::Warning => 0.65,
        HapticKind::Error => 0.85,
        HapticKind::Heavy => 0.9,
    }
}

fn direction_bit(direction: NavDirection) -> u8 {
    match direction {
        NavDirection::Up => 1 << 0,
        NavDirection::Down => 1 << 1,
        NavDirection::Left => 1 << 2,
        NavDirection::Right => 1 << 3,
        _ => 0,
    }
}

fn stick_direction(xy: [f32; 2], previous: Option<NavDirection>) -> Option<NavDirection> {
    const PRESS: f32 = 0.55;
    const RELEASE: f32 = 0.35;
    const SWITCH_MARGIN: f32 = 0.15;
    let [x, y] = xy.map(|axis| if axis.is_finite() { axis } else { 0.0 });
    let direction = if x.abs() >= y.abs() {
        if x >= 0.0 {
            NavDirection::Right
        } else {
            NavDirection::Left
        }
    } else if y >= 0.0 {
        NavDirection::Down
    } else {
        NavDirection::Up
    };
    let strength = |direction| match direction {
        NavDirection::Up => -y,
        NavDirection::Down => y,
        NavDirection::Left => -x,
        NavDirection::Right => x,
        _ => 0.0,
    };
    let previous = previous.filter(|&direction| strength(direction) >= RELEASE);
    if strength(direction) >= PRESS
        && previous.is_none_or(|previous| strength(direction) >= strength(previous) + SWITCH_MARGIN)
    {
        Some(direction)
    } else {
        previous
    }
}

pub(super) fn glyph_family(
    name: &str,
    vendor: Option<u16>,
    product: Option<u16>,
) -> ControllerGlyphFamily {
    use ControllerGlyphFamily::{Nintendo, PlayStation, SteamDeck, Xbox};

    let name = name.to_ascii_lowercase();
    // Chromium uses "Vendor: 054c Product: 0ce6", and Firefox uses a USB-ID prefix.
    let browser_ids = name
        .split_once('-')
        .and_then(|(vendor, tail)| Some((vendor, tail.split_once('-')?.0)));
    let hex = |value: &str| {
        (value.len() == 4)
            .then(|| u16::from_str_radix(value, 16).ok())
            .flatten()
    };
    let browser_id = |label: &str| {
        let tail = name.split_once(label)?.1.trim_start();
        hex(tail.get(..4)?)
    };
    let vendor = vendor
        .or_else(|| browser_id("vendor:"))
        .or_else(|| hex(browser_ids?.0));
    let product = product
        .or_else(|| browser_id("product:"))
        .or_else(|| hex(browser_ids?.1));
    if name.contains("steam deck") || (vendor, product) == (Some(0x28de), Some(0x1205)) {
        SteamDeck
    } else if vendor == Some(0x054c)
        || ["dualsense", "dualshock", "playstation"]
            .iter()
            .any(|model| name.contains(model))
    {
        PlayStation
    } else if vendor == Some(0x057e)
        || ["nintendo", "joy-con", "switch pro"]
            .iter()
            .any(|model| name.contains(model))
    {
        Nintendo
    } else {
        Xbox
    }
}

#[cfg(test)]
mod tests {
    use fret_core::behaviors::{NavNeighbors, NavTarget};
    use fret_core::{
        ActionId, ChangeSource, CueId, CueTrigger, EventKind, NodeKind, NodeStyle, UiAction,
        input::CueSpec,
    };
    use fret_render::Rect;

    use super::*;

    const XBOX: u32 = 4;
    const PLAYSTATION: u32 = 19;
    const FIRST: SeatId = SeatId(1);
    const SECOND: SeatId = SeatId(2);
    const RIGHT: u8 = 1 << 3;
    const CONFIRM: u8 = 1 << 4;
    const CANCEL: u8 = 1 << 5;

    fn node(tree: &mut UiTree, root: NodeId, x: f32) -> NodeId {
        let id = tree
            .spawn_child(
                root,
                NodeKind::Box,
                NodeStyle::default().with(|style| {
                    style.focus_mode = fret_core::FocusMode::All;
                }),
            )
            .unwrap();
        tree.node_mut(id)
            .unwrap()
            .set_bounds(Rect::new(x, 0.0, 10.0, 10.0))
            .unwrap();
        id
    }

    fn sample(
        gamepads: &mut Gamepads,
        tree: &mut UiTree,
        root: NodeId,
        index: u32,
        buttons: u8,
    ) -> bool {
        let name = if index == XBOX {
            "Xbox"
        } else {
            "Wireless Controller (Vendor: 054c Product: 0ce6)"
        };
        gamepads.sample(
            tree,
            root,
            Sample {
                index,
                buttons,
                stick: [0.0; 2],
            },
            true,
            || glyph_family(name, None, None),
        )
    }

    fn cue(tree: &mut UiTree, node: NodeId, trigger: CueTrigger, haptic: HapticKind) {
        tree.set_cue(
            node,
            trigger,
            Some(CueSpec {
                cue: CueId(format!("sandbox/{trigger:?}").into()),
                haptic,
                param: Some(0.75),
            }),
        );
    }

    #[test]
    fn two_devices_keep_spatial_links_actions_and_all_cues_on_their_seats() {
        use HapticKind::{Heavy, Light, Medium};

        let mut tree = UiTree::new();
        tree.set_cue_capacity(32);
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let a = node(&mut tree, root, 0.0);
        let _nearer = node(&mut tree, root, 20.0);
        let b = node(&mut tree, root, 40.0);
        let c = node(&mut tree, root, 60.0);
        let _beyond_block = node(&mut tree, root, 80.0);
        tree.set_click_action(b, Some(ActionId(7)));
        tree.set_event_actions(
            c,
            &[
                (EventKind::Click, ActionId(8)),
                (EventKind::Cancel, ActionId(9)),
            ],
        );
        tree.set_nav_neighbors(
            a,
            Some(NavNeighbors {
                right: NavTarget::Action(ActionId(7)),
                ..Default::default()
            }),
        );
        tree.set_nav_neighbors(
            c,
            Some(NavNeighbors {
                right: NavTarget::Block,
                ..Default::default()
            }),
        );
        let mut pads = Gamepads::default();
        assert!(!sample(&mut pads, &mut tree, root, XBOX, 0));
        assert!(!sample(&mut pads, &mut tree, root, PLAYSTATION, 0));
        cue(&mut tree, c, CueTrigger::Focus, Heavy);
        assert!(tree.set_focus_for_seat(root, FIRST, a));
        assert!(tree.set_focus_for_seat(root, SECOND, c));
        cue(&mut tree, b, CueTrigger::Focus, Light);
        cue(&mut tree, b, CueTrigger::Click, Heavy);
        cue(&mut tree, c, CueTrigger::Boundary, Medium);
        cue(&mut tree, c, CueTrigger::Click, Light);
        for (target, trigger) in [
            (b, CueTrigger::Navigate),
            (b, CueTrigger::Confirm),
            (c, CueTrigger::Confirm),
            (c, CueTrigger::Cancel),
        ] {
            cue(&mut tree, target, trigger, HapticKind::None);
        }

        assert!(sample(&mut pads, &mut tree, root, XBOX, RIGHT));
        assert!(sample(&mut pads, &mut tree, root, PLAYSTATION, RIGHT));
        assert!(!sample(&mut pads, &mut tree, root, PLAYSTATION, RIGHT));
        assert_eq!(
            tree.focused_seats().collect::<Vec<_>>(),
            [(FIRST, b), (SECOND, c)]
        );
        assert!(tree.pending_actions().is_empty());
        assert!(sample(&mut pads, &mut tree, root, XBOX, CONFIRM));
        assert!(sample(&mut pads, &mut tree, root, PLAYSTATION, CONFIRM));
        assert!(!sample(&mut pads, &mut tree, root, XBOX, CONFIRM));
        assert!(tree.gamepad_engaged_for_seat(FIRST));
        assert!(tree.gamepad_engaged_for_seat(SECOND));
        assert!(sample(&mut pads, &mut tree, root, PLAYSTATION, CANCEL));
        assert!(tree.gamepad_engaged_for_seat(FIRST));
        assert!(!tree.gamepad_engaged_for_seat(SECOND));
        let actions = tree.drain_actions().collect::<Vec<_>>();
        assert!(matches!(actions.as_slice(), [
            UiAction::Trigger { seat: FIRST, action: ActionId(7), surface: first, .. },
            UiAction::Trigger { seat: SECOND, action: ActionId(8), surface: second, .. },
            UiAction::Trigger { seat: SECOND, action: ActionId(9), surface: cancel, .. },
        ] if *first == tree.surface_origin(root) && first == second && first == cancel));

        let cues = tree
            .drain_cues()
            .inspect(|cue| pads.queue_haptic(cue))
            .collect::<Vec<_>>();
        assert_eq!(
            cues.iter()
                .map(|cue| (cue.seat, cue.source, cue.trigger, cue.haptic))
                .collect::<Vec<_>>(),
            [
                (SECOND, c, CueTrigger::Focus, Heavy),
                (FIRST, b, CueTrigger::Focus, Light),
                (FIRST, b, CueTrigger::Navigate, HapticKind::None),
                (SECOND, c, CueTrigger::Boundary, Medium),
                (FIRST, b, CueTrigger::Click, Heavy),
                (FIRST, b, CueTrigger::Confirm, HapticKind::None),
                (SECOND, c, CueTrigger::Click, Light),
                (SECOND, c, CueTrigger::Confirm, HapticKind::None),
                (SECOND, c, CueTrigger::Cancel, HapticKind::None),
            ]
        );
        assert_eq!(cues[0].source_kind, ChangeSource::Programmatic);
        assert!(
            cues[1..]
                .iter()
                .all(|cue| cue.source_kind == ChangeSource::Gamepad)
        );
        assert!(cues.iter().all(|cue| cue.param == Some(0.75)));
        assert_eq!(
            pads.rumbles(0.0).collect::<Vec<_>>(),
            [(XBOX, Light), (PLAYSTATION, Heavy)]
        );
        assert!(pads.rumbles(79.0).next().is_none());
        assert_eq!(
            pads.rumbles(80.0).collect::<Vec<_>>(),
            [(XBOX, Heavy), (PLAYSTATION, Medium)]
        );
        assert_eq!(
            pads.rumbles(160.0).collect::<Vec<_>>(),
            [(PLAYSTATION, Light)]
        );
        assert!(pads.rumbles(240.0).next().is_none());
        assert!(rumble_strength(Heavy) > rumble_strength(Medium));
        assert_eq!(
            tree.controller_glyph_family_for_seat(FIRST),
            ControllerGlyphFamily::Xbox
        );
        assert_eq!(
            tree.controller_glyph_family_for_seat(SECOND),
            ControllerGlyphFamily::PlayStation
        );
    }

    #[test]
    fn release_blur_and_reconnect_rearm_only_the_affected_device() {
        let mut tree = UiTree::new();
        tree.set_cue_capacity(8);
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let button = node(&mut tree, root, 0.0);
        tree.set_click_action(button, Some(ActionId(1)));
        cue(&mut tree, button, CueTrigger::Click, HapticKind::Light);
        let mut pads = Gamepads::default();
        assert!(!sample(&mut pads, &mut tree, root, XBOX, 0));
        assert!(!sample(&mut pads, &mut tree, root, PLAYSTATION, 0));
        for seat in [FIRST, SECOND] {
            assert!(tree.set_focus_for_seat(root, seat, button));
        }
        assert!(sample(&mut pads, &mut tree, root, XBOX, CONFIRM));
        assert!(sample(&mut pads, &mut tree, root, PLAYSTATION, CONFIRM));
        assert!(!sample(&mut pads, &mut tree, root, XBOX, 0));
        assert!(sample(&mut pads, &mut tree, root, XBOX, CONFIRM));
        assert!(!sample(&mut pads, &mut tree, root, PLAYSTATION, CONFIRM));
        assert_eq!(tree.drain_actions().count(), 3);

        for cue in tree.drain_cues() {
            pads.queue_haptic(&cue);
        }
        pads.suspend(&mut tree);
        assert!(pads.rumbles(0.0).next().is_none());
        assert!(!sample(&mut pads, &mut tree, root, XBOX, CONFIRM));
        assert!(!sample(&mut pads, &mut tree, root, XBOX, 0));
        assert!(sample(&mut pads, &mut tree, root, XBOX, CONFIRM));
        assert!(!sample(&mut pads, &mut tree, root, PLAYSTATION, CONFIRM));
        assert!(!sample(&mut pads, &mut tree, root, PLAYSTATION, 0));
        assert!(sample(&mut pads, &mut tree, root, PLAYSTATION, CONFIRM));
        for cue in tree.drain_cues() {
            pads.queue_haptic(&cue);
        }
        pads.disconnect(&mut tree, XBOX);
        assert_eq!(tree.focused_for_seat(FIRST), None);
        assert_eq!(tree.focused_for_seat(SECOND), Some(button));
        assert_eq!(tree.drain_actions().count(), 2);
        assert!(!sample(&mut pads, &mut tree, root, XBOX, 0));
        assert!(sample(&mut pads, &mut tree, root, XBOX, RIGHT));
        assert_eq!(tree.focused_for_seat(SeatId(3)), Some(button));
        assert_eq!(
            pads.rumbles(0.0).collect::<Vec<_>>(),
            [(PLAYSTATION, HapticKind::Light)]
        );
    }

    #[test]
    fn stick_uses_dominant_axis_with_press_release_and_diagonal_hysteresis() {
        use NavDirection::{Down, Left, Right, Up};

        let direction = stick_direction([0.65, 0.60], None);
        assert_eq!(direction, Some(Right));
        assert_eq!(stick_direction([0.60, 0.65], direction), Some(Right));
        assert_eq!(stick_direction([0.60, 0.80], direction), Some(Down));
        assert_eq!(stick_direction([0.34, 0.0], direction), None);
        assert_eq!(stick_direction([0.50, 0.0], None), None);
        assert_eq!(stick_direction([-0.60, 0.0], direction), Some(Left));
        assert_eq!(stick_direction([f32::NAN, -0.60], None), Some(Up));
        assert_eq!(
            glyph_family("28de-1205-Controller", None, None),
            ControllerGlyphFamily::SteamDeck
        );
        assert_eq!(
            glyph_family("057e-2009-Pro Controller", None, None),
            ControllerGlyphFamily::Nintendo
        );
    }
}
