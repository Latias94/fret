use fret_compiler::{
    CompileOptions, CompileOutput, MemoryPackageFs, Severity, blake3_128, blake3_128_domain,
    compile_package,
};
use fret_loader::{
    BundleRole, MountProfile, SectionKind, StaticAdmissionSummary, check_mod_admission_and_semver,
    verify_fretb_envelope,
};

fn check(height: u32, lints: &str, profile: MountProfile) -> CompileOutput {
    let mut fs = MemoryPackageFs::new();
    fs.insert_text("fret.toml", "[workspace]\nmembers = ['app', 'patch']\n");
    fs.insert_text(
        "app/fret.toml",
        "[package]\nname = 'app'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/app.fret'\n",
    );
    fs.insert_text(
        "app/src/app.fret",
        "@fret(1)\nexport component Host() { row as export part card: Skin<Paint> }\n",
    );
    fs.insert_text("patch/fret.toml", format!("[package]\nname = 'patch'\nversion = '1.1.0'\nrole = 'mod'\nentry = 'src/patch.fret'\n[mod]\ntarget = 'app'\ntarget_version = '>=1.0, <2.0'\n[assets]\ninclude = ['assets/portrait.png']\n[lints]\n{lints}\n"));
    fs.insert_text("patch/src/patch.fret", "@fret(1)\n@mod override Host { part card { bg_image: { src: \"assets/portrait.png\" } } }\n");
    // The admission probe reads the image header before any decoding or atlas allocation.
    let mut header = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    header.extend_from_slice(&2048u32.to_be_bytes());
    header.extend_from_slice(&height.to_be_bytes());
    fs.insert_bytes("patch/assets/portrait.png", header);
    compile_package(
        &fs,
        "patch",
        None,
        &CompileOptions {
            mount_profile: profile,
            pack_mod: true,
        },
    )
}

#[test]
fn mod_admission_declares_the_decoded_asset_bound_and_obeys_tighter_limits() {
    let default = MountProfile::default();
    let output = check(1700, "", default);
    let bundle = output
        .fretb
        .as_deref()
        .unwrap_or_else(|| panic!("{:#?}", output.diagnostics));
    let (_, entries) =
        verify_fretb_envelope(bundle, None, &default, blake3_128_domain, |_, _| false).unwrap();
    let bytes = entries
        .into_iter()
        .flatten()
        .find(|section| section.kind == SectionKind::StaticAdmission)
        .and_then(|section| section.slice(bundle))
        .unwrap();
    let declared = StaticAdmissionSummary::decode_48b(bytes, BundleRole::Mod).unwrap();
    let derived = StaticAdmissionSummary {
        texture_atlas_bytes: 2048 * 1700 * 4,
        ..StaticAdmissionSummary::default()
    };
    assert_eq!(declared.texture_atlas_bytes, derived.texture_atlas_bytes);
    check_mod_admission_and_semver(
        [1, 0, 0],
        &StaticAdmissionSummary::default(),
        &declared,
        &derived,
        &default,
    )
    .unwrap();
    let digest = blake3_128(bundle);
    assert_eq!(
        output.fretpak.as_deref().and_then(|pak| pak.get(48..64)),
        Some(digest.as_slice())
    );

    for (profile, diagnostic) in [
        (
            MountProfile {
                max_texture_dimension: 1024,
                ..default
            },
            "E606",
        ),
        (
            MountProfile {
                max_mod_texture_atlas_bytes: derived.texture_atlas_bytes - 1,
                ..default
            },
            "W603",
        ),
    ] {
        let tighter = check(1700, "", profile);
        assert!(
            tighter.fretb.is_none() && tighter.fretpak.is_none(),
            "{:#?}",
            tighter.diagnostics
        );
        assert!(
            tighter
                .diagnostics
                .iter()
                .any(|d| d.code == diagnostic && d.severity == Severity::Error),
            "{:#?}",
            tighter.diagnostics
        );
    }
}

#[test]
fn mod_quota_lint_uses_default_quota_at_all_manifest_levels() {
    const RULE: &str = "mod_quota_near_default_profile";
    for (lints, expected) in [
        (format!("{RULE} = 'allow'"), None),
        (format!("{RULE} = 'warn'"), Some(Severity::Warning)),
        (format!("{RULE} = 'deny'"), Some(Severity::Error)),
        (
            format!("perf = 'forbid'\n{RULE} = 'allow'"),
            Some(Severity::Error),
        ),
    ] {
        let output = check(
            1700,
            &lints,
            MountProfile {
                max_mod_texture_atlas_bytes: 32 * 1024 * 1024,
                ..MountProfile::default()
            },
        );
        assert_eq!(
            output
                .diagnostics
                .iter()
                .find(|d| d.code == RULE)
                .map(|d| d.severity),
            expected,
            "{:#?}",
            output.diagnostics
        );
        assert_eq!(
            output.fretb.is_some(),
            expected != Some(Severity::Error),
            "{:#?}",
            output.diagnostics
        );
    }
    let below = check(1638, &format!("{RULE} = 'deny'"), MountProfile::default());
    assert!(below.fretb.is_some(), "{:#?}", below.diagnostics);
    assert!(!below.diagnostics.iter().any(|d| d.code == RULE));
}
