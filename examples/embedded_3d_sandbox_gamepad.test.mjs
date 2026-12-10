import assert from 'node:assert/strict';
import {readFile} from 'node:fs/promises';
import {resolve} from 'node:path';
import test from 'node:test';
import {pathToFileURL} from 'node:url';
import {GamepadAdapter, routeKeyboardEvent} from './embedded_3d_sandbox_gamepad.mjs';

// Generate the example's web bindings with the wasm-bindgen version from Cargo.lock.
// FRET_SANDBOX_WASM_DIR can point to an alternate wasm-bindgen --target web --out-dir.
let bindings;
async function loadBindings() {
  const dir = process.env.FRET_SANDBOX_WASM_DIR;
  const glue = dir ? pathToFileURL(resolve(dir, 'embedded_3d_sandbox.js'))
    : new URL('../target/fret-webgpu/embedded_3d_sandbox.js', import.meta.url);
  const bytes = await readFile(new URL('embedded_3d_sandbox_bg.wasm', glue));
  const {initSync, BrowserInputProbe} = await import(glue);
  initSync({module: bytes});
  assert.equal(typeof BrowserInputProbe, 'function', 'Rebuild the example WASM bindings');
  return BrowserInputProbe;
}

async function probe(t, source) {
  const BrowserInputProbe = await (bindings ??= loadBindings());
  const demo = new BrowserInputProbe(source);
  t.after(() => demo.free());
  return demo;
}

function pad(index, id, pressed = [], axes = [0, 0], vibrationActuator) {
  return {
    index, id, axes, vibrationActuator, mapping: 'standard', connected: true,
    buttons: Array.from({length: 16}, (_, index) => ({pressed: pressed.includes(index)})),
  };
}

test('each standard device forwards its own presses, releases, stick and disconnect', () => {
  const events = [];
  const demo = {
    gamepad_sample: (...sample) => events.push(sample),
    gamepad_disconnect: (index) => events.push(['disconnect', index]),
  };
  const gamepads = new GamepadAdapter(demo, () => {});
  gamepads.poll([pad(0, 'Xbox', [15]), null, pad(2, 'DualSense', [1, 12], [.2, -.8]),
    {...pad(3, 'Unmapped', [0]), mapping: ''}], true);
  gamepads.poll([pad(2, 'DualSense', [1]), pad(0, 'Xbox')], false);
  gamepads.poll([pad(2, 'DualSense', [0])], true);
  gamepads.disconnect(2);
  gamepads.poll([pad(2, 'Nintendo', [0])], true);
  gamepads.poll([pad(2, 'Steam Deck', [0])], true);
  assert.deepEqual(events, [
    [0, 'Xbox', 8, 0, 0, true],
    [2, 'DualSense', 33, .2, -.8, true],
    [2, 'DualSense', 32, 0, 0, false],
    [0, 'Xbox', 0, 0, 0, false],
    [2, 'DualSense', 16, 0, 0, true],
    ['disconnect', 0],
    ['disconnect', 2],
    [2, 'Nintendo', 16, 0, 0, true],
    ['disconnect', 2],
    [2, 'Steam Deck', 16, 0, 0, true],
  ]);
});

test('WASM delivers all HUD cues in order and rumbles on each originating controller', async (t) => {
  const hud = await readFile(new URL('./sandbox_hud.fret', import.meta.url), 'utf8');
  const demo = await probe(t, hud);
  const delivered = [];
  const effects = [];
  const resets = [];
  const actuator = (index) => ({
    async playEffect(type, options) { effects.push([index, type, options]); },
    async reset() { resets.push(index); },
  });
  const xbox = actuator(0);
  const playstation = actuator(2);
  const gamepads = new GamepadAdapter(demo, (cue) => delivered.push(cue));
  for (const [first, second] of [[[15], [15]], [[0], [13]], [[], [0]], [[0], []], [[], [0]], [[0], []]]) {
    gamepads.poll([pad(0, 'Xbox', first, undefined, xbox), pad(2, 'DualSense', second, undefined, playstation)], true);
  }
  gamepads.deliverCues(20);
  gamepads.deliverCues(99);
  assert.equal(effects.length, 2);
  gamepads.deliverCues(100);
  gamepads.disconnect(0);
  gamepads.deliverCues(180);
  gamepads.stopRumble();
  const focus = (seat) => [seat, 'sandbox/focus', 'Focus', 'None', 'Gamepad'];
  const click = (seat) => [seat, 'sandbox/activate', 'Click', 'Light', 'Gamepad'];
  assert.deepEqual(delivered.map(({seat, id, trigger, haptic, source_kind}) => [seat, id, trigger, haptic, source_kind]), [
    focus(1), focus(2), click(1), focus(2), click(2), click(1), click(2), click(1),
  ]);
  assert.equal(typeof delivered[0].source, 'bigint');
  assert.equal(delivered[0].source, delivered[2].source);
  assert.equal(delivered[3].source, delivered[4].source);
  assert.notEqual(delivered[2].source, delivered[4].source);
  assert.ok(delivered[3].screen_pos.every((position) => position > 0));
  assert.deepEqual(effects.map(([index, type, options]) => [index, type, options.duration, options.strongMagnitude]), [
    [0, 'dual-rumble', 80, .3], [2, 'dual-rumble', 80, .3],
    [0, 'dual-rumble', 80, .3], [2, 'dual-rumble', 80, .3],
  ]);
  assert.deepEqual(resets, [0, 2]);
});

function key(demo, key, code, extra = {}) {
  let prevented = false;
  routeKeyboardEvent(demo, {
    type: 'keydown', key, code, repeat: false, ...extra,
    preventDefault() { prevented = true; },
  });
  return prevented;
}

test('DOM key events select text with the runtime shortcut platform and physical fallback', async (t) => {
  const source = `@fret(1)

export component SandboxHud() {
    state draft: String = "abc"

    frame {
        text_input(w: 200px, h: 35px, value <=> draft)
    }
}
`;
  for (const [platform, primary, other] of [
    ['MacIntel', {metaKey: true}, {ctrlKey: true}],
    ['Win32', {ctrlKey: true}, {metaKey: true}],
  ]) {
    const demo = await probe(t, source);
    demo.set_shortcut_platform(platform);
    assert.ok(key(demo, 'Tab', 'Tab'));
    assert.deepEqual(Array.from(demo.selection()), [3, 3]);
    key(demo, 'a', 'KeyA', other);
    assert.equal(demo.selection()[0], demo.selection()[1]);
    assert.ok(key(demo, 'a', 'KeyQ', primary));
    assert.deepEqual(Array.from(demo.selection()), [0, 3]);
    assert.ok(key(demo, 'End', 'End'));
    assert.equal(demo.selection()[0], demo.selection()[1]);
    assert.ok(key(demo, 'ש', 'KeyA', primary));
    assert.deepEqual(Array.from(demo.selection()), [0, 3]);
  }
});

test('sandbox frame steps deliver a declarative timeline cue at its marker', async (t) => {
  // Resolving the marker requires a package containing the cue asset.
  const demo = await probe(t, `@fret(1)

export component SandboxHud() {
    state playing: Bool = false

    choreography pulse(playing) {
        from false -> true {
            cue(asset("sandbox/marker"), param: 0.75) at 350ms
        }
    }

    button(label: "Play pulse", w: 120px, h: 40px) {
        on click => set playing = true
    }
}
`);
  const delivered = [];
  const gamepads = new GamepadAdapter(demo, (cue) => delivered.push(cue));
  assert.ok(key(demo, 'Tab', 'Tab'));
  assert.ok(key(demo, 'Enter', 'Enter'));
  routeKeyboardEvent(demo, {
    type: 'keyup', key: 'Enter', code: 'Enter', repeat: false, preventDefault() {},
  });
  demo.frame(0);
  for (let frame = 1; frame <= 3; frame++) {
    demo.frame(.1);
    gamepads.deliverCues(frame * 100);
  }
  assert.deepEqual(delivered, []);
  for (let frame = 4; frame <= 11; frame++) {
    demo.frame(.1);
    gamepads.deliverCues(frame * 100);
    assert.deepEqual(delivered.map(({seat, id, trigger, param}) => [seat, id, trigger, param]), [
      [0, 'sandbox/marker', 'AnimationMarker', .75],
    ]);
  }
});
