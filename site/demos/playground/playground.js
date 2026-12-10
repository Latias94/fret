import {PlayerView, bindPreferences, params, readAsset, routeMode, showError} from '../../assets/player.js';

const source = document.querySelector('#source');
const color = document.querySelector('#syntax-color');
const diagnostics = document.querySelector('#diagnostics');
const status = document.querySelector('#source-status');
const preset = document.querySelector('#preset');
const apply = document.querySelector('#apply');
const guardStatus = document.querySelector('#guard-status');
const guardButtons = [...document.querySelectorAll('[data-guard]')];
const storageKey = 'fret.playground.v1';
const maxBytes = 256 * 1024;
const encoder = new TextEncoder();
const number = new Intl.NumberFormat('en', {maximumFractionDigits: 1});

function indices(text) {
  const points = [0];
  let byte = 0;
  let offset = 0;
  for (const char of text) {
    const cp = char.codePointAt(0);
    byte += cp < 0x80 ? 1 : cp < 0x800 ? 2 : cp < 0x10000 ? 3 : 4;
    offset += char.length;
    points[byte] = offset;
  }
  return points;
}

function scrollEditor() {
  color.scrollTop = source.scrollTop;
  color.scrollLeft = source.scrollLeft;
}

function highlight(ranges, offsets) {
  const nodes = [];
  let previous = 0;
  const text = source.value;
  for (const token of ranges) {
    const start = offsets[token.start];
    const end = offsets[token.end];
    if (start == null || end == null || start < previous || end <= start) continue;
    if (start > previous) nodes.push(document.createTextNode(text.slice(previous, start)));
    const tokenSpan = document.createElement('span');
    tokenSpan.className = `token-${token.class}`;
    tokenSpan.textContent = text.slice(start, end);
    nodes.push(tokenSpan);
    previous = end;
  }
  nodes.push(document.createTextNode(`${text.slice(previous)}\n`));
  color.replaceChildren(...nodes);
  scrollEditor();
}

function showDiagnostics(entries, offsets = []) {
  if (!entries.length) {
    diagnostics.textContent = 'No diagnostics';
    return;
  }
  diagnostics.replaceChildren(...entries.map((entry) => {
    const canSelect = !entry.file && offsets[entry.start] != null;
    const row = document.createElement(canSelect ? 'button' : 'div');
    row.className = 'diagnostic';
    row.textContent = `${entry.file || 'demo.fret'} · bytes ${entry.start}–${entry.end} · ${entry.message}`;
    if (canSelect) {
      row.type = 'button';
      row.addEventListener('click', () => {
        source.focus();
        source.setSelectionRange(offsets[entry.start], offsets[entry.end] ?? offsets[entry.start]);
      });
    }
    return row;
  }));
}

function showPatch(report) {
  document.querySelector('#last-patch').textContent = report
    ? `Last Patch: Preserved ${report.preserved} | Reset ${report.reset}`
    : 'Initial mount';
  document.querySelector('#survivors').hidden = !report?.nodes.length;
  const details = document.querySelector('#patch-resources');
  if (!report) {
    details.textContent = 'Make an edit to see retained nodes and active sessions.';
    return;
  }
  const outcome = (value) => value == null ? 'Inactive' : value ? 'Preserved' : 'Reset';
  details.textContent = [
    `Focus ${outcome(report.focus_preserved)}`,
    `Draft ${outcome(report.draft_preserved)}`,
    `IME ${outcome(report.ime_preserved)}`,
    `Scroll ${report.scroll_preserved}/${report.scroll_total}`,
    `${report.entering} entering, ${report.removed} removed`,
  ].join(' · ');
  document.querySelector('#survivor-list').replaceChildren(...report.nodes.map((node) => {
    const row = document.createElement('li');
    const name = document.createElement('code');
    name.textContent = node.name;
    const state = document.createElement('span');
    state.textContent = node.outcome;
    row.append(name, state);
    return row;
  }));
}

async function transform(stream, data) {
  const output = new Blob([data]).stream().pipeThrough(stream).getReader();
  const chunks = [];
  let size = 0;
  try {
    for (;;) {
      const {done, value} = await output.read();
      if (done) break;
      size += value.length;
      if (size > maxBytes + 1024) throw new Error('Shared source exceeds the editor size limit.');
      chunks.push(value);
    }
  } catch (error) {
    await output.cancel().catch(() => {});
    throw error;
  } finally {
    output.releaseLock();
  }
  return new Uint8Array(await new Blob(chunks).arrayBuffer());
}

async function sharedCode() {
  const encoded = new URLSearchParams(location.hash.slice(1)).get('code');
  if (encoded == null) return null;
  if (encoded.length > (maxBytes + 1024) * 1.34 || !/^[A-Za-z0-9_-]+$/.test(encoded)) {
    throw new Error('Invalid shared source.');
  }
  const bytes = Uint8Array.from(atob(encoded.replaceAll('-', '+').replaceAll('_', '/')), (ch) => ch.charCodeAt(0));
  const expanded = await transform(new DecompressionStream('deflate-raw'), bytes);
  if (expanded.length > maxBytes) throw new Error('Shared source exceeds the editor size limit.');
  return new TextDecoder('utf-8', {fatal: true}).decode(expanded);
}

async function share() {
  const bytes = encoder.encode(source.value);
  if (!bytes.length || bytes.length > maxBytes) throw new Error('Enter up to 256 KiB of source to share.');
  const compressed = await transform(new CompressionStream('deflate-raw'), bytes);
  let binary = '';
  for (let i = 0; i < compressed.length; i += 8192) binary += String.fromCharCode(...compressed.subarray(i, i + 8192));
  const url = new URL(location.href);
  url.searchParams.set('preset', preset.value);
  url.hash = `code=${btoa(binary).replaceAll('+', '-').replaceAll('/', '_').replace(/=+$/, '')}`;
  history.replaceState(null, '', url);
  try {
    await navigator.clipboard.writeText(url.href);
    status.textContent = 'Share link copied';
  } catch {
    status.textContent = 'Share link is in the address bar';
  }
}

function restore() {
  try { return JSON.parse(localStorage.getItem(storageKey)); } catch { return null; }
}

function save() {
  try { localStorage.setItem(storageKey, JSON.stringify({preset: preset.value, code: source.value})); } catch { /* Storage is optional. */ }
}

function reorderMeters(text) {
  const meters = /(^[ \t]+\/\/ Meter order begins\.\n)([ \t]+Meter &[\s\S]+?\n)([ \t]+Meter &[\s\S]+?\n)(?=[ \t]+\/\/ Meter order ends\.$)/m;
  return text.replace(meters, (_block, beginning, first, second) => `${beginning}${second}${first}`);
}

function guardCandidate(text, kind) {
  const anchor = '        // Guard test anchor.';
  if (!text.includes(anchor)) throw new Error('The preset’s guard test anchor has been removed.');
  if (kind === 'gpu') {
    const indent = (depth) => '    '.repeat(depth + 2);
    const nested = Array.from({length: 16}, (_, depth) =>
      `${indent(depth)}frame(w: .fill, h: .fill, backdrop_blur: 18dp) {\n`).join('');
    const close = Array.from({length: 16}, (_, depth) => `${indent(15 - depth)}}\n`).join('');
    return text.replace(anchor, `${nested}${close}${anchor}`);
  }
  return text.replace(/(@fret\(1\)[^\S\n]*\n)/, '$1\nextern readonly private_gauge: Secret<Int> = "demo.private_gauge"\n')
    .replace(anchor, `        frame &private_probe(w: private_gauge * 1dp, h: 8dp, bg: #fa0)\n${anchor}`);
}

async function main() {
  if (!routeMode('playground')) return;
  const knownPreset = (key) => [...preset.options].some((option) => option.value === key);
  const loadPreset = (key) => readAsset(new URL(`./presets/${key}.fret`, import.meta.url));
  const saved = restore();
  const requested = params.get('preset');
  if (knownPreset(requested)) preset.value = requested;
  else if (knownPreset(saved?.preset)) preset.value = saved.preset;

  let incoming;
  try { incoming = await sharedCode(); } catch (error) { showError(status, error); }
  const initial = incoming ?? (saved?.preset === preset.value && typeof saved.code === 'string' ? saved.code : await loadPreset(preset.value));
  source.value = initial;
  highlight([], []);
  save();

  let view;
  let debounce;
  let faulted = false;
  let faultCheck;
  let loadGeneration = 0;
  const syncGuards = () => {
    const game = preset.value === 'game-hud';
    document.querySelector('#game-checks').hidden = !game;
    for (const button of guardButtons) button.disabled = !view || !game;
  };
  const update = () => {
    clearTimeout(debounce);
    if (!view) return null;
    try {
      const result = view.loadSource(source.value);
      const offsets = indices(source.value);
      highlight(result.highlights, offsets);
      showDiagnostics(result.diagnostics, offsets);
      if (!result.diagnostics.length) showPatch(result.survivors);
      return result;
    } catch (error) {
      showError(diagnostics, error);
      return null;
    }
  };
  const preferences = bindPreferences((theme, rtl) => view?.player.preferences(theme, rtl));
  source.addEventListener('scroll', scrollEditor);
  source.addEventListener('input', () => {
    highlight([], []);
    save();
    clearTimeout(debounce);
    debounce = setTimeout(update, 200);
  });
  source.addEventListener('keydown', (event) => {
    if ((event.metaKey || event.ctrlKey) && event.key === 'Enter' && !event.isComposing) {
      event.preventDefault();
      update();
    }
  });
  apply.addEventListener('click', update);
  preset.addEventListener('change', async () => {
    const generation = ++loadGeneration;
    try {
      const text = await loadPreset(preset.value);
      if (generation !== loadGeneration) return;
      source.value = text;
      source.scrollTop = source.scrollLeft = 0;
      history.replaceState(null, '', location.pathname + location.search);
      faulted = false;
      faultCheck = null;
      view?.player.shield_max(100);
      guardStatus.textContent = 'Select a check to exercise the running HUD.';
      guardButtons.at(-1).textContent = '0 / 0 Telemetry Resilience';
      highlight([], []);
      save();
      syncGuards();
      update();
    } catch (error) { showError(status, error); }
  });
  document.querySelector('#share').addEventListener('click', () => share().catch((error) => showError(status, error)));
  document.querySelector('#viewport').addEventListener('click', (event) => {
    const mobile = document.querySelector('#preview-area').toggleAttribute('data-mobile');
    event.currentTarget.setAttribute('aria-pressed', mobile);
    event.currentTarget.textContent = mobile ? 'Desktop viewport' : 'Mobile viewport';
  });

  for (const button of guardButtons) {
    button.addEventListener('pointerdown', (event) => event.preventDefault());
    button.addEventListener('click', () => {
      try {
        clearTimeout(debounce);
        const kind = button.dataset.guard;
        if (kind === 'reskin') {
          const revised = reorderMeters(source.value);
          if (revised === source.value) throw new Error('The two marked meter declarations are required for this check.');
          if (!view.surface.contains(document.activeElement)) view.surface.focus({preventScroll: true});
          if (!view.player.focus_callsign()) throw new Error('The callsign editor is missing from the running HUD.');
          view.syncEditor();
          source.value = revised;
          save();
          const result = update();
          if (result?.diagnostics.length === 0) {
            guardStatus.textContent = result.survivors?.focus_preserved
              ? 'Meter order swapped. Callsign focus survived the patch.'
              : 'Meter order swapped. The patch did not preserve callsign focus.';
          } else {
            guardStatus.textContent = 'The reskin was rejected. See Diagnostics.';
          }
        } else if (kind === 'fault') {
          faulted = !faulted;
          faultCheck = faulted ? {previous: view.player.zero_divisor_faults()} : null;
          view.player.shield_max(faulted ? 0 : 100);
          button.textContent = faulted ? 'Restore shield maximum' : '0 / 0 Telemetry Resilience';
          guardStatus.textContent = faulted ? 'Shield maximum set to zero. Sampling the next tick…' : 'Shield maximum restored to 100.';
        } else {
          const result = view.loadSource(guardCandidate(source.value, kind), false);
          showDiagnostics(result.diagnostics);
          if (!result.diagnostics.length) {
            showPatch(result.survivors);
            guardStatus.textContent = 'Unexpected acceptance. Apply the source to restore the HUD.';
            return;
          }
          const rejected = result.diagnostics.some(({code, message}) => kind === 'gpu'
            ? /BackdropBlurs|NestingDepth|OffscreenSamples/.test(message)
            : code === 'E501' || /secret.*(layout|observable|geometry)/i.test(message));
          guardStatus.textContent = rejected
            ? kind === 'gpu'
              ? 'Phase A rejected the blur stack. The running HUD stays mounted.'
              : 'Privacy proof rejected the width binding before publication.'
            : 'The candidate was rejected for a different reason. See Diagnostics.';
        }
      } catch (error) { showError(guardStatus, error); }
    });
  }

  const tickCpu = document.querySelector('#tick-cpu');
  const alloc = document.querySelector('#alloc-bytes');
  const draw = document.querySelector('#draw-calls');
  const pso = document.querySelector('#pso-switches');
  view = await PlayerView.load('playground', ({cpu, bytes, repainted, drawCalls, psoSwitches}) => {
    tickCpu.textContent = `${number.format(cpu)} µs`;
    if (!repainted) alloc.textContent = `${number.format(bytes)} B`;
    draw.textContent = drawCalls == null ? '—' : number.format(drawCalls);
    pso.textContent = psoSwitches == null ? '—' : number.format(psoSwitches);
    if (faultCheck) {
      const faults = view.player.zero_divisor_faults() - faultCheck.previous;
      guardStatus.textContent = faults > 0
        ? `The runtime recorded ${faults} ZeroDivisor faults. The shield shows its fallback. The callsign and pulse controls remain live.`
        : 'The current source did not report a ZeroDivisor Fault.';
      faultCheck = null;
    }
  });
  syncGuards();
  if (view) {
    apply.disabled = false;
    preferences();
    const result = update();
    if (result?.diagnostics.length) {
      // An unfinished draft still opens alongside a running preset.
      const running = view.loadSource(await loadPreset(preset.value), false);
      if (!running.diagnostics.length) showPatch(null);
      else showError(document.querySelector('#player-status'), new Error(running.diagnostics[0].message));
    }
  } else {
    document.querySelector('#player-placeholder p').textContent = 'This preview was built without WASM. You can browse, edit, and share the source.';
    document.querySelector('#player-status').textContent = 'Static preview';
    diagnostics.textContent = 'Live diagnostics require the WASM player.';
  }
}

main().catch((error) => {
  showError(document.querySelector('#player-status'), error);
  document.querySelector('#player-placeholder p').textContent = 'The Fret player could not load.';
});
