use fret_core::{LockOwner, input::InputDeviceId};

use crate::HostWindowId;

#[derive(Debug)]
pub(crate) struct MouseMotion {
    pub(crate) window: HostWindowId,
    pub(crate) device: InputDeviceId,
    pub(crate) owner: LockOwner,
    pub(crate) delta: [f64; 2],
    pub(crate) samples: u32,
}

#[derive(Debug, Default)]
pub(crate) struct MouseMotionBatch(Option<MouseMotion>);

impl MouseMotionBatch {
    pub(crate) fn precedes_window_event(
        &self,
        window: HostWindowId,
        device: Option<InputDeviceId>,
    ) -> bool {
        self.0
            .as_ref()
            .is_some_and(|motion| motion.window != window || Some(motion.device) != device)
    }

    pub(crate) fn cursor_retracts<P: Copy + Into<[f64; 2]>>(
        &self,
        press: Option<P>,
        cursor: Option<P>,
        next: P,
    ) -> bool {
        self.0
            .as_ref()
            .is_some_and(|motion| motion.owner == LockOwner::None)
            && press.zip(cursor).is_some_and(|(press, cursor)| {
                let [x, y] = press.into();
                let distance = |point: P| {
                    let [px, py] = point.into();
                    (px - x).powi(2) + (py - y).powi(2)
                };
                distance(next) < distance(cursor)
            })
    }

    pub(crate) fn cursor_moved<P: Copy + Into<[f64; 2]>>(
        &mut self,
        window: HostWindowId,
        device: InputDeviceId,
        owner: LockOwner,
        cursor: &mut Option<P>,
        position: P,
    ) {
        let prior = cursor.replace(position).unwrap_or(position);
        if owner == LockOwner::None {
            let [x, y] = position.into();
            let [prior_x, prior_y] = prior.into();
            self.push(window, device, owner, [x - prior_x, y - prior_y]);
        }
    }

    pub(crate) fn push(
        &mut self,
        window: HostWindowId,
        device: InputDeviceId,
        owner: LockOwner,
        delta: [f64; 2],
    ) {
        let motion = self.0.get_or_insert(MouseMotion {
            window,
            device,
            owner,
            delta: [0.0; 2],
            samples: 0,
        });
        debug_assert_eq!(
            (motion.window, motion.device, motion.owner),
            (window, device, owner)
        );
        motion.samples = motion.samples.saturating_add(1);
        for (total, step) in motion.delta.iter_mut().zip(delta) {
            *total += step;
        }
    }

    pub(crate) fn take(&mut self) -> Option<MouseMotion> {
        self.0.take()
    }
}
