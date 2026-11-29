# Plan `W4-P1`: Cross-Framework Benchmark Suite (`fret-bench`) & Data-Driven Performance Polish

- **Status**: `[READY]` (executes after `W3-Polish` / `v0.2.0`; peer benchmark crates live **strictly outside** the frozen 6-crate core workspace)
- **Owning ADRs**: [ADR-0001](../adr/0001-hostless-topology-and-budgets.md), [ADR-0004](../adr/0004-drawlist-and-lean-wgpu-pipeline.md), [ADR-0005](../adr/0005-incremental-layout-text-ime-and-a11y.md), [ADR-0010](../adr/0010-performance-registries-and-non-goals.md)

---

## Goal

Establish **reproducible, apples-to-apples, hardware-verified performance proof** comparing Fret against leading Rust UI frameworks, and apply **strictly profile-driven core optimizations** (zero speculative caching, zero LOC/shader cap regressions).

---

## Part 1: Isolated Sibling Benchmark Workspace (`benches/fret-bench/` or Sibling Repo)

> [!IMPORTANT]
> Never add `egui`, `gpui`, `slint`, `floem`, or `iced` to Fret's root `Cargo.toml`! Keep `fret-bench` as an isolated `[workspace]` (excluded from root workspace via `[workspace] exclude = ["benches/fret-bench"]` or a sibling repository) referencing Fret via `path = "../.."` so `tools/check_boundaries.py` and core build times stay 100% untouched.

### 1. Target Peer Frameworks
- **Tier 1 (Required Head-to-Head)**:
  - **`fret`** (Retained SoA + `taffy` + `parley` + `wgpu` storage-buffer instancing)
  - **`egui`** (Immediate-mode Rust standard for tools & embedded game UI)
  - **`gpui`** (Zed's View-retained / Element-immediate `wgpu` + `taffy` + `BoundsTree` peer)
  - **`slint`** (Declarative retained Rust UI peer)
- **Tier 2 (Optional Follow-Up)**: `floem`, `iced`, and `RmlUi` (C++ game UI reference).

### 2. Seven Standardized Workloads (`B1`–`B7`)
Every framework implements the exact same scene geometry, text strings, logical viewport (`1280×720`), and warmup/sample counts (`32` warmup + `128` measured frames):
- **`B1` 10k nodes + 2k text — 1 local paint update** (steady-state retained efficiency & 0-alloc gate);
- **`B2` 10k nodes + 2k text — contained text edit + glyph reshape + batch reorder**;
- **`B3` 10k-row list — selection move (`row[i] -> row[j]`)** (`O(1)` 2-node selector fanout vs `O(N)` rebuild);
- **`B4` 100k-row variable-height list / 2D grid continuous scroll** (constant resident `NodePool` + 120fps frame times);
- **`B5` 500-node nested Flex/Grid + wrapped text viewport resize** (incremental `taffy` + `parley` cache hit rate);
- **`B6` 1,000-node deep diamond reactive DAG flush** (glitch-free topological `rank` + equality cutoff);
- **`B7` 500-node live UI hot-reload latency** (Fret `.fret` parse + reconcile preserving focus/scroll/drafts vs peer rebuild/recompile baseline).

### 3. Unified Metrics & Reproducible Report
Record and emit machine-readable JSON + Markdown comparison tables (`benches/results/<machine>.md`):
- CPU frame time (`median`, `p95`, `p99`), Rust heap allocations per frame (`allocation-counter`), GPU draw calls, uploaded bytes per frame, peak & steady resident RSS;
- **Build & Footprint Metrics**: clean cold compile time, 1-line UI edit incremental compile time (or Fret `.fret` hot-reload time), and stripped release binary size.

---

## Part 2: Profile-Driven Core Optimizations (Gated Strictly by `B1`–`B7` Evidence)

Only land optimizations whose `B1`–`B7` profile proves measurable win while staying well inside core LOC caps:
1. **Pipelined multi-frame `glyph_pins` ring in `fret-wgpu`** (2–4 slots) to guarantee `0` steady-frame Rust heap allocations under multi-frame GPU pipelining without `device.poll(Wait)`;
2. **Eliminate unnecessary `Pipeline::External` batch barrier** when an `ExternalTexture` shares standard premultiplied shader clipping;
3. **Delta/overlay journal for `DataStore::draft()`** only if `B6`/`B7` shows full `StoreState::clone()` dominating p95 at 1k–10k paths;
4. **Hot-path allocation / cache-locality tightening** in `UiTree`, `BoundsTree`, `parley` text cache, and `taffy` sync verified by before/after `B1`–`B7` deltas.

---

## Acceptance Criteria

1. Running one documented script reproduces `B1`–`B7` for Fret + Tier-1 peers and generates a clean Markdown/JSON benchmark report with hardware/OS/GPU metadata.
2. Every core optimization includes before/after `B1`–`B7` measurements and zero regressions on all 7 core gates (`fmt`, `test`, `clippy`, `check_boundaries.py`, `wasm32`, `doc`, `publish --dry-run`).
