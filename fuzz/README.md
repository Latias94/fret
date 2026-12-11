# Fret fuzz targets

The standalone workspace exercises headless `fret-data`, `fret-core`, `fret-cpu`,
`fret-a11y`, `fret-syntax`, `fret-compiler`, `fret-loader`, `fret-tooling`, and `fret-test` entry points with
bounded inputs (`MAX_INPUT_BYTES = 4096`, `MAX_FRETB_BYTES = 16384`):

- `parse_blueprint` — `.fret` parser and recovery diagnostics.
- `parse_expr` — reactive `@fret(1)` expression parser and lossless roundtrip checks.
- `patch_ops` — JSON `PatchOp` sandbox admission and atomic rollback.
- `asset_uri` — canonical `AssetUri` parsing and roundtrip checks.
- `stateful_ui` — bounded stateful UI operation sequences shared with `fret-test` property shrinking.
- `decode_fretb` — ABI v1 `.fretb` and `.fretpak` container framing, BLAKE3-128 digests, 14-section directory/pool verification, static admission, and runtime sandbox mounting.
- `layout_bidi` — adversarial layout constraints (`NaN`/`Inf`/negative/deep nesting), RTL toggles, and BiDi/CJK/ZWJ IME editing invariants.
- `cpu_raster` — adversarial `DrawList` commands (including unbalanced clips/layers/transforms, blurs, masks, textures, and invalid targets) plus post-error `CpuUiRenderer` reuse recovery.
- `a11y_actions` — incremental `fret-a11y` tree updates, modal occlusion, relations, virtual viewports, deleted/synthetic targets, and AccessKit `ActionRequest` reachability.
- `data_patch` — reactive `DataStore` typed writes, `List<Record>` schema checks, ingress drains, checked arithmetic faults, and atomic `BlueprintDraft::apply` rollback.
- `lsp_incremental` — UTF-16 incremental `fret_syntax::reparse_incremental` equivalence against cold `fret_syntax::parse`, UTF-16 `LineIndex` roundtrips, and `fret-tooling` completion/hover/format safety.

Run the deterministic smoke tests with stable Rust. They replay the checked-in
seeds, structured mutation/PRNG sweeps, and all seven vertical kit fuzzers
(`fret-game`, `fret-datetime`, `fret-table`, `fret-grid`, `fret-dockspace`,
`fret-graph`, `fret-timeline`) through the same entry points and assert the
expected outcomes:

```sh
cargo test --manifest-path fuzz/Cargo.toml --locked --test corpus
```

Use `cargo-fuzz` and a nightly toolchain for libFuzzer. From the repository root,
replay each checked-in seed as an individual file:

```sh
for fuzz_target in parse_blueprint parse_expr patch_ops asset_uri stateful_ui decode_fretb layout_bidi cpu_raster a11y_actions data_patch lsp_incremental; do
    cargo +nightly fuzz run --features fuzzing "$fuzz_target" fuzz/corpus/"$fuzz_target"/* -- -runs=1
done
```

For a mutation run, pass a writable scratch corpus directory first and
`fuzz/corpus/<target>` second to keep the checked-in seeds intact. Use
`-max_len=4096` for text/generative targets, `-max_len=16384` for `decode_fretb`,
and `-max_len=192` for `stateful_ui`.
