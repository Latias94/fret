//! Wave 2A foundation integration tests for `fret-compiler`:
//! - Official BLAKE3 reference vector verification (`0 B` through `100 KiB` Merkle trees)
//! - Exact `docs/fret-pkg-abi-spec.md §1.5` `fret.toml` exemplar parsing
//! - `E601`, `E603`, `E604`, `E507`, `E608`, `E609` negative enforcement
//! - Cargo-grade `[lints]` / `[workspace.lints]` priority & `forbid` monotonicity
//! - Manifest health lints and `fret-syntax` diagnostic bridge

use std::collections::BTreeSet;

use fret_compiler::{
    Blake3Hasher, DOMAIN_PKGID, LintGroup, LintLevel, LintSetting, ManifestUsageReport,
    MemoryPackageFs, PackageRole, ResolvedLintConfig, Severity, blake3_64, blake3_128,
    blake3_128_domain, blake3_hash, discover_package_root, is_hard_error_code, lint_manifest,
    lint_workspace_unused_dependencies, normalize_contained_path, parse_manifest,
    parse_module_source, parse_semver, parse_target_version_range,
};

fn encode_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use core::fmt::Write as _;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

#[test]
fn blake3_matches_official_reference_vectors_across_chunk_and_merkle_boundaries() {
    // Expected digests generated directly by official blake3-1.8.9 C portable reference
    // on the canonical BLAKE3 test pattern `buf[i] = (i % 251) as u8`.
    const VECTORS: &[(usize, &str)] = &[
        (
            0,
            "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262",
        ),
        (
            1,
            "2d3adedff11b61f14c886e35afa036736dcd87a74d27b5c1510225d0f592e213",
        ),
        (
            63,
            "e9bc37a594daad83be9470df7f7b3798297c3d834ce80ba85d6e207627b7db7b",
        ),
        (
            64,
            "4eed7141ea4a5cd4b788606bd23f46e212af9cacebacdc7d1f4c6dc7f2511b98",
        ),
        (
            65,
            "de1e5fa0be70df6d2be8fffd0e99ceaa8eb6e8c93a63f2d8d1c30ecb6b263dee",
        ),
        (
            1023,
            "10108970eeda3eb932baac1428c7a2163b0e924c9a9e25b35bba72b28f70bd11",
        ),
        (
            1024,
            "42214739f095a406f3fc83deb889744ac00df831c10daa55189b5d121c855af7",
        ),
        (
            1025,
            "d00278ae47eb27b34faecf67b4fe263f82d5412916c1ffd97c8cb7fb814b8444",
        ),
        (
            2048,
            "e776b6028c7cd22a4d0ba182a8bf62205d2ef576467e838ed6f2529b85fba24a",
        ),
        (
            2049,
            "5f4d72f40d7a5f82b15ca2b2e44b1de3c2ef86c426c95c1af0b6879522563030",
        ),
        (
            3072,
            "b98cb0ff3623be03326b373de6b9095218513e64f1ee2edd2525c7ad1e5cffd2",
        ),
        (
            102400,
            "bc3e3d41a1146b069abffad3c0d44860cf664390afce4d9661f7902e7943e085",
        ),
    ];

    let max_len = 102400;
    let buf: Vec<u8> = (0..max_len).map(|i| (i % 251) as u8).collect();

    for &(len, expected_hex) in VECTORS {
        let slice = &buf[..len];
        let digest = blake3_hash(slice);
        assert_eq!(encode_hex(&digest), expected_hex, "mismatch at len={len}");

        // Streaming update across awkward prime chunk sizes must produce identical output.
        let mut streamed = Blake3Hasher::new();
        let mut pos = 0;
        for step in [7usize, 31, 127, 509, 1031].into_iter().cycle() {
            if pos >= slice.len() {
                break;
            }
            let end = (pos + step).min(slice.len());
            streamed.update(&slice[pos..end]);
            pos = end;
        }
        assert_eq!(
            streamed.finalize(),
            digest,
            "streaming mismatch at len={len}"
        );

        // Verify canonical little-endian BLAKE3_64 and BLAKE3_128 truncations.
        assert_eq!(
            blake3_64(slice),
            u64::from_le_bytes(digest[..8].try_into().unwrap())
        );
        assert_eq!(blake3_128(slice), digest[..16]);
    }

    // Verify domain-separated TargetPkgIdHash matches official C reference.
    let pkg_hash = blake3_128_domain(DOMAIN_PKGID, b"", b"@phantom_rpg/hud");
    assert_eq!(encode_hex(&pkg_hash), "d05fa304f267ca7fbab5cdde4a654256");
}

#[test]
fn parses_both_spec_exemplar_manifests_losslessly() {
    let fs = MemoryPackageFs::new();

    let exemplar_app = r#"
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
"#;

    let (app_opt, ws_opt, diags) = parse_manifest(&fs, "", exemplar_app, None);
    assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    assert!(ws_opt.is_none());
    let app = app_opt.expect("parsed studio_workbench manifest");
    assert_eq!(app.name, "studio_workbench");
    assert_eq!(app.version, [1, 0, 0]);
    assert_eq!(app.role, PackageRole::App);
    assert_eq!(app.entry.as_deref(), Some("src/workbench.fret"));
    assert_eq!(app.mod_target, None);
    assert_eq!(
        app.exports.get(".").map(String::as_str),
        Some("src/workbench.fret")
    );
    assert_eq!(
        app.exports.get("./types").map(String::as_str),
        Some("src/studio_types.fret")
    );
    assert_eq!(app.cursors["eyedropper"].hotspot, [2, 22]);
    assert_eq!(
        app.lints.effective_level("empty_stretch_in_fit"),
        Some(LintLevel::Deny)
    );
    assert_eq!(
        app.lints.effective_level("truncate_with_inline_margin"),
        Some(LintLevel::Warn)
    );

    // When all declared dependencies/fonts/assets are used, only JetBrains Mono's missing fallback fires.
    let mut usage = ManifestUsageReport::default();
    usage.used_dependencies.insert("@fret_ui/controls".into());
    usage.used_font_families.insert("Inter".into());
    usage.used_font_families.insert("JetBrains Mono".into());
    for g in &app.asset_includes {
        usage.used_asset_globs.insert(g.clone());
    }
    let lint_diags = lint_manifest(&app, &usage, "fret.toml");
    assert_eq!(
        lint_diags.len(),
        1,
        "expected only missing_font_fallback: {lint_diags:?}"
    );
    assert_eq!(lint_diags[0].code, "missing_font_fallback");
    assert_eq!(lint_diags[0].severity, Severity::Warning);

    let exemplar_mod = r#"
[package]
name = "obsidian_gold_inventory_mod"
version = "1.2.0"
role = "mod"
fret = ">=1.0"
entry = "src/override.fret"

[mod]
target = "@phantom_rpg/hud"
target_version = ">=1.0, <2.0"

[fonts.families]
"Cinzel Decorative" = { files = ["assets/CinzelDecorative-Bold.otf"] }

[assets]
include = ["assets/frames/*.png"]
"#;

    let (mod_opt, _, mod_diags) = parse_manifest(&fs, "", exemplar_mod, None);
    assert!(
        mod_diags.is_empty(),
        "unexpected mod diagnostics: {mod_diags:?}"
    );
    let m = mod_opt.expect("parsed mod manifest");
    assert_eq!(m.role, PackageRole::Mod);
    let mt = m.mod_target.expect("mod_target");
    assert_eq!(mt.target, "@phantom_rpg/hud");
    assert_eq!(mt.target_version.min, [1, 0, 0]);
    assert_eq!(mt.target_version.max_excl, [2, 0, 0]);
}

#[test]
fn discovers_package_root_and_enforces_e601_and_e604() {
    let mut fs = MemoryPackageFs::new();
    fs.insert_text("workspace/app/fret.toml", "[package]\n");
    fs.insert_text("workspace/app/src/ui/main.fret", "@fret(1)\n");
    assert_eq!(
        discover_package_root(&fs, "workspace/app/src/ui").unwrap(),
        "workspace/app"
    );

    // Case-mismatched Fret.toml triggers E601.
    let mut bad_manifest_fs = MemoryPackageFs::new();
    bad_manifest_fs.insert_text("pkg/Fret.toml", "[package]\n");
    let err = discover_package_root(&bad_manifest_fs, "pkg").unwrap_err();
    assert_eq!(err.code, "E601");

    // Case-mismatched Fret.lock alongside valid fret.toml triggers E601.
    let mut bad_lock_fs = MemoryPackageFs::new();
    bad_lock_fs.insert_text("pkg/fret.toml", "[package]\n");
    bad_lock_fs.insert_text("pkg/Fret.lock", "");
    let err = discover_package_root(&bad_lock_fs, "pkg").unwrap_err();
    assert_eq!(err.code, "E601");

    // Path containment blocks traversal, absolute paths, backslashes, and symlink escapes.
    let mut sym_fs = MemoryPackageFs::new();
    sym_fs.mark_symlink_escape("pkg/assets/secret.png");
    assert_eq!(
        normalize_contained_path(&sym_fs, "pkg", "src/ui", "../shared/theme.fret").unwrap(),
        "src/shared/theme.fret"
    );
    assert_eq!(
        normalize_contained_path(&sym_fs, "pkg", "src", "../../etc/passwd")
            .unwrap_err()
            .code,
        "E604"
    );
    assert_eq!(
        normalize_contained_path(&sym_fs, "pkg", "", "/abs/file.fret")
            .unwrap_err()
            .code,
        "E604"
    );
    assert_eq!(
        normalize_contained_path(&sym_fs, "pkg", "", "src\\win.fret")
            .unwrap_err()
            .code,
        "E604"
    );
    assert_eq!(
        normalize_contained_path(&sym_fs, "pkg", "", "assets/secret.png")
            .unwrap_err()
            .code,
        "E604"
    );
}

#[test]
fn enforces_role_bounds_export_paths_semver_and_hard_error_immutability() {
    let fs = MemoryPackageFs::new();

    // App with [mod] -> E507; bad export -> E603; escaping entry -> E604; hard error code in [lints] -> E608.
    let invalid_app = r#"
[package]
name = "bad_app"
version = "1.0.0"
role = "app"
entry = "../outside.fret"

[mod]
target = "other"
target_version = ">=1.0, <2.0"

[exports]
"internal/private" = "src/priv.fret"

[lints]
E501 = "allow"
E608_CORRUPT_HEADER = "allow"
nonexistent_lint = "warn"
"#;
    let (_, _, diags) = parse_manifest(&fs, "", invalid_app, None);
    let codes: Vec<&str> = diags.iter().map(|d| d.code.as_str()).collect();
    assert!(codes.contains(&"E604"), "expected E604 in {codes:?}");
    assert!(codes.contains(&"E507"), "expected E507 in {codes:?}");
    assert!(codes.contains(&"E603"), "expected E603 in {codes:?}");
    assert_eq!(
        codes.iter().filter(|&&c| c == "E608").count(),
        3,
        "expected 3 E608 diagnostics for E501, E608_CORRUPT_HEADER, and nonexistent_lint: {diags:?}"
    );

    // Mod missing [mod] -> E507.
    let missing_mod = r#"
[package]
name = "broken_mod"
version = "0.1.0"
role = "mod"
entry = "src/override.fret"
"#;
    let (_, _, diags) = parse_manifest(&fs, "", missing_mod, None);
    assert!(diags.iter().any(|d| d.code == "E507"));

    // Mod with inverted or inclusive target_version -> E609.
    assert!(parse_semver("1").is_none());
    assert_eq!(parse_semver("1.2"), Some([1, 2, 0]));
    assert!(parse_target_version_range(">=2.0, <1.0").is_none());
    assert!(parse_target_version_range(">=1.0, <=2.0").is_none());
    let bad_range_mod = r#"
[package]
name = "bad_range"
version = "0.1.0"
role = "mod"
entry = "src/override.fret"

[mod]
target = "@host/app"
target_version = ">=2.0, <1.0"
"#;
    let (_, _, diags) = parse_manifest(&fs, "", bad_range_mod, None);
    assert!(diags.iter().any(|d| d.code == "E609"));

    // Unknown field in manifest rejected via deny_unknown_fields -> E608.
    let typo_manifest = r#"
[package]
name = "typo"
version = "1.0.0"
role = "library"
unknown_knob = true
"#;
    let (_, _, diags) = parse_manifest(&fs, "", typo_manifest, None);
    assert!(diags.iter().any(|d| d.code == "E608"));

    // Valid [controls] catalog path parses cleanly; traversal/globs -> E604, unknown fields -> E608.
    let controls_manifest = r#"
[package]
name = "custom_app"
version = "1.0.0"
role = "app"
entry = "src/app.fret"

[controls]
catalog = "controls/catalog.json"
"#;
    let (pkg, _, diags) = parse_manifest(&fs, "", controls_manifest, None);
    assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    assert_eq!(
        pkg.expect("manifest")
            .controls
            .as_ref()
            .map(|c| c.catalog.as_str()),
        Some("controls/catalog.json")
    );

    for bad in [
        "../outside.json",
        "/abs/catalog.json",
        "controls/*.json",
        "controls/./catalog.json",
        "controls\\catalog.json",
    ] {
        let bad_toml = format!(
            "[package]\nname = \"bad\"\nversion = \"1.0.0\"\nrole = \"library\"\n\n[controls]\ncatalog = '{bad}'\n"
        );
        let (pkg, _, diags) = parse_manifest(&fs, "", &bad_toml, None);
        assert!(
            diags.iter().any(|d| d.code == "E604"),
            "expected E604 for `{bad}`, got {diags:?}"
        );
        assert!(pkg.is_some_and(|m| m.controls.is_none()));
    }

    let bad_controls_field = r#"
[package]
name = "bad_field"
version = "1.0.0"
role = "library"

[controls]
catalog = "controls.json"
extra = true
"#;
    let (_, _, diags) = parse_manifest(&fs, "", bad_controls_field, None);
    assert!(diags.iter().any(|d| d.code == "E608"));

    // Hard error classifier checks.
    assert!(is_hard_error_code("E101"));
    assert!(is_hard_error_code("E501_SECRET_LEAK"));
    assert!(is_hard_error_code("E616"));
    assert!(!is_hard_error_code("E700"));
    assert!(!is_hard_error_code("W601"));
    assert!(!is_hard_error_code("empty_stretch_in_fit"));
}

#[test]
fn workspace_lints_inheritance_priority_forbid_and_manifest_health_lints() {
    let fs = MemoryPackageFs::new();

    let ws_toml = r#"
[workspace]
members = ["mod_pkg"]

[workspace.dependencies]
used_lib = "1.0"
stale_lib = "1.0"

[workspace.lints]
manifest = { level = "deny", priority = -1 }
unused_font_family = { level = "allow", priority = 1 }
security = "forbid"
overbroad_secret_struct = { level = "allow", priority = 100 }
"#;
    let (pkg_opt, ws_opt, ws_diags) = parse_manifest(&fs, "", ws_toml, None);
    assert!(pkg_opt.is_none());
    assert!(ws_diags.is_empty(), "unexpected ws diags: {ws_diags:?}");
    let ws = ws_opt.expect("workspace manifest");

    // Verify priority resolution & forbid monotonicity.
    assert_eq!(
        ws.lints.effective_level("unused_dependency"),
        Some(LintLevel::Deny)
    );
    assert_eq!(
        ws.lints.effective_level("unused_font_family"),
        Some(LintLevel::Allow)
    );
    assert_eq!(
        ws.lints.effective_level("overbroad_secret_struct"),
        Some(LintLevel::Forbid),
        "forbid on group must never be lowered even by higher priority rule"
    );

    // Direct ResolvedLintConfig priority tie-breaking check.
    let mut cfg = ResolvedLintConfig::default();
    cfg.set_group(
        LintGroup::Layout,
        LintSetting {
            level: LintLevel::Deny,
            priority: 5,
        },
    );
    cfg.set_rule(
        "empty_stretch_in_fit",
        LintSetting {
            level: LintLevel::Warn,
            priority: 1,
        },
    );
    assert_eq!(
        cfg.effective_level("empty_stretch_in_fit"),
        Some(LintLevel::Deny)
    );

    // Member package inheriting workspace lints triggers manifest health lints at inherited levels.
    let member_toml = r#"
[package]
name = "sample_mod"
version = "1.0.0"
role = "mod"
entry = "src/override.fret"

[mod]
target = "@host/app"
target_version = ">=1.0, <3.0"

[dependencies]
unused_pkg = "1.0"

[fonts.families]
"UnusedFont" = { files = ["assets/a.ttf"] }

[assets]
include = ["assets/*.png"]

[i18n]
canonical = "locales/en.ftl"
locales = ["ja-JP"]

[lints]
workspace = true
"#;
    let (member_opt, _, member_diags) = parse_manifest(&fs, "mod_pkg", member_toml, Some(&ws));
    assert!(
        member_diags.is_empty(),
        "unexpected member diags: {member_diags:?}"
    );
    let member = member_opt.expect("member manifest");

    let mut usage = ManifestUsageReport::default();
    usage.declared_i18n_keys.insert("unused_key".into());
    let lints = lint_manifest(&member, &usage, "mod_pkg/fret.toml");
    let by_code: Vec<(&str, Severity)> = lints
        .iter()
        .map(|d| (d.code.as_str(), d.severity))
        .collect();

    // `unused_font_family` was allowed by workspace, all other manifest lints denied!
    assert!(
        !by_code.iter().any(|&(c, _)| c == "unused_font_family"),
        "allowed lint should be suppressed: {by_code:?}"
    );
    for expected in [
        "unused_dependency",
        "missing_font_fallback",
        "unused_asset_glob",
        "unused_i18n_key",
        "missing_locale_font_override",
        "overbroad_mod_target_version",
    ] {
        assert!(
            by_code.contains(&(expected, Severity::Error)),
            "expected denied lint {expected} in {by_code:?}"
        );
    }

    let mut ws_used = BTreeSet::new();
    ws_used.insert("used_lib".into());
    let ws_unused = lint_workspace_unused_dependencies(&ws, &ws_used, "fret.toml");
    assert_eq!(ws_unused.len(), 1);
    assert_eq!(ws_unused[0].code, "unused_workspace_dependency");
    assert_eq!(ws_unused[0].severity, Severity::Error);
    assert!(ws_unused[0].message.contains("stale_lib"));
}

#[test]
fn syntax_bridge_maps_valid_and_invalid_modules() {
    let (ok_parse, ok_diags) = parse_module_source(
        "src/app.fret",
        "@fret(1)\ncomponent App() { row { text(\"hello\") } }\n",
    );
    assert!(ok_parse.is_ok());
    assert!(ok_diags.is_empty());

    let (_, missing_hdr) = parse_module_source("src/no_hdr.fret", "component App() {}\n");
    assert!(missing_hdr.iter().any(|d| d.code == "E101"));

    let (_, bad_dir) = parse_module_source(
        "src/bad_dir.fret",
        "@fret(1)\n@unknown_dir(1)\ncomponent App() {}\n",
    );
    assert!(bad_dir.iter().any(|d| d.code == "E108"));
}
