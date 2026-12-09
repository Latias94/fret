//! Hostless Route Ω `@fret(1)` package manifest, Cargo-style lint engine, canonical pure-Rust
//! BLAKE3 hashing, and `.fretb` / `.fretpak` compilation frontend.
#![forbid(unsafe_code)]
#![warn(missing_docs, missing_debug_implementations)]

pub mod blake3;
pub mod diagnostics;
pub mod manifest;

pub use blake3::{
    Blake3Hasher, DOMAIN_PKGID, blake3_64, blake3_128, blake3_128_domain, blake3_hash,
};
pub use diagnostics::{
    CompilerDiagnostic, LintGroup, LintLevel, LintRuleSpec, LintSetting, ROUTE_OMEGA_LINT_RULES,
    ResolvedLintConfig, Severity, find_lint_rule, is_hard_error_code,
};
pub use manifest::{
    CursorAssetSpec, DependencySpec, FontFamilySpec, I18nSpec, LOCKFILE_FILENAME,
    MANIFEST_FILENAME, ManifestUsageReport, MemoryPackageFs, ModTargetSpec, PackageFs,
    PackageManifest, PackageRole, SemVer, SemVerRange, WorkspaceManifest, discover_package_root,
    lint_manifest, lint_workspace_unused_dependencies, normalize_contained_path, parse_manifest,
    parse_semver, parse_target_version_range,
};

/// Parses a `.fret` source module via `fret-syntax` and converts syntax diagnostics into
/// structured `CompilerDiagnostic` records.
pub fn parse_module_source(
    path: &str,
    source: &str,
) -> (fret_syntax::Parse, Vec<CompilerDiagnostic>) {
    let parsed = fret_syntax::parse(source);
    let diags = parsed
        .diagnostics()
        .iter()
        .map(|d| {
            let code = match d.code {
                fret_syntax::DiagnosticCode::MissingHeader
                | fret_syntax::DiagnosticCode::InvalidHeader
                | fret_syntax::DiagnosticCode::RepeatedHeader => "E101",
                fret_syntax::DiagnosticCode::UnsupportedGrammarRevision => "E102",
                _ => d.spec_code().unwrap_or("E101"),
            };
            CompilerDiagnostic::error(
                code,
                path,
                Some((d.range.start, d.range.end)),
                d.message.clone(),
            )
        })
        .collect();
    (parsed, diags)
}
