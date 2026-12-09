//! Host ABI and Mod compatibility diagnostics for `fret semver-check`.

#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::collections::BTreeMap;

use fret_loader::SLOT_TYPE_TAG_DISCRETE_ENUM;

use crate::diagnostics::{CompilerDiagnostic, ResolvedLintConfig};

/// Host-to-Mod and host FFI contracts recorded by an App build.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AbiSnapshot {
    /// Canonical hash of the five `HostBusBindings` tables.
    pub host_schema_hash: [u8; 16],
    /// Presentation hash from the App bundle header.
    pub presentation_hash: [u8; 16],
    /// Capability masks keyed by `(component name, part name)`.
    pub export_parts: BTreeMap<(String, String), u8>,
    /// ABI descriptors keyed by canonical schema name and slot path.
    pub exported_tokens: BTreeMap<String, ExportedTokenAbi>,
}

/// Type contract for a slot that Mods can import.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExportedTokenAbi {
    /// Frozen slot type tag.
    pub slot_type_tag: u8,
    /// Canonical discriminant ABI hash for `DiscreteEnum` slots.
    pub type_abi_hash: u64,
}

/// Reports the impact of evolving an App from `old` to `new` using the resolved lint levels.
/// Presentation hash changes alone are compatible.
pub fn diff_app_abi(
    old: &AbiSnapshot,
    new: &AbiSnapshot,
    lints: &ResolvedLintConfig,
    manifest_path: &str,
) -> Vec<CompilerDiagnostic> {
    let mut diagnostics = Vec::new();
    for (key, &old_caps) in &old.export_parts {
        let (component, part) = key;
        let (rule, message) = match new.export_parts.get(key) {
            None => (
                "mod_breaking_part_removed",
                format!("export part `{component}.{part}` was removed (W601 stale Mod target)"),
            ),
            Some(&new_caps) if old_caps & !new_caps != 0 => {
                let revoked = old_caps & !new_caps;
                (
                    "mod_breaking_cap_narrowed",
                    format!(
                        "export part `{component}.{part}` revoked capability bits 0x{revoked:02x} (W602 Mod rollback)"
                    ),
                )
            }
            Some(_) => continue,
        };
        diagnostics.extend(CompilerDiagnostic::from_lint(
            lints,
            rule,
            manifest_path,
            None,
            message,
        ));
    }
    for (path, old_token) in &old.exported_tokens {
        let message = match new.exported_tokens.get(path) {
            None => format!("exported token `{path}` was removed (E612 Mod rollback)"),
            Some(token) if old_token.slot_type_tag != token.slot_type_tag => format!(
                "exported token `{path}` changed slot type tag from {} to {} (E612 Mod rollback)",
                old_token.slot_type_tag, token.slot_type_tag,
            ),
            Some(token)
                if token.slot_type_tag == SLOT_TYPE_TAG_DISCRETE_ENUM
                    && old_token.type_abi_hash != token.type_abi_hash =>
            {
                format!("exported token `{path}` changed its DiscreteEnum ABI (E612 Mod rollback)")
            }
            Some(_) => continue,
        };
        diagnostics.extend(CompilerDiagnostic::from_lint(
            lints,
            "mod_breaking_token_abi",
            manifest_path,
            None,
            message,
        ));
    }
    if old.host_schema_hash != new.host_schema_hash {
        diagnostics.extend(CompilerDiagnostic::from_lint(
            lints,
            "host_schema_hash_changed",
            manifest_path,
            None,
            "HostSchemaHash changed. Rebuild the host FFI bindings.",
        ));
    }
    diagnostics
}
