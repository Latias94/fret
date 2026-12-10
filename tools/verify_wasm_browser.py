#!/usr/bin/env python3
"""Run real headless Chromium/Edge WASM browser E2E checks for Fret.

Builds `site/wasm-demos` (`fret-web-player`) for `wasm32-unknown-unknown`, runs
`wasm-bindgen --target web`, serves a self-contained browser E2E harness over
loopback HTTP, and executes it inside a real headless Chromium/Edge instance.

Zero npm dependencies (Python 3.9+ stdlib only).
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import urlsplit

ROOT = Path(__file__).resolve().parent.parent
WASM_CRATE_DIR = ROOT / "site" / "wasm-demos"
FONTS_DIR = ROOT / "kits" / "fret-ui-assets" / "assets" / "fret-ui-app" / "fonts"
WASM_TARGET = "wasm32-unknown-unknown"

HARNESS_HTML = r"""<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <title>Fret WASM Browser E2E</title>
</head>
<body>
  <canvas id="stage" width="400" height="260"></canvas>
  <textarea id="ime-proxy" aria-label="IME Proxy"></textarea>
  <script type="module">
    import init, { WebPlayer, CpuPresenter, GpuPresenter } from './pkg/fret_web_player.js';

    const report = {
      ok: false,
      checks: [],
      error: null,
      userAgent: navigator.userAgent,
      browser_errors: [],
      gpu_errors: [],
    };
    const browserErrors = report.browser_errors;
    const gpuErrors = report.gpu_errors;
    const originalConsoleError = console.error.bind(console);
    let observedGpuDevice = null;

    function errorText(value) {
      if (value?.stack) return String(value.stack);
      if (value?.message) return String(value.message);
      try {
        const json = JSON.stringify(value);
        return json === undefined ? String(value) : json;
      } catch (_) {
        return String(value);
      }
    }

    function recordError(target, source, value) {
      const detail = errorText(value);
      if (!target.some((entry) => entry.source === source && entry.detail === detail)) {
        target.push({ source, detail });
      }
    }

    function consoleErrorText(args) {
      return args.map((value) => typeof value === 'string' ? value : errorText(value)).join(' ');
    }

    console.error = (...args) => {
      recordError(browserErrors, 'console.error', consoleErrorText(args));
      originalConsoleError(...args);
    };
    window.addEventListener('error', (event) => {
      const location = event.filename
        ? ` at ${event.filename}:${event.lineno}:${event.colno}`
        : '';
      recordError(browserErrors, 'window.error', `${event.message || errorText(event.error)}${location}`);
    });
    window.addEventListener('unhandledrejection', (event) => {
      recordError(browserErrors, 'unhandledrejection', event.reason);
    });

    function addSkippedCheck(name, detail) {
      report.checks.push({ name, status: 'skipped', ms: 0, detail });
    }

    function skipped(detail) {
      return { skipped: true, detail };
    }

    async function runCheck(name, fn) {
      const t0 = performance.now();
      try {
        const detail = await fn();
        const isSkipped = detail?.skipped === true;
        report.checks.push({
          name,
          status: isSkipped ? 'skipped' : 'pass',
          ms: Math.round((performance.now() - t0) * 100) / 100,
          detail: isSkipped ? detail.detail : (detail ?? ''),
        });
      } catch (err) {
        report.checks.push({
          name,
          status: 'fail',
          ms: Math.round((performance.now() - t0) * 100) / 100,
          detail: String(err?.stack || err),
        });
        throw err;
      }
    }

    function assert(cond, msg) {
      if (!cond) throw new Error(msg || 'assertion failed');
    }

    function recordGpuError(source, value) {
      recordError(gpuErrors, source, value);
    }

    function observeGpuDevice(canvas) {
      const context = canvas.getContext('webgpu');
      const configuration = context?.getConfiguration?.();
      const device = configuration?.device;
      if (!device || device === observedGpuDevice) return device || observedGpuDevice;
      observedGpuDevice = device;
      device.addEventListener?.('uncapturederror', (event) => {
        event.preventDefault?.();
        const error = event.error;
        recordGpuError('uncapturederror', `${error?.name || 'GPUError'}: ${error?.message || errorText(error)}`);
      });
      device.lost?.then?.((info) => {
        recordGpuError('device.lost', `${info?.reason || 'unknown'}: ${info?.message || 'device lost'}`);
      }, (error) => {
        recordGpuError('device.lost', error);
      });
      return device;
    }

    function describeGpuSurface(canvas) {
      const context = canvas.getContext('webgpu');
      const config = context?.getConfiguration?.();
      return {
        format: config?.format ?? null,
        alphaMode: config?.alphaMode ?? null,
        usage: config?.usage ?? null,
      };
    }

    function startGpuCornersDirectCopy(canvas) {
      const context = canvas.getContext('webgpu');
      const config = context?.getConfiguration?.();
      const device = config?.device;
      const debug = describeGpuSurface(canvas);
      const canCopy = typeof GPUTextureUsage !== 'undefined'
        && ((config?.usage ?? 0) & GPUTextureUsage.COPY_SRC) !== 0;
      if (!device || !canCopy) return null;
      const texture = context.getCurrentTexture();
      const encoder = device.createCommandEncoder();
      const rowStride = 256;
      const staging = device.createBuffer({
        size: rowStride * 2,
        usage: GPUBufferUsage.COPY_DST | GPUBufferUsage.MAP_READ,
      });
      try {
        encoder.copyTextureToBuffer(
          { texture, origin: { x: 8, y: 8 } },
          { buffer: staging, offset: 0, bytesPerRow: rowStride },
          { width: 1, height: 1, depthOrArrayLayers: 1 },
        );
        encoder.copyTextureToBuffer(
          { texture, origin: { x: canvas.width - 8, y: canvas.height - 8 } },
          { buffer: staging, offset: rowStride, bytesPerRow: rowStride },
          { width: 1, height: 1, depthOrArrayLayers: 1 },
        );
        device.queue.submit([encoder.finish()]);
      } catch (err) {
        staging.destroy();
        throw err;
      }
      const isBgra = typeof config.format === 'string' && config.format.startsWith('bgra');
      return (async () => {
        try {
          if (device.queue?.onSubmittedWorkDone) {
            await device.queue.onSubmittedWorkDone();
          }
          await staging.mapAsync(GPUMapMode.READ);
          const mapped = new Uint8Array(staging.getMappedRange());
          const readPx = (offset) => (isBgra
            ? [mapped[offset + 2], mapped[offset + 1], mapped[offset], mapped[offset + 3]]
            : [mapped[offset], mapped[offset + 1], mapped[offset + 2], mapped[offset + 3]]);
          return { pixels: [...readPx(0), ...readPx(rowStride)], debug };
        } finally {
          try { staging.unmap(); } catch {}
          staging.destroy();
        }
      })();
    }

    async function presentGpuFrame(presenter, player, canvas) {
      const device = observeGpuDevice(canvas);
      let validationScope = false;
      if (device?.pushErrorScope && device?.popErrorScope) {
        device.pushErrorScope('validation');
        validationScope = true;
      }
      try {
        const draw = presenter.present(player);
        assert(draw && draw.draw_calls > 0, 'GpuPresenter submitted no draw calls');
        // Prefer direct WebGPU COPY_SRC readback and await its completion cleanly before
        // touching Canvas2D: on headless Linux Chromium SwiftShader, racing drawImage(canvas)
        // against an in-flight copyTextureToBuffer/mapAsync on the swapchain texture can
        // trigger device destruction.
        const directCopy = startGpuCornersDirectCopy(canvas);
        let drawImagePixels = null;
        let directResult = null;
        if (directCopy) {
          directResult = await directCopy;
        } else {
          const copy = document.createElement('canvas');
          copy.width = 2;
          copy.height = 1;
          const ctx = copy.getContext('2d');
          ctx.drawImage(canvas, 8, 8, 1, 1, 0, 0, 1, 1);
          ctx.drawImage(canvas, canvas.width - 8, canvas.height - 8, 1, 1, 1, 0, 1, 1);
          drawImagePixels = Array.from(ctx.getImageData(0, 0, 2, 1).data);
        }
        const directPixels = directResult?.pixels ?? null;
        const pixels = directPixels ?? drawImagePixels ?? [];
        const drawCalls = draw.draw_calls;
        draw.free?.();
        return {
          pixels,
          drawImagePixels,
          directPixels,
          surfaceDebug: directResult?.debug ?? describeGpuSurface(canvas),
          drawCalls,
          size: `${canvas.width}x${canvas.height}`,
        };
      } finally {
        observeGpuDevice(canvas);
        if (validationScope) {
          try {
            await device.queue?.onSubmittedWorkDone?.();
          } catch (error) {
            recordGpuError('queue', error);
          }
          const validationError = await device.popErrorScope();
          if (validationError) {
            recordGpuError(
              'validation',
              `${validationError.name || 'GPUValidationError'}: ${validationError.message || errorText(validationError)}`,
            );
          }
        }
      }
    }

    async function settleGpuWork() {
      const device = observedGpuDevice;
      if (device?.queue?.onSubmittedWorkDone) {
        await device.queue.onSubmittedWorkDone();
      }
      await new Promise((resolve) => setTimeout(resolve, 0));
    }

    function assertNoNewErrors(browserStart, gpuStart) {
      const newBrowserErrors = browserErrors.slice(browserStart);
      const newGpuErrors = gpuErrors.slice(gpuStart);
      assert(newBrowserErrors.length === 0,
        `browser console/page errors: ${JSON.stringify(newBrowserErrors)}`);
      assert(newGpuErrors.length === 0,
        `GPU validation/device errors: ${JSON.stringify(newGpuErrors)}`);
    }

    const SCENE_V1 = `@fret(1)
template Demo {
    state count: Int = 1
    state query: String = "Alpha"
    state enabled: Bool = true
    col {
        width: 400px
        height: 260px
        bg: #141820
        padding: 16px
        gap: 10px
        text &title {
            key: "title"
            value: f"Fret Browser E2E ({count})"
            color: #f3f6fb
            font-size: 16px
        }
        text_input &editor {
            key: "editor"
            width: 240px
            height: 32px
            padding: 6px
            bg: #1f2633
            color: #ffffff
            border-width: 1
            border-color: #4f7cff
            value <=> query
            focusable: true
        }
        row {
            gap: 8px
            box &btn {
                key: "btn"
                width: 96px
                height: 30px
                bg: #2563eb
                radius: 6
                focusable: true
                text { value: "Click"; color: #ffffff; font-size: 13px }
                on click => { set count = count + 1 }
            }
        }
    }
}
`;

    const SCENE_V2 = SCENE_V1.replace('#141820', '#1e293b').replace('Fret Browser E2E', 'Reloaded E2E');
    const SCENE_BROKEN = `@fret(1)\ntemplate Demo { box { width: ??? } }\n`;

    async function main() {
      await init('./pkg/fret_web_player_bg.wasm');

      const [uiFontBuf, monoFontBuf] = await Promise.all([
        fetch('./fonts/InterVariable.ttf').then((r) => {
          assert(r.ok, `failed to fetch InterVariable.ttf: ${r.status}`);
          return r.arrayBuffer();
        }),
        fetch('./fonts/JetBrainsMonoVariable.ttf').then((r) => {
          assert(r.ok, `failed to fetch JetBrainsMonoVariable.ttf: ${r.status}`);
          return r.arrayBuffer();
        }),
      ]);

      const canvas = document.getElementById('stage');
      const ctx = canvas.getContext('2d', { willReadFrequently: true });
      const player = new WebPlayer(
        new Uint8Array(uiFontBuf),
        new Uint8Array(monoFontBuf),
        'playground',
        false,
      );
      const presenter = new CpuPresenter(canvas);
      let ts = 16.0;
      const stepFrame = () => {
        ts += 16.0;
        const sample = player.frame(ts);
        const stats = presenter.present(player);
        return { sample, stats };
      };

      await runCheck('wasm_canvas2d_150dpi_paint', async () => {
        player.resize(400, 260, 1.5);
        player.window_focus(true);
        const res = player.reload(SCENE_V1, true);
        assert(Array.isArray(res.diagnostics) && res.diagnostics.length === 0,
          `unexpected diagnostics: ${JSON.stringify(res.diagnostics)}`);
        const { sample } = stepFrame();
        assert(sample.repainted === true, 'initial frame must repaint');
        assert(canvas.width === 600 && canvas.height === 390,
          `expected 600x390 physical canvas at 1.5x DPI, got ${canvas.width}x${canvas.height}`);
        const img = ctx.getImageData(0, 0, canvas.width, canvas.height).data;
        const distinct = new Set();
        for (let i = 0; i < img.length; i += 4 * 29) {
          if (img[i + 3] > 0) {
            distinct.add((img[i] << 16) | (img[i + 1] << 8) | img[i + 2]);
          }
        }
        assert(distinct.size >= 4, `expected painted multi-color UI pixels, got ${distinct.size} colors`);
        return `canvas=${canvas.width}x${canvas.height} colors=${distinct.size}`;
      });

      await runCheck('wasm_idle_frame_zero_alloc', async () => {
        // Warm up 2 frames, then assert idle frame has 0 allocations and no redundant repaint.
        stepFrame();
        stepFrame();
        const { sample } = stepFrame();
        assert(sample.repainted === false, 'idle frame should not repaint');
        assert(sample.steady_alloc_bytes === 0,
          `expected 0 steady_alloc_bytes on idle WASM frame, got ${sample.steady_alloc_bytes}`);
        return `steady_alloc_bytes=${sample.steady_alloc_bytes} cpu_us=${sample.tick_cpu_us.toFixed(1)}`;
      });

      await runCheck('wasm_cjk_ime_preedit_cancel_commit', async () => {
        // Focus editor via Tab from window root.
        player.keyboard('Tab', 'Tab', 0, true, false);
        player.keyboard('Tab', 'Tab', 0, false, false);
        stepFrame();

        // Dispatch real DOM CompositionEvent through proxy textarea as well as WASM bridge.
        const proxy = document.getElementById('ime-proxy');
        proxy.focus();
        proxy.dispatchEvent(new CompositionEvent('compositionstart', { data: '' }));
        player.preedit('한글');
        stepFrame();
        const active = player.editor();
        assert(active && active.marked === true && Array.isArray(active.rect) && active.rect.length === 3,
          `expected active IME editor during preedit: ${JSON.stringify(active)}`);

        player.cancel_ime();
        stepFrame();
        player.preedit('中文');
        stepFrame();
        const committed = player.text_commit('中文');
        assert(committed === true, 'CJK text_commit should be consumed by focused editor');
        const { sample } = stepFrame();
        assert(sample.repainted === true, 'CJK commit must trigger repaint');
        return `editor_marked=${active.marked} rect=[${active.rect.map((v) => Math.round(v)).join(',')}]`;
      });

      await runCheck('wasm_clipboard_and_pointer_interaction', async () => {
        // Select all & copy in focused editor (ctrl bit = 2).
        player.keyboard('a', 'KeyA', 2, true, false);
        player.keyboard('c', 'KeyC', 2, true, false);
        const copied = player.clipboard_text();
        assert(typeof copied === 'string' && copied.includes('中文'),
          `expected copied text to contain committed CJK text, got ${JSON.stringify(copied)}`);
        player.keyboard('v', 'KeyV', 2, true, false);
        player.paste('FretWasm');
        stepFrame();
        player.keyboard('a', 'KeyA', 2, true, false);
        player.keyboard('c', 'KeyC', 2, true, false);
        const afterPaste = player.clipboard_text();
        assert(afterPaste && afterPaste.includes('FretWasm'),
          `expected clipboard after paste to contain FretWasm, got ${JSON.stringify(afterPaste)}`);
        // Also exercise pointer move + click on the canvas.
        player.pointer('mouse', 0, 'pointermove', -1, [48, 120], [4, 0]);
        player.pointer('mouse', 0, 'pointerdown', 0, [48, 120], [0, 0]);
        player.pointer('mouse', 0, 'pointerup', 0, [48, 120], [0, 0]);
        stepFrame();
        return `copied=${JSON.stringify(afterPaste)}`;
      });

      await runCheck('wasm_rtl_preferences_and_hot_reload', async () => {
        const beforePx = Array.from(ctx.getImageData(8, 8, 1, 1).data);
        assert(beforePx[0] === 0x14 && beforePx[1] === 0x18 && beforePx[2] === 0x20 && beforePx[3] === 255,
          `expected #141820 before reload, got rgba(${beforePx.join(',')})`);
        player.preferences('light', true);
        const res = player.reload(SCENE_V2, true);
        assert(Array.isArray(res.diagnostics) && res.diagnostics.length === 0,
          `hot reload V2 failed: ${JSON.stringify(res.diagnostics)}`);
        const { sample } = stepFrame();
        assert(sample.repainted === true, 'hot reload + RTL switch must repaint');
        const afterPx = Array.from(ctx.getImageData(8, 8, 1, 1).data);
        assert(afterPx[0] === 0x1e && afterPx[1] === 0x29 && afterPx[2] === 0x3b && afterPx[3] === 255,
          `expected #1e293b after reload, got rgba(${afterPx.join(',')})`);
        return `bg=rgb(${beforePx.slice(0, 3).join(',')})->rgb(${afterPx.slice(0, 3).join(',')})`;
      });

      let webgpuAdapter = null;
      await runCheck('webgpu_adapter_probe', async () => {
        if (!navigator.gpu || typeof navigator.gpu.requestAdapter !== 'function') {
          return skipped('SKIPPED (no WebGPU adapter)');
        }
        webgpuAdapter = await navigator.gpu.requestAdapter();
        if (!webgpuAdapter) {
          return skipped('SKIPPED (no WebGPU adapter)');
        }
        const info = webgpuAdapter.info || {};
        return `adapter=${info.vendor || 'unknown'} ${info.architecture || 'unknown'}`;
      });

      if (!webgpuAdapter) {
        addSkippedCheck('webgpu_gpu_presenter_render_resize', 'SKIPPED (no WebGPU adapter)');
      } else {
        await runCheck('webgpu_gpu_presenter_render_resize', async () => {
          const browserErrorStart = browserErrors.length;
          const gpuErrorStart = gpuErrors.length;
          const gpuCanvas = document.createElement('canvas');
          gpuCanvas.setAttribute('aria-hidden', 'true');
          document.body.appendChild(gpuCanvas);
          try {
            const gpuPlayer = new WebPlayer(
              new Uint8Array(uiFontBuf),
              new Uint8Array(monoFontBuf),
              'playground',
              false,
            );
            gpuPlayer.window_focus(true);
            gpuPlayer.resize(400, 260, 1.5);
            const responsiveScene = SCENE_V1.replace(
              'width: 400px\n        height: 260px', 'width: 100vw\n        height: 100vh');
            const reload = gpuPlayer.reload(responsiveScene, true);
            assert(Array.isArray(reload.diagnostics) && reload.diagnostics.length === 0,
              `WebGPU scene diagnostics: ${JSON.stringify(reload.diagnostics)}`);
            const gpuPresenter = await GpuPresenter.create(gpuCanvas);
            let gpuTs = 0.0;

            const render = async (width, height, dpr) => {
              gpuPlayer.resize(width, height, dpr);
              gpuTs += 16.0;
              const sample = gpuPlayer.frame(gpuTs);
              assert(sample.repainted === true,
                `resize frame did not repaint at ${width}x${height}@${dpr}`);
              const evidence = await presentGpuFrame(gpuPresenter, gpuPlayer, gpuCanvas);
              const expectedSize = `${width * dpr}x${height * dpr}`;
              assert(evidence.size === expectedSize,
                `expected GPU surface ${expectedSize}, got ${evidence.size}`);
              const expected = [0x14, 0x18, 0x20, 255];
              assert(evidence.pixels.every((byte, index) => Math.abs(byte - expected[index % 4]) <= 1),
                `expected opaque scene background at both GPU canvas corners, got ${evidence.pixels} `
                + `(drawImage=${JSON.stringify(evidence.drawImagePixels)} `
                + `direct=${JSON.stringify(evidence.directPixels)} `
                + `surface=${JSON.stringify(evidence.surfaceDebug)} drawCalls=${evidence.drawCalls})`);
              if (evidence.directPixels) {
                assert(evidence.directPixels.every((byte, index) => Math.abs(byte - expected[index % 4]) <= 1),
                  `direct WebGPU COPY_SRC readback mismatch: got ${evidence.directPixels} `
                  + `(surface=${JSON.stringify(evidence.surfaceDebug)})`);
              }
              return evidence;
            };

            const first = await render(400, 260, 1.5);
            assert(observedGpuDevice, 'GpuPresenter did not expose a configured GPU device');
            await settleGpuWork();
            const resized = await render(280, 180, 2.0);
            await settleGpuWork();
            assertNoNewErrors(browserErrorStart, gpuErrorStart);
            return `first=${first.size}/${first.drawCalls} resized=${resized.size}/${resized.drawCalls} corners=rgba(${resized.pixels.slice(0, 4)}) direct=${resized.directPixels ? 'ok' : 'none'}`;
          } finally {
            gpuCanvas.remove();
          }
        });
      }

      await runCheck('wasm_malformed_blueprint_diagnostic_recovery', async () => {
        const res = player.reload(SCENE_BROKEN, true);
        assert(Array.isArray(res.diagnostics) && res.diagnostics.length > 0,
          'malformed blueprint must report structured diagnostics');
        const { sample } = stepFrame();
        assert(Number.isFinite(sample.tick_cpu_us), 'player must remain healthy after diagnostic error');
        return `diagnostics=${res.diagnostics.length}`;
      });

      report.ok = report.checks.every((c) => c.status === 'pass' || c.status === 'skipped')
        && browserErrors.length === 0
        && gpuErrors.length === 0;
    }

    main()
      .catch((err) => {
        report.ok = false;
        report.error = String(err?.stack || err);
      })
      .finally(async () => {
        try {
          await fetch('/__report', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(report),
          });
        } catch (postErr) {
          console.error('Failed to POST report:', postErr);
        }
      });
  </script>
</body>
</html>
"""


def find_browser(explicit: str | None) -> str | None:
    if explicit:
        return explicit if Path(explicit).exists() or shutil.which(explicit) else None
    env_bin = os.environ.get("CHROME_BIN") or os.environ.get("BROWSER_BIN")
    if env_bin and (Path(env_bin).exists() or shutil.which(env_bin)):
        return env_bin
    for name in ("google-chrome", "google-chrome-stable", "chromium", "chromium-browser", "msedge", "chrome"):
        found = shutil.which(name)
        if found:
            return found
    for candidate in (
        r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
    ):
        if Path(candidate).exists():
            return candidate
    return None


def build_wasm_pkg(out_dir: Path, target_dir: Path, release: bool) -> Path:
    cmd = [
        "cargo",
        "build",
        "--manifest-path",
        str(WASM_CRATE_DIR / "Cargo.toml"),
        "--locked",
        "--lib",
        "--target",
        WASM_TARGET,
    ]
    if release:
        cmd.append("--release")
    env = os.environ.copy()
    env["CARGO_TARGET_DIR"] = str(target_dir)
    print(f"[wasm-e2e] building fret-web-player ({'release' if release else 'dev'})...")
    subprocess.run(cmd, check=True, env=env, cwd=str(ROOT))

    profile_dir = "release" if release else "debug"
    wasm_path = target_dir / WASM_TARGET / profile_dir / "fret_web_player.wasm"
    if not wasm_path.exists():
        raise FileNotFoundError(f"Expected compiled wasm artifact at {wasm_path}")

    pkg_dir = out_dir / "pkg"
    pkg_dir.mkdir(parents=True, exist_ok=True)
    print(f"[wasm-e2e] running wasm-bindgen on {wasm_path.name}...")
    subprocess.run(
        [
            "wasm-bindgen",
            "--target",
            "web",
            "--no-typescript",
            "--out-dir",
            str(pkg_dir),
            str(wasm_path),
        ],
        check=True,
        cwd=str(ROOT),
    )
    return pkg_dir


def browser_gpu_flags(software_gpu: bool | None) -> list[str]:
    if not sys.platform.startswith("linux"):
        return []
    if software_gpu is None:
        software_gpu = bool(os.environ.get("CI")) or not any(
            node.exists() for node in Path("/dev/dri").glob("renderD*")
        )
    flags = ["--enable-unsafe-swiftshader"]
    if software_gpu:
        flags.extend((
            "--use-angle=swiftshader",
            "--use-vulkan=swiftshader",
            "--enable-features=Vulkan",
            "--use-webgpu-adapter=swiftshader",
        ))
    return flags


def run_browser_e2e(
    pkg_dir: Path, browser: str, timeout_s: float, *, software_gpu: bool | None = None
) -> dict:
    done = threading.Event()
    holder: dict[str, dict | None] = {"report": None}

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, format: str, *args: object) -> None:
            return

        def do_GET(self) -> None:
            path = urlsplit(self.path).path
            if path in ("/", "/index.html"):
                body = HARNESS_HTML.encode("utf-8")
                self._send(200, "text/html; charset=utf-8", body)
                return
            if path.startswith("/pkg/"):
                rel = path.removeprefix("/pkg/")
                file_path = (pkg_dir / rel).resolve()
                if file_path.is_file() and file_path.is_relative_to(pkg_dir.resolve()):
                    ctype = (
                        "application/wasm"
                        if file_path.suffix == ".wasm"
                        else "text/javascript; charset=utf-8"
                    )
                    self._send(200, ctype, file_path.read_bytes())
                    return
            if path.startswith("/fonts/"):
                rel = path.removeprefix("/fonts/")
                file_path = (FONTS_DIR / rel).resolve()
                if file_path.is_file() and file_path.is_relative_to(FONTS_DIR.resolve()):
                    self._send(200, "font/ttf", file_path.read_bytes())
                    return
            self._send(404, "text/plain; charset=utf-8", b"Not Found")

        def do_POST(self) -> None:
            if urlsplit(self.path).path != "/__report":
                self._send(404, "text/plain; charset=utf-8", b"Not Found")
                return
            length = int(self.headers.get("Content-Length", "0"))
            raw = self.rfile.read(length)
            try:
                holder["report"] = json.loads(raw.decode("utf-8"))
            except json.JSONDecodeError as exc:
                holder["report"] = {"ok": False, "error": f"invalid JSON report: {exc}", "checks": []}
            self._send(200, "application/json", b'{"received":true}')
            done.set()

        def _send(self, code: int, content_type: str, body: bytes) -> None:
            self.send_response(code)
            self.send_header("Content-Type", content_type)
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            self.wfile.write(body)

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    port = server.server_address[1]
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()

    user_data_dir = Path(tempfile.mkdtemp(prefix="fret-wasm-e2e-profile-"))
    url = f"http://127.0.0.1:{port}/index.html"
    chrome_cmd = [
        browser,
        "--headless=new",
        "--enable-unsafe-webgpu",
        "--no-sandbox",
        "--disable-dev-shm-usage",
        "--disable-extensions",
        "--no-first-run",
        f"--user-data-dir={user_data_dir}",
        "--enable-logging=stderr",
        "--v=0",
        *browser_gpu_flags(software_gpu),
        url,
    ]
    print(f"[wasm-e2e] launching headless browser: {browser}")
    proc = subprocess.Popen(
        chrome_cmd,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.PIPE,
    )
    try:
        finished = done.wait(timeout=timeout_s)
        if not finished:
            raise TimeoutError(f"Headless browser E2E timed out after {timeout_s}s")
    finally:
        proc.terminate()
        try:
            _, stderr = proc.communicate(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
            _, stderr = proc.communicate(timeout=5)
        server.shutdown()
        server.server_close()
        shutil.rmtree(user_data_dir, ignore_errors=True)

    report = holder["report"]
    if report is None:
        snippet = (stderr or b"").decode("utf-8", errors="replace")[-1200:]
        raise RuntimeError(f"Browser exited without posting E2E report. stderr:\n{snippet}")
    if not report.get("ok"):
        snippet = (stderr or b"").decode("utf-8", errors="replace")[-1500:].strip()
        if snippet:
            print(f"[wasm-e2e] browser stderr tail:\n{snippet}", file=sys.stderr)
    return report


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--browser", help="Explicit path to Chromium/Chrome/Edge executable")
    parser.add_argument("--target-dir", help="Cargo target directory for wasm32 build")
    parser.add_argument("--pkg-dir", help="Reuse pre-built wasm-bindgen pkg directory")
    parser.add_argument("--release", action="store_true", help="Build wasm32 in release profile")
    parser.add_argument("--timeout", type=float, default=60.0, help="Browser execution timeout (seconds)")
    parser.add_argument(
        "--software-gpu",
        action=argparse.BooleanOptionalAction,
        help="Use SwiftShader Vulkan on Linux (automatic in CI or without a DRM render node)",
    )
    args = parser.parse_args()

    browser = find_browser(args.browser)
    if not browser:
        print("[wasm-e2e] ERROR: no Chromium/Chrome/Edge executable found (set CHROME_BIN)", file=sys.stderr)
        return 1

    if not args.pkg_dir and not shutil.which("wasm-bindgen"):
        print("[wasm-e2e] ERROR: wasm-bindgen CLI not found on PATH", file=sys.stderr)
        return 1

    scratch = Path(tempfile.mkdtemp(prefix="fret-wasm-e2e-"))
    try:
        if args.pkg_dir:
            pkg_dir = Path(args.pkg_dir)
        else:
            default_target = Path(os.environ.get("CARGO_TARGET_DIR", str(scratch / "target")))
            target_dir = Path(args.target_dir) if args.target_dir else default_target
            pkg_dir = build_wasm_pkg(scratch, target_dir, args.release)

        started = time.monotonic()
        report = run_browser_e2e(pkg_dir, browser, args.timeout, software_gpu=args.software_gpu)
        elapsed = time.monotonic() - started
    finally:
        shutil.rmtree(scratch, ignore_errors=True)

    print(f"[wasm-e2e] browser={report.get('userAgent', 'unknown')} ({elapsed:.2f}s)")
    for check in report.get("checks", []):
        tag = {"pass": "PASS", "skipped": "SKIPPED", "fail": "FAIL"}.get(
            check["status"], check["status"].upper()
        )
        print(f"  [{tag}] {check['name']} ({check['ms']}ms) {check.get('detail', '')}")

    if not report.get("ok"):
        for category in ("browser_errors", "gpu_errors"):
            errors = report.get(category) or []
            if errors:
                print(f"[wasm-e2e] {category}: {json.dumps(errors, ensure_ascii=False)}", file=sys.stderr)
        if report.get("error"):
            print(f"[wasm-e2e] ERROR: {report['error']}", file=sys.stderr)
        return 1

    checks = report.get("checks", [])
    skipped = sum(check["status"] == "skipped" for check in checks)
    passed = len(checks) - skipped
    suffix = f" ({skipped} skipped)" if skipped else ""
    print(f"[wasm-e2e] all {passed} real browser WASM E2E checks passed{suffix}.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
