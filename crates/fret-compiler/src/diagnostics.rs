//! Unified Fret compiler diagnostics (`E1xx`–`E6xx`, `W601`–`W603`) and Cargo-style `[lints]` registry.

use core::fmt;
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};

/// Severity emitted to CLI/LSP consumers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Severity {
    /// Hard compile or ABI error (`E1xx`–`E6xx`, or denied lint).
    Error,
    /// Non-blocking warning (`W601`–`W603`, or warned lint).
    Warning,
}

/// Cargo-compatible lint level configured in `fret.toml [lints]` or `[workspace.lints]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LintLevel {
    /// Suppress warning. Never permitted for hard error codes `E1xx`–`E6xx`.
    Allow,
    /// Emit warning.
    Warn,
    /// Upgrade warning to compile error.
    Deny,
    /// Upgrade warning to compile error and forbid lower-level overrides.
    Forbid,
}

/// Thematic lint groups addressable as group-level entries in `fret.toml [lints]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LintGroup {
    /// Package manifest, lockfile, unused dependencies/assets/fonts/i18n, and Mod target SemVer hygiene.
    Manifest,
    /// Single-slot sizing, Taffy constraints, scroll viewports, split scopes, and RTL edges.
    Layout,
    /// Multi-`@theme` geometry invalidation, Mod admission quotas, exit snapshot duration, and 120 Hz hot loops.
    Perf,
    /// Two-level `Secret` ergonomics and dead nullability/match patterns.
    Security,
    /// Accessibility roles, focus, touch targets, and contrast hooks.
    A11y,
    /// `fret semver-check` host-to-Mod ABI evolution compatibility warnings.
    ModCompat,
}

impl LintGroup {
    /// Canonical `fret.toml` key name for this lint group.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Manifest => "manifest",
            Self::Layout => "layout",
            Self::Perf => "perf",
            Self::Security => "security",
            Self::A11y => "a11y",
            Self::ModCompat => "mod_compat",
        }
    }

    /// Parses a lint group name from `fret.toml [lints]`.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "manifest" => Some(Self::Manifest),
            "layout" => Some(Self::Layout),
            "perf" => Some(Self::Perf),
            "security" => Some(Self::Security),
            "a11y" => Some(Self::A11y),
            "mod_compat" => Some(Self::ModCompat),
            _ => None,
        }
    }
}

/// Descriptor for a registered Fret lint rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LintRuleSpec {
    /// Canonical snake_case lint name used in `fret.toml [lints]`.
    pub name: &'static str,
    /// Group to which this rule belongs.
    pub group: LintGroup,
    /// Default level when not overridden in `fret.toml`.
    pub default_level: LintLevel,
    /// Short summary explaining what the lint checks.
    pub summary: &'static str,
}

/// Complete registry of built-in `@fret(1)` lint rules.
pub const BUILTIN_LINT_RULES: &[LintRuleSpec] = &[
    // Manifest group (Cargo-grade package hygiene)
    LintRuleSpec {
        name: "unused_dependency",
        group: LintGroup::Manifest,
        default_level: LintLevel::Warn,
        summary: "declared package dependency is never imported by any module",
    },
    LintRuleSpec {
        name: "unused_workspace_dependency",
        group: LintGroup::Manifest,
        default_level: LintLevel::Warn,
        summary: "declared workspace dependency is unused by all workspace members",
    },
    LintRuleSpec {
        name: "unused_asset_glob",
        group: LintGroup::Manifest,
        default_level: LintLevel::Warn,
        summary: "asset include glob matches files never referenced by any module",
    },
    LintRuleSpec {
        name: "unused_font_family",
        group: LintGroup::Manifest,
        default_level: LintLevel::Warn,
        summary: "declared font family is never referenced by any token, theme, or component",
    },
    LintRuleSpec {
        name: "unused_i18n_key",
        group: LintGroup::Manifest,
        default_level: LintLevel::Warn,
        summary: "canonical localization message key is never referenced by t(...)",
    },
    LintRuleSpec {
        name: "missing_font_fallback",
        group: LintGroup::Manifest,
        default_level: LintLevel::Warn,
        summary: "font family omits a fallback chain for missing scripts",
    },
    LintRuleSpec {
        name: "missing_locale_font_override",
        group: LintGroup::Manifest,
        default_level: LintLevel::Warn,
        summary: "CJK or script-sensitive locale in [i18n] lacks a matching [fonts.lang_overrides] entry",
    },
    LintRuleSpec {
        name: "overbroad_mod_target_version",
        group: LintGroup::Manifest,
        default_level: LintLevel::Warn,
        summary: "mod target_version spans multiple major host versions",
    },
    // Layout group (single-slot sizing & Taffy traps)
    LintRuleSpec {
        name: "empty_stretch_in_fit",
        group: LintGroup::Layout,
        default_level: LintLevel::Warn,
        summary: "fill/fr child placed directly inside a .fit container without a minimum size",
    },
    LintRuleSpec {
        name: "truncate_with_inline_margin",
        group: LintGroup::Layout,
        default_level: LintLevel::Warn,
        summary: "ellipsis truncation combined with inline margin or missing min: 0px may clip siblings",
    },
    LintRuleSpec {
        name: "unbounded_scroll_viewport",
        group: LintGroup::Layout,
        default_level: LintLevel::Warn,
        summary: "scroll_view inside an unconstrained .fit parent has no bounded viewport axis",
    },
    LintRuleSpec {
        name: "aspect_ratio_overconstrained",
        group: LintGroup::Layout,
        default_level: LintLevel::Warn,
        summary: "definite width and height make aspect_ratio dead",
    },
    LintRuleSpec {
        name: "split_scope_unbounded_lead",
        group: LintGroup::Layout,
        default_level: LintLevel::Warn,
        summary: "split_scope omits explicit min/max clamping bounds or nests redundantly",
    },
    LintRuleSpec {
        name: "physical_edge_in_rtl_project",
        group: LintGroup::Layout,
        default_level: LintLevel::Allow,
        summary: "physical left/right edge authored in a package declaring RTL locales",
    },
    LintRuleSpec {
        name: "misplaced_controller_config",
        group: LintGroup::Layout,
        default_level: LintLevel::Warn,
        summary: "controller configuration property declared as an out port or placed off the wrapped controller root",
    },
    LintRuleSpec {
        name: "incompatible_controller_topology",
        group: LintGroup::Layout,
        default_level: LintLevel::Warn,
        summary: "controller requires a non-wrapping linear layout topology instead of a wrapping flow container",
    },
    // Perf group (120Hz HUD, multi-@theme & Mod quotas)
    LintRuleSpec {
        name: "theme_geom_invalidation_hotspot",
        group: LintGroup::Perf,
        default_level: LintLevel::Warn,
        summary: "@theme overrides geometry tokens on a high-frequency subtree",
    },
    LintRuleSpec {
        name: "mod_quota_near_default_profile",
        group: LintGroup::Perf,
        default_level: LintLevel::Warn,
        summary: "mod static admission quota exceeds 80% of default MountProfile limits",
    },
    LintRuleSpec {
        name: "exit_snapshot_long_duration",
        group: LintGroup::Perf,
        default_level: LintLevel::Warn,
        summary: "phase: .exit animation holds detached exiting snapshot for a long duration",
    },
    LintRuleSpec {
        name: "hot_list_dynamic_gradient",
        group: LintGroup::Perf,
        default_level: LintLevel::Warn,
        summary: "dynamic gradient constructed inside a repeated loop may exhaust dynamic_gradient_slots",
    },
    // Security & typing ergonomics group
    LintRuleSpec {
        name: "overbroad_secret_struct",
        group: LintGroup::Security,
        default_level: LintLevel::Warn,
        summary: "Secret<Struct> wraps an entire multi-field struct where field-level Secret<T> suffices",
    },
    LintRuleSpec {
        name: "redundant_coalesce_or_opt_chain",
        group: LintGroup::Security,
        default_level: LintLevel::Warn,
        summary: "optional chaining (?.) or null-coalescing (??) applied to a non-nullable value",
    },
    LintRuleSpec {
        name: "unreachable_match_arm",
        group: LintGroup::Security,
        default_level: LintLevel::Warn,
        summary: "match arm is shadowed by an earlier exhaustive pattern",
    },
    LintRuleSpec {
        name: "redundant_secret_wrap",
        group: LintGroup::Security,
        default_level: LintLevel::Warn,
        summary: "value is already OuterSecret and needs no additional Secret lift",
    },
    // Accessibility group
    LintRuleSpec {
        name: "redundant_accessible_role",
        group: LintGroup::A11y,
        default_level: LintLevel::Warn,
        summary: "wrapper and inner control publish duplicate interactive accessibility roles",
    },
    LintRuleSpec {
        name: "small_coarse_touch_target",
        group: LintGroup::A11y,
        default_level: LintLevel::Allow,
        summary: "interactive control hit target is smaller than 44dp for coarse pointer input",
    },
    LintRuleSpec {
        name: "invalid_a11y_relation_ref",
        group: LintGroup::A11y,
        default_level: LintLevel::Warn,
        summary: "accessibility relation property expects a scoped &handle reference rather than a string literal",
    },
    LintRuleSpec {
        name: "overlay_dismiss_deadlock",
        group: LintGroup::A11y,
        default_level: LintLevel::Warn,
        summary: "overlay binds read-only open without a dismiss route or duplicates an exclusive trigger/close part",
    },
    // Mod ABI evolution group (fret semver-check)
    LintRuleSpec {
        name: "mod_breaking_part_removed",
        group: LintGroup::ModCompat,
        default_level: LintLevel::Warn,
        summary: "removing or renaming an export part triggers W601 stale-part degradation on existing Mods",
    },
    LintRuleSpec {
        name: "mod_breaking_cap_narrowed",
        group: LintGroup::ModCompat,
        default_level: LintLevel::Deny,
        summary: "narrowing export part capabilities triggers W602 whole-package rollback on existing Mods",
    },
    LintRuleSpec {
        name: "mod_breaking_token_abi",
        group: LintGroup::ModCompat,
        default_level: LintLevel::Deny,
        summary: "removing or retyping an exported token or DiscreteEnum triggers E612 rollback on existing Mods",
    },
    LintRuleSpec {
        name: "app_breaking_host_slot_removed",
        group: LintGroup::ModCompat,
        default_level: LintLevel::Deny,
        summary: "removing a host_slot from an exported entry or making its guaranteed presence conditional breaks host attachments",
    },
    LintRuleSpec {
        name: "host_schema_hash_changed",
        group: LintGroup::ModCompat,
        default_level: LintLevel::Warn,
        summary: "0x0A HostBusBindings changed HostSchemaHash; host Rust/C++ FFI rebuild is required",
    },
];

/// Looks up a registered built-in lint rule by name.
pub fn find_lint_rule(name: &str) -> Option<&'static LintRuleSpec> {
    BUILTIN_LINT_RULES.iter().find(|r| r.name == name)
}

/// Returns whether a key resembles a frozen hard error code (`E1xx`–`E6xx`) that cannot be configured in `[lints]`.
pub fn is_hard_error_code(code: &str) -> bool {
    let bytes = code.as_bytes();
    if bytes.len() >= 4
        && bytes[0] == b'E'
        && (b'1'..=b'6').contains(&bytes[1])
        && bytes[2].is_ascii_digit()
        && bytes[3].is_ascii_digit()
    {
        return bytes.len() == 4 || bytes[4] == b'_';
    }
    false
}

/// Single entry in `[lints]` supporting Cargo's `level` + `priority` ordering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LintSetting {
    /// Configured lint level.
    pub level: LintLevel,
    /// Evaluation priority (higher priority wins, matching Cargo's `[lints]` semantics; default `0`).
    pub priority: i32,
}

/// Resolved lint configuration for a package (after `[workspace.lints]` inheritance).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResolvedLintConfig {
    groups: FxHashMap<LintGroup, LintSetting>,
    rules: FxHashMap<String, LintSetting>,
}

impl ResolvedLintConfig {
    /// Records a group-level lint setting.
    pub fn set_group(&mut self, group: LintGroup, setting: LintSetting) {
        self.groups.insert(group, setting);
    }

    /// Records a rule-level lint setting.
    pub fn set_rule(&mut self, name: impl Into<String>, setting: LintSetting) {
        self.rules.insert(name.into(), setting);
    }

    /// Resolves the effective level for a known built-in lint rule, honoring `forbid` and Cargo priority order.
    pub fn effective_level(&self, rule_name: &str) -> Option<LintLevel> {
        let spec = find_lint_rule(rule_name)?;
        let group_cfg = self.groups.get(&spec.group).copied();
        let rule_cfg = self.rules.get(rule_name).copied();
        match (group_cfg, rule_cfg) {
            (None, None) => Some(spec.default_level),
            (Some(g), None) => Some(g.level),
            (None, Some(r)) => Some(r.level),
            (Some(g), Some(r)) => {
                if g.level == LintLevel::Forbid || r.level == LintLevel::Forbid {
                    Some(LintLevel::Forbid)
                } else if r.priority >= g.priority {
                    Some(r.level)
                } else {
                    Some(g.level)
                }
            }
        }
    }
}

/// Structured compiler, manifest, or lint diagnostic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompilerDiagnostic {
    /// Normative code (`E1xx`–`E6xx`, `W601`–`W603`, or lint rule name).
    pub code: String,
    /// Resolved severity.
    pub severity: Severity,
    /// Package-relative path (e.g., `"fret.toml"`, `"src/workbench.fret"`).
    pub path: String,
    /// Optional UTF-8 byte range inside `path`.
    pub span: Option<(u32, u32)>,
    /// Human-readable message.
    pub message: String,
}

impl CompilerDiagnostic {
    /// Constructs a hard compile/ABI error (cannot be suppressed by `[lints]`).
    pub fn error(
        code: impl Into<String>,
        path: impl Into<String>,
        span: Option<(u32, u32)>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            code: code.into(),
            severity: Severity::Error,
            path: path.into(),
            span,
            message: message.into(),
        }
    }

    /// Emits a lint diagnostic if not configured to `Allow`, upgrading `Deny`/`Forbid` to `Severity::Error`.
    pub fn from_lint(
        config: &ResolvedLintConfig,
        rule_name: &str,
        path: impl Into<String>,
        span: Option<(u32, u32)>,
        message: impl Into<String>,
    ) -> Option<Self> {
        let level = config.effective_level(rule_name)?;
        let severity = match level {
            LintLevel::Allow => return None,
            LintLevel::Warn => Severity::Warning,
            LintLevel::Deny | LintLevel::Forbid => Severity::Error,
        };
        Some(Self {
            code: rule_name.to_owned(),
            severity,
            path: path.into(),
            span,
            message: message.into(),
        })
    }
}

impl fmt::Display for CompilerDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let sev = match self.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
        };
        write!(f, "{sev}[{}] ({}): {}", self.code, self.path, self.message)
    }
}
