import {hasWasm} from './site-build.js';

export const params = new URLSearchParams(location.search);

export async function readAsset(url, as = 'text') {
  const response = await fetch(url);
  if (!response.ok) throw new Error(`Could not load ${url.pathname.split('/').pop()} (${response.status})`);
  return response[as]();
}

export function showError(status, error) {
  status.textContent = error?.message || String(error);
}

export function routeMode(mode) {
  const requested = params.get('demo');
  const route = requested === 'story' ? 'gallery' : requested;
  if (route === mode || !['playground', 'gallery'].includes(route)) return mode;
  const url = new URL(`../${route}/`, location.href);
  url.search = location.search;
  url.hash = location.hash;
  location.replace(url);
  return null;
}

export function bindPreferences(apply) {
  const choices = [...document.querySelectorAll('[data-theme-choice]')];
  const rtlButton = document.querySelector('#rtl');
  const themes = ['dark', 'light', 'hc'];
  let theme = params.get('theme');
  if (!themes.includes(theme)) theme = 'dark';
  let rtl = params.get('dir') === 'rtl';
  const sync = () => {
    for (const button of choices) button.setAttribute('aria-pressed', String(button.dataset.themeChoice === theme));
    rtlButton?.setAttribute('aria-pressed', String(rtl));
    apply(theme, rtl);
  };
  for (const button of choices) {
    button.addEventListener('click', () => {
      theme = button.dataset.themeChoice;
      sync();
    });
  }
  rtlButton?.addEventListener('click', () => { rtl = !rtl; sync(); });
  window.addEventListener('message', (event) => {
    if ((event.source === window.parent || event.source === window) && themes.includes(event.data?.theme)) {
      theme = event.data.theme;
      sync();
    }
  });
  sync();
  return sync;
}

function modifiers(event) {
  return Number(event.shiftKey) | (Number(event.ctrlKey) << 1) | (Number(event.altKey) << 2) |
    (Number(event.metaKey) << 3) | (Number(event.getModifierState('CapsLock')) << 4) |
    (Number(event.getModifierState('NumLock')) << 5);
}

export class PlayerView {
  static async load(mode, onSample = () => {}) {
    if (!hasWasm) return null;
    const moduleUrl = new URL('../demos/playground/pkg/fret_web_player.js', import.meta.url);
    const uiFont = new URL('./fonts/InterVariable.ttf', import.meta.url);
    const monoFont = new URL('./fonts/JetBrainsMonoVariable.ttf', import.meta.url);
    const [wasm, inter, mono] = await Promise.all([
      import(moduleUrl), readAsset(uiFont, 'arrayBuffer'), readAsset(monoFont, 'arrayBuffer'),
    ]);
    await wasm.default();
    const macKeys = /^(mac|iphone|ipad|ipod)/i.test(navigator.userAgentData?.platform || navigator.platform || '');
    const player = new wasm.WebPlayer(new Uint8Array(inter), new Uint8Array(mono), mode, macKeys);
    return new PlayerView(wasm, player, onSample);
  }

  constructor(wasm, player, onSample) {
    this.wasm = wasm;
    this.player = player;
    this.onSample = onSample;
    this.surface = document.querySelector('#surface');
    this.ime = document.querySelector('#ime-input');
    this.toggle = document.querySelector('#backend-toggle');
    this.backendName = document.querySelector('#backend-name');
    this.status = document.querySelector('#player-status');
    this.placeholder = document.querySelector('#player-placeholder');
    this.lastSampleAt = -Infinity;
    this.pointers = new Map();
    this.toggle.addEventListener('pointerdown', (event) => event.preventDefault());
    this.toggle.addEventListener('click', () => this.setBackend(this.active?.kind === 'wgpu' ? 'cpu' : 'wgpu'));
    this.bindInput();
    this.measure();
  }

  loadSource(source, highlights = true) {
    this.measure();
    const result = this.player.reload(source, highlights);
    if (!result.diagnostics.length) {
      this.frameError = null;
      this.syncEditor();
      if (!this.started) {
        this.started = true;
        this.player.window_focus(!document.hidden && document.hasFocus());
        requestAnimationFrame((now) => this.frame(now));
        const requested = params.get('backend');
        this.setBackend(requested === 'cpu' ? 'cpu' : 'wgpu');
      }
    }
    return result;
  }

  async makeBackend(kind) {
    const canvas = document.createElement('canvas');
    canvas.setAttribute('aria-hidden', 'true');
    const renderer = kind === 'wgpu' ? await this.wasm.GpuPresenter.create(canvas) : new this.wasm.CpuPresenter(canvas);
    return {kind, canvas, renderer, remaining: 3000};
  }

  async setBackend(kind, note = '') {
    if (this.switching || (this.active?.kind === kind && !note)) return;
    this.switching = true;
    this.toggle.disabled = true;
    this.status.textContent = kind === 'wgpu' ? 'Requesting WebGPU…' : 'Starting Canvas2D…';
    try {
      if (kind === 'wgpu') {
        try {
          if (!navigator.gpu) throw new Error('WebGPU is unavailable');
          this.pending = await this.makeBackend('wgpu');
        } catch (error) {
          note = error?.message || 'WebGPU could not start';
          if (this.active?.kind === 'cpu') {
            this.status.textContent = `${note}. Canvas2D remains active.`;
            return;
          }
        }
      }
      this.pending ??= await this.makeBackend('cpu');
      this.pending.note = note;
    } catch (error) {
      this.showFallback(error);
    } finally {
      if (!this.pending) this.finishSwitch();
    }
  }

  finishSwitch() {
    this.switching = false;
    this.toggle.disabled = false;
  }

  showFallback(error) {
    showError(this.status, error);
    if (!this.active) {
      this.placeholder.hidden = false;
      this.placeholder.querySelector('p').textContent = 'The renderer could not start. Use the backend button to retry.';
    }
  }

  measure() {
    const width = this.surface.clientWidth;
    const height = this.surface.clientHeight;
    if (!width || !height) return;
    this.player.resize(width, height, window.devicePixelRatio || 1);
  }

  reportDraw(renderer) {
    const draw = renderer.present(this.player);
    if (!draw) return false;
    this.drawCalls = draw.draw_calls;
    this.psoSwitches = draw.pso_switches;
    draw.free();
    return true;
  }

  present(now) {
    const pending = this.pending;
    if (pending) {
      try {
        if (this.reportDraw(pending.renderer)) {
          this.active?.canvas.replaceWith(pending.canvas);
          this.active?.renderer.free();
          this.active = pending;
          if (!pending.canvas.isConnected) this.surface.prepend(pending.canvas);
          this.placeholder.hidden = true;
          this.pending = null;
          this.finishSwitch();
          const name = pending.kind === 'wgpu' ? 'WebGPU' : 'Canvas2D';
          this.surface.dataset.backend = pending.kind;
          this.backendName.textContent = name;
          this.toggle.setAttribute('aria-label', `WebGPU ⇄ Canvas2D. Active renderer ${name}`);
          this.status.textContent = pending.note ? `${pending.note}. Rendering with ${name}.` : `Rendering with ${name}.`;
          this.lastSampleAt = -Infinity;
          return;
        }
        pending.remaining -= Math.min(50, now - (this.previousFrame ?? now));
        if (pending.remaining <= 0) throw new Error('The canvas never returned a frame');
      } catch (error) {
        pending.renderer.free();
        this.pending = null;
        this.finishSwitch();
        if (pending.kind === 'wgpu' && this.active?.kind !== 'cpu') {
          this.setBackend('cpu', error?.message || 'WebGPU presentation failed');
        } else {
          this.showFallback(error);
        }
      }
    }
    if (this.active && !this.active.failed) {
      try {
        this.reportDraw(this.active.renderer);
      } catch (error) {
        this.active.failed = true;
        if (this.active.kind === 'wgpu' && !this.pending && !this.switching) {
          this.setBackend('cpu', error?.message || 'WebGPU presentation failed');
        } else {
          this.showFallback(error);
        }
      }
    }
  }

  frame(now) {
    if (!document.hidden) {
      try {
        this.measure();
        const tick = this.player.frame(now);
        const repainted = tick.repainted;
        const cpu = tick.tick_cpu_us;
        const bytes = tick.steady_alloc_bytes;
        tick.free();
        this.present(now);
        if (repainted && this.surface.contains(document.activeElement)) this.syncEditor();
        if (now - this.lastSampleAt >= 180) {
          this.lastSampleAt = now;
          this.onSample({cpu, bytes, repainted, drawCalls: this.drawCalls, psoSwitches: this.psoSwitches});
        }
        if (this.frameError) {
          this.frameError = null;
          this.status.textContent = 'Live frame recovered.';
        }
      } catch (error) {
        const message = error?.message || String(error);
        if (this.frameError !== message) showError(this.status, error);
        this.frameError = message;
      }
    }
    this.previousFrame = now;
    requestAnimationFrame((next) => this.frame(next));
  }

  syncEditor() {
    if (!this.surface.contains(document.activeElement)) return;
    const editor = this.player.editor();
    if (this.composition && this.composition.token !== editor?.token) this.composition.valid = false;
    if (editor) {
      const [x, y, height] = editor.rect;
      this.ime.style.left = `${x}px`;
      this.ime.style.top = `${y}px`;
      this.ime.style.height = `${height}px`;
      this.ime.inputMode = editor.purpose;
      if (document.activeElement !== this.ime) this.ime.focus({preventScroll: true});
    } else if (document.activeElement === this.ime && !this.composition) {
      this.surface.focus({preventScroll: true});
    }
  }

  bindInput() {
    const surface = this.surface;
    const ime = this.ime;
    const pointer = (event, phase, xy = [], delta = [], button = event.button) =>
      this.player.pointer(event.pointerType, event.pointerId, phase, button, xy, delta);
    for (const phase of ['pointerdown', 'pointermove', 'pointerup']) {
      surface.addEventListener(phase, (event) => {
        if (!this.active) return;
        const rect = surface.getBoundingClientRect();
        const xy = [event.clientX - rect.left, event.clientY - rect.top];
        const prior = this.pointers.get(event.pointerId);
        const delta = prior ? xy.map((value, axis) => value - prior.xy[axis]) : [0, 0];
        if (phase === 'pointerdown' && !surface.contains(document.activeElement)) surface.focus({preventScroll: true});
        // Mouse chording sends button transitions as pointermove while another button stays down.
        let consumed = false;
        if (phase === 'pointermove' && prior && prior.buttons !== event.buttons) {
          const masks = [1, 4, 2, 8, 16];
          for (const [i, mask] of masks.entries()) {
            if ((prior.buttons ^ event.buttons) & mask) {
              consumed = pointer(event, event.buttons & mask ? 'pointerdown' : 'pointerup', xy, delta, i) || consumed;
            }
          }
        }
        if (phase === 'pointerup') this.pointers.delete(event.pointerId);
        else this.pointers.set(event.pointerId, {xy, buttons: event.buttons, kind: event.pointerType});
        consumed = pointer(event, phase, xy, delta) || consumed;
        if (phase === 'pointerdown') {
          try { surface.setPointerCapture(event.pointerId); } catch { /* A synthetic event has no native capture. */ }
        }
        if (consumed) event.preventDefault();
        this.syncEditor();
      });
    }
    for (const eventName of ['pointercancel', 'lostpointercapture', 'pointerleave']) {
      surface.addEventListener(eventName, (event) => {
        if (eventName === 'lostpointercapture' && !this.pointers.has(event.pointerId)) return;
        if (eventName !== 'pointerleave' || !surface.hasPointerCapture(event.pointerId)) this.pointers.delete(event.pointerId);
        pointer(event, eventName === 'pointerleave' ? 'pointerleave' : 'pointercancel');
      });
    }
    surface.addEventListener('wheel', (event) => {
      if (!this.active) return;
      const rect = surface.getBoundingClientRect();
      const units = event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? rect.height : 1;
      if (this.player.wheel(event.clientX - rect.left, event.clientY - rect.top,
        event.deltaX * units, event.deltaY * units, modifiers(event))) event.preventDefault();
    }, {passive: false});
    surface.addEventListener('contextmenu', (event) => event.preventDefault());
    for (const type of ['keydown', 'keyup']) {
      surface.addEventListener(type, (event) => {
        if (!this.active || event.isComposing || event.keyCode === 229) return;
        if (type === 'keydown' && event.key === 'Escape' && event.shiftKey) {
          event.preventDefault();
          this.toggle.focus();
          return;
        }
        const flags = this.player.keyboard(event.key, event.code, modifiers(event), type === 'keydown', event.repeat);
        const insert = (flags & 2) && [...event.key].length === 1 && !(event.metaKey || (event.ctrlKey && !event.getModifierState('AltGraph')));
        if ((flags & 1) && !insert && !(flags & 4)) event.preventDefault();
        this.syncEditor();
      });
    }
    ime.addEventListener('compositionstart', () => {
      const token = this.player.editor()?.token;
      this.composition = {token, valid: Boolean(token)};
    });
    ime.addEventListener('compositionupdate', (event) => {
      const current = this.composition;
      if (!current?.valid || this.player.editor()?.token !== current.token) return;
      this.player.preedit(event.data);
      this.composition.token = this.player.editor()?.token;
      this.syncEditor();
    });
    ime.addEventListener('compositionend', (event) => {
      const current = this.composition;
      this.composition = null;
      if (current?.valid && this.player.editor()?.token === current.token) {
        if (event.data) this.player.text_commit(event.data);
        else this.player.cancel_ime();
      }
      ime.value = '';
      this.syncEditor();
    });
    ime.addEventListener('input', (event) => {
      if (event.isComposing || this.composition || /Composition/.test(event.inputType || '')) return;
      const text = event.data ?? ime.value;
      if (text) this.player.text_commit(text);
      // Mobile keyboards can emit deletion as input without a keydown.
      if (event.inputType === 'deleteContentBackward' || event.inputType === 'deleteContentForward') {
        const key = event.inputType === 'deleteContentBackward' ? 'Backspace' : 'Delete';
        this.player.keyboard(key, key, 0, true, false);
        this.player.keyboard(key, key, 0, false, false);
      }
      ime.value = '';
      this.syncEditor();
    });
    ime.addEventListener('paste', (event) => {
      if (!event.clipboardData) return;
      event.preventDefault();
      this.player.paste(event.clipboardData.getData('text/plain'));
    });
    for (const type of ['copy', 'cut']) {
      ime.addEventListener(type, (event) => {
        const text = this.player.clipboard_text();
        if (text == null || !event.clipboardData) return;
        event.clipboardData.setData('text/plain', text);
        event.preventDefault();
        if (type === 'cut') this.player.finish_cut();
      });
    }
    const blur = () => {
      for (const [id, pointer] of this.pointers) {
        this.player.pointer(pointer.kind, id, 'pointercancel', 0, [], []);
        if (surface.hasPointerCapture(id)) surface.releasePointerCapture(id);
      }
      this.pointers.clear();
      this.composition = null;
      this.player.window_focus(false);
      ime.value = '';
    };
    const resume = () => {
      if (document.hidden) return;
      this.player.window_focus(document.hasFocus());
      if (!this.active?.failed) this.active?.renderer.invalidate();
      this.pending?.renderer.invalidate();
    };
    window.addEventListener('blur', blur);
    window.addEventListener('focus', resume);
    window.addEventListener('pagehide', blur);
    window.addEventListener('pageshow', resume);
    document.addEventListener('visibilitychange', () => document.hidden ? blur() : resume());
  }
}
