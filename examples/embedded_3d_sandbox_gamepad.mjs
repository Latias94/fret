// Up, down, left, right, confirm, cancel in the Rust adapter's bit order.
const buttons = [12, 13, 14, 15, 0, 1];

export function routeKeyboardEvent(demo, event) {
  const modifiers = (event.shiftKey ? 1 : 0) | (event.ctrlKey ? 2 : 0)
    | (event.altKey ? 4 : 0) | (event.metaKey ? 8 : 0);
  if (demo.keyboard(event.key, event.code, modifiers, event.type === 'keydown', event.repeat)) {
    event.preventDefault();
  }
}

export class GamepadAdapter {
  constructor(demo, onCue) {
    this.demo = demo;
    this.onCue = onCue;
    this.pads = new Map();
  }

  poll(pads, focused) {
    const absent = new Set(this.pads.keys());
    for (const pad of pads) {
      if (pad?.mapping !== 'standard' || pad.connected === false) continue;
      const previous = this.pads.get(pad.index);
      if (previous && previous.id !== pad.id) this.disconnect(pad.index);
      absent.delete(pad.index);
      this.pads.set(pad.index, pad);
      const mask = buttons.reduce((mask, index, bit) => (
        pad.buttons[index]?.pressed ? mask | (1 << bit) : mask
      ), 0);
      this.demo.gamepad_sample(pad.index, pad.id, mask, pad.axes[0] ?? 0, pad.axes[1] ?? 0, focused);
    }
    for (const index of absent) this.disconnect(index);
  }

  disconnect(index) {
    const pad = this.pads.get(index);
    if (!pad) return;
    this.pads.delete(index);
    this.demo.gamepad_disconnect(index);
    pad.vibrationActuator?.reset?.()?.catch(() => {});
  }

  stopRumble() {
    for (const pad of this.pads.values()) {
      pad.vibrationActuator?.reset?.()?.catch(() => {});
    }
  }

  deliverCues(now) {
    for (const cue of this.demo.drain_cues()) {
      const {source, seat, id, trigger, source_kind, haptic, param, screen_x, screen_y} = cue;
      cue.free();
      this.onCue({source, seat, id, trigger, source_kind, haptic, param, screen_pos: [screen_x, screen_y]});
    }
    for (const rumble of this.demo.next_rumbles(now)) {
      const {index, duration, magnitude} = rumble;
      rumble.free();
      this.pads.get(index)?.vibrationActuator?.playEffect?.('dual-rumble', {
        duration, strongMagnitude: magnitude, weakMagnitude: magnitude * .35,
      })?.catch(() => {});
    }
  }
}
