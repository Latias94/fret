# Fret Pre-1.0 Package Manifest, Binary Container ABI, and Zero-Trust Mod Evolution Specification (`fret-pkg-abi-spec` / `RFC v1.0-final`)

> **Status**: `v1.0-final` (**Frozen**; byte-for-byte aligned with the frozen [Core Language and Layout Specification](fret-language-spec.md) `v1.0-final`; 100% self-contained). Incorporates all red-team hardening rounds through `ABI-R7-1`–`ABI-R7-4` and final penetration calibrations `ABI-F1`–`ABI-F4`: (1) `OP_FIELD_OR_TUPLE_GET` natively supports `Secret<Struct>.field` and branchless `Secret<Struct?>?.field` monadic projection (`E506` flattening via `arg_c`), `OP_WRAP_SECRET (0x1F)` provides one-way promotion (`U -> SecretWrap(U)`, `U? -> SecretWrap(U?)`, and `Secret<U>? -> Secret<U?>`), and `OP_EQ_NE_CMP` strips `NULLABLE_TYPE_BIT` both before and after `unwrap_secret_of`; (2) `OP_MAKE_COMPOSITE` enforces exact per-slot `type_assignable_to_slot` matching and locks `NominalTypeKind::Enum` exclusively to single-instruction immutable Forms 1/2 (full `u16` discriminants; multi-field payloads packed into a single `Tuple`/`Struct`; runtime `OP_VARIANT_PAYLOAD_GET` verifies active discriminant), while `is_any_nullable` blocks both outer `T?` and inner `Secret<T?>` from `OP_LIST_LEN` and `_ =>` scalar arithmetic (`rt == joined_taint`), and `0x04 TypeTable` verifies unboxed acyclicity (`child_base < self_id`, forward references allowed only on boxed `List`) and fixed-point taint in non-recursive `O(N+E)` via `verify_type_table`; (3) freezes builtin `TypeId(0..=21)` and 16-bucket `out_coarse_ty`, adds `0 B` chained `OP_BUILD_RICH_TEXT (0x1E)` and `E210`-aligned `OP_FORMAT (0x20)`; (4) hardens `verify_mod_motion_timing` against strobe (`iterations > 16.0`) and zero-duration spin, completes 12-pool `PoolRelocationBase` (adding `type_base: u16`), extends `ImportedTokenSlotDesc` with `type_abi_hash: u64` and `local_type_id: u16` for cross-package `DiscreteEnum` tokens (`E612`), and enforces zeroed `target_min/max_excl_semver` on `ROLE_APP` `StaticAdmission`.

---

## 0. Package and Binary ABI Constitution (6 Physical Invariants)

1. **Single Semantic Source of Truth (`fret.toml`, Anti-LSP/Build Split-Brain)**: The sole legal manifest filename stack-wide is exact lowercase **`fret.toml`** (paired with **`fret.lock`**). Opening any single `.fret` file resolves upward to `PACKAGE_ROOT`. **Host build scripts (Rust `build.rs`, C++ CMake, Unreal `.Build.cs`) must never override `role`, `exports`, `dependencies`, `fonts`, `i18n`, or `lints`**, ensuring `fret-lsp`, headless previews, and release `.fretb` share 100% identical semantics.
2. **Zero-Parser / Zero-`unsafe` / Zero-Panic / Zero-Ambient-I/O Single-Pass Streaming Loader**: `.fretb` and `.fretpak` are little-endian, 16 B zero-gap aligned flat containers, with `.fretb`'s 14 sections ordered in strict single-pass topological ascending order `0x01..=0x0E`. `fret-loader` enforces `#![forbid(unsafe_code)]`, forbids raw pointer casts, unchecked arithmetic, and slice-index panics, bakes `.ftl` messages and primary font baseline metrics offline, and **performs zero ambient filesystem I/O** (all raw texture/font/audio bytes come through host-injected `AssetProvider`).
3. **Defense-in-Depth Zero-Trust Verification (Never Trust Unverified Self-Reported Metadata)**: Enforces header-plus-body domain-separated `BLAKE3-128` integrity, zero-gap all-zero padding, independent static lower-bound `derived_min` calculation across sections and `AssetProvider::probe_decoded_gpu_bytes`, non-recursive `0x04 TypeTable` acyclicity + fixed-point taint verification, zero-orphan structured `FlatExprDag` live-register bitmask + exact `TypeId(u16)` + total `taint_of_type_id` verification, offline ROM dynamic-slot bans + `NaN`/micro-font/negative-delay/strobe/spin-`iterations` bounds, **12-pool watermark relocation** (including `type_base`) + `LocaleInterner` interning, and runtime frame-boundary `ModRuntimeLedger` guards.
4. **Dual-Hash Zero-Second-Rebuild Isolation (`HostSchemaHash` vs `PresentationHash`)**: `HostSchemaHash` uses domain prefix `*b"fretb-v1-hostabi"` over lexicographically sorted FFI descriptors and `EntryPortDesc` root ports in `0x0A`. Pure presentation edits (layout, `skin`, `tokens`, `theme`, `keyframes`, private `state`) leave `HostSchemaHash` unchanged for **0-second host Rust/C++/C# rebuilds**, hot-reloading in place via `TemplateRom`'s stable `BLAKE3_64` + `value_type_hash` `Survivor Map`.
5. **Cross-Generation `@fret(N)` Frontend Isolation on One Shared `.fretb` ABI v1**: Major language generations (`@fret(1)`, future `@fret(2)`) isolate purely in frontend desugaring and compile to the same `.fretb` `ABI v1`. All `library` crates link statically into `app.fretb`; runtime `fret-loader` mounts only `ROLE_APP` and `ROLE_MOD`, so an `@fret(2)` host natively runs legacy `@fret(1)` Mods with zero translation.
6. **Binary Determinism for Mod Evolution and Multi-Mod Layering (Soft Degradation vs. Whole-Package Atomic Rollback)**: Only removing or renaming a non-critical `export part` triggers local soft degradation (`W601_MOD_STALE_PART`). Host token additions/reordering remain **100% backward-compatible** via demand-based sparse slot imports. Capability revocation (`W602`), missing/retyped tokens or enum discriminant drift (`E612`), wrong host/SemVer (`E609`), or static/runtime quota breaches (`W603`) perform **whole-package atomic Fail-Closed rollback via the 12-pool watermark**.

---

## 1. `fret.toml` Manifest, `fret.lock`, Dependency Resolution, and 48 B Flat `.fretpak`

### 1.1 Exact-Case Naming Law, Upward Discovery, and `[workspace]`

- **On-disk case check (`E601_MANIFEST_CASE_MISMATCH`)**: Even on case-insensitive filesystems (NTFS, APFS), the toolchain inspects `DirEntry::file_name` byte-for-byte; any non-lowercase `fret.toml`/`fret.lock` (e.g., `Fret.toml`) emits `E601` with a rename Quick-Fix.
- **Upward root discovery**: Opening any `.fret` file walks upward to locate `PACKAGE_ROOT` and any enclosing `[workspace]` root sharing a single deterministic `fret.lock`.

### 1.2 Three-Role Permission Matrix, Diamond Dependencies, and Mod `theme` Scope Lock

- Package identifiers use lowercase `[@scope/]pkg_name`. Package dependency graphs and intra-package import graphs must be strictly acyclic (`E602_CYCLIC_IMPORT`).
- `role = "library"` produces compile-time `.fretlib` archives linked statically into `app.fretb`; incompatible major versions exporting colliding public symbols emit `E615_DIAMOND_VERSION_CONFLICT`.
- `theme` declarations in `role = "mod"` apply only to Mod-owned `tokens` or register as host-selectable `export theme`s (never silently overwriting host defaults), with `PAINT | METRICS | LAYOUT` `diff_mask` independently recomputed at mount time.

| `package.role` | Allowed Dependency Roles | Allowed Top-Level Language Declarations | Compiled Artifact |
| --- | --- | --- | --- |
| **`"library"`** | `"library"` | All except `@mod override` (`extern`/`action` restricted to `export(package)` -> `E109`) | Compile-time archive `.fretlib` (statically linked into `app.fretb`) |
| **`"app"`** | `"library"` | All except `@mod override`; generates host `fret-bindgen` bindings | Self-contained host bundle **`.fretb` (`ROLE_APP`)** |
| **`"mod"`** | `"library"` (pure tokens/skins/types only) + `[mod] target` pointing to host `"app"` | Strictly bounded by **`E507_MOD_FORBIDDEN_DECL`**: `import`, `const`, constant `let`, `type`, `enum`, `struct`, `fn`, `tokens`, `theme`, `Emit`-free `keyframes`, `skin`, `@mod override` | Zero-trust patch **`.fretb` (`ROLE_MOD`)** or 48 B flat archive **`.fretpak`** |

### 1.3 `[exports]` Explicit Subpath Facade and Two-Class `import` Resolution

External packages and third-party Mods cannot bypass `[exports]` to import private internal files (`E603_PRIVATE_MODULE_IMPORT`):
1. **Relative intra-package imports (`./`, `../`)**: Must normalize inside `PACKAGE_ROOT/src/` with zero symlink escape (`E604_PATH_TRAVERSAL_FORBIDDEN`).
2. **Cross-package imports (`<pkg_id>` or `<pkg_id>/<subpath>`)**: Resolve package via `[dependencies]` (or `[mod] target`) and match normalized `<subpath>` strictly against the target's `[exports]` table (`E603` on miss).

### 1.4 `[fonts]`, `[assets]`, `[i18n]`, `[lints]`, and 48 B Anti-Poisoning Flat `.fretpak`

- **`[fonts]`**: Every `font_family` must resolve in `[fonts.families]` (`E605_UNDECLARED_FONT_FAMILY`), baking `16 B` `BakedFontMetrics` offline; BCP-47 `lang` tags intern into `UiTree`'s global **`LocaleInterner`** so Mod `lang: "ja"` hits host `lang_overrides` accurately.
- **`[assets]` & `AssetProvider`**: Content-addressed `BLAKE3_128` digests (`E606_MISSING_ASSET`); `.fretb` never embeds bulk binary assets. At mount time, **`AssetProvider::probe_decoded_gpu_bytes(&digest, kind, max_texture_dimension)`** (default `4096`) reads headers only and computes decoded VRAM via `checked_mul` (blocking PNG/KTX2 decompression bombs).
- **48 B Flat `.fretpak` (Single-File Workshop Mod Archive)**:
  - **48 B Header**: `0..8 magic = b"FRETPAK\0"`, `8..10 version = 1`, `10..12 flags = 0`, `12..16 entry_count: u32 ∈ 1..=4096`, `16..24 total_byte_len: u64` (`% 16 == 0`, `<= profile.max_mod_pak_bytes`, `== raw_pak.len()`), `24..32 reserved = 0`, `32..48 dir_blake3_128` (domain `*b"fretpak-v1-dir\0\0"` over `header[0..32] || dir_bytes`);
  - **`N × 32 B` Aligned Directory Entries**: `0..16 digest: [u8; 16]`, `16..24 byte_offset: u64` (`== align16(prev_end)`, all alignment/tail padding zero), `24..28 byte_len: u32 > 0`, `28 kind: u8`, `29..32 reserved = [0; 3]`;
  - **Uniform Payload Digest**: Every entry `0..N` satisfies **`digest == BLAKE3_128(payload)`** (natively supporting signed `mod.fretb` with trailing `64 B` Ed25519 signature). `entry[0]` must have `kind == 0` (`mod.fretb`, verified immediately on unpack); `entries[1..]` lock `1 <= kind <= 5` sorted strictly ascending by `(kind, digest)` with no duplicates.
- **`[i18n]`, `[controls]`, & `[lints]`**: Bidirectional `t(...)` validation (`E607_I18N_CONTRACT_MISMATCH`) baked into `0x0C`; optional `[controls] catalog = "<relative-path>"` declares a contained custom-control catalog path (`E604` on traversal/globs/symlink escape) shared identically across compiler, CLI, LSP, and preview tooling; `[lints]` adjusts warning lints only and never disables `E1xx`–`E6xx` hard errors.

### 1.5 Production `fret.toml` Exemplars

```toml
# === Exemplar 1: 3D Studio Host Application fret.toml (role = "app") ===
[package]
name = "studio_workbench"
version = "1.0.0"
role = "app"
fret = ">=1.0"
entry = "src/workbench.fret"

[dependencies]
"@fret_ui/controls" = { path = "../fret_ui_controls" }

[exports]
"." = "src/workbench.fret"
"./types" = "src/studio_types.fret"

[fonts.families]
"Inter" = { files = ["assets/fonts/Inter-Variable.ttf"], fallback = ["Noto Sans CJK SC", "Noto Sans Arabic"] }
"JetBrains Mono" = { files = ["assets/fonts/JetBrainsMono-Regular.ttf"] }

[fonts.lang_overrides]
"ja" = ["Noto Sans JP"]
"zh-Hant" = ["Noto Sans TC"]

[assets]
include = ["assets/icons/**/*.svg", "assets/textures/**/*.ktx2", "assets/cursors/**/*.png"]

[assets.cursors."eyedropper"]
file = "assets/cursors/eyedropper.png"
hotspot = [2, 22]

[i18n]
canonical = "locales/en-US.ftl"
locales = ["zh-CN", "ja-JP", "ar-SA"]

[lints]
empty_stretch_in_fit = "deny"
truncate_with_inline_margin = "warn"
```

```toml
# === Exemplar 2: Third-Party RPG Inventory Skin Pack fret.toml (role = "mod") ===
[package]
name = "obsidian_gold_inventory_mod"
version = "1.2.0"
role = "mod"
fret = ">=1.0"
entry = "src/override.fret"

[mod]
target = "@phantom_rpg/hud"
target_version = ">=1.0, <2.0" # encoded offline in 0x01 StaticAdmission as binary SemVer range [1,0,0]..[2,0,0)

[fonts.families]
"Cinzel Decorative" = { files = ["assets/CinzelDecorative-Bold.otf"] }

[assets]
include = ["assets/frames/*.png"]
```

---

## 2. Cross-Generation `@fret(N)` Compilation, `HostSchemaHash` Zero-Rebuild Isolation, and Canonical Hashes

- **Cross-generation execution**: `@fret(1)` and future `@fret(2)` desugar in the compiler frontend onto one `.fretb` `ABI v1`; an `@fret(2)` host `UiTree` runs legacy `@fret(1)` Mods natively.
- **Canonical little-endian `BLAKE3` & `E616`**:
  - `BLAKE3_64(msg) = u64::from_le_bytes(blake3(msg)[0..8])`;
  - `BLAKE3_128(msg) = blake3(msg)[0..16]`;
  - Link-time 64-bit hash collision among exported symbols within one package emits **`E616_SYMBOL_HASH_COLLISION`**.
- **Dual-hash contract**:
  - `App` `binding_hash` = **`HostSchemaHash`** (domain `*b"fretb-v1-hostabi"`, UTF-8 lexicographically ordered across all 5 tables of `0x0A HostBusBindings`: `extern`, `action`, FFI `struct`/`enum`/`VirtualAdapter<T>`, `wraps`, `@material`, and `EntryPortDesc` root ports);
  - `Mod` `binding_hash` = **`TargetPkgIdHash`** (domain `*b"fretb-v1-pkgid\0\0"`), decoupled from host internal logic updates;
  - `presentation_hash` identifies the full presentation snapshot for hot reload and `fret watch --remote`.
- **Cross-package non-exhaustive `enum` (`E213`) & per-part `ExportPartTable`**: Host DOM refactors preserving `export part` names and non-shrinking `Skin<...>` capabilities keep existing Mods compatible with zero recompilation.

---

## 3. `.fretb` Binary Container Format (Little-Endian, 16 B Zero-Gap, Strict Single-Pass Topological Order)

### 3.1 File Layout and 64-Byte Fixed Header (`FretbHeader`)

`.fretb` is a contiguous concatenation of **`64 B` fixed header** + **`N × 16 B` strictly ascending section directory (`1 <= N <= 16`)** + **zero-gap 16 B-aligned read-only sections (all alignment/tail padding bytes `0x00`)** + **optional trailing `64 B` Ed25519 signature**:

| Byte Offset | Field | Type | Semantics & Mount-Time Hard Verification |
| --- | --- | --- | --- |
| `0..8` | `magic` | `[u8; 8]` | Fixed magic `b"FRETB\x00\x01\x00"` (ABI v1.0; mismatch -> `E608`) |
| `8` | `role` | `u8` | `1 = App`, `2 = Mod` |
| `9` | `flags` | `u8` | `bit 0`: `HAS_SIGNATURE`; `bit 1`: `USES_HDR_COLOR` (hint only; Mod still verifies every color); `bit 2..7`: must be `0` |
| `10..12` | `section_count` | `u16` | Directory entries (`1..=16`, else `E608`) |
| `12..16` | `total_byte_len` | `u32` | Total container bytes excluding signature (`>= 64`, `% 16 == 0`, `total + sig_tail == raw_file.len()`, `== align16(last_sec_end)`) |
| `16..32` | `binding_hash` | `[u8; 16]` | `App` = `HostSchemaHash`; `Mod` = `TargetPkgIdHash` (mismatch -> `E609`) |
| `32..48` | `presentation_hash` | `[u8; 16]` | Presentation snapshot digest |
| `48..64` | `content_blake3_128` | `[u8; 16]` | **Header+body digest**: `BLAKE3_128(*b"fretb-v1-content" \|\| header[0..48] \|\| raw_file[64..total_byte_len])` |
| `total..total+64` | `ed25519_sig` (opt) | `[u8; 64]` | Present when `HAS_SIGNATURE == 1`; signs fixed `80 B` `*b"fretb-v1-ed25519" \|\| header[0..64]`; failure -> `E614`; `FretbHeader` exposes only cryptographically verified `signature_verified: bool` |

### 3.2 Strict Single-Pass Ascending 14-Section Directory (`0x01..=0x0E`)

Each `SectionEntry` is fixed `16 B`: `(kind: u16, version: u16, elem_count: u32, byte_offset: u32, byte_len: u32)`. Mount enforces: (1) `kind_raw > prev_kind_raw`; (2) `version == 1`; (3) `byte_len > 0`; (4) zero-gap `byte_offset == align16(prev_end)` with all padding zero; (5) `StaticAdmission.byte_len == 48`; (6) `App` requires `{0x01, 0x02, 0x0A, 0x0B}` and forbids `0x0E`; `Mod` requires `{0x01, 0x02, 0x0E}` and forbids `0x0A..=0x0C` (`E610`).

| `kind` | Section Name | Role | Single-Pass Verification, Unified `SecretWrap`, and 12-Pool Relocation |
| --- | --- | --- | --- |
| `0x01` | `StaticAdmission` | Shared (req, `48 B`) | Microsecond-0 fast reject on binary SemVer (`E609`) and `declared <= MountProfile` (`W603`); post-scan verifies `declared >= derived_min` (`E613`). See §3.7. |
| `0x02` | `StringAndSymPool` | Shared (req) | UTF-8 byte pool, string index table, and BCP-47 `locale` table interned into global **`LocaleInterner`**. |
| `0x03` | `AssetAndFontTable` | Shared | `AssetDescriptor` (`32 B`) + `BakedFontMetrics` (`16 B`); accumulates `derived_min` via `AssetProvider::probe_decoded_gpu_bytes`; relocates `font_base`/`asset_base`. |
| `0x04` | `TypeAndSchemaTable` | Shared | (1) **Shared Exact Nominal `TypeTable`**: defines local `TypeId(32..=32767)` relocated by **`type_base: u16`** (`base + type_base < 0x8000`) covering `Struct`/`Tuple`/`Enum` (multi-field enum variant payloads packed into an anonymous `Tuple`/`Struct` `PayloadTypeId` so every `Enum` variant has `0` or `1` payload)/`List<T>` and **`SecretWrap { inner: TypeId }`** (all `Secret<U>` uniformly encoded as `SecretWrap`); **unboxed value types (`Struct`/`Tuple`/`Enum`/`SecretWrap`) enforce strict backward references `child_base < self_id`** (eliminating infinite value cycles and nested `SecretWrap` -> `E506`), while **only boxed `List { elem }` may forward-reference `elem_base < total_types && elem_base != self_id`** (natively supporting recursive trees like `SceneNode`); non-recursive `O(N+E)` **`verify_type_table`** checks fixed-point taint (`ROLE_MOD` forbids `SecretWrap` and any non-public taint -> `E610`);<br>(2) **`DefinedSchemas`** (`TokenSchemaId(2..=255)`; `App` hot reload reuses same `(pkg_id_hash, schema_name_hash)` in place) + **`ImportedSchemas`** (demand-based `24 B` records `(slot_path_hash: u64, type_abi_hash: u64, local_slot: u16, expected_type_tag: u8, flags: u8, local_type_id: u16, reserved: u16)`, matching host `(global_schema, global_slot)` and verifying `DiscreteEnum` `type_abi_hash` against local `TypeTable[local_type_id]` -> `E612`; `0 = $view`, `1 = $env`). |
| `0x05` | `SizingAndCalcPool` | Shared | Static `SizingClampPool` & linear `CalcPool` (`<= 8` terms, finite `f32`, cached `has_percent`/`has_viewport_unit`); offline forbids `bit 27 == 1` and `bit 0 == 1`; relocates `sizing_clamp_base`/`calc_base` (`<= 0x07FF_FFFF`). |
| `0x06` | `RawTokenTables` | Shared | `16 B` `RawTokenSlot([u32; 4])` + `SlotTypeTag(u8)`; forbids `$view`/`$env`; validates & relocates `64 B` `TextStyle` (§3.3) and `Color` (`verify_static_rgba_slot`); Mod `export theme` clones host base and independently recomputes `diff_mask`. |
| `0x07` | `InkAndGradientPool` | Shared | Static RGBA table (`verify_static_rgba_slot`) + `80 B` `GradientTemplateDesc` + `32 B` `BgImageTemplateDesc` (§3.4); offline forbids `0b10`, gradient `bit 29 == 1`, and nested gradients; relocates `static_ink_base`/`static_grad_base`/`bg_image_base` and token colors. |
| `0x08` | `TextMetricsPool` | Shared | 10-property inheritable typography dedup table (`MetricField<T>`); applies §3.3 bounds & `LocaleInterner`; relocates `text_metrics_base`; excludes leaf `max_lines`. |
| `0x09` | `SkinAndKeyframeLut` | Shared | Discrete variants (`<= 64`) × 15-bit `PseudoState` LUT (`skin_lut_base`) & pure-static `KeyframeTrack` table (forbids `$view`/`$env`, `keyframe_base`); `ROLE_MOD` `Emit` -> `E504`; enforces **`verify_mod_motion_timing`** and updates `derived_min`. |
| `0x0A` | `HostBusBindings` | **[App only, req]** | `32 B` header + **5 lexicographically sorted `32 B` descriptor tables** (§3.5, including `EntryPortDesc`). |
| `0x0B` | `TemplateRom` | **[App only, req]** | Component templates, `TextLeafPayload`, `ExportPartTable`, `Survivor Map` stable `BLAKE3_64` + `value_type_hash: u64` index, and dynamic binding expected `(TypeId, taint)` records for `0x0D`. |
| `0x0C` | `I18nCatalog` | **[App only]** | Offline precompiled Fluent messages and inline rich-text slot signatures. |
| `0x0D` | `FlatExprDag` | Shared | Zero-orphan directory (`dag_base`, 4-state `DagOwnerKind`) + exact `TypeId(u16)` + total `taint_of_type_id` + structured live-mask + zeroed-unused-bits `FlatExprOp` (§3.6). |
| `0x0E` | `ModOverrides` | **[Mod only, req]** | Target `(comp_name_hash, part_name_hash, required_caps: u8)` + 15-bit `PseudoState` buckets referencing relocated 12-pool handles; verifies §3.8 bounds, `verify_mod_motion_timing`, and final `derived_min` against `0x01`. |

### 3.3 `TextStyle` 64-Byte (4 Consecutive `RawTokenSlot`) Layout, Anti-Micro-Font Phishing, and `LocaleInterner`

Each `TextStyle` composite token occupies **4 consecutive `TokenSlotId(u16)` (`64 B`)**:
- **`Slot + 0` (`16 B`)**: `w0 = present_mask: u32` (low 9 bits `0x01FF` = `font_family, font_size, font_weight, line_height, font_style, font_numeric, letter_spacing, lang, overflow_wrap`; upper 23 bits `0`), `w1 = local_font_family_id: u32`, `w2 = (font_weight: u16) | ((locale_id: u16) << 16)`, `w3 = (font_style: u8) | ((font_numeric: u8) << 8) | ((overflow_wrap: u8) << 16)` (top byte `0`);
- **`Slot + 1` (`16 B`)**: `w0 = font_size_unit_tag: u32`, `w1 = font_size_bits_or_calc_id: u32`, `w2 = line_height_f32_bits: u32` (finite `> 0.0`), `w3 = 0`;
- **`Slot + 2` (`16 B`)**: `w0 = letter_spacing_unit_tag: u32`, `w1 = letter_spacing_bits_or_calc_id: u32`, `w2 = 0`, `w3 = 0`;
- **`Slot + 3` (`16 B`)**: All `0` in `@fret(1)` (reserved for `@fret(2)` variable-font axes; non-zero -> `E608`).

Single-pass verification on `0x06`/`0x08` enforces: (1) unset payloads all zero, enum ranges (`<= 1`), `font_weight ∈ [1, 1000]`, `font_family_id < local_font_len`; (2) `ROLE_MOD` bans viewport units (`vw`/`vh`/`vmin`/`vmax` including `CalcPool.has_viewport_unit`), clamps `font_size` `dp`/`px ∈ [8.0, 64.0]` & `rem ∈ [0.5, 4.0]` (plus runtime `css_clamp` per frame), `line_height ∈ [0.8, 3.0]`, `letter_spacing` `dp`/`px ∈ [-8.0, 8.0]` & `rem ∈ [-0.1, 0.5]`, `StaticCalc` bans `%` (and viewport units for Mod); (3) relocates `font_family_id`, `calc_id` (`<= 0x07FF_FFFF`), and `locale_id` (via `LocaleInterner`).

### 3.4 CPU ROM Templates (`0x07`) vs. Per-Frame Multi-`@theme` GPU `PaintPayloadBuffer` SSBO

`QuadInstance <= 64 B` carries only 32-bit indices, separating immutable ROM templates from per-frame themed GPU SSBOs:
1. **CPU ROM Templates (`0x07`)**:
   - **`GradientTemplateDesc` (`80 B = 5 × 16 B`)**: `0..16` `(kind: u8 [0..=2], stop_count: u8 [2..=8], flags: u16 [bit 0 = OKLAB_INTERP], angle_or_from_rad: f32, center_x: f32, center_y: f32)`; `16..48` `stops_ink: [InkSlotId; 8]` (unused zero, no `0b10` or nested `0b11`); `48..80` `stops_pos: [f32; 8]` (finite, `[0.0, 1.0]`, non-decreasing); relocated by `static_grad_base`;
   - **`BgImageTemplateDesc` (`32 B = 2 × 16 B`)**: `0..16` `(asset_id: u32 [+ asset_base], tint: InkSlotId [0b00|0b01], fit: u8 [0..=3], repeat: u8 [0..=3], sampling: u8 [0..=1], flags: u8 [0], reserved: u32 [0])`; `16..32` `slice_top/bottom/start/end: f32` (finite `>= 0.0`, clamped proportionally by `min(1.0, dst / slice_sum)`); relocated by `bg_image_base`.
2. **Per-Frame GPU `PaintPayloadBuffer` SSBO**: Emission resolves premultiplied linear RGBA keyed by **`(TemplateId, ThemeContextId)`** into `GpuGradientPayload` (`176 B = 11 × 16 B`) and `GpuBgImagePayload` (`48 B = 3 × 16 B`), cached across frames until the corresponding `@theme` `PAINT` dirties (zero dual-`@theme` color bleed).

### 3.5 `HostBusBindings` (`0x0A`, App Only, 5 Lexicographically Sorted `32 B` Tables)

`32 B` header: `(extern_count: u32, action_count: u32, control_wrap_count: u32, material_count: u32, entry_port_count: u32, reserved: [u32; 3])` (`reserved == 0`), followed by 5 UTF-8 key-sorted `32 B` tables:
1. **`ExternSlotDesc` (`32 B`)**: `key_hash: u64`, `type_layout_hash: u64`, `slot_id: u32`, `byte_size: u32`, `byte_align: u16`, `flags: u16` (`bit 0 = READONLY`, `bit 1 = IS_OUTER_SECRET`, `bit 2 = CONTAINS_SECRET`), `secret_mask_table_offset: u32`;
2. **`ActionDesc` (`32 B`)**: `key_hash: u64`, `payload_layout_hash: u64`, `action_id: u32`, `payload_byte_size: u32`, `flags: u32` (`bit 0 = HAS_SECRET_FIELD`), `reserved: u32`;
3. **`ControlWrapDesc` (`32 B`)**: `controller_tag_hash: u64`, `protocol_hash: u64`, `tag_id: u32`, `flags: u32` (`bit 0 = ACCEPTS_SECRET`), `reserved: [u32; 2]`;
4. **`MaterialParamLayout` (`32 B`)**: `material_name_hash: u64`, `param_schema_hash: u64`, `byte_size: u32` (`<= 64 B`, 16 B aligned), `flags: u32`, `reserved: [u32; 2]`;
5. **`EntryPortDesc` (`32 B`)**: `comp_name_hash: u64`, `port_name_hash: u64`, `type_layout_hash: u64`, `port_kind: u8` (`0 = CompParam, 1 = Event, 2 = Out`), `flags: u8` (`bit 0 = REQUIRED, bit 1 = INOUT`), `port_id: u16`, `reserved: u32` (`== 0`).

### 3.6 Frozen Built-In `TypeId(0..=21)`, Total `taint_of_type_id`, and Structured `FlatExprDag` (`0x0D`)

#### 1. Frozen Built-In Primitive `TypeId(0..=21)` and 16-Bucket `out_coarse_ty` Mapping

In `TypeId(u16)`, `bit 15 = NULLABLE_TYPE_BIT (0x8000)` (`(T?)? ≡ T?`). Low 15 bits partition as:
- **`0..=21`**: 22 frozen primitive base IDs (`15 = TY_NULL_BASE_ID` is legal solely when ORed with `0x8000` as `TY_NULL_LITERAL = 0x800F`);
- **`22..=31`**: ABI v1 reserved dead zone (`taint_of_type_id` always returns `None`);
- **`32..=32767`**: `0x04 TypeTable` nominal types (`Struct`/`Tuple`/`Enum`/`List<T>`/`SecretWrap`), relocated by `reloc.type_base`.

| Base `TypeId` | Built-In Language Type | `out_coarse_ty` (4-bit) | Notes |
| --- | --- | --- | --- |
| `0` | `Bool` | `0` (`COARSE_BOOL`) | Boolean scalar |
| `1` / `2` | `Int` / `u64` (`RowKey`) | `1` (`COARSE_INT_U64`) | 64-bit integer / unsigned key handle |
| `3` | `Number` | `2` (`COARSE_NUMBER`) | `f64` scalar |
| `4` / `5` | `Ratio` / `RatioScale` (`1.4x`) | `3` (`COARSE_RATIO`) | `[0.0, 1.0]` ratio & line-height scale |
| `6` / `20` / `21` | `Length` / `Size` / `TrackSize` | `4` (`COARSE_LENGTH_SIZE`) | Length, axis sizing & grid track |
| `7` | `Angle` | `5` (`COARSE_ANGLE`) | Radian-normalized angle |
| `8` | `Duration` | `6` (`COARSE_DURATION`) | Millisecond-normalized duration |
| `9` | `Color` | `7` (`COARSE_COLOR`) | Premultiplied linear RGBA / `InkSlotId` |
| `10` | `Gradient` | `8` (`COARSE_GRADIENT`) | `2..=8`-stop gradient handle |
| `11` | `String` | `9` (`COARSE_STRING`) | UTF-8 string (`StrRef`) |
| `12` | `RichSpan` | `12` (`COARSE_RICH_SPAN`) | Inline rich-text span |
| `13` | `RichText` | `13` (`COARSE_RICH_TEXT`) | Multi-span rich text |
| `14`, `16..=19` | `AssetRef<Icon\|Image\|Cue\|Font\|Cursor>` | `10` (`COARSE_ASSET_REF`) | Five typed asset handles |
| `15` | `NullBase` (only `0x800F` legal) | `15` (`COARSE_NULL`) | Untyped `null` literal |
| `32..=32767` | Nominal `Enum` / Nominal `Struct\|Tuple\|List` | `11` (`COARSE_ENUM`) / `14` (`COARSE_COMPOSITE`) | `SecretWrap(inner)` forwards `coarse_ty_of(inner)` |

#### 2. Section Layout, Zero-Orphan Directory, and Four-State `DagOwnerKind`

`0x0D` layout: `16 B` header `(dag_count: u32, total_ops: u32, reserved: [u32; 2])` + `dag_count × 16 B` `DagDesc` `(op_offset: u32, op_len: u16, expected_result_ty_id: u16, expected_result_taint: u8, owner_kind: u8, owner_id: u16, const_base: u32)` + `total_ops × 8 B` `FlatExprOp` `(opcode: u8, flags: u8, arg_a: u16, arg_b: u16, arg_c: u16)`.

- **Zero-orphan compact directory**: enforces `16 + dag_count * 16 + total_ops * 8 == sec_len`, `op_offset == prev_end`, `1 <= op_len <= 256`, and final `prev_end == total_ops`.
- **`FlatExprOp.flags` layout**: `bit 0..2 = a/b/c_is_reg`, `bit 3..6 = out_coarse_ty (0..=15)`, `bit 7 = out_is_nullable`. All unused register flags, unused `arg_*` fields, and `OP_BRANCH_FALSE`'s upper 5 flag bits must be strictly zero; every opcode obeys the **`<= 3` explicit register arity invariant** (no implicit `(start_reg, count)` ranges).
- **Four-state `DagOwnerKind` & opcode zones**:
  - Shared pure static/algebraic **`0x01..=0x13`**: permitted for `AppComponent`/`AppSkin`/`ModOverride`/`ModSkin` (`ROLE_MOD` bans `$view(0)`, allows `$env(1)` slots `0..=1` only when `allow_mod_hdr_headroom == true`; `ModOverride`/`ModSkin`/`AppSkin` require `expected_result_taint == TAINT_PUBLIC`);
  - `OP_LOAD_PARAM (0x14)`: permitted for `AppComponent`/`AppSkin`/`ModSkin`;
  - Host/secret/rich-text extensions **`0x15..=0x20`**: `AppComponent` only (including `OP_WRAP_SECRET (0x1F)` and `OP_FORMAT (0x20)`).

#### 3. Unified `SecretWrap` Monadic Projection, Atomic `Enum` Construction, Dual-Layer Null Check, Chained Rich Text, and `OP_FORMAT`

- **Structured single-entry/single-exit branches & 256-bit live mask**: `OP_BRANCH_FALSE(cond, then_len, else_len)` (`<= 16` nested levels, upper 5 flag bits zero) paired with `OP_PHI_MERGE(then_reg, else_reg, branch_idx)` and `[u64; 4]` `live_mask` eliminates uninitialized reads and crossing jumps; `merge_branch_types` joins `(T, Null) -> T?` and `(T, T?) -> T?`.
- **One-way promotion `OP_WRAP_SECRET (0x1F)`**: strictly taint-increasing; supports `U -> SecretWrap(U)`, `U? -> SecretWrap(U?)`, and monadic flatten-lift `Secret<U>? (0b01) -> Secret<U?> (0b10)` (rejects `TY_NULL_LITERAL`, already-`TAINT_OUTER_SECRET` inputs, and mismatched targets), enabling `opt_sec ?? "fallback"`, `flag ? sec_str : "fallback"`, and `flag ? sec_point?.x : opt_sec_num`.
- **Branchless monadic projection `OP_FIELD_OR_TUPLE_GET (0x0E)`**: public/contains-secret containers require `arg_c == 0`; `SecretWrap(Struct)` and `SecretWrap(Struct?)` pass the target `SecretWrap` `TypeId` in `arg_c`, verified in `O(1)` with `E506` flattening (`Secret<Secret<U>> -> Secret<U>`, `Secret<Secret<U>?> -> Secret<U?>`) to support `sec_point.x` and `sec_opt?.x -> Secret<Number?>`.
- **Double-strip equality `OP_EQ_NE_CMP (0x0B)`**: strips outer `0x8000`, `SecretWrap`, and inner `0x8000` before comparing base types, supporting `RowKey == RowKey?`, `Secret<Int> == Int`, `Secret<Int>? == Int`, and `Secret<Int?> == Int?`; forces `SecretWrap(Bool)` whenever `joined_taint != TAINT_PUBLIC`.
- **Per-slot exact matching & atomic `Enum` construction `OP_MAKE_COMPOSITE (0x10)`**: supports 4 legal forms (empty/unit enum, 1-slot/payload enum, 2-slot direct, chained write), enforcing **`type_assignable_to_slot(val_ty, slot_ty)`** on every written slot (blocking `SecretWrap(String)` laundering into `AccountProfile.username: String`). **`NominalTypeKind::Enum` is strictly restricted to single-instruction immutable Forms 1 (`arg_b` = full `u16` variant) and 2 (`arg_c` = full `u16` variant; multi-field payloads packed as a single `Tuple`/`Struct`)—Forms 3 and 4 forbid `Enum`**, paired with runtime discriminant verification in `OP_VARIANT_PAYLOAD_GET` (mismatch yields single-slot `Fault`) and `Fault`-sentinel initialization for unwritten `Struct`/`Tuple` slots. Both `OP_LIST_LEN` and `_ =>` scalar fallback use dual-layer **`is_any_nullable`** to block both `T?` and `Secret<T?>`, and `_ =>` forbids `ContainsSecret` and locks `rt == joined_taint`.
- **`0 B` chained `OP_BUILD_RICH_TEXT (0x1E)` and `OP_FORMAT (0x20)`**:
  - `OP_BUILD_RICH_TEXT` accepts either a single `List<(Secret?)RichSpan>` register (`a_is_reg && !b_is_reg && !c_is_reg`, blocked on `Secret<List<?>?>` via `is_any_nullable`) or `0 B` chained `(opt_prev_rich, span_a, opt_span_b)` (`b_is_reg == true`, mixing public and secret spans with zero heap `Vec`), promoting any secret input to `SecretWrap(RichText)`;
  - `OP_FORMAT(opt_prev_str, val_reg, fmt_spec)` matches `E210` byte-for-byte: accepts only non-null `String | Int | u64 | Number | Ratio | Bool` and their `SecretWrap` (writing UTF-8 into `UiTree.frame_scratch_bytes` for `0 B` steady-state heap allocation), precision `arg_c = 0x0100 | (0..=18)` valid exclusively on `Number | Ratio` (and their `SecretWrap`), promoting any secret input to `SecretWrap(String)`.

### 3.7 `0x01 StaticAdmission` Exact `48 B` Binary Layout

| Byte Offset | Field | Type | Notes |
| --- | --- | --- | --- |
| `0..8` | `offscreen_layers`, `dynamic_ink_slots`, `dynamic_gradient_slots`, `dynamic_clamp_calc_slots` | `[u16; 4]` | Offscreen layer & 4 dynamic pool peaks (`>= derived_min`) |
| `8..16` | `concurrent_anim_tracks: u16`, `reserved_u16: u16` (`==0`), `max_blur_radius_dp: f32` | `8 B` | Concurrent tracks & finite non-negative max blur (`<= min(64.0, profile)`) |
| `16..24` | `font_atlas_bytes: u32`, `texture_atlas_bytes: u32` | `8 B` | Font/texture VRAM peaks (`>= sum(AssetProvider::probe_decoded_gpu_bytes)`) |
| `24..42` | `pkg_semver: [u16; 3]`, `target_min_semver: [u16; 3]`, `target_max_excl_semver: [u16; 3]` | `18 B` | Package version & `[min, max_excl)` host range (`App` requires `target_* == [0; 3]`) |
| `42..48` | `semver_flags: u16` (`bit 0 = HAS_TARGET_RANGE`, rest `0`), `reserved_u32: u32` (`==0`) | `6 B` | `Mod` requires `HAS_TARGET_RANGE == 1` & `min < max_excl`; `App` requires `0` & zero `target_*` |

### 3.8 `ROLE_MOD` Five-Capability Binary Hard Clamping Reference

| Capability | Mount-Time Static Gate (Violation -> `E613`) | Runtime Secondary Clamping |
| --- | --- | --- |
| **`Paint`** | SDR `[0.0, 1.0]` default (unless `allow_mod_hdr_headroom`); `outline.width <= 8dp`, `\|outline.offset\| <= 8dp`; **bans `cursor: .none`**; bans viewport units | Clamps RGB to `[0.0, 1.0]` in `OP_PURE_COLOR_OP` / dynamic gradients |
| **`Composite`** | `backdrop_blur <= min(64dp, profile.max_mod_blur_radius_dp)`; `box_shadow.blur <= 64dp`, `\|offset/spread\| <= 32dp`; bans viewport units | `css_clamp` during dynamic blur/shadow eval |
| **`Typography`** | `font_size`: `dp`/`px ∈ [8.0, 64.0]`, `rem ∈ [0.5, 4.0]`; `line_height ∈ [0.8, 3.0]`; `letter_spacing`: `dp`/`px ∈ [-8.0, 8.0]`, `rem ∈ [-0.1, 0.5]`; `text_outline.width <= 4dp`, `text_shadow.blur <= 4dp`, `\|offset\| <= 8dp`; bans viewport units & `%` | Per-frame `css_clamp(0.5*rem, v, min(4.0*rem, 64*dp))` |
| **`Transform`** | `scale`/`scale_x`/`scale_y ∈ [0.5, 1.5]`; `\|x\|, \|y\| <= 16dp`; `pivot ∈ [0%, 100%]^2`; `\|rotate\| <= 15deg`; bans viewport units | Per-frame animated output clamping |
| **`Motion`** | Enforces **`verify_mod_motion_timing`**: finite `duration_ms >= 0.0`, `delay_ms >= 0.0`, **`iterations ∈ [0.0, 16.0]`** (and **`iterations <= 1.0` when `duration_ms == 0.0`**), **`delay_ms + duration_ms * iterations <= 2000ms` (`phase: .exit <= 500ms`)**, bans `.infinite`, `reduced_motion: .keep`, and `Emit` (`E504`), `<= 4` tracks/part | Enforces `$env.prefers_reduced_motion` and `ModRuntimeLedger` total track cap |

---

## 4. Zero-Trust Mod Mount Admission (`MountProfile`), Frame-Boundary Ledger, and Evolution Matrix

### 4.1 Host `MountProfile` 16 Admission Parameters and Dual Defense Lines

1. `max_app_bundle_bytes: u32` (default `32 MiB`)
2. `max_mod_bundle_bytes: u32` (default `4 MiB`)
3. `max_mod_pak_bytes: u64` (default `64 MiB`)
4. `max_texture_dimension: u32` (default `4096`)
5. `require_ed25519_signature: bool`
6. `verify_optional_signature: bool`
7. `allow_mod_hdr_headroom: bool` (default `false`)
8. `max_mod_offscreen_layers: u16` (default `4`)
9. `max_mod_blur_radius_dp: f32` (hard cap `<= 64.0`)
10. `max_mod_dynamic_ink_slots: u16` (default `64`)
11. `max_mod_dynamic_gradient_slots: u16` (default `16`)
12. `max_mod_dynamic_clamp_calc_slots: u16` (default `32`)
13. `max_mod_total_anim_tracks: u16` (default `32`)
14. `max_mod_font_atlas_bytes: u32` (default `8 MiB`)
15. `max_mod_texture_atlas_bytes: u32` (default `16 MiB`)
16. `min_mod_cue_interval_ms: u16` (default `80 ms`)

- **Mount-time static defense**: `0x01` fast-rejects SemVer and self-reported quota overflow; full single-pass scan computes `derived_min` and verifies `declared >= derived_min` (`E613`) and cumulative `MountProfile` limits (`W603`).
- **Runtime frame-boundary defense (`ModRuntimeLedger`)**: When `for` loop amplification pushes live Mod allocations past `MountProfile`, the Mod is flagged **`Quarantined`** and atomically rolled back **at the next frame-prepare boundary** (never mutating the tree mid-Taffy recursion), emitting `W603`.

### 4.2 Multi-Mod 12-Pool Watermark Rollback, Compaction, and Cross-Version Evolution Matrix

Before mounting a Mod, snapshot **`PoolRelocationBase`** (12 pool bases including `type_base: u16`). Any mount failure truncates all 12 pools back to `base` in `O(1)` and releases newly allocated `TokenSchemaId`s with zero side effects on prior Mods. Toggling Mods in settings rebuilds only the active Mod overlay slice in priority order `[Mod_0, ..., Mod_{k-1}]` without touching the host `App` base pools.

| Host Evolution or Runtime Anomaly | Verdict | Deterministic Behavior |
| --- | --- | --- |
| Host refactors DOM preserving `export part` names & non-shrinking `Caps` | **100% compatible** | Existing `mod.fretb` applies unchanged with zero recompile |
| Host adds/reorders tokens or adds internal `extern`/`action` | **100% compatible** | Sparse slot relocation succeeds; `App` hot reload reuses `TokenSchemaId` |
| Host removes/renames a non-critical `export part badge` | **Local soft degradation (`W601_MOD_STALE_PART`)** | Skips stale part; remaining parts in the same Mod apply normally |
| Host tightens part caps so `ModReqCaps ⊈ HostCaps` | **Whole-package Fail-Closed (`W602_MOD_CAP_REVOKED`)** | Atomic 12-pool watermark rollback of entire Mod (prior Mods intact) |
| Host removes/retypes referenced token or changes `DiscreteEnum` discriminants | **Whole-package Fail-Closed (`E612_TOKEN_ABI_MISMATCH`)** | Atomic 12-pool watermark rollback |
| Host major version outside `[target_min, target_max_excl)` or wrong target game | **Fail-Closed (`E609`)** | Zero-allocation mount rejection |
| Tampered bundle (micro-font, value-type cycle, struct/enum laundering, strobe/spin `iterations`, orphan ops, PNG bomb, forged `.fretpak`) | **Fail-Closed hard reject (`E608`/`E611`/`E613`)** | Watermark rollback and bundle drop |
| Cumulative quota overflow, `> 254` schemas, `TypeId >= 32768`, or runtime loop amplification | **Whole-package Fail-Closed (`W603`)** | Atomic rejection or frame-boundary quarantine; prior Mods and 120Hz frame pacing preserved |

---

## 5. `fret-loader` Zero-`unsafe` / Zero-Panic Rust Core Verifier Blueprint (Verified via `rustc -D warnings` and Adversarial Test Suite)

```rust
#![forbid(unsafe_code)]

pub const FRETB_MAGIC: [u8; 8] = *b"FRETB\x00\x01\x00";
pub const FRETPAK_MAGIC: [u8; 8] = *b"FRETPAK\0";
pub const DOMAIN_CONTENT: &[u8; 16] = b"fretb-v1-content";
pub const DOMAIN_ED25519: &[u8; 16] = b"fretb-v1-ed25519";
pub const DOMAIN_HOSTABI: &[u8; 16] = b"fretb-v1-hostabi";
pub const DOMAIN_FRETPAK: &[u8; 16] = b"fretpak-v1-dir\0\0";
pub const FRETB_HEADER_LEN: usize = 64;
pub const FRETPAK_HEADER_LEN: usize = 48;
pub const FRETPAK_ENTRY_LEN: usize = 32;
pub const MAX_FRETPAK_ENTRIES: usize = 4096;
pub const SECTION_ENTRY_LEN: usize = 16;
pub const STATIC_ADMISSION_LEN: usize = 48;
pub const MAX_SECTIONS: usize = 16;
pub const EXPECTED_SECTION_VERSION: u16 = 1;
pub const CALC_POOL_INDEX_MASK: u32 = 0x07FF_FFFF;

#[inline]
pub fn align16(v: usize) -> Option<usize> {
    v.checked_add(15).map(|x| x & !15)
}

#[inline]
pub fn align16_u64(v: u64) -> Option<u64> {
    v.checked_add(15).map(|x| x & !15)
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BundleRole {
    App = 1,
    Mod = 2,
}

#[repr(u16)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SectionKind {
    StaticAdmission    = 0x01,
    StringAndSymPool   = 0x02,
    AssetAndFontTable  = 0x03,
    TypeAndSchemaTable = 0x04, // Shared TypeTable (unboxed backward refs + unified SecretWrap) + Defined/ImportedSchemas
    SizingAndCalcPool  = 0x05,
    RawTokenTables     = 0x06,
    InkAndGradient     = 0x07,
    TextMetricsPool    = 0x08,
    SkinAndKeyframe    = 0x09,
    HostBusBindings    = 0x0A, // App only (includes 5th EntryPortDesc table) -> Mod emits E610
    TemplateRom        = 0x0B, // App only -> Mod emits E610
    I18nCatalog        = 0x0C, // App only -> Mod emits E610
    FlatExprDag        = 0x0D,
    ModOverrides       = 0x0E, // Mod only
}

impl SectionKind {
    #[inline]
    pub const fn from_u16(raw: u16) -> Option<Self> {
        match raw {
            0x01 => Some(Self::StaticAdmission),
            0x02 => Some(Self::StringAndSymPool),
            0x03 => Some(Self::AssetAndFontTable),
            0x04 => Some(Self::TypeAndSchemaTable),
            0x05 => Some(Self::SizingAndCalcPool),
            0x06 => Some(Self::RawTokenTables),
            0x07 => Some(Self::InkAndGradient),
            0x08 => Some(Self::TextMetricsPool),
            0x09 => Some(Self::SkinAndKeyframe),
            0x0A => Some(Self::HostBusBindings),
            0x0B => Some(Self::TemplateRom),
            0x0C => Some(Self::I18nCatalog),
            0x0D => Some(Self::FlatExprDag),
            0x0E => Some(Self::ModOverrides),
            _ => None,
        }
    }

    #[inline]
    pub const fn bit(self) -> u32 {
        1u32 << (self as u16)
    }
}

const REQUIRED_APP_SECTIONS: u32 = SectionKind::StaticAdmission.bit()
    | SectionKind::StringAndSymPool.bit()
    | SectionKind::HostBusBindings.bit()
    | SectionKind::TemplateRom.bit();

const REQUIRED_MOD_SECTIONS: u32 = SectionKind::StaticAdmission.bit()
    | SectionKind::StringAndSymPool.bit()
    | SectionKind::ModOverrides.bit();

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadError {
    InvalidHeaderOrDigest,      // E608
    BindingOrVersionMismatch,   // E609
    ModForbiddenBinarySection,  // E610
    InvalidExprDagTopology,     // E611
    TokenAbiMismatch,           // E612
    ModPolicyOrBoundsViolation, // E613
    SignatureRequiredOrInvalid, // E614
    QuotaExceededFailClosed,    // W603
}

#[derive(Clone, Copy)]
pub struct SafeBytes<'a>(pub &'a [u8]);

impl<'a> SafeBytes<'a> {
    #[inline]
    pub fn slice(&self, offset: usize, len: usize) -> Option<&'a [u8]> {
        let end = offset.checked_add(len)?;
        self.0.get(offset..end)
    }
    #[inline]
    pub fn is_all_zero(&self, start: usize, end: usize) -> bool {
        match self.0.get(start..end) {
            Some(s) => s.iter().all(|&b| b == 0),
            None => false,
        }
    }
    #[inline] pub fn u8_at(&self, offset: usize) -> Option<u8> { self.0.get(offset).copied() }
    #[inline]
    pub fn u16_le(&self, offset: usize) -> Option<u16> {
        Some(u16::from_le_bytes(self.slice(offset, 2)?.try_into().ok()?))
    }
    #[inline]
    pub fn u32_le(&self, offset: usize) -> Option<u32> {
        Some(u32::from_le_bytes(self.slice(offset, 4)?.try_into().ok()?))
    }
    #[inline]
    pub fn u64_le(&self, offset: usize) -> Option<u64> {
        Some(u64::from_le_bytes(self.slice(offset, 8)?.try_into().ok()?))
    }
    #[inline]
    pub fn f32_le(&self, offset: usize) -> Option<f32> {
        Some(f32::from_bits(self.u32_le(offset)?))
    }
    #[inline]
    pub fn bytes16(&self, offset: usize) -> Option<[u8; 16]> {
        self.slice(offset, 16)?.try_into().ok()
    }
    #[inline]
    pub fn bytes64(&self, offset: usize) -> Option<[u8; 64]> {
        self.slice(offset, 64)?.try_into().ok()
    }
}

#[derive(Debug, Clone, Copy)]
pub struct FretbHeader {
    pub role: BundleRole,
    pub signature_verified: bool,
    pub uses_hdr_color: bool,
    pub section_count: u16,
    pub total_byte_len: u32,
    pub binding_hash: [u8; 16],
    pub presentation_hash: [u8; 16],
    pub content_blake3_128: [u8; 16],
}

#[derive(Debug, Clone, Copy)]
pub struct SectionEntry {
    pub kind: SectionKind,
    pub version: u16,
    pub elem_count: u32,
    pub byte_offset: u32,
    pub byte_len: u32,
}

/// 12-pool watermark relocation bases (including type_base: u16 to avoid 0x04 TypeTable collisions across bundles).
#[derive(Debug, Clone, Copy, Default)]
pub struct PoolRelocationBase {
    pub static_ink_base: u32,
    pub static_grad_base: u32,
    pub bg_image_base: u32,
    pub text_metrics_base: u32,
    pub sizing_clamp_base: u32,
    pub calc_base: u32,
    pub skin_lut_base: u32,
    pub keyframe_base: u32,
    pub dag_base: u32,
    pub font_base: u32,
    pub asset_base: u32,
    pub type_base: u16,
}

pub fn verify_fretpak_envelope(
    raw_pak: &[u8],
    max_mod_pak_bytes: u64,
    digest_dir_blake3_128: impl Fn(&[u8; 16], &[u8], &[u8]) -> [u8; 16],
    digest_payload_blake3_128: impl Fn(&[u8]) -> [u8; 16],
) -> Result<(usize, usize), LoadError> {
    if raw_pak.len() < FRETPAK_HEADER_LEN || (raw_pak.len() as u64) > max_mod_pak_bytes {
        return Err(LoadError::InvalidHeaderOrDigest);
    }
    let r = SafeBytes(raw_pak);
    if r.slice(0, 8) != Some(&FRETPAK_MAGIC)
        || r.u16_le(8) != Some(1)
        || r.u16_le(10) != Some(0)
        || r.u64_le(24) != Some(0)
    {
        return Err(LoadError::InvalidHeaderOrDigest);
    }
    let entry_count = r.u32_le(12).ok_or(LoadError::InvalidHeaderOrDigest)? as usize;
    let total_byte_len = r.u64_le(16).ok_or(LoadError::InvalidHeaderOrDigest)?;
    let dir_digest = r.bytes16(32).ok_or(LoadError::InvalidHeaderOrDigest)?;

    if entry_count == 0
        || entry_count > MAX_FRETPAK_ENTRIES
        || (total_byte_len % 16) != 0
        || total_byte_len != (raw_pak.len() as u64)
    {
        return Err(LoadError::InvalidHeaderOrDigest);
    }
    let dir_bytes_len = entry_count.checked_mul(FRETPAK_ENTRY_LEN).ok_or(LoadError::InvalidHeaderOrDigest)?;
    let header_prefix = r.slice(0, 32).ok_or(LoadError::InvalidHeaderOrDigest)?;
    let dir_bytes = r.slice(FRETPAK_HEADER_LEN, dir_bytes_len).ok_or(LoadError::InvalidHeaderOrDigest)?;
    if digest_dir_blake3_128(DOMAIN_FRETPAK, header_prefix, dir_bytes) != dir_digest {
        return Err(LoadError::InvalidHeaderOrDigest);
    }

    let mut prev_end = (FRETPAK_HEADER_LEN as u64)
        .checked_add(dir_bytes_len as u64)
        .ok_or(LoadError::InvalidHeaderOrDigest)?;
    let mut prev_asset_key: Option<(u8, [u8; 16])> = None;
    let mut bundle_span = (0usize, 0usize);
    let mut entry0_digest = [0u8; 16];

    for i in 0..entry_count {
        let off = FRETPAK_HEADER_LEN + i * FRETPAK_ENTRY_LEN;
        let digest   = r.bytes16(off).ok_or(LoadError::InvalidHeaderOrDigest)?;
        let byte_off = r.u64_le(off + 16).ok_or(LoadError::InvalidHeaderOrDigest)?;
        let byte_len = r.u32_le(off + 24).ok_or(LoadError::InvalidHeaderOrDigest)?;
        let kind     = r.u8_at(off + 28).ok_or(LoadError::InvalidHeaderOrDigest)?;
        if byte_len == 0 || !r.is_all_zero(off + 29, off + 32) {
            return Err(LoadError::InvalidHeaderOrDigest);
        }
        if i == 0 {
            if kind != 0 {
                return Err(LoadError::InvalidHeaderOrDigest);
            }
            bundle_span = (
                usize::try_from(byte_off).map_err(|_| LoadError::InvalidHeaderOrDigest)?,
                byte_len as usize,
            );
            entry0_digest = digest;
        } else {
            if !(1..=5).contains(&kind) {
                return Err(LoadError::InvalidHeaderOrDigest);
            }
            let key = (kind, digest);
            if let Some(prev) = prev_asset_key {
                if key <= prev {
                    return Err(LoadError::InvalidHeaderOrDigest);
                }
            }
            prev_asset_key = Some(key);
        }
        let expected_off = align16_u64(prev_end).ok_or(LoadError::InvalidHeaderOrDigest)?;
        if byte_off != expected_off {
            return Err(LoadError::InvalidHeaderOrDigest);
        }
        let pad_start = usize::try_from(prev_end).map_err(|_| LoadError::InvalidHeaderOrDigest)?;
        let pad_end = usize::try_from(expected_off).map_err(|_| LoadError::InvalidHeaderOrDigest)?;
        if !r.is_all_zero(pad_start, pad_end) {
            return Err(LoadError::InvalidHeaderOrDigest);
        }
        prev_end = byte_off.checked_add(byte_len as u64).ok_or(LoadError::InvalidHeaderOrDigest)?;
        if prev_end > total_byte_len {
            return Err(LoadError::InvalidHeaderOrDigest);
        }
    }

    let expected_total = align16_u64(prev_end).ok_or(LoadError::InvalidHeaderOrDigest)?;
    let tail_start = usize::try_from(prev_end).map_err(|_| LoadError::InvalidHeaderOrDigest)?;
    if expected_total != total_byte_len || !r.is_all_zero(tail_start, raw_pak.len()) {
        return Err(LoadError::InvalidHeaderOrDigest);
    }
    let bundle_bytes = r.slice(bundle_span.0, bundle_span.1).ok_or(LoadError::InvalidHeaderOrDigest)?;
    if digest_payload_blake3_128(bundle_bytes) != entry0_digest {
        return Err(LoadError::InvalidHeaderOrDigest);
    }
    Ok(bundle_span)
}

#[inline]
pub fn verify_static_rgba_slot(rgba: [f32; 4], role: BundleRole, allow_mod_hdr: bool) -> Result<(), LoadError> {
    let [r, g, b, a] = rgba;
    if !r.is_finite()
        || !g.is_finite()
        || !b.is_finite()
        || !a.is_finite()
        || r < 0.0
        || g < 0.0
        || b < 0.0
        || !(0.0..=1.0).contains(&a)
    {
        return Err(LoadError::ModPolicyOrBoundsViolation);
    }
    if role == BundleRole::Mod && !allow_mod_hdr && (r > 1.0 || g > 1.0 || b > 1.0) {
        return Err(LoadError::ModPolicyOrBoundsViolation);
    }
    Ok(())
}

/// Mod motion timing verification (required on 0x09 and 0x0E): blocks strobe (iterations > 16), zero-duration spin, and zombie exit-snapshot DoS.
#[inline]
pub fn verify_mod_motion_timing(
    duration_ms: f32,
    delay_ms: f32,
    iterations: f32,
    is_exit_phase: bool,
    is_infinite: bool,
    reduced_motion_keep: bool,
) -> Result<(), LoadError> {
    if is_infinite
        || reduced_motion_keep
        || !duration_ms.is_finite()
        || !delay_ms.is_finite()
        || !iterations.is_finite()
        || duration_ms < 0.0
        || delay_ms < 0.0
        || !(0.0..=16.0).contains(&iterations)
        || (duration_ms == 0.0 && iterations > 1.0)
    {
        return Err(LoadError::ModPolicyOrBoundsViolation);
    }
    let total = delay_ms + duration_ms * iterations;
    let cap = if is_exit_phase { 500.0 } else { 2000.0 };
    if !total.is_finite() || total > cap {
        return Err(LoadError::ModPolicyOrBoundsViolation);
    }
    Ok(())
}

const DYNAMIC_INK_BIT: u32      = 1 << 31;
const TOKEN_INK_BIT: u32        = 1 << 30;
const INK_TAG_MASK: u32         = DYNAMIC_INK_BIT | TOKEN_INK_BIT;
const GRADIENT_INK_BITS: u32    = DYNAMIC_INK_BIT | TOKEN_INK_BIT;
const GRADIENT_DYNAMIC_BIT: u32 = 1 << 29;
const GRADIENT_INDEX_MASK: u32  = 0x1FFF_FFFF;
const INK_INDEX_MASK: u32       = !INK_TAG_MASK;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct InkSlotId(pub u32);

impl InkSlotId {
    #[inline] pub const fn from_static_rgba(index: u32) -> Self { Self(index & INK_INDEX_MASK) }
    #[inline] pub const fn from_token(schema: u8, slot: u16) -> Self {
        Self(TOKEN_INK_BIT | ((schema as u32) << 16) | (slot as u32))
    }
    #[inline] pub const fn from_dynamic_slot(index: u32) -> Self { Self(DYNAMIC_INK_BIT | (index & INK_INDEX_MASK)) }
    #[inline] pub const fn from_gradient(index: u32, is_dynamic_slot: bool) -> Self {
        let dyn_bit = if is_dynamic_slot { GRADIENT_DYNAMIC_BIT } else { 0 };
        Self(GRADIENT_INK_BITS | dyn_bit | (index & GRADIENT_INDEX_MASK))
    }
    #[inline] pub const fn is_token(self) -> bool    { (self.0 & INK_TAG_MASK) == TOKEN_INK_BIT }
    #[inline] pub const fn is_dynamic(self) -> bool  { (self.0 & INK_TAG_MASK) == DYNAMIC_INK_BIT }
    #[inline] pub const fn is_gradient(self) -> bool { (self.0 & INK_TAG_MASK) == GRADIENT_INK_BITS }
    #[inline] pub const fn gradient_slot(self) -> Option<(bool, usize)> {
        if self.is_gradient() {
            Some(((self.0 & GRADIENT_DYNAMIC_BIT) != 0, (self.0 & GRADIENT_INDEX_MASK) as usize))
        } else {
            None
        }
    }
    #[inline] pub const fn as_token(self) -> Option<(u8, u16)> {
        if self.is_token() {
            Some((((self.0 >> 16) & 0xFF) as u8, (self.0 & 0xFFFF) as u16))
        } else {
            None
        }
    }
    #[inline] pub const fn pool_index(self) -> usize { (self.0 & INK_INDEX_MASK) as usize }
}

pub fn verify_and_relocate_rom_ink(
    raw: InkSlotId,
    allow_gradient: bool,
    local_rgba_len: u32,
    local_gradient_len: u32,
    reloc: &PoolRelocationBase,
    resolve_color_token: impl Fn(u8, u16) -> Option<(u8, u16)>,
) -> Result<InkSlotId, LoadError> {
    if raw.is_dynamic() {
        return Err(LoadError::ModPolicyOrBoundsViolation);
    }
    if let Some((is_dyn, idx)) = raw.gradient_slot() {
        let idx_u32 = idx as u32;
        if !allow_gradient || is_dyn || idx_u32 >= local_gradient_len {
            return Err(LoadError::ModPolicyOrBoundsViolation);
        }
        let global_idx = reloc.static_grad_base.checked_add(idx_u32)
            .filter(|&v| v <= GRADIENT_INDEX_MASK)
            .ok_or(LoadError::QuotaExceededFailClosed)?;
        return Ok(InkSlotId::from_gradient(global_idx, false));
    }
    if let Some((local_schema, local_slot)) = raw.as_token() {
        if (raw.0 & 0x3F00_0000) != 0 || local_schema < 2 {
            return Err(LoadError::TokenAbiMismatch);
        }
        let (global_schema, global_slot) = resolve_color_token(local_schema, local_slot)
            .filter(|&(gs, _)| gs >= 2)
            .ok_or(LoadError::TokenAbiMismatch)?;
        return Ok(InkSlotId::from_token(global_schema, global_slot));
    }
    let local_idx = raw.pool_index() as u32;
    if local_idx >= local_rgba_len {
        return Err(LoadError::InvalidHeaderOrDigest);
    }
    let global_idx = reloc.static_ink_base.checked_add(local_idx)
        .filter(|&v| v <= INK_INDEX_MASK)
        .ok_or(LoadError::QuotaExceededFailClosed)?;
    Ok(InkSlotId::from_static_rgba(global_idx))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextStyleTokenSlots {
    pub present_mask: u32,
    pub font_family_id: u32,
    pub font_weight: u16,
    pub locale_id: u16,
    pub font_style: u8,
    pub font_numeric: u8,
    pub overflow_wrap: u8,
    pub font_size_parts: (u32, u32),
    pub line_height_bits: u32,
    pub letter_spacing_parts: (u32, u32),
}

pub const LEN_TAG_PX: u32          = 3;
pub const LEN_TAG_DP: u32          = 4;
pub const LEN_TAG_REM: u32         = 5;
pub const LEN_TAG_VW: u32          = 11;
pub const LEN_TAG_VH: u32          = 12;
pub const LEN_TAG_VMIN: u32        = 13;
pub const LEN_TAG_VMAX: u32        = 14;
pub const LEN_TAG_STATIC_CALC: u32 = 15;

#[inline]
fn is_viewport_len_tag(tag: u32) -> bool {
    matches!(tag, LEN_TAG_VW | LEN_TAG_VH | LEN_TAG_VMIN | LEN_TAG_VMAX)
}

#[inline]
fn is_valid_non_percent_len_tag(tag: u32) -> bool {
    matches!(tag, LEN_TAG_PX | LEN_TAG_DP | LEN_TAG_REM | LEN_TAG_STATIC_CALC) || is_viewport_len_tag(tag)
}

impl TextStyleTokenSlots {
    pub fn decode_verify_and_relocate(
        s: [[u32; 4]; 4],
        local_font_len: u32,
        local_calc_len: u32,
        reloc: &PoolRelocationBase,
        role: BundleRole,
        resolve_interned_locale: impl Fn(u16) -> Option<u16>,
        calc_flags_of: impl Fn(u32) -> Option<(bool, bool)>,
    ) -> Result<Self, LoadError> {
        if s[3] != [0, 0, 0, 0]
            || s[1][3] != 0
            || s[2][2] != 0
            || s[2][3] != 0
            || (s[0][0] & !0x01FF) != 0
            || (s[0][3] & 0xFF00_0000) != 0
        {
            return Err(LoadError::InvalidHeaderOrDigest);
        }
        let pm = s[0][0];
        let mut font_family_id = s[0][1];
        let font_weight = (s[0][2] & 0xFFFF) as u16;
        let mut locale_id = (s[0][2] >> 16) as u16;
        let font_style = (s[0][3] & 0xFF) as u8;
        let font_numeric = ((s[0][3] >> 8) & 0xFF) as u8;
        let overflow_wrap = ((s[0][3] >> 16) & 0xFF) as u8;

        if ((pm & (1 << 0)) == 0 && font_family_id != 0)
            || ((pm & (1 << 1)) == 0 && (s[1][0] != 0 || s[1][1] != 0))
            || ((pm & (1 << 2)) == 0 && font_weight != 0)
            || ((pm & (1 << 3)) == 0 && s[1][2] != 0)
            || ((pm & (1 << 4)) == 0 && font_style != 0)
            || ((pm & (1 << 5)) == 0 && font_numeric != 0)
            || ((pm & (1 << 6)) == 0 && (s[2][0] != 0 || s[2][1] != 0))
            || ((pm & (1 << 7)) == 0 && locale_id != 0)
            || ((pm & (1 << 8)) == 0 && overflow_wrap != 0)
        {
            return Err(LoadError::InvalidHeaderOrDigest);
        }
        if font_style > 1 || font_numeric > 1 || overflow_wrap > 1 {
            return Err(LoadError::InvalidHeaderOrDigest);
        }
        if (pm & (1 << 0)) != 0 {
            if font_family_id >= local_font_len {
                return Err(LoadError::InvalidHeaderOrDigest);
            }
            font_family_id = reloc.font_base.checked_add(font_family_id)
                .ok_or(LoadError::QuotaExceededFailClosed)?;
        }

        let mut font_size_parts = (s[1][0], s[1][1]);
        if (pm & (1 << 1)) != 0 {
            let (tag, raw) = font_size_parts;
            if !is_valid_non_percent_len_tag(tag) || (role == BundleRole::Mod && is_viewport_len_tag(tag)) {
                return Err(LoadError::ModPolicyOrBoundsViolation);
            }
            if tag == LEN_TAG_STATIC_CALC {
                let (has_pct, has_vp) = (raw < local_calc_len)
                    .then(|| calc_flags_of(raw))
                    .flatten()
                    .ok_or(LoadError::ModPolicyOrBoundsViolation)?;
                if has_pct || (role == BundleRole::Mod && has_vp) {
                    return Err(LoadError::ModPolicyOrBoundsViolation);
                }
                let global_calc = reloc.calc_base.checked_add(raw)
                    .filter(|&v| v <= CALC_POOL_INDEX_MASK)
                    .ok_or(LoadError::QuotaExceededFailClosed)?;
                font_size_parts = (tag, global_calc);
            } else {
                let v = f32::from_bits(raw);
                if !v.is_finite() || v <= 0.0 {
                    return Err(LoadError::ModPolicyOrBoundsViolation);
                }
                if role == BundleRole::Mod
                    && (((tag == LEN_TAG_DP || tag == LEN_TAG_PX) && !(8.0..=64.0).contains(&v))
                        || (tag == LEN_TAG_REM && !(0.5..=4.0).contains(&v)))
                {
                    return Err(LoadError::ModPolicyOrBoundsViolation);
                }
            }
        }
        if (pm & (1 << 2)) != 0 && !(1..=1000).contains(&font_weight) {
            return Err(LoadError::ModPolicyOrBoundsViolation);
        }
        if (pm & (1 << 3)) != 0 {
            let lh = f32::from_bits(s[1][2]);
            if !lh.is_finite() || lh <= 0.0 || (role == BundleRole::Mod && !(0.8..=3.0).contains(&lh)) {
                return Err(LoadError::ModPolicyOrBoundsViolation);
            }
        }

        let mut letter_spacing_parts = (s[2][0], s[2][1]);
        if (pm & (1 << 6)) != 0 {
            let (tag, raw) = letter_spacing_parts;
            if !is_valid_non_percent_len_tag(tag) || (role == BundleRole::Mod && is_viewport_len_tag(tag)) {
                return Err(LoadError::ModPolicyOrBoundsViolation);
            }
            if tag == LEN_TAG_STATIC_CALC {
                let (has_pct, has_vp) = (raw < local_calc_len)
                    .then(|| calc_flags_of(raw))
                    .flatten()
                    .ok_or(LoadError::ModPolicyOrBoundsViolation)?;
                if has_pct || (role == BundleRole::Mod && has_vp) {
                    return Err(LoadError::ModPolicyOrBoundsViolation);
                }
                let global_calc = reloc.calc_base.checked_add(raw)
                    .filter(|&v| v <= CALC_POOL_INDEX_MASK)
                    .ok_or(LoadError::QuotaExceededFailClosed)?;
                letter_spacing_parts = (tag, global_calc);
            } else {
                let v = f32::from_bits(raw);
                if !v.is_finite() {
                    return Err(LoadError::ModPolicyOrBoundsViolation);
                }
                if role == BundleRole::Mod
                    && (((tag == LEN_TAG_DP || tag == LEN_TAG_PX) && v.abs() > 8.0)
                        || (tag == LEN_TAG_REM && !(-0.1..=0.5).contains(&v)))
                {
                    return Err(LoadError::ModPolicyOrBoundsViolation);
                }
            }
        }
        if (pm & (1 << 7)) != 0 {
            locale_id = resolve_interned_locale(locale_id).ok_or(LoadError::InvalidHeaderOrDigest)?;
        }

        Ok(Self {
            present_mask: pm,
            font_family_id,
            font_weight,
            locale_id,
            font_style,
            font_numeric,
            overflow_wrap,
            font_size_parts,
            line_height_bits: s[1][2],
            letter_spacing_parts,
        })
    }
}

/// Frozen built-in primitive TypeId(0..=21) table, nominal TypeTable verification, and total taint_of_type_id:
/// Every Secret<U> encodes as an explicit SecretWrap entry in 0x04 TypeTable (inherent = OUTER_SECRET).
pub const NULLABLE_TYPE_BIT: u16     = 0x8000;
pub const TY_BOOL_ID: u16            = 0;
pub const TY_INT_ID: u16             = 1;
pub const TY_U64_ID: u16             = 2;  // u64 / RowKey
pub const TY_NUMBER_ID: u16          = 3;
pub const TY_RATIO_ID: u16           = 4;
pub const TY_RATIO_SCALE_ID: u16     = 5;  // 1.4x RatioScale
pub const TY_LENGTH_ID: u16          = 6;
pub const TY_ANGLE_ID: u16           = 7;
pub const TY_DURATION_ID: u16        = 8;
pub const TY_COLOR_ID: u16           = 9;
pub const TY_GRADIENT_ID: u16        = 10;
pub const TY_STRING_ID: u16          = 11;
pub const TY_RICH_SPAN_ID: u16       = 12;
pub const TY_RICH_TEXT_ID: u16       = 13;
pub const TY_ASSET_ICON_ID: u16      = 14;
pub const TY_NULL_BASE_ID: u16       = 15; // Legal solely when ORed with NULLABLE_TYPE_BIT (0x800F)
pub const TY_ASSET_IMAGE_ID: u16     = 16;
pub const TY_ASSET_CUE_ID: u16       = 17;
pub const TY_ASSET_FONT_ID: u16      = 18;
pub const TY_ASSET_CURSOR_ID: u16    = 19;
pub const TY_SIZE_SPEC_ID: u16       = 20;
pub const TY_TRACK_SIZE_ID: u16      = 21;
pub const BUILTIN_TYPE_LIMIT: u16    = 22;
pub const TY_NULL_LITERAL: u16       = NULLABLE_TYPE_BIT | TY_NULL_BASE_ID;
pub const FIRST_NOMINAL_TYPE_ID: u16 = 32;

pub const TAINT_PUBLIC: u8          = 0b00;
pub const TAINT_CONTAINS_SECRET: u8 = 0b01;
pub const TAINT_OUTER_SECRET: u8    = 0b10;

pub const SLOT_TYPE_TAG_DISCRETE_ENUM: u8 = 11;

#[inline]
pub const fn is_valid_builtin_base(base_ty: u16) -> bool {
    base_ty < BUILTIN_TYPE_LIMIT && base_ty != TY_NULL_BASE_ID
}

#[inline]
pub const fn builtin_coarse_ty(base_ty: u16) -> Option<u8> {
    match base_ty {
        TY_BOOL_ID => Some(0),
        TY_INT_ID | TY_U64_ID => Some(1),
        TY_NUMBER_ID => Some(2),
        TY_RATIO_ID | TY_RATIO_SCALE_ID => Some(3),
        TY_LENGTH_ID | TY_SIZE_SPEC_ID | TY_TRACK_SIZE_ID => Some(4),
        TY_ANGLE_ID => Some(5),
        TY_DURATION_ID => Some(6),
        TY_COLOR_ID => Some(7),
        TY_GRADIENT_ID => Some(8),
        TY_STRING_ID => Some(9),
        TY_ASSET_ICON_ID | TY_ASSET_IMAGE_ID | TY_ASSET_CUE_ID | TY_ASSET_FONT_ID | TY_ASSET_CURSOR_ID => Some(10),
        TY_RICH_SPAN_ID => Some(12),
        TY_RICH_TEXT_ID => Some(13),
        TY_NULL_BASE_ID => Some(15),
        _ => None,
    }
}

#[inline]
pub const fn join_taint(a: u8, b: u8) -> u8 {
    if ((a | b) & TAINT_OUTER_SECRET) != 0 {
        TAINT_OUTER_SECRET
    } else if ((a | b) & TAINT_CONTAINS_SECRET) != 0 {
        TAINT_CONTAINS_SECRET
    } else {
        TAINT_PUBLIC
    }
}

#[inline]
pub fn taint_of_type_id(
    ty_id: u16,
    nominal_inherent_taint_of: &impl Fn(u16) -> Option<u8>,
) -> Option<u8> {
    if ty_id == TY_NULL_LITERAL {
        return Some(TAINT_PUBLIC);
    }
    let base_ty = ty_id & !NULLABLE_TYPE_BIT;
    let base_taint = if base_ty < FIRST_NOMINAL_TYPE_ID {
        if !is_valid_builtin_base(base_ty) {
            return None;
        }
        TAINT_PUBLIC
    } else {
        nominal_inherent_taint_of(base_ty).filter(|&t| t <= TAINT_OUTER_SECRET)?
    };
    if (ty_id & NULLABLE_TYPE_BIT) != 0 {
        Some(if base_taint == TAINT_PUBLIC { TAINT_PUBLIC } else { TAINT_CONTAINS_SECRET })
    } else {
        Some(base_taint)
    }
}

/// 0x04 TypeTable nominal type header (for O(N+E) non-recursive value-type acyclicity and fixed-point taint verification).
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NominalTypeKind {
    Struct     = 0,
    Tuple      = 1,
    Enum       = 2,
    List       = 3,
    SecretWrap = 4,
}

#[derive(Debug, Clone, Copy)]
pub struct NominalTypeHeader {
    pub kind: NominalTypeKind,
    pub declared_taint: u8,
    pub child_offset: u32,
    pub child_count: u16,
}

/// 0x04 TypeTable non-recursive single-pass verification:
/// 1) Struct/Tuple/Enum/SecretWrap enforce strict backward refs child_base < self_id (eliminates value-type cycles and nested SecretWrap);
/// 2) Only boxed List permits forward refs elem_base < total_types (with elem_base != self_id), supporting recursive trees like SceneNode;
/// 3) Single-pass check that each declared taint equals the fixed-point disjunction of children, zero recursion and sound against taint under-reporting.
pub fn verify_type_table(
    headers: &[NominalTypeHeader],
    children: &[u16],
    role: BundleRole,
) -> Result<(), LoadError> {
    let total_nominal = headers.len();
    let max_nominal = (NULLABLE_TYPE_BIT as usize) - (FIRST_NOMINAL_TYPE_ID as usize);
    if total_nominal > max_nominal {
        return Err(LoadError::QuotaExceededFailClosed);
    }

    let mut cursor: usize = 0;
    for (k, h) in headers.iter().enumerate() {
        let self_id = FIRST_NOMINAL_TYPE_ID + (k as u16);
        let off = h.child_offset as usize;
        let cnt = h.child_count as usize;
        if off != cursor {
            return Err(LoadError::InvalidHeaderOrDigest);
        }
        let end = off.checked_add(cnt).ok_or(LoadError::InvalidHeaderOrDigest)?;
        let kids = children.get(off..end).ok_or(LoadError::InvalidHeaderOrDigest)?;
        cursor = end;

        if role == BundleRole::Mod
            && (h.kind == NominalTypeKind::SecretWrap || h.declared_taint != TAINT_PUBLIC)
        {
            return Err(LoadError::ModForbiddenBinarySection);
        }

        match h.kind {
            NominalTypeKind::SecretWrap => {
                if kids.len() != 1 || h.declared_taint != TAINT_OUTER_SECRET {
                    return Err(LoadError::InvalidHeaderOrDigest);
                }
                let inner = kids[0];
                if inner == TY_NULL_LITERAL {
                    return Err(LoadError::InvalidHeaderOrDigest);
                }
                let inner_base = inner & !NULLABLE_TYPE_BIT;
                if inner_base < FIRST_NOMINAL_TYPE_ID {
                    if !is_valid_builtin_base(inner_base) {
                        return Err(LoadError::InvalidHeaderOrDigest);
                    }
                } else {
                    if inner_base >= self_id {
                        return Err(LoadError::InvalidHeaderOrDigest);
                    }
                    let target = &headers[(inner_base - FIRST_NOMINAL_TYPE_ID) as usize];
                    // Statically forbids nested Secret<Secret<U>> and Secret<Secret<U>?> (E506)
                    if target.kind == NominalTypeKind::SecretWrap {
                        return Err(LoadError::InvalidHeaderOrDigest);
                    }
                }
            }
            NominalTypeKind::Struct | NominalTypeKind::Tuple | NominalTypeKind::Enum => {
                if h.declared_taint > TAINT_CONTAINS_SECRET {
                    return Err(LoadError::InvalidHeaderOrDigest);
                }
                let mut any_secret = false;
                for &c in kids {
                    if c == TY_NULL_LITERAL {
                        return Err(LoadError::InvalidHeaderOrDigest);
                    }
                    let c_base = c & !NULLABLE_TYPE_BIT;
                    if c_base < FIRST_NOMINAL_TYPE_ID {
                        if !is_valid_builtin_base(c_base) {
                            return Err(LoadError::InvalidHeaderOrDigest);
                        }
                    } else {
                        if c_base >= self_id {
                            return Err(LoadError::InvalidHeaderOrDigest);
                        }
                        let target = &headers[(c_base - FIRST_NOMINAL_TYPE_ID) as usize];
                        if target.declared_taint != TAINT_PUBLIC {
                            any_secret = true;
                        }
                    }
                }
                let expected = if any_secret { TAINT_CONTAINS_SECRET } else { TAINT_PUBLIC };
                if h.declared_taint != expected {
                    return Err(LoadError::InvalidHeaderOrDigest);
                }
            }
            NominalTypeKind::List => {
                if kids.len() != 1 || h.declared_taint > TAINT_CONTAINS_SECRET {
                    return Err(LoadError::InvalidHeaderOrDigest);
                }
                let elem = kids[0];
                if elem == TY_NULL_LITERAL {
                    return Err(LoadError::InvalidHeaderOrDigest);
                }
                let elem_base = elem & !NULLABLE_TYPE_BIT;
                let elem_taint = if elem_base < FIRST_NOMINAL_TYPE_ID {
                    if !is_valid_builtin_base(elem_base) {
                        return Err(LoadError::InvalidHeaderOrDigest);
                    }
                    TAINT_PUBLIC
                } else {
                    let idx = (elem_base - FIRST_NOMINAL_TYPE_ID) as usize;
                    if idx >= total_nominal || elem_base == self_id {
                        return Err(LoadError::InvalidHeaderOrDigest);
                    }
                    let t = headers[idx].declared_taint;
                    if t > TAINT_OUTER_SECRET {
                        return Err(LoadError::InvalidHeaderOrDigest);
                    }
                    t
                };
                let expected = if elem_taint != TAINT_PUBLIC { TAINT_CONTAINS_SECRET } else { TAINT_PUBLIC };
                if h.declared_taint != expected {
                    return Err(LoadError::InvalidHeaderOrDigest);
                }
            }
        }
    }
    if cursor != children.len() {
        return Err(LoadError::InvalidHeaderOrDigest);
    }
    Ok(())
}

/// Relocates bundle-local TypeId by PoolRelocationBase.type_base into UiTree global TypeTable without 0x8000 overflow.
#[inline]
pub fn relocate_type_id(
    local_ty: u16,
    local_nominal_count: u16,
    reloc: &PoolRelocationBase,
) -> Result<u16, LoadError> {
    if local_ty == TY_NULL_LITERAL {
        return Ok(TY_NULL_LITERAL);
    }
    let nullable = local_ty & NULLABLE_TYPE_BIT;
    let base = local_ty & !NULLABLE_TYPE_BIT;
    if base < FIRST_NOMINAL_TYPE_ID {
        if !is_valid_builtin_base(base) {
            return Err(LoadError::InvalidHeaderOrDigest);
        }
        return Ok(local_ty);
    }
    let local_idx = base - FIRST_NOMINAL_TYPE_ID;
    if local_idx >= local_nominal_count {
        return Err(LoadError::InvalidHeaderOrDigest);
    }
    let global_base = base
        .checked_add(reloc.type_base)
        .filter(|&v| v < NULLABLE_TYPE_BIT)
        .ok_or(LoadError::QuotaExceededFailClosed)?;
    Ok(global_base | nullable)
}

/// A Mod's 12-byte unit-enum type row carries its 0x02 symbol index plus one in the
/// little-endian u16 lanes at offsets 2 (low) and 10 (high). A zero index denotes an
/// absent symbol. Imported enum types require the symbol, which contains the nominal
/// name and discriminant-ordered variant names separated by NUL. Recompute the ABI
/// hash from those names after checking the row's kind and unit-variant count.
///
/// 0x04 ImportedSchemas sparse imported slot (24 B aligned):
/// Non-enum slots require type_abi_hash == 0 and a valid built-in base local_type_id (0 for TextStyle/Bool);
/// DiscreteEnum slots require type_abi_hash to match both host and local TypeTable[local_type_id] discriminant hash (E612 on mismatch).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImportedTokenSlotDesc {
    pub slot_path_hash: u64,
    pub type_abi_hash: u64,
    pub local_slot: u16,
    pub expected_type_tag: u8,
    pub flags: u8,
    pub local_type_id: u16, // Bundle-local TypeId (for DiscreteEnum, indexes bundle 0x04 Enum verified against host type_abi_hash)
    pub reserved: u16,      // Must be 0
}

#[inline]
pub fn verify_imported_token_slot(
    imp: ImportedTokenSlotDesc,
    host_slot_type_tag: u8,
    host_type_abi_hash: u64,
    local_enum_abi_hash: impl Fn(u16) -> Option<u64>,
) -> Result<(), LoadError> {
    if imp.flags != 0 || imp.reserved != 0 || imp.expected_type_tag != host_slot_type_tag {
        return Err(LoadError::TokenAbiMismatch);
    }
    if imp.expected_type_tag == SLOT_TYPE_TAG_DISCRETE_ENUM {
        if imp.type_abi_hash == 0
            || imp.type_abi_hash != host_type_abi_hash
            || imp.local_type_id < FIRST_NOMINAL_TYPE_ID
            || (imp.local_type_id & NULLABLE_TYPE_BIT) != 0
            || local_enum_abi_hash(imp.local_type_id) != Some(host_type_abi_hash)
        {
            return Err(LoadError::TokenAbiMismatch);
        }
    } else if imp.type_abi_hash != 0
        || (imp.local_type_id & NULLABLE_TYPE_BIT) != 0
        || !is_valid_builtin_base(imp.local_type_id)
    {
        return Err(LoadError::TokenAbiMismatch);
    }
    Ok(())
}

#[inline]
pub const fn merge_branch_types(ta: u16, tb: u16) -> Option<u16> {
    if ta == tb {
        return Some(ta);
    }
    if ta == TY_NULL_LITERAL && (tb & !NULLABLE_TYPE_BIT) != TY_NULL_BASE_ID {
        return Some(tb | NULLABLE_TYPE_BIT);
    }
    if tb == TY_NULL_LITERAL && (ta & !NULLABLE_TYPE_BIT) != TY_NULL_BASE_ID {
        return Some(ta | NULLABLE_TYPE_BIT);
    }
    if (ta & !NULLABLE_TYPE_BIT) == (tb & !NULLABLE_TYPE_BIT) && (ta & !NULLABLE_TYPE_BIT) != TY_NULL_BASE_ID {
        return Some(ta | tb);
    }
    None
}

/// Exact slot assignment match: requires exact equality, or for nullable slots TY_NULL_LITERAL / non-null base (blocks SecretWrap laundering).
#[inline]
pub const fn type_assignable_to_slot(val_ty: u16, slot_ty: u16) -> bool {
    if val_ty == slot_ty {
        return true;
    }
    if (slot_ty & NULLABLE_TYPE_BIT) != 0 {
        let slot_base = slot_ty & !NULLABLE_TYPE_BIT;
        if val_ty == TY_NULL_LITERAL || val_ty == slot_base {
            return true;
        }
    }
    false
}

pub const MAX_DAG_LEN: usize = 256;
pub const MAX_BRANCH_DEPTH: usize = 16;
pub const FMT_PRECISION_FLAG: u16 = 0x0100;
pub const FMT_MAX_PRECISION: u16 = 18;

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DagOwnerKind {
    AppComponent = 0,
    AppSkin      = 1,
    ModOverride  = 2,
    ModSkin      = 3, // Permits ROLE_MOD parameterized skins to use pure ops + OP_LOAD_PARAM for own SkinParam
}

// Shared pure static & algebraic opcodes: 0x01..=0x13 (zero host bus, zero ambient state; shared by App & Mod)
pub const OP_CONST_SCALAR: u8        = 0x01;
pub const OP_CONST_COLOR: u8         = 0x02;
pub const OP_LOAD_TOKEN: u8          = 0x03;
pub const OP_LOAD_PSEUDO_STATE: u8   = 0x04;
pub const OP_PURE_ARITH: u8          = 0x05;
pub const OP_PURE_CLAMP: u8          = 0x06;
pub const OP_PURE_COLOR_OP: u8       = 0x07;
pub const OP_BUILD_GRADIENT: u8      = 0x08;
pub const OP_SELECT: u8              = 0x09;
pub const OP_BRANCH_FALSE: u8        = 0x0A;
pub const OP_EQ_NE_CMP: u8           = 0x0B; // arg_c: 0 ==, 1 !=
pub const OP_IS_NULL: u8             = 0x0C;
pub const OP_PHI_MERGE: u8           = 0x0D;
pub const OP_FIELD_OR_TUPLE_GET: u8  = 0x0E; // For SecretWrap projection, arg_c carries target SecretWrap TypeId
pub const OP_UNWRAP_OPT: u8          = 0x0F;
pub const OP_MAKE_COMPOSITE: u8      = 0x10; // Exact per-slot TypeId matching + atomic Enum Forms 1/2
pub const OP_LIST_LEN: u8            = 0x11;
pub const OP_IS_VARIANT: u8          = 0x12;
pub const OP_VARIANT_PAYLOAD_GET: u8 = 0x13;

// Parameter and host-state extension opcodes: 0x14..=0x20
pub const OP_LOAD_PARAM: u8          = 0x14; // Allowed in AppComponent / AppSkin / ModSkin
pub const OP_LOAD_EXTERN: u8         = 0x15;
pub const OP_LOAD_STATE: u8          = 0x16;
pub const OP_LOAD_CONTEXT: u8        = 0x17;
pub const OP_LOAD_CONTAINER: u8      = 0x18;
pub const OP_INDEX_LIST: u8          = 0x19;
pub const OP_LOAD_I18N: u8           = 0x1A;
pub const OP_CONSTRUCT_SIZE: u8      = 0x1B;
pub const OP_IS_PROVIDED: u8         = 0x1C;
pub const OP_RICH_SPAN: u8           = 0x1D; // Chained: ty_a is String/RichSpan or its SecretWrap; style args strictly PUBLIC
pub const OP_BUILD_RICH_TEXT: u8     = 0x1E; // Supports single-arg List var and 0 B chained (opt_prev_rich, span_a, opt_span_b)
pub const OP_WRAP_SECRET: u8         = 0x1F; // One-way lift U -> SecretWrap(U) and Secret<U>? -> Secret<U?>
pub const OP_FORMAT: u8              = 0x20; // Format string f"..." (E210 6-scalar allowlist & :.0..=18 precision)

#[derive(Clone, Copy, Default)]
struct BranchFrame {
    branch_idx: u16,
    then_end: usize,
    merge_idx: usize,
    saved_live: [u64; 4],
    then_result_live: [u64; 4],
}

#[inline]
fn bit_is_set(mask: &[u64; 4], idx: usize) -> bool {
    (mask[idx >> 6] & (1u64 << (idx & 63))) != 0
}
#[inline]
fn bit_set(mask: &mut [u64; 4], idx: usize) {
    mask[idx >> 6] |= 1u64 << (idx & 63);
}

pub fn verify_flat_expr_dag_directory(sec: &[u8], role: BundleRole) -> Result<(usize, usize), LoadError> {
    if sec.len() < 16 {
        return Err(LoadError::InvalidExprDagTopology);
    }
    let r = SafeBytes(sec);
    let dag_count = r.u32_le(0).ok_or(LoadError::InvalidExprDagTopology)? as usize;
    let total_ops = r.u32_le(4).ok_or(LoadError::InvalidExprDagTopology)? as usize;
    if r.u32_le(8) != Some(0) || r.u32_le(12) != Some(0) || dag_count == 0 {
        return Err(LoadError::InvalidExprDagTopology);
    }
    let dir_bytes = dag_count.checked_mul(16).ok_or(LoadError::InvalidExprDagTopology)?;
    let ops_bytes = total_ops.checked_mul(8).ok_or(LoadError::InvalidExprDagTopology)?;
    let expected_len = 16usize
        .checked_add(dir_bytes)
        .and_then(|v| v.checked_add(ops_bytes))
        .ok_or(LoadError::InvalidExprDagTopology)?;
    if expected_len != sec.len() {
        return Err(LoadError::InvalidExprDagTopology);
    }
    let mut cursor: usize = 0;
    for k in 0..dag_count {
        let off = 16 + k * 16;
        let op_off = r.u32_le(off).ok_or(LoadError::InvalidExprDagTopology)? as usize;
        let op_len = r.u16_le(off + 4).ok_or(LoadError::InvalidExprDagTopology)? as usize;
        let exp_taint = r.u8_at(off + 8).ok_or(LoadError::InvalidExprDagTopology)?;
        let owner_raw = r.u8_at(off + 9).ok_or(LoadError::InvalidExprDagTopology)?;
        let is_mod_owner = owner_raw == (DagOwnerKind::ModOverride as u8) || owner_raw == (DagOwnerKind::ModSkin as u8);
        if owner_raw > (DagOwnerKind::ModSkin as u8) || (role == BundleRole::Mod) != is_mod_owner {
            return Err(LoadError::ModForbiddenBinarySection);
        }
        if op_off != cursor || op_len == 0 || op_len > MAX_DAG_LEN || exp_taint > TAINT_OUTER_SECRET {
            return Err(LoadError::InvalidExprDagTopology);
        }
        if (role == BundleRole::Mod || owner_raw == DagOwnerKind::AppSkin as u8) && exp_taint != TAINT_PUBLIC {
            return Err(LoadError::ModPolicyOrBoundsViolation);
        }
        cursor = cursor.checked_add(op_len).ok_or(LoadError::InvalidExprDagTopology)?;
    }
    if cursor != total_ops {
        return Err(LoadError::InvalidExprDagTopology);
    }
    Ok((dag_count, 16 + dir_bytes))
}

pub fn verify_single_flat_expr_dag(
    raw_ops: &[u8],
    role: BundleRole,
    owner_kind: DagOwnerKind,
    allow_mod_hdr_headroom: bool,
    expected_result_ty_id: u16,
    expected_result_taint: u8,
    coarse_ty_of: impl Fn(u16) -> Option<u8>,
    nominal_kind_of: impl Fn(u16) -> Option<NominalTypeKind>, // Returns Some(kind) solely for non-null nominal TypeId (32..=32767)
    nominal_inherent_taint_of: impl Fn(u16) -> Option<u8>,
    unwrap_secret_of: impl Fn(u16) -> Option<u16>, // Returns Some(inner) solely for non-null SecretWrap(inner)
    source_ty_of: impl Fn(u8, u16, u16) -> Option<u16>,
    child_ty_of: impl Fn(u8, u16, u16, u16) -> Option<u16>,
    infer_opcode_ty: impl Fn(u8, u8, bool, Option<u16>, Option<u16>, Option<u16>, u16, u16, u16) -> Option<u16>,
) -> Result<(), LoadError> {
    if raw_ops.is_empty() || raw_ops.len() % 8 != 0 || (raw_ops.len() / 8) > MAX_DAG_LEN {
        return Err(LoadError::InvalidExprDagTopology);
    }
    let is_mod_owner = matches!(owner_kind, DagOwnerKind::ModOverride | DagOwnerKind::ModSkin);
    if (role == BundleRole::Mod) != is_mod_owner {
        return Err(LoadError::ModForbiddenBinarySection);
    }
    if matches!(owner_kind, DagOwnerKind::ModOverride | DagOwnerKind::ModSkin | DagOwnerKind::AppSkin)
        && expected_result_taint != TAINT_PUBLIC
    {
        return Err(LoadError::ModPolicyOrBoundsViolation);
    }

    // Dual-layer nullability predicate: catches both outer T? and inner-nullable Secret<T?> (SecretWrap(T | 0x8000))
    let is_any_nullable = |t: u16| {
        (t & NULLABLE_TYPE_BIT) != 0
            || matches!(unwrap_secret_of(t), Some(inner) if (inner & NULLABLE_TYPE_BIT) != 0)
    };

    let count = raw_ops.len() / 8;
    let reader = SafeBytes(raw_ops);
    let mut reg_type_id = [0u16; MAX_DAG_LEN];
    let mut live_mask = [0u64; 4];
    let mut branch_stack = [BranchFrame::default(); MAX_BRANCH_DEPTH];
    let mut branch_sp: usize = 0;

    for idx in 0..count {
        if branch_sp > 0 && idx == branch_stack[branch_sp - 1].then_end + 1 {
            branch_stack[branch_sp - 1].then_result_live = live_mask;
            live_mask = branch_stack[branch_sp - 1].saved_live;
        }

        let base = idx * 8;
        let opcode = reader.u8_at(base).ok_or(LoadError::InvalidExprDagTopology)?;
        let flags  = reader.u8_at(base + 1).ok_or(LoadError::InvalidExprDagTopology)?;
        let arg_a  = reader.u16_le(base + 2).ok_or(LoadError::InvalidExprDagTopology)?;
        let arg_b  = reader.u16_le(base + 4).ok_or(LoadError::InvalidExprDagTopology)?;
        let arg_c  = reader.u16_le(base + 6).ok_or(LoadError::InvalidExprDagTopology)?;

        let is_pure_op = (OP_CONST_SCALAR..=OP_VARIANT_PAYLOAD_GET).contains(&opcode);
        let is_app_op  = (OP_LOAD_PARAM..=OP_FORMAT).contains(&opcode);
        match owner_kind {
            DagOwnerKind::ModOverride => {
                if !is_pure_op {
                    return Err(LoadError::ModForbiddenBinarySection);
                }
            }
            DagOwnerKind::ModSkin => {
                if !is_pure_op && opcode != OP_LOAD_PARAM {
                    return Err(LoadError::ModForbiddenBinarySection);
                }
            }
            DagOwnerKind::AppSkin => {
                if !is_pure_op && opcode != OP_LOAD_PARAM {
                    return Err(LoadError::InvalidExprDagTopology);
                }
            }
            DagOwnerKind::AppComponent => {
                if !is_pure_op && !is_app_op {
                    return Err(LoadError::InvalidExprDagTopology);
                }
            }
        }

        let a_is_reg = (flags & 0b001) != 0;
        let b_is_reg = (flags & 0b010) != 0;
        let c_is_reg = (flags & 0b100) != 0;
        let out_coarse_ty = (flags >> 3) & 0x0F;
        let out_nullable  = (flags & 0x80) != 0;

        let at_merge = branch_sp > 0 && idx == branch_stack[branch_sp - 1].merge_idx;
        if at_merge != (opcode == OP_PHI_MERGE) {
            return Err(LoadError::InvalidExprDagTopology);
        }
        if opcode == OP_PHI_MERGE {
            let frame = branch_stack[branch_sp - 1];
            if !a_is_reg || !b_is_reg || c_is_reg || arg_c != frame.branch_idx {
                return Err(LoadError::InvalidExprDagTopology);
            }
            let (ta, tb) = (arg_a as usize, arg_b as usize);
            if ta >= idx
                || tb >= idx
                || !bit_is_set(&frame.then_result_live, ta)
                || !bit_is_set(&live_mask, tb)
            {
                return Err(LoadError::InvalidExprDagTopology);
            }
            let merged_ty = merge_branch_types(reg_type_id[ta], reg_type_id[tb])
                .ok_or(LoadError::InvalidExprDagTopology)?;
            taint_of_type_id(merged_ty, &nominal_inherent_taint_of)
                .ok_or(LoadError::InvalidExprDagTopology)?;
            if coarse_ty_of(merged_ty) != Some(out_coarse_ty)
                || ((merged_ty & NULLABLE_TYPE_BIT) != 0) != out_nullable
            {
                return Err(LoadError::InvalidExprDagTopology);
            }
            branch_sp -= 1;
            live_mask = frame.saved_live;
            reg_type_id[idx] = merged_ty;
            bit_set(&mut live_mask, idx);
            continue;
        }

        let fetch_live = |is_reg: bool, r_idx: u16| -> Result<(Option<u16>, u8), LoadError> {
            if !is_reg {
                return Ok((None, TAINT_PUBLIC));
            }
            let u = r_idx as usize;
            if u >= idx || !bit_is_set(&live_mask, u) {
                return Err(LoadError::InvalidExprDagTopology);
            }
            let ty = reg_type_id[u];
            let taint = taint_of_type_id(ty, &nominal_inherent_taint_of)
                .ok_or(LoadError::InvalidExprDagTopology)?;
            Ok((Some(ty), taint))
        };
        let (ty_a, taint_a) = fetch_live(a_is_reg, arg_a)?;
        let (ty_b, taint_b) = fetch_live(b_is_reg, arg_b)?;
        let (ty_c, taint_c) = fetch_live(c_is_reg, arg_c)?;

        if opcode == OP_BRANCH_FALSE {
            if !a_is_reg
                || b_is_reg
                || c_is_reg
                || out_coarse_ty != 0
                || out_nullable
                || ty_a != Some(TY_BOOL_ID)
                || taint_a != TAINT_PUBLIC
                || arg_b == 0
                || arg_c == 0
                || branch_sp >= MAX_BRANCH_DEPTH
            {
                return Err(LoadError::InvalidExprDagTopology);
            }
            let then_end = idx.checked_add(arg_b as usize).ok_or(LoadError::InvalidExprDagTopology)?;
            let merge_idx = then_end
                .checked_add(arg_c as usize)
                .and_then(|v| v.checked_add(1))
                .ok_or(LoadError::InvalidExprDagTopology)?;
            if merge_idx >= count {
                return Err(LoadError::InvalidExprDagTopology);
            }
            if branch_sp > 0 {
                let parent = branch_stack[branch_sp - 1];
                let parent_limit = if idx <= parent.then_end { parent.then_end } else { parent.merge_idx - 1 };
                if merge_idx > parent_limit {
                    return Err(LoadError::InvalidExprDagTopology);
                }
            }
            branch_stack[branch_sp] = BranchFrame {
                branch_idx: idx as u16,
                then_end,
                merge_idx,
                saved_live: live_mask,
                then_result_live: [0u64; 4],
            };
            branch_sp += 1;
            continue;
        }

        let joined_taint = join_taint(join_taint(taint_a, taint_b), taint_c);
        let computed_ty_id = match opcode {
            OP_CONST_SCALAR => {
                if a_is_reg || b_is_reg || c_is_reg || arg_b != 0 || arg_c != 0 {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                let res_ty = infer_opcode_ty(opcode, out_coarse_ty, out_nullable, ty_a, ty_b, ty_c, arg_a, arg_b, arg_c)
                    .ok_or(LoadError::InvalidExprDagTopology)?;
                if taint_of_type_id(res_ty, &nominal_inherent_taint_of) != Some(TAINT_PUBLIC) {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                res_ty
            }
            OP_CONST_COLOR => {
                if a_is_reg || b_is_reg || c_is_reg || arg_b != 0 || arg_c != 0 {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                if source_ty_of(opcode, arg_a, 0) != Some(TY_COLOR_ID) {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                TY_COLOR_ID
            }
            OP_LOAD_PSEUDO_STATE => {
                if a_is_reg || b_is_reg || c_is_reg || arg_b != 0 || arg_c != 0 || (arg_a & !0x7FFF) != 0 {
                    return Err(LoadError::ModPolicyOrBoundsViolation);
                }
                TY_BOOL_ID
            }
            OP_LOAD_TOKEN => {
                if a_is_reg || b_is_reg || c_is_reg || arg_c != 0 {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                if role == BundleRole::Mod {
                    // Mod forbids $view(0); $env(1) permits slots 0..=1 only with HDR grant (forbids pointer_coarse/keyboard_inset)
                    if arg_a == 0 || (arg_a == 1 && (!allow_mod_hdr_headroom || arg_b > 1)) {
                        return Err(LoadError::ModPolicyOrBoundsViolation);
                    }
                }
                source_ty_of(opcode, arg_a, arg_b).ok_or(LoadError::InvalidExprDagTopology)?
            }
            OP_LOAD_EXTERN | OP_LOAD_STATE | OP_LOAD_PARAM | OP_LOAD_CONTEXT | OP_LOAD_CONTAINER => {
                if a_is_reg || b_is_reg || c_is_reg || arg_b != 0 || arg_c != 0 {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                source_ty_of(opcode, arg_a, 0).ok_or(LoadError::InvalidExprDagTopology)?
            }
            OP_SELECT => {
                let (Some(ta), Some(tb)) = (ty_a, ty_b) else {
                    return Err(LoadError::InvalidExprDagTopology);
                };
                if ty_c != Some(TY_BOOL_ID) || taint_c != TAINT_PUBLIC {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                merge_branch_types(ta, tb).ok_or(LoadError::InvalidExprDagTopology)?
            }
            OP_IS_NULL => {
                let Some(ta) = ty_a else { return Err(LoadError::InvalidExprDagTopology); };
                if b_is_reg
                    || c_is_reg
                    || arg_b != 0
                    || arg_c != 0
                    || (ta & NULLABLE_TYPE_BIT) == 0
                    || taint_a == TAINT_OUTER_SECRET
                {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                TY_BOOL_ID
            }
            OP_EQ_NE_CMP => {
                let (Some(ta), Some(tb)) = (ty_a, ty_b) else {
                    return Err(LoadError::InvalidExprDagTopology);
                };
                if c_is_reg || arg_c > 1 || ta == TY_NULL_LITERAL || tb == TY_NULL_LITERAL {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                // Double-strip NULLABLE_TYPE_BIT (supports RowKey==RowKey?, Secret<Int>?==Int, and Secret<Int?>==Int)
                let strip_base = |t: u16| {
                    let s1 = t & !NULLABLE_TYPE_BIT;
                    unwrap_secret_of(s1).unwrap_or(s1) & !NULLABLE_TYPE_BIT
                };
                if strip_base(ta) != strip_base(tb) {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                if joined_taint == TAINT_PUBLIC {
                    TY_BOOL_ID
                } else {
                    let sec_bool = infer_opcode_ty(opcode, out_coarse_ty, out_nullable, ty_a, ty_b, ty_c, arg_a, arg_b, arg_c)
                        .ok_or(LoadError::InvalidExprDagTopology)?;
                    if (sec_bool & NULLABLE_TYPE_BIT) != 0 || unwrap_secret_of(sec_bool) != Some(TY_BOOL_ID) {
                        return Err(LoadError::InvalidExprDagTopology);
                    }
                    sec_bool
                }
            }
            OP_FIELD_OR_TUPLE_GET => {
                let obj_ty = ty_a
                    .filter(|&id| !b_is_reg && !c_is_reg && (id & NULLABLE_TYPE_BIT) == 0)
                    .ok_or(LoadError::InvalidExprDagTopology)?;
                if taint_a == TAINT_OUTER_SECRET {
                    // Natively supports Secret<Struct>.field and branchless Secret<Struct?>?.field (automatic E506 monadic flattening)
                    let inner_obj = unwrap_secret_of(obj_ty).ok_or(LoadError::InvalidExprDagTopology)?;
                    let inner_nullable = (inner_obj & NULLABLE_TYPE_BIT) != 0;
                    let base_struct = inner_obj & !NULLABLE_TYPE_BIT;
                    if !matches!(nominal_kind_of(base_struct), Some(NominalTypeKind::Struct | NominalTypeKind::Tuple)) {
                        return Err(LoadError::InvalidExprDagTopology);
                    }
                    let raw_field_ty = child_ty_of(opcode, base_struct, arg_b, 0)
                        .ok_or(LoadError::InvalidExprDagTopology)?;
                    let flat_field = unwrap_secret_of(raw_field_ty & !NULLABLE_TYPE_BIT)
                        .map(|u| u | (raw_field_ty & NULLABLE_TYPE_BIT))
                        .unwrap_or(raw_field_ty);
                    let expected_inner = if inner_nullable { flat_field | NULLABLE_TYPE_BIT } else { flat_field };
                    if arg_c == 0 || (arg_c & NULLABLE_TYPE_BIT) != 0 || unwrap_secret_of(arg_c) != Some(expected_inner) {
                        return Err(LoadError::InvalidExprDagTopology);
                    }
                    arg_c
                } else {
                    if arg_c != 0
                        || !matches!(nominal_kind_of(obj_ty), Some(NominalTypeKind::Struct | NominalTypeKind::Tuple))
                    {
                        return Err(LoadError::InvalidExprDagTopology);
                    }
                    child_ty_of(opcode, obj_ty, arg_b, 0).ok_or(LoadError::InvalidExprDagTopology)?
                }
            }
            OP_UNWRAP_OPT => {
                let opt_ty = ty_a
                    .filter(|&id| {
                        !b_is_reg
                            && !c_is_reg
                            && arg_b == 0
                            && arg_c == 0
                            && (id & NULLABLE_TYPE_BIT) != 0
                            && id != TY_NULL_LITERAL
                    })
                    .ok_or(LoadError::InvalidExprDagTopology)?;
                if taint_a == TAINT_OUTER_SECRET {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                let base_ty = opt_ty & !NULLABLE_TYPE_BIT;
                taint_of_type_id(base_ty, &nominal_inherent_taint_of)
                    .ok_or(LoadError::InvalidExprDagTopology)?;
                base_ty
            }
            OP_MAKE_COMPOSITE => {
                // 4 legal forms, all enforcing exact per-slot type_assignable_to_slot;
                // Enum restricted exclusively to immutable single-op Forms 1/2 (full u16 variant); Forms 3/4 forbid Enum:
                let comp_ty = match (a_is_reg, b_is_reg, c_is_reg) {
                    (false, false, false) => {
                        // Empty Struct/Tuple/List (arg_b == 0) or 0-payload unit Enum variant (arg_b = full u16 variant_idx)
                        if arg_c != 0 {
                            return Err(LoadError::InvalidExprDagTopology);
                        }
                        match nominal_kind_of(arg_a) {
                            Some(NominalTypeKind::Enum) => {
                                if source_ty_of(opcode, arg_a, arg_b) != Some(arg_a) {
                                    return Err(LoadError::InvalidExprDagTopology);
                                }
                            }
                            Some(NominalTypeKind::Struct | NominalTypeKind::Tuple | NominalTypeKind::List) => {
                                if arg_b != 0 || source_ty_of(opcode, arg_a, 0) != Some(arg_a) {
                                    return Err(LoadError::InvalidExprDagTopology);
                                }
                            }
                            _ => return Err(LoadError::InvalidExprDagTopology),
                        }
                        arg_a
                    }
                    (false, true, false) => {
                        let Some(tb) = ty_b else { return Err(LoadError::InvalidExprDagTopology); };
                        match nominal_kind_of(arg_a) {
                            Some(NominalTypeKind::Enum) => {
                                // Sole legal payload Enum constructor: arg_c = full u16 variant_idx, atomic single-op immutable wrap
                                let slot_ty = child_ty_of(OP_VARIANT_PAYLOAD_GET, arg_a, arg_c, 0)
                                    .ok_or(LoadError::InvalidExprDagTopology)?;
                                if !type_assignable_to_slot(tb, slot_ty) {
                                    return Err(LoadError::InvalidExprDagTopology);
                                }
                            }
                            Some(NominalTypeKind::Struct | NominalTypeKind::Tuple | NominalTypeKind::List) => {
                                let slot_ty = child_ty_of(opcode, arg_a, arg_c, 0)
                                    .ok_or(LoadError::InvalidExprDagTopology)?;
                                if !type_assignable_to_slot(tb, slot_ty) {
                                    return Err(LoadError::InvalidExprDagTopology);
                                }
                            }
                            _ => return Err(LoadError::InvalidExprDagTopology),
                        }
                        arg_a
                    }
                    (false, true, true) => {
                        let (Some(tb), Some(tc)) = (ty_b, ty_c) else {
                            return Err(LoadError::InvalidExprDagTopology);
                        };
                        // Forbids Enum in 2-slot init (multi-field enum payloads pack into a single Tuple/Struct PayloadTypeId)
                        if !matches!(
                            nominal_kind_of(arg_a),
                            Some(NominalTypeKind::Struct | NominalTypeKind::Tuple | NominalTypeKind::List)
                        ) {
                            return Err(LoadError::InvalidExprDagTopology);
                        }
                        let slot0 = child_ty_of(opcode, arg_a, 0, 0).ok_or(LoadError::InvalidExprDagTopology)?;
                        let slot1 = child_ty_of(opcode, arg_a, 1, 0).ok_or(LoadError::InvalidExprDagTopology)?;
                        if !type_assignable_to_slot(tb, slot0) || !type_assignable_to_slot(tc, slot1) {
                            return Err(LoadError::InvalidExprDagTopology);
                        }
                        arg_a
                    }
                    (true, true, false) => {
                        let (Some(ta), Some(tb)) = (ty_a, ty_b) else {
                            return Err(LoadError::InvalidExprDagTopology);
                        };
                        // Forbids chained slot mutation on Enum (eliminates cross-variant type confusion & Secret laundering)
                        if (ta & NULLABLE_TYPE_BIT) != 0
                            || taint_a == TAINT_OUTER_SECRET
                            || !matches!(
                                nominal_kind_of(ta),
                                Some(NominalTypeKind::Struct | NominalTypeKind::Tuple | NominalTypeKind::List)
                            )
                        {
                            return Err(LoadError::InvalidExprDagTopology);
                        }
                        let slot_ty = child_ty_of(opcode, ta, arg_c, 0)
                            .ok_or(LoadError::InvalidExprDagTopology)?;
                        if !type_assignable_to_slot(tb, slot_ty) {
                            return Err(LoadError::InvalidExprDagTopology);
                        }
                        ta
                    }
                    _ => return Err(LoadError::InvalidExprDagTopology),
                };
                if (comp_ty & NULLABLE_TYPE_BIT) != 0
                    || comp_ty < FIRST_NOMINAL_TYPE_ID
                    || unwrap_secret_of(comp_ty).is_some()
                {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                let ct = taint_of_type_id(comp_ty, &nominal_inherent_taint_of)
                    .ok_or(LoadError::InvalidExprDagTopology)?;
                if joined_taint != TAINT_PUBLIC && ct == TAINT_PUBLIC {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                comp_ty
            }
            OP_LIST_LEN => {
                let list_ty = ty_a
                    .filter(|&id| {
                        !b_is_reg
                            && !c_is_reg
                            && arg_b == 0
                            && arg_c == 0
                            && !is_any_nullable(id)
                            && id >= FIRST_NOMINAL_TYPE_ID
                    })
                    .ok_or(LoadError::InvalidExprDagTopology)?;
                let list_base = unwrap_secret_of(list_ty).unwrap_or(list_ty);
                if nominal_kind_of(list_base) != Some(NominalTypeKind::List) {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                let res_ty = child_ty_of(opcode, list_ty, 0, 0).ok_or(LoadError::InvalidExprDagTopology)?;
                let rt = taint_of_type_id(res_ty, &nominal_inherent_taint_of)
                    .ok_or(LoadError::InvalidExprDagTopology)?;
                if taint_a == TAINT_OUTER_SECRET {
                    if (res_ty & NULLABLE_TYPE_BIT) != 0 || unwrap_secret_of(res_ty) != Some(TY_INT_ID) || rt != TAINT_OUTER_SECRET {
                        return Err(LoadError::InvalidExprDagTopology);
                    }
                } else if res_ty != TY_INT_ID {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                res_ty
            }
            OP_IS_VARIANT => {
                let enum_ty = ty_a
                    .filter(|&id| !b_is_reg && !c_is_reg && arg_c == 0 && (id & NULLABLE_TYPE_BIT) == 0 && id >= FIRST_NOMINAL_TYPE_ID)
                    .ok_or(LoadError::InvalidExprDagTopology)?;
                if taint_a == TAINT_OUTER_SECRET
                    || nominal_kind_of(enum_ty) != Some(NominalTypeKind::Enum)
                    || child_ty_of(opcode, enum_ty, arg_b, 0).is_none()
                {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                TY_BOOL_ID
            }
            OP_VARIANT_PAYLOAD_GET => {
                let enum_ty = ty_a
                    .filter(|&id| !b_is_reg && !c_is_reg && (id & NULLABLE_TYPE_BIT) == 0 && id >= FIRST_NOMINAL_TYPE_ID)
                    .ok_or(LoadError::InvalidExprDagTopology)?;
                if taint_a == TAINT_OUTER_SECRET || nominal_kind_of(enum_ty) != Some(NominalTypeKind::Enum) {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                child_ty_of(opcode, enum_ty, arg_b, arg_c).ok_or(LoadError::InvalidExprDagTopology)?
            }
            OP_INDEX_LIST => {
                let list_ty = ty_a
                    .filter(|&id| {
                        b_is_reg
                            && !c_is_reg
                            && arg_c == 0
                            && (id & NULLABLE_TYPE_BIT) == 0
                            && id >= FIRST_NOMINAL_TYPE_ID
                    })
                    .ok_or(LoadError::InvalidExprDagTopology)?;
                if !matches!(ty_b, Some(TY_INT_ID | TY_U64_ID))
                    || taint_a == TAINT_OUTER_SECRET
                    || taint_b != TAINT_PUBLIC
                    || nominal_kind_of(list_ty) != Some(NominalTypeKind::List)
                {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                child_ty_of(opcode, list_ty, 0, 0).ok_or(LoadError::InvalidExprDagTopology)?
            }
            OP_IS_PROVIDED => {
                if a_is_reg || b_is_reg || c_is_reg || arg_c != 0 || source_ty_of(opcode, arg_a, arg_b).is_none() {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                TY_BOOL_ID
            }
            OP_RICH_SPAN => {
                let Some(ta) = ty_a else { return Err(LoadError::InvalidExprDagTopology); };
                let inner_a = unwrap_secret_of(ta).unwrap_or(ta);
                if (ta & NULLABLE_TYPE_BIT) != 0
                    || (inner_a != TY_STRING_ID && inner_a != TY_RICH_SPAN_ID)
                    || taint_b != TAINT_PUBLIC
                    || taint_c != TAINT_PUBLIC
                {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                if taint_a == TAINT_OUTER_SECRET {
                    let res_ty = infer_opcode_ty(opcode, out_coarse_ty, out_nullable, ty_a, ty_b, ty_c, arg_a, arg_b, arg_c)
                        .ok_or(LoadError::InvalidExprDagTopology)?;
                    if (res_ty & NULLABLE_TYPE_BIT) != 0 || unwrap_secret_of(res_ty) != Some(TY_RICH_SPAN_ID) {
                        return Err(LoadError::InvalidExprDagTopology);
                    }
                    res_ty
                } else {
                    TY_RICH_SPAN_ID
                }
            }
            OP_BUILD_RICH_TEXT => {
                // Mode 1 (single-arg List variable): (a_is_reg, !b_is_reg, !c_is_reg), arg_b==0 && arg_c==0
                // Mode 2 (0 B chained append): b_is_reg == true, (opt_prev_rich, span_a, opt_span_b)
                if a_is_reg && !b_is_reg && !c_is_reg {
                    let Some(ta) = ty_a else { return Err(LoadError::InvalidExprDagTopology); };
                    if arg_b != 0 || arg_c != 0 || is_any_nullable(ta) {
                        return Err(LoadError::InvalidExprDagTopology);
                    }
                    let list_ty = unwrap_secret_of(ta).unwrap_or(ta);
                    if nominal_kind_of(list_ty) != Some(NominalTypeKind::List) {
                        return Err(LoadError::InvalidExprDagTopology);
                    }
                    let elem_ty = child_ty_of(OP_INDEX_LIST, list_ty, 0, 0)
                        .ok_or(LoadError::InvalidExprDagTopology)?;
                    let elem_inner = unwrap_secret_of(elem_ty).unwrap_or(elem_ty);
                    if (elem_ty & NULLABLE_TYPE_BIT) != 0 || elem_inner != TY_RICH_SPAN_ID {
                        return Err(LoadError::InvalidExprDagTopology);
                    }
                } else if b_is_reg {
                    if let Some(ta) = ty_a {
                        let inner_a = unwrap_secret_of(ta).unwrap_or(ta);
                        if (ta & NULLABLE_TYPE_BIT) != 0 || inner_a != TY_RICH_TEXT_ID {
                            return Err(LoadError::InvalidExprDagTopology);
                        }
                    } else if arg_a != 0 {
                        return Err(LoadError::InvalidExprDagTopology);
                    }
                    let Some(tb) = ty_b else { return Err(LoadError::InvalidExprDagTopology); };
                    let inner_b = unwrap_secret_of(tb).unwrap_or(tb);
                    if (tb & NULLABLE_TYPE_BIT) != 0 || inner_b != TY_RICH_SPAN_ID {
                        return Err(LoadError::InvalidExprDagTopology);
                    }
                    if let Some(tc) = ty_c {
                        let inner_c = unwrap_secret_of(tc).unwrap_or(tc);
                        if (tc & NULLABLE_TYPE_BIT) != 0 || inner_c != TY_RICH_SPAN_ID {
                            return Err(LoadError::InvalidExprDagTopology);
                        }
                    } else if arg_c != 0 {
                        return Err(LoadError::InvalidExprDagTopology);
                    }
                } else {
                    return Err(LoadError::InvalidExprDagTopology);
                }

                if joined_taint != TAINT_PUBLIC {
                    let res_ty = infer_opcode_ty(opcode, out_coarse_ty, out_nullable, ty_a, ty_b, ty_c, arg_a, arg_b, arg_c)
                        .ok_or(LoadError::InvalidExprDagTopology)?;
                    if (res_ty & NULLABLE_TYPE_BIT) != 0 || unwrap_secret_of(res_ty) != Some(TY_RICH_TEXT_ID) {
                        return Err(LoadError::InvalidExprDagTopology);
                    }
                    res_ty
                } else {
                    TY_RICH_TEXT_ID
                }
            }
            OP_WRAP_SECRET => {
                // One-way lift (0 B, O(1) check): U -> SecretWrap(U), U? -> SecretWrap(U?), Secret<U>? -> Secret<U?>
                let Some(ta) = ty_a else { return Err(LoadError::InvalidExprDagTopology); };
                if b_is_reg
                    || c_is_reg
                    || arg_c != 0
                    || ta == TY_NULL_LITERAL
                    || taint_a == TAINT_OUTER_SECRET
                    || (arg_b & NULLABLE_TYPE_BIT) != 0
                {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                let expected_inner = unwrap_secret_of(ta & !NULLABLE_TYPE_BIT)
                    .map(|u| u | (ta & NULLABLE_TYPE_BIT))
                    .unwrap_or(ta);
                if unwrap_secret_of(arg_b) != Some(expected_inner) {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                arg_b
            }
            OP_FORMAT => {
                // Chained f"..." formatting (E210: 6 non-null scalars & their SecretWrap; precision :.0..=18 on Number|Ratio only)
                let Some(tb) = ty_b else { return Err(LoadError::InvalidExprDagTopology); };
                if c_is_reg || (tb & NULLABLE_TYPE_BIT) != 0 {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                if let Some(ta) = ty_a {
                    let inner_a = unwrap_secret_of(ta).unwrap_or(ta);
                    if (ta & NULLABLE_TYPE_BIT) != 0 || inner_a != TY_STRING_ID {
                        return Err(LoadError::InvalidExprDagTopology);
                    }
                } else if arg_a != 0 {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                let inner_b = unwrap_secret_of(tb).unwrap_or(tb);
                if !matches!(
                    inner_b,
                    TY_STRING_ID | TY_INT_ID | TY_U64_ID | TY_NUMBER_ID | TY_RATIO_ID | TY_BOOL_ID
                ) {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                if arg_c != 0 {
                    let prec = arg_c & 0x00FF;
                    if (arg_c & !0x01FF) != 0
                        || (arg_c & FMT_PRECISION_FLAG) == 0
                        || prec > FMT_MAX_PRECISION
                        || !matches!(inner_b, TY_NUMBER_ID | TY_RATIO_ID)
                    {
                        return Err(LoadError::InvalidExprDagTopology);
                    }
                }
                if joined_taint != TAINT_PUBLIC {
                    let res_ty = infer_opcode_ty(opcode, out_coarse_ty, out_nullable, ty_a, ty_b, ty_c, arg_a, arg_b, arg_c)
                        .ok_or(LoadError::InvalidExprDagTopology)?;
                    if (res_ty & NULLABLE_TYPE_BIT) != 0 || unwrap_secret_of(res_ty) != Some(TY_STRING_ID) {
                        return Err(LoadError::InvalidExprDagTopology);
                    }
                    res_ty
                } else {
                    TY_STRING_ID
                }
            }
            OP_BUILD_GRADIENT => {
                if joined_taint != TAINT_PUBLIC {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                let res_ty = infer_opcode_ty(opcode, out_coarse_ty, out_nullable, ty_a, ty_b, ty_c, arg_a, arg_b, arg_c)
                    .ok_or(LoadError::InvalidExprDagTopology)?;
                if res_ty != TY_GRADIENT_ID {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                TY_GRADIENT_ID
            }
            OP_CONSTRUCT_SIZE => {
                if joined_taint != TAINT_PUBLIC {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                let res_ty = infer_opcode_ty(opcode, out_coarse_ty, out_nullable, ty_a, ty_b, ty_c, arg_a, arg_b, arg_c)
                    .ok_or(LoadError::InvalidExprDagTopology)?;
                if !matches!(res_ty, TY_SIZE_SPEC_ID | TY_TRACK_SIZE_ID) {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                res_ty
            }
            OP_LOAD_I18N => {
                if joined_taint != TAINT_PUBLIC {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                let res_ty = infer_opcode_ty(opcode, out_coarse_ty, out_nullable, ty_a, ty_b, ty_c, arg_a, arg_b, arg_c)
                    .ok_or(LoadError::InvalidExprDagTopology)?;
                if !matches!(res_ty, TY_STRING_ID | TY_RICH_TEXT_ID) {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                res_ty
            }
            _ => {
                // Scalar fallback (OP_PURE_ARITH / OP_PURE_CLAMP / OP_PURE_COLOR_OP): dual-layer null check, forbids ContainsSecret, locks rt == joined_taint
                if matches!(ty_a, Some(t) if is_any_nullable(t))
                    || matches!(ty_b, Some(t) if is_any_nullable(t))
                    || matches!(ty_c, Some(t) if is_any_nullable(t))
                {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                let res_ty = infer_opcode_ty(opcode, out_coarse_ty, out_nullable, ty_a, ty_b, ty_c, arg_a, arg_b, arg_c)
                    .ok_or(LoadError::InvalidExprDagTopology)?;
                let rt = taint_of_type_id(res_ty, &nominal_inherent_taint_of)
                    .ok_or(LoadError::InvalidExprDagTopology)?;
                if joined_taint == TAINT_CONTAINS_SECRET || rt != joined_taint {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                res_ty
            }
        };

        let computed_taint = taint_of_type_id(computed_ty_id, &nominal_inherent_taint_of)
            .ok_or(LoadError::InvalidExprDagTopology)?;
        if is_mod_owner && computed_taint != TAINT_PUBLIC {
            return Err(LoadError::ModPolicyOrBoundsViolation);
        }
        if coarse_ty_of(computed_ty_id) != Some(out_coarse_ty)
            || ((computed_ty_id & NULLABLE_TYPE_BIT) != 0) != out_nullable
        {
            return Err(LoadError::InvalidExprDagTopology);
        }
        reg_type_id[idx] = computed_ty_id;
        bit_set(&mut live_mask, idx);
    }

    let final_taint = taint_of_type_id(reg_type_id[count - 1], &nominal_inherent_taint_of)
        .ok_or(LoadError::InvalidExprDagTopology)?;
    if branch_sp != 0
        || !bit_is_set(&live_mask, count - 1)
        || reg_type_id[count - 1] != expected_result_ty_id
        || final_taint != expected_result_taint
    {
        return Err(LoadError::InvalidExprDagTopology);
    }
    Ok(())
}

#[derive(Debug, Clone, Copy)]
pub struct MountProfile {
    pub max_app_bundle_bytes: u32,
    pub max_mod_bundle_bytes: u32,
    pub max_mod_pak_bytes: u64,
    pub max_texture_dimension: u32,
    pub require_ed25519_signature: bool,
    pub verify_optional_signature: bool,
    pub allow_mod_hdr_headroom: bool,
    pub max_mod_offscreen_layers: u16,
    pub max_mod_blur_radius_dp: f32,
    pub max_mod_dynamic_ink_slots: u16,
    pub max_mod_dynamic_gradient_slots: u16,
    pub max_mod_dynamic_clamp_calc_slots: u16,
    pub max_mod_total_anim_tracks: u16,
    pub max_mod_font_atlas_bytes: u32,
    pub max_mod_texture_atlas_bytes: u32,
    pub min_mod_cue_interval_ms: u16,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct StaticAdmissionSummary {
    pub offscreen_layers: u16,
    pub dynamic_ink_slots: u16,
    pub dynamic_gradient_slots: u16,
    pub dynamic_clamp_calc_slots: u16,
    pub concurrent_anim_tracks: u16,
    pub max_blur_radius_dp: f32,
    pub font_atlas_bytes: u32,
    pub texture_atlas_bytes: u32,
    pub pkg_semver: [u16; 3],
    pub target_min_semver: [u16; 3],
    pub target_max_excl_semver: [u16; 3],
    pub has_target_range: bool,
}

impl StaticAdmissionSummary {
    pub fn decode_48b(sec: &[u8], role: BundleRole) -> Result<Self, LoadError> {
        if sec.len() != STATIC_ADMISSION_LEN {
            return Err(LoadError::InvalidHeaderOrDigest);
        }
        let r = SafeBytes(sec);
        let reserved_u16 = r.u16_le(10).ok_or(LoadError::InvalidHeaderOrDigest)?;
        let semver_flags = r.u16_le(42).ok_or(LoadError::InvalidHeaderOrDigest)?;
        let reserved_u32 = r.u32_le(44).ok_or(LoadError::InvalidHeaderOrDigest)?;
        if reserved_u16 != 0 || (semver_flags & !1) != 0 || reserved_u32 != 0 {
            return Err(LoadError::InvalidHeaderOrDigest);
        }
        let has_target_range = (semver_flags & 1) != 0;
        if (role == BundleRole::Mod && !has_target_range) || (role == BundleRole::App && has_target_range) {
            return Err(LoadError::InvalidHeaderOrDigest);
        }
        let read_semver = |off: usize| -> Option<[u16; 3]> {
            Some([r.u16_le(off)?, r.u16_le(off + 2)?, r.u16_le(off + 4)?])
        };
        let target_min_semver = read_semver(30).ok_or(LoadError::InvalidHeaderOrDigest)?;
        let target_max_excl_semver = read_semver(36).ok_or(LoadError::InvalidHeaderOrDigest)?;
        if has_target_range {
            if target_min_semver >= target_max_excl_semver {
                return Err(LoadError::InvalidHeaderOrDigest);
            }
        } else if target_min_semver != [0; 3] || target_max_excl_semver != [0; 3] {
            return Err(LoadError::InvalidHeaderOrDigest);
        }
        Ok(Self {
            offscreen_layers: r.u16_le(0).ok_or(LoadError::InvalidHeaderOrDigest)?,
            dynamic_ink_slots: r.u16_le(2).ok_or(LoadError::InvalidHeaderOrDigest)?,
            dynamic_gradient_slots: r.u16_le(4).ok_or(LoadError::InvalidHeaderOrDigest)?,
            dynamic_clamp_calc_slots: r.u16_le(6).ok_or(LoadError::InvalidHeaderOrDigest)?,
            concurrent_anim_tracks: r.u16_le(8).ok_or(LoadError::InvalidHeaderOrDigest)?,
            max_blur_radius_dp: r.f32_le(12).ok_or(LoadError::InvalidHeaderOrDigest)?,
            font_atlas_bytes: r.u32_le(16).ok_or(LoadError::InvalidHeaderOrDigest)?,
            texture_atlas_bytes: r.u32_le(20).ok_or(LoadError::InvalidHeaderOrDigest)?,
            pkg_semver: read_semver(24).ok_or(LoadError::InvalidHeaderOrDigest)?,
            target_min_semver,
            target_max_excl_semver,
            has_target_range,
        })
    }
}

pub fn check_mod_admission_and_semver(
    host_semver: [u16; 3],
    already_used: &StaticAdmissionSummary,
    declared: &StaticAdmissionSummary,
    derived_min: &StaticAdmissionSummary,
    profile: &MountProfile,
) -> Result<StaticAdmissionSummary, LoadError> {
    if !declared.has_target_range
        || host_semver < declared.target_min_semver
        || host_semver >= declared.target_max_excl_semver
    {
        return Err(LoadError::BindingOrVersionMismatch);
    }
    if !declared.max_blur_radius_dp.is_finite()
        || !derived_min.max_blur_radius_dp.is_finite()
        || declared.max_blur_radius_dp < 0.0
        || declared.max_blur_radius_dp < derived_min.max_blur_radius_dp
        || declared.offscreen_layers < derived_min.offscreen_layers
        || declared.dynamic_ink_slots < derived_min.dynamic_ink_slots
        || declared.dynamic_gradient_slots < derived_min.dynamic_gradient_slots
        || declared.dynamic_clamp_calc_slots < derived_min.dynamic_clamp_calc_slots
        || declared.concurrent_anim_tracks < derived_min.concurrent_anim_tracks
        || declared.font_atlas_bytes < derived_min.font_atlas_bytes
        || declared.texture_atlas_bytes < derived_min.texture_atlas_bytes
        || declared.max_blur_radius_dp > profile.max_mod_blur_radius_dp.min(64.0)
    {
        return Err(LoadError::ModPolicyOrBoundsViolation);
    }

    let offscreen_layers = already_used.offscreen_layers.checked_add(declared.offscreen_layers)
        .filter(|&v| v <= profile.max_mod_offscreen_layers)
        .ok_or(LoadError::QuotaExceededFailClosed)?;
    let dynamic_ink_slots = already_used.dynamic_ink_slots.checked_add(declared.dynamic_ink_slots)
        .filter(|&v| v <= profile.max_mod_dynamic_ink_slots)
        .ok_or(LoadError::QuotaExceededFailClosed)?;
    let dynamic_gradient_slots = already_used.dynamic_gradient_slots.checked_add(declared.dynamic_gradient_slots)
        .filter(|&v| v <= profile.max_mod_dynamic_gradient_slots)
        .ok_or(LoadError::QuotaExceededFailClosed)?;
    let dynamic_clamp_calc_slots = already_used.dynamic_clamp_calc_slots.checked_add(declared.dynamic_clamp_calc_slots)
        .filter(|&v| v <= profile.max_mod_dynamic_clamp_calc_slots)
        .ok_or(LoadError::QuotaExceededFailClosed)?;
    let concurrent_anim_tracks = already_used.concurrent_anim_tracks.checked_add(declared.concurrent_anim_tracks)
        .filter(|&v| v <= profile.max_mod_total_anim_tracks)
        .ok_or(LoadError::QuotaExceededFailClosed)?;
    let font_atlas_bytes = already_used.font_atlas_bytes.checked_add(declared.font_atlas_bytes)
        .filter(|&v| v <= profile.max_mod_font_atlas_bytes)
        .ok_or(LoadError::QuotaExceededFailClosed)?;
    let texture_atlas_bytes = already_used.texture_atlas_bytes.checked_add(declared.texture_atlas_bytes)
        .filter(|&v| v <= profile.max_mod_texture_atlas_bytes)
        .ok_or(LoadError::QuotaExceededFailClosed)?;

    Ok(StaticAdmissionSummary {
        offscreen_layers,
        dynamic_ink_slots,
        dynamic_gradient_slots,
        dynamic_clamp_calc_slots,
        concurrent_anim_tracks,
        max_blur_radius_dp: already_used.max_blur_radius_dp.max(declared.max_blur_radius_dp),
        font_atlas_bytes,
        texture_atlas_bytes,
        ..StaticAdmissionSummary::default()
    })
}

pub fn verify_fretb_envelope(
    raw_file: &[u8],
    expected_binding_hash: Option<[u8; 16]>,
    profile: &MountProfile,
    digest_blake3_128: impl Fn(&[u8; 16], &[u8], &[u8]) -> [u8; 16],
    verify_ed25519: impl Fn(&[u8; 80], &[u8; 64]) -> bool,
) -> Result<(FretbHeader, [Option<SectionEntry>; MAX_SECTIONS]), LoadError> {
    if raw_file.len() < FRETB_HEADER_LEN {
        return Err(LoadError::InvalidHeaderOrDigest);
    }
    let r = SafeBytes(raw_file);
    if r.slice(0, 8) != Some(&FRETB_MAGIC) {
        return Err(LoadError::InvalidHeaderOrDigest);
    }
    let role = match r.u8_at(8) {
        Some(1) => BundleRole::App,
        Some(2) => BundleRole::Mod,
        _ => return Err(LoadError::InvalidHeaderOrDigest),
    };
    let max_bytes = match role {
        BundleRole::App => profile.max_app_bundle_bytes as usize,
        BundleRole::Mod => profile.max_mod_bundle_bytes as usize,
    };
    if raw_file.len() > max_bytes {
        return Err(LoadError::InvalidHeaderOrDigest);
    }

    let flags = r.u8_at(9).ok_or(LoadError::InvalidHeaderOrDigest)?;
    if (flags & !0b0000_0011) != 0 {
        return Err(LoadError::InvalidHeaderOrDigest);
    }
    let has_signature = (flags & 0b01) != 0;
    let uses_hdr_color = (flags & 0b10) != 0;

    if profile.require_ed25519_signature && !has_signature {
        return Err(LoadError::SignatureRequiredOrInvalid);
    }
    if role == BundleRole::Mod && uses_hdr_color && !profile.allow_mod_hdr_headroom {
        return Err(LoadError::ModPolicyOrBoundsViolation);
    }

    let section_count = r.u16_le(10).ok_or(LoadError::InvalidHeaderOrDigest)?;
    let total_byte_len = r.u32_le(12).ok_or(LoadError::InvalidHeaderOrDigest)?;
    let total_usize = total_byte_len as usize;
    let sig_tail = if has_signature { 64usize } else { 0usize };

    let body_len = total_usize
        .checked_sub(FRETB_HEADER_LEN)
        .ok_or(LoadError::InvalidHeaderOrDigest)?;
    if section_count == 0
        || (section_count as usize) > MAX_SECTIONS
        || (total_byte_len % 16) != 0
        || total_usize.checked_add(sig_tail) != Some(raw_file.len())
    {
        return Err(LoadError::InvalidHeaderOrDigest);
    }

    let binding_hash = r.bytes16(16).ok_or(LoadError::InvalidHeaderOrDigest)?;
    let presentation_hash = r.bytes16(32).ok_or(LoadError::InvalidHeaderOrDigest)?;
    let content_blake3_128 = r.bytes16(48).ok_or(LoadError::InvalidHeaderOrDigest)?;

    if let Some(expected) = expected_binding_hash {
        if binding_hash != expected {
            return Err(LoadError::BindingOrVersionMismatch);
        }
    }

    let header_prefix = r.slice(0, 48).ok_or(LoadError::InvalidHeaderOrDigest)?;
    let body = r.slice(FRETB_HEADER_LEN, body_len).ok_or(LoadError::InvalidHeaderOrDigest)?;
    if digest_blake3_128(DOMAIN_CONTENT, header_prefix, body) != content_blake3_128 {
        return Err(LoadError::InvalidHeaderOrDigest);
    }

    let mut signature_verified = false;
    if has_signature && (profile.require_ed25519_signature || profile.verify_optional_signature) {
        let full_header = r.bytes64(0).ok_or(LoadError::SignatureRequiredOrInvalid)?;
        let sig_bytes = r.bytes64(total_usize).ok_or(LoadError::SignatureRequiredOrInvalid)?;
        let mut sig_msg = [0u8; 80];
        sig_msg[..16].copy_from_slice(DOMAIN_ED25519);
        sig_msg[16..80].copy_from_slice(&full_header);
        if !verify_ed25519(&sig_msg, &sig_bytes) {
            return Err(LoadError::SignatureRequiredOrInvalid);
        }
        signature_verified = true;
    }

    let mut prev_end = FRETB_HEADER_LEN
        .checked_add((section_count as usize) * SECTION_ENTRY_LEN)
        .ok_or(LoadError::InvalidHeaderOrDigest)?;
    if prev_end > total_usize {
        return Err(LoadError::InvalidHeaderOrDigest);
    }

    let mut prev_kind_raw: u16 = 0;
    let mut seen_mask: u32 = 0;
    let mut entries = [None; MAX_SECTIONS];
    for i in 0..(section_count as usize) {
        let ent_off = FRETB_HEADER_LEN + i * SECTION_ENTRY_LEN;
        let kind_raw = r.u16_le(ent_off).ok_or(LoadError::InvalidHeaderOrDigest)?;
        let version  = r.u16_le(ent_off + 2).ok_or(LoadError::InvalidHeaderOrDigest)?;
        let elem_cnt = r.u32_le(ent_off + 4).ok_or(LoadError::InvalidHeaderOrDigest)?;
        let sec_off  = r.u32_le(ent_off + 8).ok_or(LoadError::InvalidHeaderOrDigest)? as usize;
        let sec_len  = r.u32_le(ent_off + 12).ok_or(LoadError::InvalidHeaderOrDigest)? as usize;

        let kind = SectionKind::from_u16(kind_raw).ok_or(LoadError::InvalidHeaderOrDigest)?;
        if version != EXPECTED_SECTION_VERSION || kind_raw <= prev_kind_raw || sec_len == 0 {
            return Err(LoadError::InvalidHeaderOrDigest);
        }
        prev_kind_raw = kind_raw;
        seen_mask |= kind.bit();

        let expected_off = align16(prev_end).ok_or(LoadError::InvalidHeaderOrDigest)?;
        if sec_off != expected_off || !r.is_all_zero(prev_end, expected_off) {
            return Err(LoadError::InvalidHeaderOrDigest);
        }
        prev_end = sec_off.checked_add(sec_len).ok_or(LoadError::InvalidHeaderOrDigest)?;
        if prev_end > total_usize {
            return Err(LoadError::InvalidHeaderOrDigest);
        }
        if kind == SectionKind::StaticAdmission && sec_len != STATIC_ADMISSION_LEN {
            return Err(LoadError::InvalidHeaderOrDigest);
        }
        if role == BundleRole::Mod
            && matches!(kind, SectionKind::HostBusBindings | SectionKind::TemplateRom | SectionKind::I18nCatalog)
        {
            return Err(LoadError::ModForbiddenBinarySection);
        }
        if role == BundleRole::App && kind == SectionKind::ModOverrides {
            return Err(LoadError::InvalidHeaderOrDigest);
        }

        entries[i] = Some(SectionEntry {
            kind,
            version,
            elem_count: elem_cnt,
            byte_offset: sec_off as u32,
            byte_len: sec_len as u32,
        });
    }

    let expected_total = align16(prev_end).ok_or(LoadError::InvalidHeaderOrDigest)?;
    if expected_total != total_usize || !r.is_all_zero(prev_end, total_usize) {
        return Err(LoadError::InvalidHeaderOrDigest);
    }

    let required = match role {
        BundleRole::App => REQUIRED_APP_SECTIONS,
        BundleRole::Mod => REQUIRED_MOD_SECTIONS,
    };
    if (seen_mask & required) != required {
        return Err(LoadError::InvalidHeaderOrDigest);
    }

    Ok((
        FretbHeader {
            role,
            signature_verified,
            uses_hdr_color,
            section_count,
            total_byte_len,
            binding_hash,
            presentation_hash,
            content_blake3_128,
        },
        entries,
    ))
}
```

---

## 6. Normative Appendix: Package and Binary ABI Diagnostic Codes (`E6xx` / `W6xx`)

> Orthogonal to frozen core language codes `E1xx`–`E5xx`.

| Code | Canonical Name | Stage | Deterministic Semantics & Recovery |
| --- | --- | --- | --- |
| **`E601`** | `E_MANIFEST_CASE_MISMATCH` | Compile/LSP | On-disk directory entry is not exact lowercase `fret.toml` / `fret.lock` (rename Quick-Fix) |
| **`E602`** | `E_CYCLIC_IMPORT` | Compile/Link | Cycle in package dependency graph or intra-package `.fret` import graph |
| **`E603`** | `E_PRIVATE_MODULE_IMPORT` | Compile/Link | Cross-package import targets a path not exposed in `[exports]` |
| **`E604`** | `E_PATH_TRAVERSAL_FORBIDDEN` | Compile/Asset | Relative import or `[assets]`/`[fonts]` path escapes package root or symlink boundary |
| **`E605`** | `E_UNDECLARED_FONT_FAMILY` | Compile/Pack | References logical font family not registered in `[fonts.families]` |
| **`E606`** | `E_MISSING_ASSET` | Compile/Pack | Referenced `[assets]`/`[fonts]`/`[i18n]` file missing or corrupt |
| **`E607`** | `E_I18N_CONTRACT_MISMATCH` | Compile/Check | `t("key", ...)` key or `args`/`inline` signature mismatches `.ftl` |
| **`E608`** | `E_CORRUPT_FRETB_CONTAINER` | Mount | Malformed `.fretb`/`.fretpak`, broken 16 B zero-gap/zero-padding, non-ascending/empty/missing required sections, non-zero `App` target SemVer, `0x04 TypeTable` value-type cycle or taint fixed-point mismatch, or `BLAKE3_128` failure |
| **`E609`** | `E_BINDING_OR_VERSION_MISMATCH` | Mount | `App` `HostSchemaHash` mismatch, or `Mod` `TargetPkgIdHash` / binary `target_version` SemVer range mismatch |
| **`E610`** | `E_MOD_FORBIDDEN_BINARY_SECTION` | Mount | `mod.fretb` carries `0x0A..=0x0C`, `0x04` contains `SecretWrap` or non-public taint, illegal `owner_raw`, or non-allowlisted `FlatExprDag` opcode |
| **`E611`** | `E_INVALID_EXPR_DAG` | Mount | `0x0D` orphan ops, cross-branch uninitialized register read, crossing branches, non-zero unused flags/args, mixed-`Struct` or cross-variant `Enum` secret laundering, `Secret<T?>` inner-null penetration, illegal `OP_WRAP_SECRET`/`OP_FORMAT` type or precision, `TypeId`/`SecretWrap` taint mismatch, secret `span` style, `AppSkin` privilege escalation, or `OuterSecret` control-flow escape |
| **`E612`** | `E_TOKEN_ABI_MISMATCH` | Mount | Demand-imported `(slot_path_hash, SlotTypeTag)` missing or retyped, `DiscreteEnum` `type_abi_hash` / `local_type_id` mismatch, illegal `$view`/`$env` ref in `0x06`/`0x09`, or out-of-range `local_schema` |
| **`E613`** | `E_MOD_BINARY_BOUNDS_VIOLATION` | Mount | Offline ROM dynamic slot or nested gradient, `NaN`/ungranted HDR static RGBA, Mod viewport units / `0.01px` micro-font / negative delay / `iterations > 16` strobe / zero-duration spin / forbidden `$env` slot, `0x01` `declared < derived_min`, or PNG decompression bomb |
| **`E614`** | `E_BUNDLE_SIGNATURE_INVALID` | Mount | Policy requires Ed25519 signature but missing or 80 B domain-separated verification fails |
| **`E615`** | `E_DIAMOND_VERSION_CONFLICT` | Compile/Link | Incompatible major versions of the same package export colliding public symbols |
| **`E616`** | `E_SYMBOL_HASH_COLLISION` | Compile/Link | 64-bit little-endian `BLAKE3_64` collision among exported symbols in one package |
| **`W601`** | `W_MOD_STALE_PART` | Mount | `@mod` targets an `export part` absent in current host (**local soft degradation**; other parts remain active) |
| **`W602`** | `W_MOD_CAP_REVOKED` | Mount | Host narrowed part capabilities so `ModReqCaps ⊈ HostCaps` (**whole-package 12-pool watermark atomic rollback**) |
| **`W603`** | `W_MOD_QUOTA_EXCEEDED` | Mount / Frame | Cumulative quota overflow, `> 254` schemas, `TypeId >= 32768`, or runtime loop amplification triggers frame-boundary `Quarantined` atomic rollback |
