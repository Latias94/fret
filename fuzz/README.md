# Fret fuzz targets

The standalone workspace exercises four headless `fret-data` entry points that
accept up to 4 KiB of UTF-8 per input. The patch target deserializes JSON
arrays of `PatchOp` and applies them to an in-memory mount with a restricted
`SandboxPolicy`. Rejected batches are checked against the original draft,
mounted source, public tree snapshot, and store snapshot.

The `stateful_ui` target decodes up to 64 operations from raw bytes. It shares
the operation model and oracles with `fret-test`'s deterministic property test,
which shrinks failures by removing operations while preserving the failing assertion.
The failure output includes the minimized operation sequence and its replayable corpus bytes.

Run the deterministic smoke tests with stable Rust. They replay the checked-in
seeds through the same entry points and assert the expected outcomes.

```sh
cargo test --manifest-path fuzz/Cargo.toml --test corpus
```

Use `cargo-fuzz` and a nightly toolchain for libFuzzer. From the repository root,
replay each checked-in seed as an individual file.

```sh
for fuzz_target in parse_blueprint parse_expr patch_ops asset_uri stateful_ui; do
    cargo +nightly fuzz run --features fuzzing "$fuzz_target" fuzz/corpus/"$fuzz_target"/* -- -runs=1
done
```

For a mutation run, pass a writable scratch corpus directory first and
`fuzz/corpus/<target>` second to keep the checked-in seeds intact. Use
`-max_len=4096` for the text targets and `-max_len=192` for `stateful_ui`.
