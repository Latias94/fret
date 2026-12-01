"""Run the sandbox's browser WebGPU acceptance at both physical pixel densities.

Requires Python Playwright and a WebGPU-capable Chromium. Serve the built example
from the repository root before running this script.
"""

import argparse
import json
import sys

from playwright.sync_api import sync_playwright


def verify_pointer(page, report):
    canvas = page.locator("canvas")
    canvas.evaluate("c => c.addEventListener('pointerdown', e => window.probePointer = e.pointerId)")
    rect = canvas.bounding_box()
    px, py = report["visible"]["point"]
    x = rect["x"] + (px + 0.5) / report["dpr"]
    y = rect["y"] + (py + 0.5) / report["dpr"]
    ready = report["visible"]["panel"]
    counts = [0] * 7

    def expect_events(gesture, expected):
        nonlocal counts
        current = page.evaluate("() => window.readSandboxPointerCounts()")
        delta = [after - before for after, before in zip(current, counts)]
        if delta != expected:
            raise RuntimeError(f"{gesture} routed unexpected down/up/cancel/click counts: {delta}")
        counts = current

    def press(at_x, at_y):
        page.mouse.move(at_x, at_y)
        page.mouse.down()
        if not canvas.evaluate("c => c.hasPointerCapture(window.probePointer)"):
            raise RuntimeError("Browser did not capture the pointer on press")

    def expect_ready(gesture):
        if page.evaluate("() => window.readSandboxPanel()") != ready:
            raise RuntimeError(f"{gesture} activated the world button")

    press(2, 2)
    page.mouse.move(x, y)
    page.mouse.up()
    expect_ready("Scene press dragged onto the panel")
    expect_events("Scene press dragged onto the panel", [1, 1, 0, 0, 0, 0, 0])

    press(x, y)
    page.mouse.move(x, rect["y"] + rect["height"] + 10)
    page.mouse.up()
    expect_ready("Panel press released outside the canvas")
    expect_events("Panel press released outside the canvas", [0, 0, 0, 1, 1, 0, 0])

    press(x, y)
    page.mouse.move(x + 2, y)  # Let the browser apply its pending pointer capture.
    canvas.evaluate("c => c.releasePointerCapture(window.probePointer)")
    page.mouse.move(x + 1, y)
    page.mouse.up()
    expect_ready("Lost pointer capture")
    expect_events("Lost pointer capture", [0, 0, 0, 1, 0, 1, 0])

    page.mouse.click(x, y)
    paused = page.evaluate("() => window.readSandboxPanel()")
    if paused[0] <= paused[1] or paused == ready:
        raise RuntimeError(f"A fresh panel click failed to pause rotation: {paused}")
    expect_events("Fresh world click", [0, 0, 0, 1, 1, 0, 1])
    page.mouse.click(x, y)
    if page.evaluate("() => window.readSandboxPanel()") != ready:
        raise RuntimeError("Second panel click did not restore the original fill")
    expect_events("Second world click", [0, 0, 0, 1, 1, 0, 1])

    def move_buttons(buttons, button):
        canvas.dispatch_event("pointermove", {
            "pointerId": page.evaluate("window.probePointer"), "pointerType": "mouse",
            "clientX": 2, "clientY": 2, "buttons": buttons, "button": button,
        })

    press(2, 2)
    move_buttons(7, 2)  # Both secondary and middle changed while primary retained capture.
    move_buttons(1, 2)
    page.mouse.up()
    expect_events("Simultaneous changed buttons", [3, 3, 0, 0, 0, 0, 0])

    press(2, 2)
    canvas.evaluate("c => c.style.height = '0px'")
    move_buttons(1, -1)
    if canvas.evaluate("c => c.hasPointerCapture(window.probePointer)"):
        raise RuntimeError("A zero-height canvas retained pointer capture")
    canvas.evaluate("c => c.style.height = ''")
    page.mouse.up()
    expect_events("Zero-height canvas", [1, 0, 1, 0, 0, 0, 0])
    return counts


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--url", default="http://127.0.0.1:8000/examples/embedded_3d_sandbox.html")
    parser.add_argument("--executable", help="Path to a WebGPU-capable Chrome/Chromium executable")
    parser.add_argument("--headed", action="store_true")
    args = parser.parse_args()
    chromium_args = ["--enable-unsafe-webgpu"]
    if sys.platform == "darwin":
        chromium_args += ["--enable-gpu", "--use-angle=metal", "--disable-software-rasterizer"]
    with sync_playwright() as playwright:
        browser = playwright.chromium.launch(
            executable_path=args.executable, channel=None if args.executable else "chromium",
            headless=not args.headed, args=chromium_args,
        )
        try:
            for dpr in (1, 2):
                context = browser.new_context(viewport={"width": 960, "height": 648}, device_scale_factor=dpr)
                try:
                    page = context.new_page()
                    errors = []
                    page.on("pageerror", lambda error: errors.append(str(error)))
                    page.goto(args.url + "?probe=1")
                    status = page.locator("#status[data-result]")
                    status.wait_for(timeout=120_000)
                    if errors or status.get_attribute("data-result") != "passed":
                        raise RuntimeError(f"DPR {dpr}: {status.inner_text()}\n" + "\n".join(errors))
                    result = status.get_attribute("data-report")
                    report = json.loads(result)
                    if report["dpr"] != dpr or report["size"] != [960 * dpr, 600 * dpr]:
                        raise RuntimeError(f"Unexpected canvas geometry: {result}")
                    report["pointer_counts"] = verify_pointer(page, report)
                    if errors:
                        raise RuntimeError("\n".join(errors))
                    print(json.dumps(report), flush=True)
                finally:
                    context.close()
        finally:
            browser.close()


if __name__ == "__main__":
    main()
