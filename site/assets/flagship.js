import {hasWasm} from './site-build.js';

export {hasWasm};
export const reducedMotion = matchMedia('(prefers-reduced-motion: reduce)').matches;

export async function asset(url, kind = 'text') {
  const response = await fetch(url);
  if (!response.ok) throw new Error(`Could not load ${url.pathname.split('/').at(-1)} (${response.status})`);
  return response[kind]();
}

export async function wasmModule(url) {
  const wasm = await import(url);
  await wasm.default();
  return wasm;
}

export function canvas() {
  const element = document.createElement('canvas');
  element.setAttribute('aria-hidden', 'true');
  return element;
}

export function capability(label, description, active = false) {
  const badge = document.querySelector('#capability');
  badge.className = `badge badge-${active ? 'green' : 'amber'}`;
  badge.textContent = label;
  document.querySelector('#status').textContent = description;
}

export function message(error) {
  return error?.message || String(error);
}

function modifiers(event) {
  return Number(event.shiftKey) | Number(event.ctrlKey) << 1 | Number(event.altKey) << 2 |
    Number(event.metaKey) << 3 | Number(event.getModifierState('CapsLock')) << 4 |
    Number(event.getModifierState('NumLock')) << 5;
}

export function gameKey(app, key) {
  const code = key === ' ' ? 'Space' : key;
  app.keyboard(key, code, 0, true, false);
  app.keyboard(key, code, 0, false, false);
}

// Coordinates stay in the native design space as CSS fits the canvas to the page.
export function bindGameInput(surface, app, [width, height], onError) {
  const abort = new AbortController();
  const signal = abort.signal;
  const pointers = new Map();
  const listen = (target, type, listener) => target.addEventListener(type, (event) => {
    try { listener(event); } catch (error) { onError(error); }
  }, {signal});

  const release = (id, kind, phase) => {
    pointers.delete(id);
    app.pointer(phase, kind, id, 0, [], []);
    if (surface.hasPointerCapture(id)) surface.releasePointerCapture(id);
  };

  for (const phase of ['pointerdown', 'pointermove', 'pointerup']) {
    listen(surface, phase, (event) => {
      const {pointerId: id, pointerType: kind} = event;
      const bounds = surface.getBoundingClientRect();
      if (!bounds.width || !bounds.height) return;
      const xy = [(event.clientX - bounds.left) * width / bounds.width, (event.clientY - bounds.top) * height / bounds.height];
      const prior = pointers.get(id)?.xy || xy;
      if (phase === 'pointerdown') {
        surface.focus({preventScroll: true});
        surface.setPointerCapture(id);
      }
      if (phase === 'pointerup') pointers.delete(id);
      else pointers.set(id, {xy, kind});
      if (app.pointer(phase, kind, id, event.button, xy, [xy[0] - prior[0], xy[1] - prior[1]])) event.preventDefault();
    });
  }
  for (const phase of ['pointercancel', 'lostpointercapture', 'pointerleave']) {
    listen(surface, phase, (event) => {
      const {pointerId: id, pointerType: kind} = event;
      if (phase === 'pointerleave' && surface.hasPointerCapture(id)) return;
      if (pointers.has(id) || phase === 'pointerleave') release(id, kind, phase === 'pointerleave' ? phase : 'pointercancel');
    });
  }
  for (const type of ['keydown', 'keyup']) {
    listen(surface, type, (event) => {
      if (event.isComposing || event.keyCode === 229) return;
      if (app.keyboard(event.key, event.code, modifiers(event), type === 'keydown', event.repeat) ||
          [' ', 'Backspace', 'ArrowUp', 'ArrowDown', 'ArrowLeft', 'ArrowRight'].includes(event.key)) event.preventDefault();
    });
  }
  listen(surface, 'contextmenu', (event) => event.preventDefault());
  const blur = () => {
    for (const [id, pointer] of pointers) release(id, pointer.kind, 'pointercancel');
    app.focus(false);
  };
  listen(window, 'blur', blur);
  listen(window, 'focus', () => app.focus(document.hasFocus()));
  listen(window, 'pagehide', blur);
  listen(window, 'pageshow', () => app.focus(document.hasFocus()));
  listen(document, 'visibilitychange', () => document.hidden ? blur() : app.focus(document.hasFocus()));
  app.focus(document.hasFocus());
  return () => abort.abort();
}
