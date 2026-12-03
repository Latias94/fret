# Changelog

## 0.2.0

Fret `0.2.0` is a ground-up rewrite of the original `0.1.0` UI framework. It introduces a hostless, data-driven retained architecture with new Rust, `.fret`, and shader interfaces.

### Migration

- Use `LayoutPass` and `UiTree::dispatch` with `DispatchOptions` for layout and input. Mutate retained nodes through `NodeMut`, keep a `PaintCache` per surface, and use a separate `A11yCursor` per accessibility projection. See [engine integration](docs/engine-integration.md).
- Rebuild custom materials with `fret_render::QUAD_SHADER_PRELUDE`. Fret uses group 0 for globals, instances, and clips; material bindings use groups 1–3. The backend targets `wgpu 30`.
- Use compiled modules, scoped slots, part selectors, and declarative layers for authored components. Compile with `fret_base::CONTROL_TAGS` and enable mount deltas to attach the authored controls through `BaseRuntime`. See the [language reference](docs/fret-language-spec.md) and [registry guide](registries/README.md).
- `fret-table` and `fret-grid` use the native `VirtualAxis` and shared selection state instead of `virtualizer`. `fret-test` runs without a GPU by default; enable `golden` for offscreen image assertions.

### Highlights

- Embed overlays, offscreen surfaces, or depth-tested world-space UI in a caller-owned render pass, including Reverse-Z, HDR, and zero-copy external textures. The optional desktop host adds multi-window docking, native clipboard, asset watching, and shared-device recovery hooks.
- Reload KDL v2 source without recompiling Rust. The borrowing parser produces source diagnostics, and in-place reconciliation preserves compatible keyed interactions. Authored transitions support springs, exit motion, and layout transitions.
- Mix 18 App and 10 Studio components on one surface. Namespaced palettes preserve each pack's control density while a shared system preference switches both between light and dark. Both packs render Lucide-style outlines, and the App light palette gives controls more visible borders.
- Use the standalone kits for reflection derives, typed binding generation, virtual tables and grids, Fluent localization, and semantic and visual assertions. See the [companion kits](kits/README.md) and [benchmark results](benches/fret-bench/RESULTS.md).
