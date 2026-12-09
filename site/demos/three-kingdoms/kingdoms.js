import {asset, bindGameInput, canvas, capability, gameKey, hasWasm, message, reducedMotion, wasmModule} from '../../assets/flagship.js';

const surface = document.querySelector('#surface');
const fallback = document.querySelector('#fallback');
const controls = document.querySelector('#controls');
const keys = document.querySelector('#keys');
const hero = document.querySelector('#hero');
const menu = [...controls.querySelectorAll('[data-menu]')];
const toggle = document.querySelector('#backend-toggle');

async function decodeSprite(blob) {
  const url = URL.createObjectURL(blob);
  try {
    const image = new Image();
    image.src = url;
    await image.decode();
    return image;
  } finally { URL.revokeObjectURL(url); }
}

function sprites(manifest) {
  const cache = new Map();
  const scratch = canvas();
  const context = scratch.getContext('2d', {willReadFrequently: true});
  if (!context) throw new Error('Sprite decoding requires Canvas2D');
  const request = (id) => {
    if (!cache.has(id)) cache.set(id, asset(new URL(`./sprites/${manifest[id]}`, import.meta.url), 'blob'));
    return cache.get(id);
  };
  return async (backend, textures) => {
    const missing = [...textures].filter((id) => Object.hasOwn(manifest, id) && !backend.loaded.has(id));
    const blobs = await Promise.all(missing.map(request));
    for (const [index, id] of missing.entries()) {
      const image = await decodeSprite(blobs[index]);
      const {naturalWidth: width, naturalHeight: height} = image;
      scratch.width = width;
      scratch.height = height;
      context.drawImage(image, 0, 0);
      const {data} = context.getImageData(0, 0, width, height);
      await backend.renderer.upload(id, width, height, new Uint8Array(data.buffer));
      backend.loaded.add(id);
    }
    if (missing.length) scratch.width = scratch.height = 1;
  };
}

function showFallback(error) {
  surface.hidden = controls.hidden = keys.hidden = true;
  surface.replaceChildren();
  fallback.hidden = false;
  capability('Recorded fallback', `${message(error)}. Showing the native GPU capture.`);
}

async function start() {
  if (!hasWasm) {
    fallback.hidden = false;
    capability('Recorded fallback', 'The live party menu is available in the WASM build.');
    return;
  }
  capability('Starting game', 'Loading the retained menu and its CJK font.');
  const [wasm, source, font, manifest] = await Promise.all([
    wasmModule(new URL('./pkg/three_kingdoms_web.js', import.meta.url)),
    asset(new URL('./three_kingdoms_menu.fret', import.meta.url)),
    asset(new URL('./fonts/NotoSansSC-Menu.ttf', import.meta.url), 'arrayBuffer'),
    asset(new URL('./sprites/index.json', import.meta.url), 'json'),
  ]);
  const app = new wasm.BrowserKingdoms(source, new Uint8Array(font), reducedMotion);
  const loadSprites = sprites(manifest);
  const forceCpu = new URLSearchParams(location.search).get('backend') === 'cpu';
  let request = {kind: forceCpu ? 'cpu' : 'wgpu'};
  let current;
  let active;
  let previous = null;
  let failed = false;
  let unbind;

  const stop = (error) => {
    if (failed) return;
    failed = true;
    unbind?.();
    showFallback(error);
  };
  const safe = (action) => () => {
    try { action(); } catch (error) { stop(error); }
  };
  unbind = bindGameInput(surface, app, [1200, 675], stop);

  // Commands share native state with the canvas and preserve it across renderer switches.
  hero.addEventListener('change', safe(() => app.select_hero(Number(hero.value))));
  for (const button of menu) button.addEventListener('click', safe(() => app.open_menu(Number(button.dataset.menu))));
  for (const button of controls.querySelectorAll('[data-key]')) {
    button.addEventListener('click', safe(() => gameKey(app, button.dataset.key)));
  }
  toggle.addEventListener('click', () => {
    if (!active) return;
    request = {kind: active.kind === 'wgpu' ? 'cpu' : 'wgpu'};
    toggle.disabled = true;
  });

  async function backend({kind, note}) {
    const element = canvas();
    let renderer;
    if (kind === 'wgpu') {
      try {
        if (!navigator.gpu) throw new Error('WebGPU unavailable');
        renderer = await wasm.KingdomsGpu.create(element);
      } catch (error) {
        note = message(error);
        if (active?.kind === 'cpu') {
          active.note = note;
          announce(active);
          return active;
        }
        return backend({kind: 'cpu', note});
      }
    } else {
      renderer = new wasm.KingdomsCpu(element, app);
    }
    return {kind, note, element, renderer, loaded: new Set(), waited: 0};
  }

  function announce(painter) {
    const gpu = painter.kind === 'wgpu';
    const details = gpu ? 'Live stage shader and sprite animation.' : 'Retained menu and sprites with a simpler stage background.';
    capability(gpu ? 'WebGPU live' : 'Canvas2D live', painter.note ? `${painter.note}. ${details}` : details, true);
    toggle.textContent = gpu ? 'Use Canvas2D' : 'Try WebGPU';
    toggle.disabled = !gpu && !navigator.gpu;
  }

  async function frame(now) {
    if (failed) {
      if (current && current !== active) current.renderer.free();
      active?.renderer.free();
      app.free();
      return;
    }
    try {
      if (document.hidden) previous = null;
      else {
        if (request) {
          const wanted = request;
          request = null;
          capability(wanted.kind === 'wgpu' ? 'Starting WebGPU' : 'Starting Canvas2D', 'Preparing the party menu renderer.');
          current = await backend(wanted);
          previous = null;
        }
        const dt = Math.min(.05, (now - (previous ?? now)) / 1000);
        previous = now;
        app.tick(dt, current.kind === 'wgpu');
        await loadSprites(current, app.textures());
        if (failed) { requestAnimationFrame(frame); return; }
        if (current.renderer.present(app)) {
          current.waited = 0;
          if (current !== active) {
            active?.renderer.free();
            active = current;
            surface.replaceChildren(active.element);
            surface.dataset.backend = active.kind;
            surface.hidden = controls.hidden = keys.hidden = false;
            fallback.hidden = true;
            announce(active);
          }
          const screen = app.screen();
          surface.dataset.screen = screen;
          hero.value = String(app.hero());
          for (const button of menu) button.setAttribute('aria-pressed', String(screen === 'detail' && Number(button.dataset.menu) === app.menu()));
        } else if ((current.waited += dt) > 3) {
          throw new Error('The canvas did not return a frame');
        }
      }
    } catch (error) {
      if (current?.kind === 'wgpu') {
        current.renderer.free();
        if (current === active) active = null;
        current = null;
        request = {kind: 'cpu', note: message(error)};
      } else stop(error);
    }
    requestAnimationFrame(frame);
  }
  requestAnimationFrame(frame);
}

start().catch(showFallback);
