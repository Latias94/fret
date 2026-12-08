#!/usr/bin/env python3
"""Build and run independent consumers of the unpacked Fret .crate archives."""

from __future__ import annotations

import argparse
from concurrent.futures import ThreadPoolExecutor, TimeoutError as ReadTimeout
import json
import os
from pathlib import Path, PurePosixPath
import shutil
import subprocess
import sys
import tarfile
import tempfile
from time import monotonic

from check_package import workspace_members

KITS = {"fret-bindgen", "fret-cli", "fret-datetime", "fret-dockspace", "fret-game", "fret-graph", "fret-grid", "fret-lsp", "fret-table", "fret-test", "fret-timeline", "fret-tooling", "fret-ui-assets"}
DIRECT_DEPS = ("fret-base", "fret-core", "fret-data", "fret-dockspace", "fret-grid", "fret-host", "fret-table", "fret-test", "fret-ui-assets")
ACTIONS = {
    "app": {
        "FretUiAppCommandExportJpeg", "FretUiAppCommandExportPng", "GalleryApply",
        "GalleryConfirmApply", "GalleryConfirmCancel", "GalleryConfirmOpen",
        "GalleryExport", "GalleryExportCancel", "GalleryExportConfirm", "GalleryMenuSelect",
        "GalleryMotionPlay", "GalleryMotionReverse", "GalleryMotionSample", "GalleryMotionStep",
        "GalleryPasswordSubmit", "GalleryToastPreview",
        "ShowcasePaletteDismiss", "ShowcasePaletteOpen", "ShowcasePalettePick",
    },
    "studio": {
        "FretUiStudioAssetChoose", "FretUiStudioAssetsSelect", "FretUiStudioColorEdit",
        "FretUiStudioConsoleClear", "FretUiStudioDockClose", "FretUiStudioOutlinerRename",
        "FretUiStudioPropertyCopy", "FretUiStudioPropertyKeyframe", "FretUiStudioPropertyReset",
        "FretUiStudioToolsActivate",
    },
}


def unpack(path: Path, destination: Path) -> Path:
    root = PurePosixPath(path.stem)
    package = destination / root
    with tarfile.open(path, "r:gz") as archive:
        for member in archive:
            name = PurePosixPath(member.name)
            if not name.is_relative_to(root) or ".." in name.parts or any(c in member.name for c in "\\:"):
                raise ValueError(f"{path.name}: unsafe member {member.name!r}")
            target = destination / name
            if member.isdir():
                target.mkdir(parents=True, exist_ok=True)
            elif member.isfile() and name != root:
                target.parent.mkdir(parents=True, exist_ok=True)
                with archive.extractfile(member) as source, target.open("xb") as output:
                    shutil.copyfileobj(source, output)
            else:
                raise ValueError(f"{path.name}: expected a regular file or directory: {member.name}")
    return package


def workspace(root: Path, core: Path, kits: Path) -> None:
    companion_packages = [
        package for package in workspace_members("kits/Cargo.toml") if package["name"] in KITS
    ]
    manifests = [(core, workspace_members("Cargo.toml")), (kits, companion_packages)]
    packages = {}
    for archive_dir, members in manifests:
        for pkg in members:
            name, version = pkg["name"], pkg["version"]
            path = unpack(archive_dir / f"{name}-{version}.crate", root / "unpacked")
            packages[name] = (version, path.relative_to(root).as_posix())

    members = [path for _, path in packages.values()]
    dependencies = []
    for name in DIRECT_DEPS:
        features = ', features = ["hot-reload"]' if name == "fret-host" else ""
        dependencies.append(f'{name} = {{ version = "={packages[name][0]}", default-features = false{features} }}')
    patches = [f'{name} = {{ path = {json.dumps(path)} }}' for name, (_, path) in sorted(packages.items())]
    patches.extend([
        'dockspace = { git = "https://github.com/Latias94/dockspace.git", branch = "main" }',
        'dockspace_chrome = { git = "https://github.com/Latias94/dockspace.git", branch = "main" }',
    ])
    (root / "Cargo.toml").write_text("\n".join([
        '[package]', 'name = "fret-packaged-smoke"', 'version = "0.0.0"', 'edition = "2024"',
        '[workspace]', 'resolver = "2"', f"members = {json.dumps(members)}",
        '[profile.dev]', 'debug = 0',
        '[dependencies]', *dependencies, '[patch.crates-io]', *patches, '',
    ]), encoding="utf-8")
    host_lock = root / packages["fret-host"][1] / "Cargo.lock"
    shutil.copyfile(host_lock, root / "Cargo.lock")
    shutil.copytree(Path(__file__).with_name("packaged_smoke"), root / "src" / "bin")


def smoke(root: Path, mode: str) -> None:
    target_dir = root / os.environ.get("CARGO_TARGET_DIR", "target")

    def cargo(*args: str, capture: bool = False, stdin: str | bytes | None = None) -> str | None:
        command, *arguments = args
        result = subprocess.run(
            ["cargo", command, "--target-dir", target_dir, *arguments],
            cwd=root, check=True, text=not isinstance(stdin, bytes), stdout=subprocess.PIPE if capture else None,
            input=stdin,
        )
        return result.stdout.decode("utf-8") if isinstance(result.stdout, bytes) else result.stdout

    assert not (root / "registries").exists()
    cargo("check", "-p", "fret-host", "-p", "fret-tooling")
    docs = cargo("run", "--quiet", "-p", "fret-cli", "--bin", "fret", "--", "docs", "select", capture=True)
    if not docs or "data-active" not in docs or "Minimal Skin" not in docs:
        raise ValueError("packaged CLI could not query the shared control schema")
    with tempfile.TemporaryDirectory(prefix="docs-", dir=root) as sandbox:
        blocks = docs.split("## Minimal Skin", 1)[1].split("```fret\n")[1:]
        if not blocks:
            raise ValueError("packaged CLI docs did not include a Fret example")
        for index, block in enumerate(blocks):
            source, close, _ = block.partition("```")
            if not close or not source.startswith("@fret(1)\n"):
                raise ValueError("packaged CLI docs contain an invalid Fret code block")
            example = Path(sandbox) / f"example-{index}.fret"
            example.write_text(source, encoding="utf-8")
            cargo("run", "--quiet", "-p", "fret-cli", "--bin", "fret", "--", "check", str(example))
    cargo("build", "-p", "fret-lsp", "--bin", "fret-lsp")
    executable = "fret-lsp.exe" if os.name == "nt" else "fret-lsp"
    verify_lsp(target_dir / "debug" / executable, root)
    print("Packaged fret-lsp stdio smoke passed", flush=True)
    with tempfile.TemporaryDirectory(prefix="mcp-", dir=root) as sandbox:
        project = Path(sandbox)
        entry = project / "entry.fret"
        source = '@fret(1)\nstate caption: String = "Original"\ntemplate Main { text(caption) { aria-label: caption } }\n'
        entry.write_text(source, encoding="utf-8")
        baseline_report = cargo(
            "run", "--quiet", "-p", "fret-cli", "--bin", "fret", "--",
            "patch", str(entry), "--root", str(project), "--format=json", capture=True,
        )
        baseline = json.loads(baseline_report or "{}")["baseline"]
        responses = cargo(
            "run", "--quiet", "-p", "fret-cli", "--bin", "fret", "--",
            "mcp", "--workspace", str(project), "--allow-add", capture=True,
            stdin=mcp_requests(root / "Cargo.toml", baseline),
        )
        verify_mcp(responses or "")
        if entry.read_text(encoding="utf-8") != source:
            raise ValueError("packaged MCP patched the entry on disk")
    cargo("test", "-p", "fret-data", "-p", "fret-grid", "--lib")
    if mode != "fs-only":
        cargo("run", "--bin", "builtin")
        for registry, expected in ACTIONS.items():
            code = cargo("run", "--quiet", "-p", "fret-cli", "--bin", "fret", "--", "bindgen",
                         "--builtin", "--entry", "Gallery", f"@fret-ui/{registry}/gallery.fret", capture=True)
            _, marker, tail = code.partition("pub enum Action {\n")
            if not marker:
                raise ValueError(f"{registry} Gallery is missing its Action enum")
            variants = [line.strip().removesuffix(",").split("(", 1)[0] for line in tail.split("\n}", 1)[0].splitlines()]
            if sorted(variants) != sorted(expected):
                raise ValueError(f"{registry} Gallery Action enum: expected {sorted(expected)}, got {variants}")
            print(f"Verified {registry} Gallery action enum ({len(variants)} variants)", flush=True)
    if mode == "builtin-only":
        cargo("build", "--bin", "fs_overlay")
    else:
        cargo("run", "--bin", "fs_overlay")


def verify_lsp(binary: Path, root: Path) -> None:
    deadline = monotonic() + 15
    with ThreadPoolExecutor(max_workers=1) as reader, subprocess.Popen(
        [binary], cwd=root, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
    ) as server:
        def send(method: str, **fields) -> None:
            body = json.dumps({"jsonrpc": "2.0", "method": method, **fields}).encode("utf-8")
            server.stdin.write(f"Content-Length: {len(body)}\r\n\r\n".encode("ascii") + body)
            server.stdin.flush()

        def read() -> dict:
            header = server.stdout.readline()
            name, _, value = header.partition(b":")
            if name.lower() != b"content-length" or server.stdout.readline() != b"\r\n":
                raise ValueError(f"packaged LSP returned an invalid frame header: {header!r}")
            size = int(value)
            return json.loads(server.stdout.read(size))

        def response() -> dict:
            return reader.submit(read).result(timeout=max(0, deadline - monotonic()))

        try:
            send("initialize", id=1, params={"capabilities": {}})
            initialized = response()
            result = initialized.get("result", {})
            if (initialized.get("id") != 1
                    or result.get("serverInfo", {}).get("name") != "fret-lsp"
                    or result.get("capabilities", {}).get("positionEncoding") != "utf-16"):
                raise ValueError(f"packaged LSP did not initialize: {initialized}")
            send("initialized", params={})
            send("shutdown", id=2)
            shutdown = response()
            if shutdown != {"jsonrpc": "2.0", "id": 2, "result": None}:
                raise ValueError(f"packaged LSP did not shut down: {shutdown}")
            send("exit")
            status = server.wait(timeout=max(0, deadline - monotonic()))
            if status != 0:
                raise ValueError(f"packaged LSP exited with status {status}")
        except (ReadTimeout, subprocess.TimeoutExpired) as error:
            raise ValueError("packaged LSP lifecycle exceeded 15 seconds") from error
        finally:
            if server.poll() is None:
                server.kill()


def mcp_requests(outside: Path, baseline: str) -> str:
    tools = [
        ("check", {"path": "entry.fret"}),
        ("docs", {"symbol": "select"}),
        ("patch_sandbox", {"entry": "entry.fret", "ops": {
            "protocol": 2, "baseline": baseline, "ops": [{
                "op": "UpdateState",
                "target": {"document": "entry.fret", "owner": "$module", "kind": "module"},
                "name": "caption",
                "expect": {"presence": "present", "declaration": 'state caption: String = "Original"'},
                "replacement": 'state caption: String = "Packaged preview"',
            }],
        }}),
        ("preview_check", {"entry": "entry.fret"}),
        ("add", {"recipe": "@fret-ui/icons"}),
        ("check", {"path": str(outside)}),
    ]
    requests = [
        {"id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}},
        {"method": "notifications/initialized"},
        {"id": 2, "method": "tools/list"},
    ]
    requests.extend(
        {"id": index, "method": "tools/call", "params": {"name": name, "arguments": args}}
        for index, (name, args) in enumerate(tools, start=3)
    )
    return "".join(json.dumps({"jsonrpc": "2.0", **request}) + "\n" for request in requests)


def verify_mcp(stdout: str) -> None:
    responses = [json.loads(line) for line in stdout.splitlines()]
    if [(response.get("jsonrpc"), response.get("id")) for response in responses] != [
        ("2.0", index) for index in range(1, 9)
    ]:
        raise ValueError(f"packaged MCP returned unexpected JSON-RPC responses: {stdout}")
    init, listing, check, docs, patch, preview, add, outside = [response.get("result", {}) for response in responses]
    if init.get("protocolVersion") != "2025-06-18" or init.get("serverInfo", {}).get("name") != "fret":
        raise ValueError(f"packaged MCP failed to initialize: {init}")
    if {tool["name"] for tool in listing.get("tools", [])} != {
        "check", "docs", "patch_sandbox", "preview_check", "add",
        "fret_context_pack", "fret_apply_and_verify", "fret_fixes", "fret_stress",
    }:
        raise ValueError(f"packaged MCP returned the wrong tools: {listing}")

    def content(result: dict) -> dict:
        if result.get("isError") is not False:
            raise ValueError(f"packaged MCP tool failed: {result}")
        return result.get("structuredContent", {})

    if (content(check).get("success") is not True
            or "data-active" not in content(docs).get("text", "")
            or content(patch).get("status") != "sandboxed"
            or content(add).get("entry") != "ui/fret-ui/icons/index.fret"):
        raise ValueError("packaged MCP check, docs, patch_sandbox, or add returned unexpected content")
    checked = content(preview)
    if checked.get("phases", {}).get("semantics") != "passed" or not any(
        node.get("name") == "Packaged preview" for node in checked.get("semantics", {}).values()
    ):
        raise ValueError(f"packaged MCP preview did not use the draft: {checked}")
    if outside.get("isError") is not True or "outside workspace" not in outside.get("structuredContent", {}).get("error", ""):
        raise ValueError(f"packaged MCP did not reject an out-of-workspace path: {outside}")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive_dir", type=lambda path: Path(path).resolve())
    parser.add_argument("kits_archive_dir", type=lambda path: Path(path).resolve())
    parser.add_argument("--scratch-dir", type=Path, default=Path(tempfile.gettempdir()))
    parser.add_argument("--mode", choices=("all", "builtin-only", "fs-only"), default="all")
    args = parser.parse_args()
    try:
        args.scratch_dir.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(prefix="fret-package-smoke-", dir=args.scratch_dir) as sandbox:
            root = Path(sandbox).resolve()
            workspace(root, args.archive_dir, args.kits_archive_dir)
            smoke(root, args.mode)
    except (OSError, ValueError, EOFError, tarfile.TarError, subprocess.CalledProcessError) as error:
        print(f"Packaged Fret smoke failed: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
