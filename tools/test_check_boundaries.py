"""Regression checks for boundary diagnostics and Cargo resolution."""

import json
import os
import subprocess
import sys
import unittest
from contextlib import redirect_stderr, redirect_stdout
from io import StringIO
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import check_boundaries


class FloatingBoundaryTests(unittest.TestCase):
    def test_only_production_controls_must_use_floating(self):
        base = check_boundaries.ROOT / "crates" / "fret-base" / "src"
        sources = {
            base / "controls" / "menu.rs": '''
fn present() {
    fret_core::behaviors::Layer /* comment */ :: new(root, kind);
    tree . open_layer(surface, layer);
    UiTree::open_layer_for_seat(tree, surface, layer, seat);
    tree.r#open_presentation(request);
    tree.open_layer_with_command_context(surface, layer, context);
    UiTree::open_portal_overlay_for_seat(tree, host, layer, anchor, seat);
    tree.replace_presentation(opening, request);
    tree.open_portal_overlay(host, layer, anchor);
    floating.present(tree, request);
    let label = "tree.open_layer(surface, layer)";
}
#[cfg(test)]
mod fixture;
#[cfg(all(test, feature = "gpu"))]
fn test_open() { tree.open_presentation(request); }
''',
            base / "controls" / "menu" / "fixture.rs": "fn make() { tree.open_layer(surface, layer); }",
            base / "overlay.rs": "fn open() { tree.open_presentation(request); }",
        }
        errors = []
        check_boundaries.check_base_floating(sources, errors)
        self.assertEqual([message.split(":")[1:3] for message in errors], [
            ["3", " Layer"], ["4", " open_layer; use BaseRuntime's floating subsystem"],
            ["5", " open_layer_for_seat; use BaseRuntime's floating subsystem"],
            ["6", " open_presentation; use BaseRuntime's floating subsystem"],
            ["7", " open_layer_with_command_context; use BaseRuntime's floating subsystem"],
            ["8", " open_portal_overlay_for_seat; use BaseRuntime's floating subsystem"],
            ["9", " replace_presentation; use BaseRuntime's floating subsystem"],
            ["10", " open_portal_overlay; use BaseRuntime's floating subsystem"],
        ])
        self.assertTrue(all("src/controls/menu.rs" in message for message in errors))


class SatelliteBoundaryTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(TemporaryDirectory()))
        self.enterContext(patch.object(check_boundaries, "ROOT", self.root))

    def write(self, relative, source):
        path = self.root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(source, encoding="utf-8")
        return path

    def test_legacy_artifact_discovery_covers_satellites_and_skips_generated_files(self):
        paths = (
            "registries/package/main.fret", "examples/demo/main.rs", "site/demos/demo.mjs",
            "benches/package/Cargo.toml", "editors/grammar/queries/highlights.scm",
            "fuzz/fuzz_targets/parse.rs", ".agents/skills/demo/SKILL.md",
        )
        retired_magic = "FRETB" + "2"
        expected = {self.write(path, retired_magic) for path in paths}
        for ignored in (
            "benches/target/generated.rs", "site/node_modules/package/index.js",
            "site/dist/bundled.js", "tools/check_boundaries.py", "tools/test_check_boundaries.py",
        ):
            self.write(ignored, retired_magic)

        sources = check_boundaries.collect_legacy_sources()
        self.assertEqual(set(sources), expected)
        errors = []
        check_boundaries.check_no_legacy_artifacts(sources, errors)
        self.assertEqual(len(errors), len(paths), errors)

    def test_v1_dsl_markers_cover_shipped_sources_and_embedded_rust(self):
        self.write("registries/package/main.fret", "@fret(1)\nexport template Main {}\n")
        self.write("registries/package/fret.toml", '[dependencies]\n"@fret-ui/app" = "1"\n')
        self.write("examples/demo/main.rs", 'const SOURCE: &str = r##"@fret(1)\nstyle (.old) {}\n"##;\n')
        self.write("site/demos/demo/preset.fret", "layer base {}\n@style-facts\n")
        self.write("site/demos/demo/source.mjs", "const source = `@fret(1)\ntext($(label))`;\n")
        self.write("kits/fret-ui-assets/assets/package/main.fret", "@fret(1)\ntext($(label))\n")
        self.write("site/wasm-demos/src/skipped.fret", "template OutsideCheckedRoots {}\n")
        self.write("examples/README.md", "Run `$(command)` from the example directory.\n")
        self.write("examples/macro.rs", "macro_rules! list { ($($item:expr),*) => { [$($item),*] }; }\n")
        self.write(
            "examples/current.fret",
            '@fret(1)\nimport { AppTokens } from "@fret_ui/app"\n'
            'export component Main() { text("Hello", color: $AppTokens.text.primary) }\n',
        )

        errors = []
        check_boundaries.check_no_legacy_dsl(check_boundaries.collect_legacy_sources(), errors)
        self.assertEqual([error.split(": ", 1)[0] for error in errors], [
            "examples/demo/main.rs:2",
            "kits/fret-ui-assets/assets/package/main.fret:2",
            "registries/package/fret.toml:2",
            "registries/package/main.fret:2",
            "site/demos/demo/preset.fret:1",
            "site/demos/demo/preset.fret:2",
            "site/demos/demo/source.mjs:2",
        ])
        markers = ("style (", "$(", "@fret-ui/", "template", "layer base", "@style-facts", "$(")
        for error, marker in zip(errors, markers):
            self.assertIn(f"forbidden v0 DSL marker {marker!r}", error)

    def test_taffy_encapsulation_checks_satellite_targets_and_manifests(self):
        self.write(
            "Cargo.toml",
            '[workspace.dependencies]\ntaffy = { version = "0.16", default-features = false }\n',
        )
        self.write("crates/fret-core/Cargo.toml", "[dependencies]\ntaffy.workspace = true\n")
        self.write("crates/fret-core/tests/layout.rs", "use taffy::Layout;\n")
        self.write("examples/target/generated.rs", "use taffy::Layout;\n")
        self.write("examples/demo/tests/example.rs", "#![cfg(test)]\nuse taffy::Layout;\n")

        targets = (
            "benches/demo/benches/grid.rs", "examples/nested/demo/src/main.rs",
            "fuzz/fuzz_targets/layout.rs", "site/wasm-demos/build.rs",
        )
        for path in targets:
            self.write(path, "// Production target.\nuse {taffy as solver};\n")
        manifests = (
            "benches/demo/Cargo.toml", "examples/nested/demo/Cargo.toml",
            "fuzz/Cargo.toml", "site/wasm-demos/Cargo.toml",
        )
        for path in manifests:
            self.write(path, '[target."cfg(unix)".build-dependencies]\nsolver = { package = "taffy", version = "0.16" }\n')

        errors = []
        check_boundaries.check_taffy_workspace(errors)
        self.assertEqual(len(errors), len(targets) + len(manifests), errors)
        for path in targets:
            self.assertIn(f"{path}:2: taffy must remain encapsulated inside crates/fret-core", errors)
        for path in manifests:
            self.assertIn(
                f"{path} (target.cfg(unix).build-dependencies.solver): direct taffy dependency is allowed only inside crates/fret-core",
                errors,
            )


class BoundaryReportTests(unittest.TestCase):
    workspaces = {
        "Cargo.toml": check_boundaries.ALLOWED_INTERNAL_DEPS,
        "kits/Cargo.toml": check_boundaries.KIT_DEPS,
        "fuzz/Cargo.toml": {"fret-fuzz": set()},
    }

    def report(
        self, dependencies=None, resolved=None, manifests=None, package_paths=None, trees=None,
        *, offline="false", cargo_errors=None,
    ):
        dependencies = dependencies or {}
        resolved = resolved or {}
        manifests = manifests or {}
        package_paths = package_paths or {}
        trees = trees or {}
        cargo_errors = cargo_errors or {}
        commands = []

        def package(name, manifest):
            paths = {
                "Cargo.toml": f"crates/{name}/Cargo.toml",
                "kits/Cargo.toml": f"kits/{name}/Cargo.toml",
                "fuzz/Cargo.toml": manifest,
                "examples/settings-starter/Cargo.toml": manifest,
            }
            return {
                "id": name,
                "name": name,
                "manifest_path": str(check_boundaries.ROOT / package_paths.get((manifest, name), paths[manifest])),
                "targets": [],
                "dependencies": dependencies.get((manifest, name), dependencies.get(name, [])),
            }

        def check_output(command, **_kwargs):
            commands.append(command)
            if command == ["rustc", "--print", "target-list"]:
                return "riscv64gc-unknown-linux-gnu\nx86_64-pc-windows-msvc\nx86_64-unknown-linux-gnu\n"
            manifest = command[command.index("--manifest-path") + 1]
            if diagnostic := cargo_errors.get((command[1], manifest, "--offline" in command)):
                raise subprocess.CalledProcessError(101, command, stderr=diagnostic)
            if command[1] == "tree":
                self.assertIn("--locked", command)
                self.assertEqual(command[command.index("--edges") + 1], "normal,build")
                self.assertEqual(command[command.index("--color") + 1], "never")
                root = command[command.index("--package") + 1]
                target = command[command.index("--target") + 1]
                return trees.get((root, target), f"0 {root} v1.0.0\n")

            if manifest in {"crates/fret-host/Cargo.toml", "crates/fret-driver/Cargo.toml"}:
                manifest = "Cargo.toml"
            elif Path(manifest).is_absolute() and "backend-cpu" in command:
                manifest = "examples/settings-starter/Cargo.toml"
            members = self.workspaces.get(manifest, {"fret-settings-starter": set()})
            packages = [package(name, manifest) for name in members]
            result = {"packages": packages, "workspace_members": list(members)}
            if "--no-deps" not in command:
                edges = resolved.get((manifest, "backend-cpu"), {}) if "--no-default-features" in command else resolved.get(manifest, {})
                names = set(edges) | {dep["pkg"] for deps in edges.values() for dep in deps}
                packages.extend(package(name, manifest) for name in sorted(names - members.keys()))
                result["resolve"] = {"nodes": [
                    {"id": pkg["id"], "deps": edges.get(pkg["id"], [])} for pkg in packages
                ]}
            return json.dumps(result)

        def run(command, **_kwargs):
            try:
                return subprocess.CompletedProcess(command, 0, check_output(command), "")
            except subprocess.CalledProcessError as error:
                return subprocess.CompletedProcess(command, error.returncode, "", error.stderr)

        default_root_workspace = {
            "dependencies": {
                "taffy": {
                    "version": "0.16",
                    "default-features": False,
                    "features": ["std", "flexbox", "grid", "calc"],
                }
            }
        }

        def read_manifest(path):
            relative = path.relative_to(check_boundaries.ROOT).as_posix()
            if relative in manifests:
                return manifests[relative]
            if relative == "Cargo.toml":
                return {
                    "workspace": default_root_workspace,
                    "lints": {"rust": {"unsafe_code": "forbid"}},
                }
            return {
                "workspace": {},
                "lints": {"rust": {"unsafe_code": "forbid"}},
            }

        stdout, stderr = StringIO(), StringIO()
        with (
            patch.dict(os.environ, {"CARGO_NET_OFFLINE": offline}),
            patch.object(check_boundaries.subprocess, "check_output", side_effect=check_output),
            patch.object(check_boundaries.subprocess, "run", side_effect=run),
            patch.object(check_boundaries, "read_manifest", side_effect=read_manifest),
            patch.object(check_boundaries, "walk_source_roots", return_value=()),
            patch.object(check_boundaries, "collect_legacy_sources", return_value={}),
            redirect_stdout(stdout), redirect_stderr(stderr),
        ):
            status = check_boundaries.main()
        return status, stdout.getvalue(), stderr.getvalue(), commands

    def test_only_violating_crates_report_failed(self):
        dependencies = {
            "fret-core": [{"name": "fret-base", "kind": None}],
            "fret-data": [{"name": "winit", "kind": None}],
        }
        status, stdout, stderr, _ = self.report(dependencies=dependencies)
        self.assertEqual(status, 1)
        statuses = dict(
            (line.split()[0], line.split()[-1])
            for line in stdout.splitlines()
            if line.endswith(("[OK]", "[FAILED]")) and not line.strip().startswith("WGSL manifest")
        )
        self.assertEqual(
            statuses,
            {
                name: "[FAILED]" if name in dependencies else "[OK]"
                for packages in self.workspaces.values()
                for name in packages
            },
        )
        self.assertIn("disallowed internal dependencies ['fret-base']", stderr)
        self.assertIn("forbidden external dependencies ['winit']", stderr)

    def test_aliased_target_dockspace_edges_are_restricted_for_every_kind(self):
        for kind in (None, "build", "dev"):
            with self.subTest(kind=kind):
                edge = {"name": "dockspace", "rename": "layout", "kind": kind, "target": "cfg(windows)"}
                status, _, stderr, _ = self.report(dependencies={"fret-core": [edge]})
                self.assertEqual(status, 1)
                self.assertIn("crates/fret-core/Cargo.toml: dockspace", stderr)
                status, _, stderr, _ = self.report(dependencies={
                    "fret-host": [edge], "fret-dockspace": [edge],
                })
                self.assertEqual(status, 0, stderr)

    def test_driver_rejects_windowing_and_accessibility_in_all_features(self):
        status, _, stderr, _ = self.report(
            dependencies={"fret-driver": [
                {"name": "winit-core", "rename": "native", "kind": "dev", "target": "cfg(windows)"},
            ]},
            resolved={"Cargo.toml": {
                "fret-driver": [self.edge("helper", "dev")],
                "helper": [self.edge("accesskit_xplat", "build")],
            }},
        )
        self.assertEqual(status, 1)
        self.assertIn("fret-driver: forbidden external dependencies ['winit-core']", stderr)
        self.assertIn("fret-driver -> helper -> accesskit_xplat", stderr)

    def test_dockspace_owner_is_matched_by_manifest_path_even_for_inactive_declarations(self):
        for kind in (None, "build", "dev"):
            with self.subTest(kind=kind):
                status, _, stderr, _ = self.report(
                    dependencies={("fuzz/Cargo.toml", "fret-host"): [{
                        "name": "dockspace", "rename": "layout", "kind": kind,
                        "target": "cfg(windows)", "optional": True,
                    }]},
                    resolved={"fuzz/Cargo.toml": {"fret-fuzz": [self.edge("fret-host")]}},
                    package_paths={("fuzz/Cargo.toml", "fret-host"): "third-party/fret-host/Cargo.toml"},
                )
                self.assertEqual(status, 1)
                self.assertIn("third-party/fret-host/Cargo.toml: dockspace", stderr)

    def test_upstream_dockspace_chrome_companion_may_depend_on_dockspace(self):
        status, _, stderr, _ = self.report(
            dependencies={
                "fret-dockspace": [
                    {"name": "dockspace", "kind": None},
                    {"name": "dockspace_chrome", "kind": None},
                ],
                ("kits/Cargo.toml", "dockspace_chrome"): [{"name": "dockspace", "kind": None}],
            },
            resolved={
                "kits/Cargo.toml": {
                    "fret-dockspace": [self.edge("dockspace"), self.edge("dockspace_chrome")],
                    "dockspace_chrome": [self.edge("dockspace")],
                }
            },
            package_paths={
                ("kits/Cargo.toml", "dockspace_chrome"): "third-party/dockspace_chrome/Cargo.toml",
            },
        )
        self.assertEqual(status, 0, stderr)

    def test_chrono_is_rejected_in_manifests_and_all_workspace_locks(self):
        status, _, stderr, _ = self.report(
            dependencies={"fret-data": [
                {"name": "chrono", "rename": "calendar", "kind": "dev", "target": "cfg(windows)"},
            ]},
            manifests={
                "kits/Cargo.toml": {"workspace": {"dependencies": {"calendar": {"package": "chrono"}}}},
                **{path: {"package": [{"name": "chrono"}]} for path in (
                    "Cargo.lock", "kits/Cargo.lock", "fuzz/Cargo.lock",
                )},
            },
        )
        self.assertEqual(status, 1)
        for path in ("crates/fret-data/Cargo.toml", "kits/Cargo.toml", "Cargo.lock", "kits/Cargo.lock", "fuzz/Cargo.lock"):
            with self.subTest(path=path):
                self.assertIn(f"\n  - {path}: chrono", stderr)

    def test_chrono_is_rejected_in_aliased_patches_and_unused_lock_entries(self):
        patch_table = {"patch": {"crates-io": {"calendar": {"package": "chrono", "path": "vendor/calendar"}}}}
        taffy_table = {"dependencies": {"taffy": {"version": "0.16", "default-features": False, "features": ["std", "flexbox", "grid", "calc"]}}}
        status, _, stderr, _ = self.report(manifests={
            "Cargo.toml": {"workspace": taffy_table, **patch_table},
            "kits/fret-grid/Cargo.toml": {"lints": {"rust": {"unsafe_code": "forbid"}}, **patch_table},
            "kits/Cargo.lock": {"patch": {"unused": [{"name": "chrono"}]}},
        })
        self.assertEqual(status, 1)
        self.assertIn("\n  - Cargo.toml: chrono", stderr)
        self.assertIn("kits/fret-grid/Cargo.toml: chrono", stderr)
        self.assertIn("kits/Cargo.lock: chrono", stderr)

    def test_syntax_has_no_dependencies_including_dev_and_build(self):
        for kind in (None, "build", "dev"):
            for name in ("fret-core", "serde"):
                with self.subTest(kind=kind, name=name):
                    status, _, stderr, _ = self.report(dependencies={
                        "fret-syntax": [{"name": name, "kind": kind}],
                    })
                    self.assertEqual(status, 1)
                    self.assertIn("fret-syntax:", stderr)
                    self.assertIn(name, stderr)

    def test_retired_dock_is_rejected_before_kind_filtering(self):
        for kind in (None, "build", "dev"):
            with self.subTest(kind=kind):
                status, _, stderr, _ = self.report(dependencies={"fret-core": [{
                    "name": "fret-dock", "rename": "layout", "kind": kind,
                    "target": "cfg(windows)", "optional": True,
                }]})
                self.assertEqual(status, 1)
                self.assertIn("crates/fret-core/Cargo.toml: fret-dock", stderr)

    def test_transitive_declarations_ban_retired_dock_and_allow_third_party_test_dependencies(self):
        for name, expected in (("chrono", 0), ("fret-dock", 1)):
            with self.subTest(name=name):
                status, _, stderr, _ = self.report(
                    dependencies={"helper": [{"name": name, "kind": "dev"}]},
                    resolved={"fuzz/Cargo.toml": {"fret-fuzz": [self.edge("helper")]}},
                    package_paths={("fuzz/Cargo.toml", "helper"): "vendor/helper/Cargo.toml"},
                )
                self.assertEqual(status, expected, stderr)
                if expected:
                    self.assertIn("vendor/helper/Cargo.toml: fret-dock", stderr)

    def test_retired_dock_is_rejected_in_every_product_lockfile(self):
        for lockfile in ("Cargo.lock", "kits/Cargo.lock", "fuzz/Cargo.lock"):
            with self.subTest(lockfile=lockfile):
                status, _, stderr, _ = self.report(manifests={lockfile: {"package": [
                    {"name": "helper", "dependencies": ["fret-dock"]}, {"name": "fret-dock"},
                ]}})
                self.assertEqual(status, 1)
                self.assertIn(f"{lockfile}: fret-dock", stderr)

    def test_dependency_and_patch_aliases_can_match_forbidden_package_names(self):
        status, _, stderr, _ = self.report(
            dependencies={"fret-data": [
                {"name": "calendar", "rename": "chrono", "kind": "dev"},
                {"name": "layout", "rename": "dockspace", "kind": "dev"},
                {"name": "layout", "rename": "fret-dock", "kind": "dev"},
            ]},
            manifests={"Cargo.toml": {
                "workspace": {"dependencies": {"taffy": {"version": "0.16", "default-features": False, "features": ["std", "flexbox", "grid", "calc"]}}},
                "patch": {"crates-io": {
                "chrono": {"package": "calendar", "path": "vendor/calendar"},
            }}}},
        )
        self.assertEqual(status, 0, stderr)

    def test_locked_resolution_is_limited_to_product_workspaces(self):
        status, _, stderr, commands = self.report(manifests={
            "benches/fret-bench/Cargo.toml": {
                "dependencies": {"chrono": "0.4"},
                "patch": {"crates-io": {"calendar": {"package": "chrono"}}},
            },
            "benches/fret-bench/Cargo.lock": {
                "package": [{"name": "chrono"}, {"name": "fret-dock"}],
                "patch": {"unused": [{"name": "chrono"}]},
            },
        })
        self.assertEqual(status, 0, stderr)
        self.assertEqual(
            [command[-1] for command in commands if command[:2] == ["cargo", "metadata"]
             and "--all-features" in command and "--no-deps" not in command and "--locked" in command],
            ["Cargo.toml", "kits/Cargo.toml", "fuzz/Cargo.toml"],
        )

    def test_explicit_offline_covers_metadata_and_dependency_trees(self):
        status, _, stderr, commands = self.report(offline="true")
        self.assertEqual(status, 0, stderr)
        self.assertEqual({command[1] for command in commands}, {"metadata", "tree"})
        self.assertTrue(all("--offline" in command for command in commands))

    def test_network_failure_retries_the_same_query_offline(self):
        for query, diagnostic in (
            ("metadata", "error: failed to get a dependency\n\nCaused by:\n  [6] Could not resolve hostname"),
            ("tree", "error: failed to download a package\n\nCaused by:\n  [28] Timeout was reached"),
            ("metadata", "fatal: unable to access 'https://example.com/': Could not resolve host: example.com\n"),
        ):
            with self.subTest(query=query, diagnostic=diagnostic):
                status, _, stderr, commands = self.report(cargo_errors={
                    (query, "Cargo.toml", False): diagnostic,
                })
                self.assertEqual(status, 0, stderr)
                retry_index = next(index for index, command in enumerate(commands) if "--offline" in command)
                initial = commands[retry_index - 1]
                retry = commands[retry_index]
                self.assertEqual(initial[:2], ["cargo", query])
                self.assertEqual(initial, [argument for argument in retry if argument != "--offline"])
                self.assertTrue(all("--offline" in command for command in commands[retry_index:]))

    def test_metadata_errors_remain_fatal_without_an_offline_retry(self):
        for diagnostic in (
            "error: cannot update the lock file because --locked was passed",
            "warning: spurious network error (3 tries remaining): [6] Could not resolve hostname\n"
            "error: failed to parse manifest",
            "error: failed to select a version for the requirement `foo = \"^1\"`",
            "error: failed to get `foo` as a dependency\n\nCaused by:\n  revision abc not found",
        ):
            with self.subTest(diagnostic=diagnostic):
                status, _, stderr, commands = self.report(cargo_errors={
                    ("metadata", "Cargo.toml", False): diagnostic,
                })
                self.assertEqual(status, 1)
                self.assertIn(diagnostic, stderr)
                self.assertFalse(any("--offline" in command for command in commands))

    def test_cold_offline_cache_fails_the_boundary_check(self):
        status, _, stderr, commands = self.report(cargo_errors={
            ("metadata", "Cargo.toml", False): "error: failed to get a dependency\n  [7] Could not connect to server",
            ("metadata", "Cargo.toml", True): "error: no matching package named `foo` found in offline mode",
        })
        self.assertEqual(status, 1)
        self.assertIn("no matching package named `foo` found in offline mode", stderr)
        self.assertEqual(len([
            command for command in commands
            if command[:2] == ["cargo", "metadata"] and command[-1] == "Cargo.toml"
        ]), 2)

    @staticmethod
    def edge(package, kind=None, *, alias=None, target=None):
        return {"pkg": package, "name": alias or package, "dep_kinds": [{"kind": kind, "target": target}]}

    def test_cpu_host_ignores_unrelated_workspace_and_dev_edges(self):
        meta = {
            "packages": [{"id": name, "name": name} for name in ("fret-host", "fret-wgpu", "naga", "helper")],
            "workspace_members": ["fret-host", "fret-wgpu"],
            "resolve": {"nodes": [
                {"id": "fret-host", "deps": [self.edge("fret-wgpu", "dev"), self.edge("helper")]},
                {"id": "fret-wgpu", "deps": [self.edge("naga")]},
                {"id": "naga", "deps": []},
                {"id": "helper", "deps": []},
            ]},
        }
        check = check_boundaries.resolved_dependency_chain
        self.assertIsNone(check(meta, "fret-host", {"fret-wgpu"}, {"wgpu", "naga"}))
        meta["resolve"]["nodes"][-1]["deps"] = [self.edge("naga", "build", alias="shader")]
        self.assertEqual(check(meta, "fret-host", {"fret-wgpu"}, {"wgpu", "naga"}), "fret-host -> helper -> naga")

    def test_native_window_imports_are_confined_to_the_shell(self):
        host = check_boundaries.ROOT / "crates/fret-host/src"
        errors = []
        check_boundaries.check_host_sources({
            host / "driver_core/input.rs": "use ::r#winit::{event};",
            host / "surface/gpu.rs": "#[cfg(test)] use winit_core::window::Window;",
            host / "driver_core/clock.rs": 'const LABEL: &str = "winit"; // winit::Window',
            host / "shell/input.rs": "use winit::event;",
        }, errors)
        self.assertEqual(len(errors), 2, errors)
        self.assertIn("driver_core/input.rs:1", errors[0])
        self.assertIn("surface/gpu.rs:1", errors[1])

    def test_inner_host_layers_cannot_include_or_import_shell_implementations(self):
        host = check_boundaries.ROOT / "crates/fret-host/src"
        errors = []
        check_boundaries.check_host_sources({
            host / "surface/gpu.rs": "use crate::{session as platform, HostBackend};",
            host / "driver_core/input.rs": '#[path = "../shell/input.rs"] mod platform;',
            host / "shell/mod.rs": "use fret_core::{__private, UiTree};",
            host / "shell/input.rs": 'include!("../../../../fret-core/src/lib.rs");',
        }, errors)
        self.assertEqual(len(errors), 4, errors)

    def test_cpu_host_and_starter_check_platform_filtered_normal_and_build_edges(self):
        starter = "examples/settings-starter/Cargo.toml"
        status, _, stderr, commands = self.report(resolved={
            ("Cargo.toml", "backend-cpu"): {"fret-host": [self.edge("wgpu-core", "build")]},
            (starter, "backend-cpu"): {"fret-settings-starter": [self.edge("naga")]},
        })
        self.assertEqual(status, 1)
        self.assertIn("fret-host -> wgpu-core", stderr)
        self.assertIn("fret-settings-starter -> naga", stderr)
        queries = [command for command in commands if "--no-default-features" in command]
        self.assertEqual(len(queries), 3 * len(check_boundaries.CI_TARGETS))
        self.assertTrue(all("--filter-platform" in command for command in queries))

    def test_minimal_closure_ignores_dev_edges_and_allows_platform_support(self):
        status, _, stderr, _ = self.report(resolved={"Cargo.toml": {
            "fret-core": [self.edge("windows-sys"), self.edge("codec", "dev")],
            "windows-sys": [self.edge("syn", "build"), self.edge("winit", "dev")],
            "codec": [self.edge("metal")],
            "fret-host": [self.edge("wgpu")],
        }}, trees={
            ("fret-core", "all"): "0 fret-core v1.0.0\n1 windows-sys v1.0.0\n2 syn v1.0.0 (proc-macro)\n",
        })
        self.assertEqual(status, 0, stderr)

    def test_minimal_closure_reports_build_and_target_edges_by_package_name(self):
        for forbidden in ("winit", "wgpu-core", "accesskit_macos", "bevy_ecs", "godot-core"):
            with self.subTest(forbidden=forbidden):
                chain = f"0 fret-dockspace v1.0.0\n1 codec v1.0.0\n2 {forbidden} v1.0.0\n"
                status, _, stderr, _ = self.report(resolved={"kits/Cargo.toml": {
                    "fret-dockspace": [self.edge("codec", target="cfg(windows)")],
                    "codec": [self.edge(forbidden, "build", alias="platform")],
                }}, trees={
                    ("fret-dockspace", "all"): chain,
                    ("fret-dockspace", "x86_64-pc-windows-msvc"): chain,
                })
                self.assertEqual(status, 1)
                self.assertIn(f"fret-dockspace -> codec -> {forbidden}", stderr)

    def test_lsp_has_a_separate_denylist(self):
        chain = "0 fret-lsp v1.0.0\n1 helper v1.0.0\n2 fret-cpu v1.0.0\n"
        status, _, stderr, _ = self.report(resolved={"kits/Cargo.toml": {
            "fret-lsp": [self.edge("helper")],
            "helper": [self.edge("fret-cpu", "build")],
        }}, trees={("fret-lsp", "all"): chain, ("fret-lsp", "x86_64-unknown-linux-gnu"): chain})
        self.assertEqual(status, 1)
        self.assertIn("fret-lsp -> helper -> fret-cpu", stderr)

    def test_headless_tooling_has_no_transitive_png_codec(self):
        chain = "0 fret-tooling v1.0.0\n1 helper v1.0.0\n2 png v1.0.0\n"
        status, _, stderr, _ = self.report(trees={
            ("fret-tooling", "all"): chain,
            ("fret-tooling", "wasm32-unknown-unknown"): chain,
        })
        self.assertEqual(status, 1)
        self.assertIn("fret-tooling -> helper -> png", stderr)

    def test_tooling_can_parse_compiler_manifests_without_host_dependencies(self):
        allowed = [{"name": name, "kind": None} for name in ("fret-compiler", "toml")]
        status, _, stderr, _ = self.report(dependencies={"fret-tooling": allowed})
        self.assertEqual(status, 0, stderr)
        for name in ("fret-host", "wgpu"):
            with self.subTest(name=name):
                status, _, stderr, _ = self.report(dependencies={
                    "fret-tooling": [*allowed, {"name": name, "kind": None}],
                })
                self.assertEqual(status, 1)
                self.assertIn(name, stderr)

    def test_closures_ignore_features_enabled_by_other_workspace_members(self):
        for manifest, root, other, forbidden in (
            ("Cargo.toml", "fret-core", "fret-host", "wgpu"),
            ("kits/Cargo.toml", "fret-lsp", "fret-cli", "fret-cpu"),
        ):
            with self.subTest(root=root):
                status, _, stderr, commands = self.report(resolved={manifest: {
                    root: [self.edge("shared")], other: [self.edge("shared")],
                    "shared": [self.edge(forbidden)],
                }}, trees={(root, "all"): f"0 {root} v1.0.0\n1 shared v1.0.0\n"})
                self.assertEqual(status, 0, stderr)
                self.assertEqual(
                    {command[command.index("--package") + 1] for command in commands if command[1] == "tree"},
                    check_boundaries.MINIMAL_ROOTS | {"fret-lsp", "fret-tooling"},
                )

    def test_closures_do_not_join_mutually_exclusive_target_edges(self):
        status, _, stderr, _ = self.report(resolved={"Cargo.toml": {
            "fret-core": [self.edge("codec", target="cfg(unix)")],
            "codec": [self.edge("winit", target="cfg(windows)")],
        }}, trees={
            ("fret-core", "all"): "0 fret-core v1.0.0\n1 codec v1.0.0\n2 winit v1.0.0\n",
            ("fret-core", "x86_64-unknown-linux-gnu"): "0 fret-core v1.0.0\n1 codec v1.0.0\n",
        })
        self.assertEqual(status, 0, stderr)

    def test_closure_checks_targets_outside_the_ci_matrix(self):
        chain = "0 fret-base v1.0.0\n1 codec v1.0.0\n2 winit v1.0.0\n"
        status, _, stderr, _ = self.report(trees={
            ("fret-base", "all"): chain,
            ("fret-base", "riscv64gc-unknown-linux-gnu"): chain,
        })
        self.assertEqual(status, 1)
        self.assertIn("fret-base -> codec -> winit", stderr)
        self.assertIn("riscv64gc-unknown-linux-gnu", stderr)

    def test_unregistered_wgsl_file_is_rejected(self):
        with patch.object(
            check_boundaries,
            "BUILTIN_WGSL_MANIFEST",
            check_boundaries.BUILTIN_WGSL_MANIFEST - {"src/shaders/glyph.wgsl"},
        ):
            status, stdout, stderr, _ = self.report()
        self.assertEqual(status, 1)
        self.assertIn("WGSL manifest", stdout)
        self.assertIn("[FAILED]", stdout)
        self.assertIn("unregistered .wgsl files ['src/shaders/glyph.wgsl']", stderr)

    def test_taffy_encapsulation_manifest_and_source_edge_cases(self):
        good_root = {
            "workspace": {
                "dependencies": {
                    "taffy": {
                        "version": "0.16",
                        "default-features": False,
                        "features": ["std", "flexbox", "grid", "calc"],
                    }
                }
            }
        }
        # Clean root + comments/plain identifiers/cfg(test) items pass.
        clean_errors = []
        check_boundaries.check_taffy_encapsulation(
            good_root,
            {
                check_boundaries.ROOT / "crates" / "fret-core" / "src" / "lib.rs": (
                    "// pub use taffy::style::Direction;\n"
                    "pub(crate) use taffy::style::Direction as TaffyDir;\n"
                ),
                check_boundaries.ROOT / "crates" / "fret-data" / "src" / "ok.rs": (
                    "#[cfg(test)]\nmod tests { use taffy::style::Direction; }\n"
                    "fn taffy() -> usize { 1 }\n"
                ),
            },
            clean_errors,
            core_manifest={"dependencies": {"taffy": {"workspace": True, "features": ["content_size"]}}},
        )
        self.assertEqual(clean_errors, [])

        # Missing taffy, exact pins (including spaced/compound), string shorthand, default-features, and forbidden features.
        for label, root, core, expected_sub in (
            ("missing", {"workspace": {}}, None, "normal semver requirement"),
            ("exact_pin", {"workspace": {"dependencies": {"taffy": {"version": "=0.16.1", "default-features": False}}}}, None, "not an exact '=' pin"),
            ("spaced_exact", {"workspace": {"dependencies": {"taffy": {"version": " =0.16.1", "default-features": False}}}}, None, "not an exact '=' pin"),
            ("compound_exact", {"workspace": {"dependencies": {"taffy": {"version": ">=0.16, =0.16.1", "default-features": False}}}}, None, "not an exact '=' pin"),
            ("string_shorthand", {"workspace": {"dependencies": {"taffy": "0.16"}}}, None, "default-features = false"),
            ("default_features_true", {"workspace": {"dependencies": {"taffy": {"version": "0.16", "default-features": True}}}}, None, "default-features = false"),
            ("root_taffy_tree", {"workspace": {"dependencies": {"taffy": {"version": "0.16", "default-features": False, "features": ["taffy_tree"]}}}}, None, "taffy_tree"),
            ("root_block_layout", {"workspace": {"dependencies": {"taffy": {"version": "0.16", "default-features": False, "features": ["block_layout"]}}}}, None, "block_layout"),
            ("member_forbidden", good_root, {"dependencies": {"taffy": {"workspace": True, "features": ["block_layout"]}}}, "crates/fret-core/Cargo.toml"),
            ("member_string", good_root, {"dependencies": {"taffy": "=0.16.1"}}, "not use an exact '=' pin"),
            ("member_target_alias", good_root, {"target": {"cfg(unix)": {"dependencies": {"layout_eng": {"package": "taffy", "version": "0.16", "default-features": False, "features": ["taffy_tree"]}}}}}, "taffy_tree"),
        ):
            with self.subTest(case=label):
                errs = []
                check_boundaries.check_taffy_encapsulation(root, {}, errs, core_manifest=core)
                self.assertTrue(any(expected_sub in e for e in errs), f"{label}: {errs}")

        # Direct non-dev taffy dependency in another crate (including alias/target) is rejected.
        other_errs = []
        check_boundaries.check_taffy_encapsulation(
            good_root,
            {},
            other_errs,
            other_manifests={
                "crates/fret-data/Cargo.toml": {
                    "target": {"cfg(all())": {"dependencies": {"solver": {"package": "taffy", "version": "0.16"}}}}
                }
            },
        )
        self.assertEqual(len(other_errs), 1, other_errs)
        self.assertIn("direct taffy dependency is allowed only inside crates/fret-core", other_errs[0])

        # Grouped Direction & non-Direction re-exports, extern fn under #[cfg(all(test))], grouped `use {taffy as solver};`, and production usage after #[cfg(test)].
        src_errs = []
        check_boundaries.check_taffy_encapsulation(
            good_root,
            {
                check_boundaries.ROOT / "crates" / "fret-core" / "src" / "layout.rs": (
                    "#[cfg(all(test))]\nextern \"C\" fn helper() {}\n"
                    "pub use taffy::style::{Direction, Display};\n"
                    "pub use taffy::Layout;\n"
                ),
                check_boundaries.ROOT / "ffi" / "fret-ffi" / "src" / "leak.rs": (
                    "#[cfg(test)]\nmod t {}\n"
                    "pub fn leak() { let _ = taffy::style::Direction::Ltr; }\n"
                ),
                check_boundaries.ROOT / "crates" / "fret-data" / "src" / "grouped.rs": (
                    "use {taffy as solver};\n"
                ),
            },
            src_errs,
        )
        self.assertEqual(len(src_errs), 4, src_errs)
        self.assertTrue(any("do not re-export taffy::style::Direction" in e for e in src_errs))
        self.assertTrue(any("do not publicly re-export taffy items from fret-core" in e for e in src_errs))
        self.assertTrue(any("ffi/fret-ffi/src/leak.rs:3: taffy must remain encapsulated" in e for e in src_errs))
        self.assertTrue(any("crates/fret-data/src/grouped.rs:1: taffy must remain encapsulated" in e for e in src_errs))

    def test_no_legacy_artifacts_ratchet(self):
        clean: list[str] = []
        check_boundaries.check_no_legacy_artifacts(
            {check_boundaries.ROOT / "crates" / "fret-loader" / "src" / "lib.rs": "const MAGIC: &[u8; 4] = b\"FRTB\";\n"},
            clean,
        )
        self.assertEqual(clean, [])

        bad: list[str] = []
        check_boundaries.check_no_legacy_artifacts(
            {
                check_boundaries.ROOT / "crates" / "fret-loader" / "src" / "old.rs": (
                    "const LEGACY: &str = \"" + "FRETB" + "2\";\n"
                ),
                check_boundaries.ROOT / "docs" / "note.md": (
                    "See " + "Route " + "\u03a9" + " and " + "omega" + "-spec.\n"
                ),
            },
            bad,
        )
        self.assertEqual(len(bad), 3, bad)
        self.assertTrue(any("crates/fret-loader/src/old.rs:1:" in e for e in bad))
        self.assertTrue(any("docs/note.md:1:" in e for e in bad))


if __name__ == "__main__":
    unittest.main()
