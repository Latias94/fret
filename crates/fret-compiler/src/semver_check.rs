//! Host ABI and Mod compatibility diagnostics for `fret semver-check`.

#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::{collections::BTreeMap, fmt};

use fret_loader::SLOT_TYPE_TAG_DISCRETE_ENUM;
use serde::{Deserialize, Serialize};

use crate::diagnostics::{CompilerDiagnostic, ResolvedLintConfig};

/// Host-to-Mod and host FFI contracts recorded by an App build.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AbiSnapshot {
    /// Canonical hash of the five `HostBusBindings` tables.
    pub host_schema_hash: [u8; 16],
    /// Presentation hash from the App bundle header.
    pub presentation_hash: [u8; 16],
    /// Capability masks keyed by `(component name, part name)`.
    #[serde(with = "pair_entries")]
    pub export_parts: BTreeMap<(String, String), u8>,
    /// ABI descriptors keyed by canonical schema name and slot path.
    #[serde(deserialize_with = "deserialize_tokens")]
    pub exported_tokens: BTreeMap<String, ExportedTokenAbi>,
    /// Reachable host attachments keyed by `(entry name, attachment key)`.
    #[serde(default, with = "pair_entries")]
    pub host_slots: BTreeMap<(String, String), HostSlotPresence>,
}

/// Whether a host attachment is present through every structural path of an entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostSlotPresence {
    /// The attachment may be absent, for example in an optional branch or loop.
    Conditional,
    /// The attachment exists regardless of branch selection or loop contents.
    Unconditional,
}

/// Type contract for a slot that Mods can import.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportedTokenAbi {
    /// Frozen slot type tag.
    pub slot_type_tag: u8,
    /// Canonical discriminant ABI hash for `DiscreteEnum` slots.
    pub type_abi_hash: u64,
}

mod pair_entries {
    use super::*;

    type Entries<T> = BTreeMap<(String, String), T>;

    pub(super) fn serialize<S: serde::Serializer, T: Serialize>(
        entries: &Entries<T>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(entries)
    }

    pub(super) fn deserialize<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
        deserializer: D,
    ) -> Result<Entries<T>, D::Error> {
        let mut result = Entries::new();
        for (key, value) in Vec::<((String, String), T)>::deserialize(deserializer)? {
            match result.entry(key) {
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert(value);
                }
                std::collections::btree_map::Entry::Occupied(entry) => {
                    let (owner, name) = entry.key();
                    return Err(serde::de::Error::custom(format_args!(
                        "duplicate ABI snapshot key `{owner}.{name}`"
                    )));
                }
            }
        }
        Ok(result)
    }
}

fn deserialize_tokens<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, ExportedTokenAbi>, D::Error> {
    struct Tokens;

    impl<'de> serde::de::Visitor<'de> for Tokens {
        type Value = BTreeMap<String, ExportedTokenAbi>;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("an object of exported token ABI descriptors")
        }

        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut map: A,
        ) -> Result<Self::Value, A::Error> {
            let mut tokens = BTreeMap::new();
            while let Some((path, token)) = map.next_entry()? {
                match tokens.entry(path) {
                    std::collections::btree_map::Entry::Vacant(entry) => {
                        entry.insert(token);
                    }
                    std::collections::btree_map::Entry::Occupied(entry) => {
                        return Err(serde::de::Error::custom(format_args!(
                            "duplicate exported token `{}` in ABI snapshot",
                            entry.key()
                        )));
                    }
                }
            }
            Ok(tokens)
        }
    }

    deserializer.deserialize_map(Tokens)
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
    for (contract @ (entry, key), &old_presence) in &old.host_slots {
        let change = match new.host_slots.get(contract) {
            None => "was removed",
            Some(&presence) if presence < old_presence => "is no longer unconditional",
            Some(_) => continue,
        };
        diagnostics.extend(CompilerDiagnostic::from_lint(
            lints,
            "app_breaking_host_slot_removed",
            manifest_path,
            None,
            format!("host_slot key `{key}` in entry `{entry}` {change}. Host attachments to it must be updated."),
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
