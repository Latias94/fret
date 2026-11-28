# Plan `M7`: Flagship Showcase Demos (Native + WebGPU), Engine Adapter Guide & `0.2.0` Release Readiness

- **Status**: `[PENDING]`
- **Owning ADRs**: [ADR-0001](../adr/0001-hostless-topology-and-budgets.md), [ADR-0009](../adr/0009-extension-boundaries-testing-macros-and-ecosystem.md)
- **Target Files**:
  - `examples/`
  - `docs/engine-integration.md`
  - `README.md`

---

## Deliverables

### 1. Three Flagship Showcase Demos
1. **Game HUD + 3D `WorldSpace3D` Diegetic UI + Custom WGSL Shader + Particle Vertex-Pull + Theme/Locale Hot-Swap** (runs on native desktop AND WebGPU in browser).
2. **0ms `.fret` Live Hot-Reload + Self-Hosted Visual UI Inspector** (live KDL/theme/shader editing with preserved focus, scroll, and draft state).
3. **Zero-Copy 3D Engine Editor** (`dockspace` multi-window tear-out + Reflection Inspector with single-step Undo + 100k Virtual Console + optional `vello_gpu` curve overlay).

### 2. Engine Interop & Ecosystem Integration Guide (`docs/engine-integration.md`)
- Concise ~300-LOC reference adapter blueprint covering:
  - Embedding Fret into `nara` or custom `wgpu` engines (4-stage frame loop, `LockOwner` / `EngineCapture` / `WorldUiHit` click arbitration, `ExternalTextureDesc` leases);
  - `fluent-rs` `Localizer` adapter (~35 LOC);
  - Custom node/curve canvases (`MaterialDesc` + `MountDelta` + 36 Canonical Semantic Tokens);
  - Bidirectional RenderTextures, curved 3D meshes, and Spine2D/Live2D hooks.

### 3. `0.2.0` Release Gate
- `cargo fmt --all -- --check`
- `cargo test --workspace`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `python3 tools/check_boundaries.py`
- `cargo check --target wasm32-unknown-unknown -p fret-render -p fret-core -p fret-data -p fret-wgpu -p fret-widgets`
- `cargo doc --workspace --no-deps` (zero broken links/warnings)
- `cargo publish --dry-run` verified in dependency order (`fret-render` → `fret-core` → `fret-data` → `fret-wgpu` → `fret-widgets` → `fret-host`).
