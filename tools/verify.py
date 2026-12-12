#!/usr/bin/env python3
"""Run Fret's local verification presets using the commands from CI."""

import argparse
import os
import shlex
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
KITS = ("--manifest-path", "kits/Cargo.toml")
FUZZ = ("--manifest-path", "fuzz/Cargo.toml")
TEST = ("cargo", "test", "--locked")
CHECK = ("cargo", "check", "--locked")
CLIPPY = ("cargo", "clippy", "--locked")
DENY_WARNINGS = ("--", "-D", "warnings")
WASM = ("--target", "wasm32-unknown-unknown")

WASM_CHECKS = (
    (*CHECK, *WASM, "-p", "fret-syntax", "-p", "fret-loader", "-p", "fret-compiler", "-p", "fret-render",
     "-p", "fret-core", "-p", "fret-cpu", "-p", "fret-data", "-p", "fret-base", "-p", "fret-canvas",
     "-p", "fret-inspector", "-p", "fret-devtools", "-p", "fret-wgpu", "-p", "fret-a11y", "-p", "fret-driver"),
    (*CHECK, *WASM, "-p", "fret-wgpu", "--features", "vello"),
    (*CHECK, *WASM, "-p", "fret-wgpu", "--example", "embedded_3d_sandbox"),
    (*CHECK, *KITS, *WASM, "-p", "fret-datetime", "-p", "fret-dockspace", "-p", "fret-game", "-p", "fret-graph",
     "-p", "fret-table", "-p", "fret-timeline", "-p", "fret-grid", "-p", "fret-fluent", "-p", "fret-tooling",
     "-p", "fret-ui-assets"),
    (*CHECK, *KITS, *WASM, "-p", "fret-game", "--features", "graph"),
    (*CHECK, "--manifest-path", "site/wasm-demos/Cargo.toml", *WASM, "--all-targets"),
)

LINT_CHECKS = (
    (*CLIPPY, "--workspace", "--all-targets", *DENY_WARNINGS),
    (*CLIPPY, "-p", "fret-wgpu", "--all-targets", "--features", "vello", *DENY_WARNINGS),
    (*CLIPPY, "-p", "fret-host", "--all-targets", "--features", "vello", *DENY_WARNINGS),
    (*CLIPPY, "-p", "fret-core", "--features", "complex-scripts", *DENY_WARNINGS),
    (*CLIPPY, "-p", "fret-host", "--features", "complex-scripts", *DENY_WARNINGS),
    (*CLIPPY, *KITS, "--workspace", "--all-targets", *DENY_WARNINGS),
    (*CLIPPY, *FUZZ, "--all-targets", *DENY_WARNINGS),
    (*CHECK, *FUZZ, "--features", "fuzzing", "--bins"),
    (*CHECK, *KITS, "-p", "fret-cli", "--features", "gpu"),
    (*CHECK, "-p", "fret-host", "--no-default-features"),
)

GPU_CHECKS = (
    (*TEST, "-p", "fret-wgpu", "--test", "pixel_tests"),
    (*TEST, "-p", "fret-wgpu", "--features", "vello", "--test", "vello_layer"),
    (*TEST, "-p", "fret-driver", "--lib"),
    (*TEST, "-p", "fret-wgpu", "--test", "wave5c_upload_scroll", "--test", "wave6_plan15a",
     "--test", "wave6_plan15c_wesl"),
    (*TEST, *KITS, "-p", "fret-ui-assets", "--features", "registry-goldens",
     "--test", "pixel_goldens", "--test", "dynamic_state_goldens", "--test", "w2b_kit_goldens",
     "--", "--nocapture"),
    (*TEST, *KITS, "-p", "fret-test", "--features", "golden",
     "--test", "golden", "--test", "external_widget", "--test", "stress_helios_breach",
     "--", "--nocapture"),
    (*TEST, *KITS, "-p", "fret-test", "--features", "golden", "--test", "suite",
     "--", "--ignored", "--exact", "stress_phantom_stage::phantom_stage_headless_pixels_show_the_slot_and_copy_boundary",
     "stress_pie_chaos::play_in_editor_preserves_gpu_glyph_residency"),
    (*TEST, *KITS, "-p", "fret-ui-assets", "--features", "registry-goldens", "--test", "registries",
     "--", "--nocapture"),
    (*TEST, *KITS, "-p", "fret-cli", "--features", "gpu", "--test", "preview",
     "phantom_renders_offscreen_around_the_unavailable_host_render_slot", "--", "--exact"),
)


def boundary_python() -> str:
    # The launcher supports Python 3.9+, and the boundary checker reads TOML with tomllib.
    if sys.version_info >= (3, 11):
        return sys.executable
    for name in ("python3", "python", "python3.14", "python3.13", "python3.12", "python3.11"):
        executable = shutil.which(name)
        if executable and subprocess.run(
            [executable, "-B", "-c", "import tomllib"], capture_output=True,
        ).returncode == 0:
            return executable
    raise RuntimeError("The crate boundary checks require a Python 3.11+ interpreter on PATH.")


def fast_checks() -> tuple[tuple[str, ...], ...]:
    python = boundary_python()
    return (
        ("cargo", "fmt", "--all", "--", "--check"),
        ("cargo", "fmt", *KITS, "--all", "--", "--check"),
        ("cargo", "fmt", *FUZZ, "--all", "--", "--check"),
        (python, "tools/check_boundaries.py"),
        (python, "-m", "unittest", "tools/test_check_boundaries.py"),
        (python, "tools/check_docs.py"),
    )


def native_checks() -> tuple[tuple[str, ...], ...]:
    nextest = shutil.which("cargo-nextest") is not None
    runner = ("cargo", "nextest", "run", "--locked") if nextest else TEST
    suites = runner if nextest else (*runner, "--tests")
    return (
        (*suites, "--workspace", "--exclude", "fret-wgpu"),
        (*suites, "-p", "fret-core", "--features", "complex-scripts"),
        (*runner, "-p", "fret-wgpu", "--lib"),
        (*TEST, "--doc", "--workspace"),
        (*TEST, "--no-run", "-p", "fret-wgpu", "--features", "vello"),
        (*suites, *KITS, "--workspace"),
        (*TEST, *KITS, "-p", "fret-lsp", "--test", "stdio"),
        (*runner, *KITS, "-p", "fret-test", "--features", "stateful", "--test", "stateful_t1"),
        (*TEST, "--doc", *KITS, "--workspace"),
        (*TEST, *FUZZ, "--test", "corpus"),
    )


def run(command: tuple[str, ...], **overrides: str) -> None:
    print(f"+ {shlex.join(command)}", flush=True)
    env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1", **overrides}
    subprocess.run(command, cwd=ROOT, env=env, check=True)


def run_checks(commands: tuple[tuple[str, ...], ...]) -> None:
    for command in commands:
        run(command)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    presets = parser.add_mutually_exclusive_group()
    for name, help_text in (
        ("fast", "Check formatting, crate boundaries and docs links (default)."),
        ("full", "Run fast checks, native root/kits/fuzz tests and wasm32 checks."),
        ("gpu", "Run the real-adapter GPU checks from CI."),
        ("pre-push", "Run full checks, Clippy and warning-free Rustdoc."),
    ):
        presets.add_argument(f"--{name}", dest="preset", action="store_const", const=name, help=help_text)
    parser.set_defaults(preset="fast")
    preset = parser.parse_args().preset

    try:
        if preset == "gpu":
            run_checks(GPU_CHECKS)
        else:
            run_checks(fast_checks())
            if preset in ("full", "pre-push"):
                run_checks(native_checks())
                run_checks(WASM_CHECKS)
            if preset == "pre-push":
                run_checks(LINT_CHECKS)
                run(("cargo", "doc", "--locked", "--workspace", "--no-deps"), RUSTDOCFLAGS="-D warnings")
    except subprocess.CalledProcessError as error:
        return error.returncode if error.returncode > 0 else 128 - error.returncode
    except (OSError, RuntimeError) as error:
        print(error, file=sys.stderr)
        return 1
    except KeyboardInterrupt:
        return 130
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
