# Fret fuzz targets

The standalone workspace exercises four headless `fret-data` entry points. The
targets accept up to 4 KiB of UTF-8 per input. The patch target deserializes JSON
arrays of `PatchOp` and applies them to an in-memory mount with a restricted
`SandboxPolicy`. Rejected batches are checked against the original draft,
mounted source, public tree snapshot, and store snapshot.

Run the deterministic smoke tests with stable Rust. They replay the checked-in
seeds through the same entry points and assert the expected outcomes.

```sh
cargo test --manifest-path fuzz/Cargo.toml --test corpus
```

Use `cargo-fuzz` and a nightly toolchain for libFuzzer. From the repository root,
replay each checked-in seed as an individual file.

```sh
for fuzz_target in parse_blueprint parse_expr patch_ops asset_uri; do
    cargo +nightly fuzz run --features fuzzing "$fuzz_target" fuzz/corpus/"$fuzz_target"/* -- -runs=1
done
```

For a mutation run, pass a writable scratch corpus directory first and
`fuzz/corpus/<target>` second to keep the checked-in seeds intact. Use
`-max_len=4096` to match the harness limit.
