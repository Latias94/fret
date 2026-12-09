import {asset, bindGameInput, canvas, capability, hasWasm, message, reducedMotion, wasmModule} from '../../assets/flagship.js';

const surface = document.querySelector('#surface');
const fallback = document.querySelector('#fallback');
const controls = document.querySelector('#controls');
const keys = document.querySelector('#keys');
const state = document.querySelector('#battle-state');

let unbind;
let app;

function recording(label, description) {
  fallback.hidden = false;
  capability(label, description);
}

function stop(error) {
  unbind?.();
  const failed = app;
  app = null;
  surface.hidden = controls.hidden = keys.hidden = true;
  surface.replaceChildren();
  recording('Recorded fallback', `${message(error)}. Showing the native GPU capture.`);
  try { failed?.free(); } catch { /* A trapped instance can also fail during release. */ }
}

function bindControls() {
  const pointerId = 1_000_000;
  const send = (phase, key) => {
    if (!app) return;
    const point = app.control_point(key);
    if (point) app.pointer(phase, 'touch', pointerId, 0, point, []);
  };
  const act = (handler) => (event) => {
    try { handler(event); } catch (error) { stop(error); }
  };
  for (const control of controls.querySelectorAll('[data-control]')) {
    control.addEventListener('click', act(() => {
      send('pointerdown', control.dataset.control);
      send('pointerup', control.dataset.control);
      surface.focus({preventScroll: true});
    }));
  }
  const ultimate = document.querySelector('#ultimate');
  ultimate.addEventListener('pointerdown', act((event) => {
    if (event.button !== 0) return;
    ultimate.setPointerCapture(event.pointerId);
    send('pointerdown', 'ult-trigger');
  }));
  ultimate.addEventListener('pointerup', act(() => send('pointerup', 'ult-trigger')));
  for (const name of ['pointercancel', 'lostpointercapture', 'blur']) {
    ultimate.addEventListener(name, act(() => app?.pointer('pointercancel', 'touch', pointerId, 0, [], [])));
  }
  for (const name of ['keydown', 'keyup']) {
    ultimate.addEventListener(name, act((event) => {
      if (![' ', 'Enter'].includes(event.key)) return;
      event.preventDefault();
      if (!event.repeat) send(name === 'keydown' ? 'pointerdown' : 'pointerup', 'ult-trigger');
    }));
  }
}

async function start() {
  if (!hasWasm) return recording('Recorded fallback', 'The live HUD is available in the WASM build.');
  if (!navigator.gpu) return recording('WebGPU unavailable', 'Showing the native GPU capture.');
  capability('Starting WebGPU', 'Loading the Cinder Vault and its retained HUD.');
  const [wasm, source, font] = await Promise.all([
    wasmModule(new URL('./pkg/phantom_hud_web.js', import.meta.url)),
    asset(new URL('./phantom_hud.fret', import.meta.url)),
    asset(new URL('../../assets/fonts/InterVariable.ttf', import.meta.url), 'arrayBuffer'),
  ]);
  const output = canvas();
  app = await wasm.BrowserPhantom.create(output, source, new Uint8Array(font), reducedMotion);
  unbind = bindGameInput(surface, app, [1152, 704], stop);
  bindControls();
  let previous = null;
  let firstFrame = 0;
  let summary = '';
  const frame = (now) => {
    if (!app) return;
    try {
      if (document.hidden) previous = null;
      else {
        const dt = Math.min(.05, (now - (previous ?? now)) / 1000);
        previous = now;
        if (app.frame(dt)) {
          if (surface.hidden) {
            surface.append(output);
            surface.dataset.backend = 'wgpu';
            surface.hidden = controls.hidden = keys.hidden = false;
            fallback.hidden = true;
            capability('WebGPU live', 'Reverse-Z arena and retained HUD.', true);
          }
          const next = `Rift / ${app.skill()} · Ultimates ${app.ultimates()} · Arena drags ${app.arena_presses()}`;
          if (next !== summary) state.textContent = summary = next;
        } else if (surface.hidden && (firstFrame += dt) > 3) {
          throw new Error('The canvas did not return a frame');
        }
      }
      requestAnimationFrame(frame);
    } catch (error) { stop(error); }
  };
  requestAnimationFrame(frame);
}

start().catch(stop);
