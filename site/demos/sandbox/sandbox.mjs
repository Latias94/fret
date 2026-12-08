const canvas = document.getElementById('canvas');
const stage = document.getElementById('stage');
const status = document.getElementById('status');
const capability = document.getElementById('capability');
const fallback = document.getElementById('fallback');
const retry = document.getElementById('retry');

function setStatus(label, message, color = 'amber') {
  capability.textContent = label;
  capability.className = `badge badge-${color}`;
  status.textContent = message;
}

function showFallback(label, message, canRetry = false) {
  const restoreFocus = document.activeElement === canvas;
  canvas.hidden = true;
  fallback.hidden = false;
  retry.hidden = !canRetry;
  setStatus(label, message);
  if (canRetry && restoreFocus) retry.focus({preventScroll: true});
}

async function readAsset(path, type) {
  const response = await fetch(new URL(path, import.meta.url));
  if (!response.ok) throw new Error(`Could not load ${path} (HTTP ${response.status}).`);
  return response[type]();
}

function browserGamepads() {
  try {
    return navigator.getGamepads?.() ?? [];
  } catch (error) {
    if (error.name === 'SecurityError') return [];
    throw error;
  }
}

function runDemo(demo, {GamepadAdapter, routeKeyboardEvent}) {
  const listeners = new AbortController();
  const captured = new Map();
  const buttonMasks = [1, 4, 2, 8, 16, 32];
  const gamepads = new GamepadAdapter(demo, (detail) => {
    canvas.dispatchEvent(new CustomEvent('fret-cue', {detail}));
  });

  let pageActive = true;
  let focused;
  let request = null;
  let lastFrame = null;
  let context;
  let requestedWidth = 0, requestedHeight = 0, requestedDpr = 0;

  function release(id) {
    captured.delete(id);
    if (canvas.hasPointerCapture(id)) canvas.releasePointerCapture(id);
  }

  function cancelFrame() {
    if (request !== null) cancelAnimationFrame(request);
    request = null;
    lastFrame = null;
  }

  function stop(label, message) {
    if (listeners.signal.aborted) return;
    listeners.abort();
    cancelFrame();
    showFallback(label, message, true);
    try {
      for (const id of captured.keys()) release(id);
      gamepads.stopRumble();
    } catch {
      // Input devices can disappear during teardown.
    }
    try {
      demo.free();
    } catch {
      // A trapped WASM instance can also fail during teardown.
    }
    context?.unconfigure();
  }

  function fail(error) {
    stop('WebGPU sandbox stopped', error?.message || String(error));
  }

  function listen(target, type, callback, options) {
    target.addEventListener(type, (event) => {
      try {
        callback(event);
      } catch (error) {
        fail(error);
      }
    }, {...options, signal: listeners.signal});
  }

  function point(event) {
    const rect = canvas.getBoundingClientRect();
    if (rect.width === 0 || rect.height === 0) return null;
    return [
      (event.clientX - rect.left) * canvas.width / rect.width,
      (event.clientY - rect.top) * canvas.height / rect.height,
    ];
  }

  function routePointer(event) {
    const {pointerId, pointerType, type, button, buttons} = event;
    const xy = point(event);
    if (!xy) {
      if (captured.has(pointerId)) {
        demo.pointer_exit(pointerType, pointerId, true);
        release(pointerId);
      }
      return;
    }
    if (type === 'pointerdown') canvas.focus({preventScroll: true});
    const route = (phase, button) => demo.pointer(pointerType, pointerId, phase, button, ...xy);
    let consumed = false;
    if (type === 'pointermove' && captured.has(pointerId)) {
      const previous = captured.get(pointerId);
      // Pointer Events deliver extra mouse button presses and releases as moves.
      for (const [phase, changed] of [['pointerup', previous & ~buttons], ['pointerdown', buttons & ~previous]]) {
        for (const [index, mask] of buttonMasks.entries()) {
          if (changed & mask) consumed = route(phase, index) || consumed;
        }
      }
      captured.set(pointerId, buttons);
    }
    consumed = route(type, button) || consumed;
    if (type === 'pointerdown') {
      try {
        canvas.setPointerCapture(pointerId);
        captured.set(pointerId, buttons);
      } catch {
        demo.pointer_exit(pointerType, pointerId, true);
      }
    } else if (type === 'pointerup') {
      release(pointerId);
    }
    if (consumed) event.preventDefault();
  }

  function syncActivity() {
    const visible = pageActive && !document.hidden && canvas.isConnected;
    const nextFocus = visible && document.hasFocus();
    if (nextFocus !== focused || (!visible && captured.size > 0)) {
      focused = nextFocus;
      demo.window_focus(focused);
      if (!focused) {
        gamepads.stopRumble();
        for (const id of captured.keys()) release(id);
      }
    }
    if (visible) request ??= requestAnimationFrame(render);
    else cancelFrame();
  }

  function resize() {
    // Use the stage to size the backing buffer before revealing the canvas.
    const dpr = window.devicePixelRatio || 1;
    const width = Math.round(stage.clientWidth * dpr);
    const height = Math.round(stage.clientHeight * dpr);
    if (!width || !height) return false;
    if (width !== requestedWidth || height !== requestedHeight || dpr !== requestedDpr) {
      demo.resize(width, height, dpr);
      if (context.getConfiguration?.() === null) throw new Error('The WebGPU canvas could not be configured.');
      requestedWidth = width;
      requestedHeight = height;
      requestedDpr = dpr;
    }
    return true;
  }

  function render(now) {
    request = null;
    if (!pageActive || document.hidden || !canvas.isConnected) {
      lastFrame = null;
      return;
    }
    try {
      if (resize()) {
        gamepads.poll(browserGamepads(), focused);
        demo.frame(lastFrame === null ? 0 : (now - lastFrame) / 1000);
        gamepads.deliverCues(now);
        lastFrame = now;
        if (canvas.hidden) {
          setStatus('WebGPU live', 'Drag to orbit the cube. Click the world-space panel to pause rotation. Use arrows and Enter or a gamepad for the HUD.', 'green');
          fallback.hidden = true;
          canvas.hidden = false;
        }
      } else {
        lastFrame = null;
      }
      request ??= requestAnimationFrame(render);
    } catch (error) {
      fail(error);
    }
  }

  try {
    context = canvas.getContext('webgpu');
    if (!context) throw new Error('The browser could not provide a WebGPU canvas context.');
    const device = context.getConfiguration?.()?.device;
    if (device) {
      listen(device, 'uncapturederror', (event) => {
        event.preventDefault();
        fail(event.error);
      });
      device.lost.then(({message}) => {
        stop('WebGPU device lost', message || 'The graphics device was disconnected.');
      }, fail);
    }

    demo.set_shortcut_platform(navigator.userAgentData?.platform || navigator.platform || '');
    for (const type of ['pointerdown', 'pointermove', 'pointerup']) listen(canvas, type, routePointer);
    listen(canvas, 'pointercancel', ({pointerType, pointerId}) => {
      demo.pointer_exit(pointerType, pointerId, true);
      release(pointerId);
    });
    listen(document, 'lostpointercapture', ({pointerType, pointerId}) => {
      if (captured.delete(pointerId)) demo.pointer_exit(pointerType, pointerId, true);
    });
    listen(canvas, 'pointerleave', ({pointerType, pointerId}) => demo.pointer_exit(pointerType, pointerId, false));
    listen(canvas, 'wheel', (event) => {
      const xy = point(event);
      if (!xy) return;
      const unit = event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? canvas.clientHeight : 1;
      if (demo.wheel(...xy, event.deltaX * unit, event.deltaY * unit)) event.preventDefault();
    }, {passive: false});
    for (const type of ['keydown', 'keyup']) listen(canvas, type, (event) => routeKeyboardEvent(demo, event));
    listen(window, 'gamepaddisconnected', (event) => gamepads.disconnect(event.gamepad.index));
    listen(window, 'blur', syncActivity);
    listen(window, 'focus', syncActivity);
    listen(document, 'visibilitychange', syncActivity);
    listen(window, 'pagehide', () => {
      pageActive = false;
      syncActivity();
    });
    listen(window, 'pageshow', () => {
      pageActive = true;
      syncActivity();
    });
    syncActivity();
  } catch (error) {
    fail(error);
  }
}

async function start() {
  const {hasWasm} = await import('../../assets/site-build.js');
  if (!hasWasm) {
    showFallback('WebGPU required', 'The live sandbox is available in the WASM build.');
    return;
  }
  if (!navigator.gpu) {
    showFallback('WebGPU unavailable', 'Open this page over HTTPS or localhost in a browser with WebGPU enabled.');
    return;
  }
  setStatus('Starting WebGPU', 'Loading the interactive sandbox.', 'cyan');
  const [input, {default: init, BrowserSandbox}] = await Promise.all([
    import('./embedded_3d_sandbox_gamepad.mjs'),
    import('./pkg/embedded_3d_sandbox.js'),
  ]);
  const [, hud, glow, particles, font] = await Promise.all([
    init(),
    readAsset('./sandbox_hud.fret', 'text'),
    readAsset('./hud_glow.wgsl', 'text'),
    readAsset('./hud_particles.wgsl', 'text'),
    readAsset('./NotoSansHebrew.ttf', 'arrayBuffer'),
  ]);
  const demo = await BrowserSandbox.create(canvas, hud, glow, particles, new Uint8Array(font), false);
  runDemo(demo, input);
}

start().catch((error) => {
  showFallback('WebGPU sandbox unavailable', error?.message || String(error), true);
});
