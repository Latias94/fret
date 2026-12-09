import {canvas, capability, hasWasm, message, wasmModule} from '../../assets/flagship.js';

const select = (selector) => document.querySelector(selector);
const fallback = select('#fallback');
const workbench = select('#workbench');
const dock = select('#dockspace');
const chrome = select('#dock-chrome');
const viewport = select('#scene-viewport');
const cameraKeys = select('#camera-keys');
const outliner = select('#outliner');
const rows = select('#outliner-rows');
const fields = select('#fields');
const status = select('#workbench-status');
const paneNames = {1: 'Scene', 2: 'Console', 3: 'Preview'};

function element(tag, text = '', className = '') {
  const node = document.createElement(tag);
  node.textContent = text;
  if (className) node.className = className;
  if (tag === 'button') node.type = 'button';
  return node;
}

function position(node, [left, top, width, height], layer) {
  Object.assign(node.style, {left: `${left}px`, top: `${top}px`, width: `${width}px`, height: `${height}px`, zIndex: layer});
}

function report(text) {
  status.textContent = text;
  const log = select('#studio-log');
  log.prepend(element('li', text));
  if (log.children.length > 20) log.lastElementChild.remove();
}

function bindDock(app) {
  const panes = new Map([...dock.querySelectorAll('[data-pane]')].map((pane) => [Number(pane.dataset.pane), pane]));
  const target = select('#dock-target');
  let gesture;
  let previousChrome;

  function layout() {
    if (!dock.clientWidth || !dock.clientHeight) return;
    const {panes: visible, bars, floats, splitters} = app.dock_layout(dock.clientWidth, dock.clientHeight);
    for (const [id, pane] of panes) {
      const placement = visible.find((entry) => entry.id === id);
      pane.hidden = !placement;
      if (placement) position(pane, placement.bounds, placement.layer);
    }
    // Keep the same buttons through pointer and keyboard resizing.
    const shape = JSON.stringify([bars.map((bar) => bar.items), floats.length, splitters.map((split) => split.vertical)]);
    if (shape !== previousChrome) {
      previousChrome = shape;
      chrome.replaceChildren();
      for (const floating of floats) {
        const frame = element('div', '', 'studio-float');
        const grip = element('button', 'Move floating panel', 'float-handle');
        grip.dataset.handle = 'float';
        grip.dataset.index = floating.id;
        frame.append(grip);
        chrome.append(frame);
      }
      for (const bar of bars) {
        const tabs = element('div', '', 'studio-tabbar');
        tabs.setAttribute('role', 'group');
        tabs.setAttribute('aria-label', 'Dock tabs');
        for (const id of bar.items) {
          const button = element('button', paneNames[id]);
          button.dataset.selectPane = id;
          tabs.append(button);
        }
        chrome.append(tabs);
      }
      for (const [index, splitter] of splitters.entries()) {
        const handle = element('button', '', 'studio-divider');
        handle.setAttribute('aria-label', 'Resize dock split');
        handle.dataset.handle = 'splitter';
        handle.dataset.index = index;
        handle.toggleAttribute('data-vertical', splitter.vertical);
        chrome.append(handle);
      }
    }
    for (const [index, floating] of floats.entries()) position(chrome.children[index], floating.bounds, floating.layer);
    for (const [index, bar] of bars.entries()) {
      const tabs = chrome.children[floats.length + index];
      position(tabs, bar.bounds, bar.layer);
      for (const button of tabs.children) button.setAttribute('aria-pressed', String(Number(button.dataset.selectPane) === bar.selected));
    }
    for (const [index, splitter] of splitters.entries()) {
      position(chrome.children[floats.length + bars.length + index], splitter.bounds, 2);
    }
  }

  const safe = (action) => (event) => {
    try { action(event); } catch (error) { report(message(error)); }
  };
  new ResizeObserver(safe(layout)).observe(dock);
  const point = (event) => {
    const rect = dock.getBoundingClientRect();
    return [event.clientX - rect.left, event.clientY - rect.top];
  };
  chrome.addEventListener('click', safe((event) => {
    const id = event.target.closest('[data-select-pane]')?.dataset.selectPane;
    if (!id) return;
    app.dock_command('select', Number(id));
    layout();
  }));
  for (const button of document.querySelectorAll('[data-dock]')) {
    button.addEventListener('click', safe(() => {
      const action = button.dataset.dock;
      const id = Number(target.value);
      app.dock_command(action, id);
      layout();
      report(`${paneNames[id]} layout updated.`);
    }));
  }
  dock.addEventListener('pointerdown', safe((event) => {
    const handle = event.target.closest('[data-handle]');
    if (!handle || gesture !== undefined || event.button !== 0) return;
    app.dock_begin(handle.dataset.handle, Number(handle.dataset.index), ...point(event));
    gesture = event.pointerId;
    dock.setPointerCapture(gesture);
    event.preventDefault();
  }));
  dock.addEventListener('pointermove', safe((event) => {
    if (gesture !== event.pointerId) return;
    app.dock_move(...point(event));
    layout();
  }));
  for (const type of ['pointerup', 'pointercancel', 'lostpointercapture']) {
    dock.addEventListener(type, safe((event) => {
      if (gesture !== event.pointerId) return;
      gesture = undefined;
      app.dock_end(type === 'pointerup');
      layout();
    }));
  }
  chrome.addEventListener('keydown', safe((event) => {
    const handle = event.target.closest('[data-handle="splitter"]');
    if (!handle) return;
    const keys = handle.hasAttribute('data-vertical') ? ['ArrowLeft', 'ArrowRight'] : ['ArrowUp', 'ArrowDown'];
    if (!keys.includes(event.key)) return;
    app.dock_adjust(Number(handle.dataset.index), event.key === keys[0] ? -16 : 16);
    layout();
    event.preventDefault();
  }));
  layout();
}

function bindObjects(app) {
  function renderRows() {
    const view = app.outliner(outliner.scrollTop, outliner.clientHeight);
    select('#object-count').textContent = `${view.count.toLocaleString()} rows`;
    rows.style.height = `${view.height}px`;
    const fragment = document.createDocumentFragment();
    outliner.removeAttribute('aria-activedescendant');
    for (const object of view.rows) {
      const row = element('div', '', 'object-row');
      row.id = `object-${object.id}`;
      row.dataset.object = object.id;
      row.style.top = `${object.top}px`;
      row.setAttribute('role', 'treeitem');
      const group = object.expanded != null;
      row.setAttribute('aria-level', group ? '1' : '2');
      row.setAttribute('aria-selected', String(object.id === view.selected));
      if (object.id === view.selected) outliner.setAttribute('aria-activedescendant', row.id);
      if (group) {
        row.setAttribute('aria-expanded', String(object.expanded));
        const fold = element('button', object.expanded ? '▾' : '▸', 'tree-fold');
        fold.tabIndex = -1;
        fold.setAttribute('aria-label', `${object.expanded ? 'Collapse' : 'Expand'} ${object.name}`);
        fold.dataset.fold = '';
        row.append(fold);
      } else row.dataset.depth = '2';
      row.toggleAttribute('data-invisible', !object.visible);
      row.append(element('span', object.name, 'object-name'));
      fragment.append(row);
    }
    rows.replaceChildren(fragment);
  }

  function input(field, value, channel, label) {
    const control = element('input', '', 'property-input');
    control.type = {number: 'number', flag: 'checkbox', color: 'color', text: 'text'}[value.kind];
    control.setAttribute('aria-label', label);
    control.dataset.path = field.path;
    control.dataset.kind = value.kind;
    if (channel != null) control.dataset.channel = channel;
    if (value.kind === 'flag') control.checked = value.value;
    else control.value = value.value;
    if (value.kind === 'number') control.step = 'any';
    if (value.kind === 'text') control.maxLength = 512;
    return control;
  }

  function fieldRows(field, container, child = false) {
    const row = element('div', '', 'property-row');
    row.toggleAttribute('data-child', child);
    const label = element('span', field.label);
    if (field.reason) label.title = field.reason;
    row.append(label);
    if (field.children.length) {
      row.append(element('output', String(field.children.length)));
    } else if (field.read_only) {
      const value = field.value.value;
      row.append(element('output', value == null ? '—' : String(Number.isFinite(value) ? Math.round(value * 100) / 100 : value)));
    } else if (field.channels.length && field.value.kind !== 'color') {
      const vector = element('div', '', 'property-vector');
      for (const [index, [axis, value]] of field.channels.entries()) {
        const axisLabel = element('label', axis);
        axisLabel.append(input(field, value, index, `${field.label} ${axis}`));
        vector.append(axisLabel);
      }
      row.append(vector);
    } else if (field.value.kind !== 'empty') {
      row.append(input(field, field.value, null, field.label));
    }
    container.append(row);
    for (const entry of field.children) fieldRows(entry, container, true);
  }

  function renderInspector() {
    const focused = fields.contains(document.activeElement) ? document.activeElement.dataset : {};
    const name = app.active_name();
    select('#selected-name').textContent = name;
    select('#selected-preview').textContent = name;
    const fragment = document.createDocumentFragment();
    for (const section of app.inspector()) {
      const group = element('section', '', 'property-section');
      const button = element('button', section.label);
      button.dataset.group = section.label;
      button.setAttribute('aria-expanded', String(section.expanded));
      group.append(button);
      if (section.expanded) for (const field of section.fields) fieldRows(field, group);
      fragment.append(group);
    }
    fields.replaceChildren(fragment);
    if (!fields.children.length) fields.append(element('p', 'No matching properties.', 'studio-pane-footer'));
    if (focused.path || focused.group) {
      [...fields.querySelectorAll('input, button')].find(({dataset}) => focused.group
        ? dataset.group === focused.group
        : dataset.path === focused.path && dataset.channel === focused.channel)?.focus({preventScroll: true});
    }
  }

  function refresh() { renderRows(); renderInspector(); }

  new ResizeObserver(renderRows).observe(outliner);
  outliner.addEventListener('scroll', renderRows, {passive: true});
  outliner.addEventListener('click', (event) => {
    const row = event.target.closest('[data-object]');
    if (!row) return;
    const id = Number(row.dataset.object);
    if (event.target.closest('[data-fold]')) app.toggle_group(id);
    else app.select(id);
    outliner.focus({preventScroll: true});
    refresh();
  });
  outliner.addEventListener('keydown', (event) => {
    const direction = {ArrowDown: 1, ArrowUp: -1, Home: -10000, End: 10000}[event.key];
    if (direction === undefined) return;
    outliner.scrollTop = app.step_selection(direction, outliner.scrollTop, outliner.clientHeight);
    event.preventDefault();
    refresh();
  });
  select('#property-filter').addEventListener('input', (event) => {
    app.filter(event.target.value);
    renderInspector();
  });
  fields.addEventListener('click', (event) => {
    const group = event.target.closest('[data-group]')?.dataset.group;
    if (group) { app.toggle_section(group); renderInspector(); }
  });
  fields.addEventListener('change', ({target}) => {
    const {path, kind, channel} = target.dataset;
    if (!path) return;
    try {
      const value = kind === 'flag' ? String(target.checked) : target.value;
      app.edit(path, channel == null ? undefined : Number(channel), kind, value);
      report(`Updated ${target.getAttribute('aria-label')} on ${app.active_name()}.`);
    } catch (error) { report(message(error)); }
    refresh();
  });
  for (const button of document.querySelectorAll('[data-history]')) {
    button.addEventListener('click', () => {
      const redo = button.dataset.history === 'redo';
      try { report(app.history(redo) ? (redo ? 'Edit restored.' : 'Edit undone.') : 'No edit in that direction.'); }
      catch (error) { report(message(error)); }
      refresh();
    });
  }
  refresh();
}

function bindCamera(app) {
  const reset = select('#reset-camera');
  const signals = new AbortController();
  const listen = (target, type, handler) => target.addEventListener(type, handler, {signal: signals.signal, passive: false});
  let drag;
  listen(viewport, 'pointerdown', (event) => {
    if (event.button !== 0 || drag) return;
    viewport.setPointerCapture(event.pointerId);
    viewport.focus({preventScroll: true});
    drag = {id: event.pointerId, x: event.clientX, y: event.clientY};
  });
  listen(viewport, 'pointermove', (event) => {
    if (drag?.id !== event.pointerId) return;
    app.orbit(event.clientX - drag.x, event.clientY - drag.y);
    drag.x = event.clientX;
    drag.y = event.clientY;
  });
  for (const type of ['pointerup', 'pointercancel', 'lostpointercapture']) {
    listen(viewport, type, (event) => { if (drag?.id === event.pointerId) drag = undefined; });
  }
  listen(viewport, 'wheel', (event) => {
    app.zoom(event.deltaY * (event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? viewport.clientHeight : 1));
    event.preventDefault();
  });
  listen(viewport, 'keydown', (event) => {
    const orbit = {ArrowLeft: [-18, 0], ArrowRight: [18, 0], ArrowUp: [0, -18], ArrowDown: [0, 18]}[event.key];
    if (orbit) app.orbit(...orbit);
    else if (event.key === '+' || event.key === '=') app.zoom(-90);
    else if (event.key === '-') app.zoom(90);
    else if (event.key === 'Home') app.reset_camera();
    else return;
    event.preventDefault();
  });
  listen(reset, 'click', () => app.reset_camera());
  reset.disabled = false;
  viewport.tabIndex = 0;
  viewport.dataset.live = '';
  cameraKeys.hidden = false;
  return () => {
    signals.abort();
    reset.disabled = true;
    viewport.removeAttribute('tabindex');
    delete viewport.dataset.live;
    cameraKeys.hidden = true;
  };
}

async function liveViewport(wasm, app) {
  const element = canvas();
  const gpu = await wasm.StudioViewport.create(element);
  const resume = () => gpu.invalidate();
  document.addEventListener('visibilitychange', resume);
  window.addEventListener('pageshow', resume);
  let stopCamera;
  let retrySince;
  const frame = (now) => {
    try {
      if (!document.hidden && viewport.clientWidth && viewport.clientHeight) {
        if (gpu.present(app)) {
          retrySince = undefined;
          if (!stopCamera) {
            fallback.hidden = true;
            viewport.append(element);
            stopCamera = bindCamera(app);
            capability('WebGPU live', 'Scene viewport and Studio workspace are interactive.', true);
          }
        } else {
          retrySince ??= now;
          if (now - retrySince > 3000) throw new Error('The 3D viewport did not return a frame');
        }
      } else retrySince = undefined;
      requestAnimationFrame(frame);
    } catch (error) {
      stopCamera?.();
      document.removeEventListener('visibilitychange', resume);
      window.removeEventListener('pageshow', resume);
      gpu.free();
      element.remove();
      showViewportFallback(error);
    }
  };
  requestAnimationFrame(frame);
}

function showViewportFallback(error) {
  fallback.hidden = false;
  capability('Recorded viewport', `${message(error)}. Docking, the outliner, and inspector remain interactive.`);
}

async function start() {
  if (!hasWasm) {
    fallback.hidden = false;
    capability('Recorded fallback', 'The interactive workbench is available in the WASM build.');
    return;
  }
  capability('Starting Studio', 'Loading the scene document and dockspace.');
  const wasm = await wasmModule(new URL('./pkg/studio_web.js', import.meta.url));
  const app = new wasm.StudioWorkbench();
  viewport.append(fallback);
  workbench.hidden = false;
  bindDock(app);
  bindObjects(app);
  if (!navigator.gpu) return showViewportFallback('WebGPU unavailable');
  capability('Starting WebGPU', 'Preparing the scene viewport.');
  await liveViewport(wasm, app).catch(showViewportFallback);
}

start().catch((error) => {
  workbench.hidden = true;
  workbench.before(fallback);
  fallback.hidden = false;
  capability('Recorded fallback', message(error));
});
