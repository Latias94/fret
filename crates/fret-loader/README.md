# fret-loader

Zero-`unsafe`, zero-panic, zero-ambient-I/O verifier for Fret `.fretb` and `.fretpak` binary ABI v1 containers (`docs/fret-pkg-abi-spec.md`).

`fret-loader` has zero external dependencies and targets both 64-bit native hosts and 32-bit `wasm32-unknown-unknown`. Cryptographic primitives (`BLAKE3_128`, `Ed25519`) and host lookup tables are injected as closures so the verifier stays hostless and deterministic.

## Verified Layers

- **Container envelopes (`container`)**: 48 B `.fretpak` directory & payload digest checks, 64 B `.fretb` header + 16 B zero-gap/zero-padding 14-section directory (`0x01..=0x0E`), role section ACLs, and optional/required 80 B domain-separated Ed25519 signature verification.
- **Admission & Mod bounds (`admission`)**: 48 B `0x01 StaticAdmission`, binary SemVer range checks, cumulative `MountProfile` quotas, 12-pool `PoolRelocationBase`, and Mod motion timing anti-strobe / anti-spin / anti-zombie-exit verification.
- **Ink, gradients, backgrounds, and typography (`ink_and_text`)**: Four-state `InkSlotId`, static RGBA finite/HDR checks, 64 B `TextStyle` 4-slot decoding & anti-micro-font clamping, 80 B `GradientTemplateDesc`, and 32 B `BgImageTemplateDesc`.
- **Type table & sparse imports (`type_table`)**: Frozen built-in `TypeId(0..=21)`, total `taint_of_type_id`, non-recursive `O(N+E)` `verify_type_table` (unboxed backward-reference acyclicity + recursive `List` + fixed-point taint), `relocate_type_id`, and 24 B `ImportedTokenSlotDesc`.
- **Structured expression DAGs (`expr_dag`)**: Zero-orphan `0x0D FlatExprDag` directory and single-pass `verify_single_flat_expr_dag` across all 32 opcodes (`0x01..=0x20`), including two-level `SecretWrap` monadic projection, atomic `Enum` construction, dual-layer nullability checks, `0 B` chained rich text, and `OP_FORMAT`.
- **Host bus bindings (`host_bus`)**: App-only `0x0A HostBusBindings` 32 B header and 5 descriptor tables (`ExternSlotDesc`, `ActionDesc`, `ControlWrapDesc`, `MaterialParamLayout`, `EntryPortDesc`).
