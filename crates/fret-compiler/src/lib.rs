//! Hostless `@fret(1)` package manifest, Cargo-style lint engine, canonical pure-Rust
//! BLAKE3 hashing, and `.fretb` / `.fretpak` compilation frontend.
#![forbid(unsafe_code)]
#![warn(missing_docs, missing_debug_implementations)]

pub mod catalog;
pub mod diagnostics;
pub mod fmt;
pub mod manifest;

pub use diagnostics::{
    BUILTIN_LINT_RULES, CompilerDiagnostic, LintGroup, LintLevel, LintRuleSpec, LintSetting,
    ResolvedLintConfig, Severity, find_lint_rule, is_hard_error_code,
};
pub use fmt::{
    FormatError, FormatOptions, MAX_INDENT_WIDTH, TextEdit, format_edits,
    format_edits_with_options, format_source, format_source_with_options,
};
pub use fret_loader::blake3;
pub use fret_loader::blake3::{
    Blake3Hasher, DOMAIN_PKGID, blake3_64, blake3_128, blake3_128_domain, blake3_hash,
};
pub use manifest::{
    ControlsSpec, CursorAssetSpec, DependencySpec, FontFamilySpec, I18nSpec, LOCKFILE_FILENAME,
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
    use fret_syntax::DiagnosticCode;

    let parsed = fret_syntax::parse(source);
    let diags = module_syntax_diagnostics(&parsed)
        .into_iter()
        .map(|diagnostic| {
            let (code, message, range) = match diagnostic {
                ModuleSyntaxDiagnostic::Fill { error, range } => {
                    (error.code(), error.message(), range)
                }
                ModuleSyntaxDiagnostic::Parser(d) => (
                    if d.code == DiagnosticCode::UnsupportedGrammarRevision {
                        "E102"
                    } else {
                        d.spec_code().unwrap_or("E101")
                    },
                    d.message.as_str(),
                    d.range,
                ),
            };
            CompilerDiagnostic::error(code, path, Some((range.start, range.end)), message)
        })
        .collect();
    (parsed, diags)
}

/// The binder syntax of a fill, independent of the destination slot signature.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FillSyntaxError {
    /// Explicit parentheses with no arguments.
    EmptyBinders,
    /// Mixing positional arguments and named arguments.
    MixedBinders,
    /// A named payload field occurs more than once.
    DuplicateField,
    /// More than one field binds the same local name.
    DuplicateBinder,
}

impl FillSyntaxError {
    /// Frozen specification diagnostic code.
    pub const fn code(self) -> &'static str {
        match self {
            Self::EmptyBinders | Self::DuplicateField => "E410",
            Self::MixedBinders => "E101",
            Self::DuplicateBinder => "E207",
        }
    }

    /// Diagnostic text shared by compiler and source tools.
    pub const fn message(self) -> &'static str {
        match self {
            Self::EmptyBinders => "omit parentheses for a fill with no binders",
            Self::MixedBinders => "cannot mix named and positional fill arguments",
            Self::DuplicateField => "duplicate slot payload field in fill",
            Self::DuplicateBinder => "duplicate local binder in fill",
        }
    }
}

/// A parser diagnostic or a fill-specific classification at a source range.
#[derive(Debug)]
pub enum ModuleSyntaxDiagnostic<'a> {
    /// A diagnostic unmodified from the syntax parser.
    Parser(&'a fret_syntax::Diagnostic),
    /// A diagnostic specific to fill binders in the recovered syntax tree.
    Fill {
        /// The syntax error.
        error: FillSyntaxError,
        /// The relevant argument or closing parenthesis.
        range: fret_syntax::TextRange,
    },
}

/// Classifies fill binder syntax consistently for compilation, formatting, and editor feedback.
pub fn module_syntax_diagnostics(parsed: &fret_syntax::Parse) -> Vec<ModuleSyntaxDiagnostic<'_>> {
    use FillSyntaxError as F;
    use fret_syntax::{
        DiagnosticCode as D, SyntaxKind as K,
        ast::{self, AstNode},
    };
    use std::collections::BTreeSet;

    let mut diagnostics = Vec::new();
    let mut empty = BTreeSet::new();
    let mut mixed = BTreeSet::new();
    let mut binders = BTreeSet::new();
    for fill in parsed.root().descendants().filter_map(ast::FillSlot::cast) {
        let mut items = fill
            .syntax()
            .children_with_tokens()
            .filter(|item| !item.kind().is_trivia() && !item.range().is_empty());
        if items.find(|item| item.kind() == K::LParen).is_some()
            && let Some(closer) = items.next().filter(|item| item.kind() == K::RParen)
        {
            let range = closer.range();
            empty.insert(range.start);
            diagnostics.push(ModuleSyntaxDiagnostic::Fill {
                error: F::EmptyBinders,
                range,
            });
            continue;
        }
        let mut fields = BTreeSet::new();
        let mut locals = BTreeSet::new();
        let mut previous_named = None;
        for arg in fill.arguments() {
            let field = arg.key().and_then(|key| key.identifier());
            let binder = arg.binder().and_then(|binder| binder.identifier());
            let named = field.is_some();
            let head = field.as_ref().or(binder.as_ref());
            if let Some(head) = head
                && previous_named
                    .replace(named)
                    .is_some_and(|previous| previous != named)
            {
                let range = head.range();
                mixed.insert(range.start);
                diagnostics.push(ModuleSyntaxDiagnostic::Fill {
                    error: F::MixedBinders,
                    range,
                });
            }
            let duplicate_binder = binder
                .as_ref()
                .filter(|token| token.text() != "_")
                .filter(|token| !locals.insert(token.text().to_owned()));
            if let Some(field) = field.filter(|token| !fields.insert(token.text().to_owned())) {
                if let Some(binder) = duplicate_binder {
                    binders.insert(binder.range().start);
                }
                diagnostics.push(ModuleSyntaxDiagnostic::Fill {
                    error: F::DuplicateField,
                    range: field.range(),
                });
            } else if let Some(binder) = duplicate_binder {
                let range = binder.range();
                binders.insert(range.start);
                diagnostics.push(ModuleSyntaxDiagnostic::Fill {
                    error: F::DuplicateBinder,
                    range,
                });
            }
        }
    }
    diagnostics.extend(
        parsed
            .diagnostics()
            .iter()
            .filter(|diagnostic| {
                let start = &diagnostic.range.start;
                !match diagnostic.code {
                    D::InvalidIdentifier => empty.contains(start),
                    D::UnexpectedToken => {
                        mixed.contains(start) && diagnostic.message == F::MixedBinders.message()
                    }
                    D::DuplicateBinding => binders.contains(start),
                    _ => false,
                }
            })
            .map(ModuleSyntaxDiagnostic::Parser),
    );
    diagnostics.sort_by_key(|diagnostic| match diagnostic {
        ModuleSyntaxDiagnostic::Fill { range, .. } => range.start,
        ModuleSyntaxDiagnostic::Parser(diagnostic) => diagnostic.range.start,
    });
    diagnostics
}

mod component_contracts;
mod emit;
mod linker;
pub mod semver_check;
mod typecheck;

pub use component_contracts::{ComponentContract, ComponentContracts, SlotContract, SlotField};
pub use semver_check::{AbiSnapshot, ExportedTokenAbi, HostSlotPresence, diff_app_abi};
pub use typecheck::Taint;

/// Canonical closed built-in property and dot-enum tables shared with runtime parity tests.
pub mod contract {
    pub use crate::typecheck::nodes::{
        BUILTIN_PROPERTY_KEYWORDS, COMMON_PROPERTIES, CONTROLLER_KEYWORDS, ELEMENT_PROPERTIES,
    };
}

/// Compilation and packaging policy supplied by the host.
#[derive(Debug, Clone)]
pub struct CompileOptions {
    /// Loader limits the compiler uses to verify its emitted artifacts.
    pub mount_profile: fret_loader::MountProfile,
    /// Whether to assemble a flat `.fretpak` alongside a Mod's `.fretb`.
    pub pack_mod: bool,
}

impl Default for CompileOptions {
    fn default() -> Self {
        Self {
            mount_profile: fret_loader::MountProfile::default(),
            pack_mod: true,
        }
    }
}

/// Result of linking, checking, and (for Apps and Mods) encoding a package.
#[derive(Debug, Default)]
pub struct CompileOutput {
    /// Source, manifest, lint, and binary diagnostics in deterministic order.
    pub diagnostics: Vec<CompilerDiagnostic>,
    /// Verified unsigned bundle when compilation succeeds for an App or Mod.
    pub fretb: Option<Vec<u8>>,
    /// Verified flat archive for a Mod when packing is enabled.
    pub fretpak: Option<Vec<u8>>,
    /// App ABI baseline for `fret semver-check`.
    pub abi_snapshot: Option<AbiSnapshot>,
    /// Resolved source contracts, populated by [`compile_package_with_contracts`].
    pub component_contracts: ComponentContracts,
    /// Resolved module identities and imports, populated by [`compile_package_with_contracts`].
    pub source_links: std::collections::BTreeMap<String, SourceModuleLink>,
    /// Resolved asset paths relative to their owning package, keyed by package directory.
    pub asset_paths: std::collections::BTreeMap<String, std::collections::BTreeSet<String>>,
    /// Lint levels for the selected package after resolving workspace inheritance.
    pub lints: ResolvedLintConfig,
    /// Linked names and payload types for host adapters using the compiled App.
    pub host_types: HostTypes,
    /// Source-only locations for rendered template records, outside the binary image.
    pub node_sources: Vec<NodeSource>,
    /// Lexically resolved `row_template` string references mapped to ROM entry names.
    pub row_templates: Vec<RowTemplateEntry>,
    /// ROM entry names emitted solely to support non-root `row_template` targets.
    pub internal_row_entries: Vec<String>,
    /// Usage inside the selected package, suitable for manifest linting.
    pub usage: ManifestUsageReport,
    /// Verified SVG icon payloads (`kind == 1`), keyed by their 16-byte BLAKE3 digest.
    pub icon_assets: Vec<([u8; 16], Vec<u8>)>,
}

/// Linker provenance for a source module, keyed by its normalized compiler input path.
#[derive(Debug)]
pub struct SourceModuleLink {
    /// The owning package's declared identity.
    pub package: String,
    /// Normalized compiler input path of the owning package directory.
    pub package_root: String,
    /// Authored import specifiers and the normalized compiler paths they resolve to.
    pub imports: std::collections::BTreeMap<String, String>,
}

/// A lexically resolved `row_template` reference from an authored module to a ROM entry name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowTemplateEntry {
    /// Declaring source module path in the package filesystem.
    pub path: String,
    /// Authored string literal passed to `row_template`.
    pub reference: String,
    /// Canonical entry name emitted in section `0x0B`.
    pub rom_entry: String,
}

/// The authored location of an App template's retained node record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeSource {
    /// Template owner ID in section `0x0B`.
    pub owner: u16,
    /// Preorder record index within the owner.
    pub record: u32,
    /// Source module path in the package filesystem.
    pub path: String,
    /// Inclusive start and exclusive end byte offsets in the authored module.
    pub span: (u32, u32),
}

/// Source-side names indexed by the App's ABI v1 type and action identifiers.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct HostTypes {
    /// Nominal types keyed by their relocated bundle-local type ID.
    pub nominal: std::collections::BTreeMap<u16, HostType>,
    /// Payload-carrying actions keyed by their canonical host name.
    pub actions: std::collections::BTreeMap<String, u16>,
}

/// The names and member types associated with one ABI v1 nominal type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostType {
    /// ABI v1 nominal kind.
    pub kind: fret_loader::NominalTypeKind,
    /// The nominal name, empty for structural types.
    pub name: String,
    /// Fields or variants in ABI order. A unit variant has no payload type.
    pub members: Vec<(String, Option<u16>)>,
}

/// Compiles `package_root/fret.toml` and its source closure using host-supplied reads.
/// Libraries participate in static linking and can be checked independently.
#[must_use]
pub fn compile_package(
    fs: &dyn PackageFs,
    package_root: &str,
    workspace: Option<&WorkspaceManifest>,
    opts: &CompileOptions,
) -> CompileOutput {
    compile_package_inner(fs, package_root, workspace, opts, None, false)
}

/// Compiles a package and retains component slot and part contracts for authoring tools.
#[must_use]
pub fn compile_package_with_contracts(
    fs: &dyn PackageFs,
    package_root: &str,
    workspace: Option<&WorkspaceManifest>,
    opts: &CompileOptions,
) -> CompileOutput {
    compile_package_inner(fs, package_root, workspace, opts, None, true)
}

/// Compiles a package with a parsed catalog supplied by the host in place of
/// the root package's `[controls].catalog` file.
#[must_use]
pub fn compile_package_with_catalog(
    fs: &dyn PackageFs,
    package_root: &str,
    workspace: Option<&WorkspaceManifest>,
    opts: &CompileOptions,
    catalog: &catalog::ControlCatalog,
) -> CompileOutput {
    compile_package_inner(fs, package_root, workspace, opts, Some(catalog), false)
}

fn compile_package_inner(
    fs: &dyn PackageFs,
    package_root: &str,
    workspace: Option<&WorkspaceManifest>,
    opts: &CompileOptions,
    catalog: Option<&catalog::ControlCatalog>,
    collect_contracts: bool,
) -> CompileOutput {
    let linked = linker::link(fs, package_root, workspace);
    let mut output = CompileOutput {
        diagnostics: linked.diagnostics,
        ..CompileOutput::default()
    };
    let Some(program) = linked.program else {
        return output;
    };
    let Some(root) = program.packages.get(program.root) else {
        return output;
    };
    output.usage = root.usage.clone();
    output.lints = root.manifest.lints.clone();
    if collect_contracts {
        output.source_links = program.source_links();
    }
    let (catalogs, diagnostics) = catalog::PackageCatalogs::load(fs, &program, catalog);
    output.diagnostics.extend(diagnostics);
    let checked = typecheck::check(
        fs,
        &program,
        program.emission_modules().to_vec(),
        root.manifest.role,
        &opts.mount_profile,
        &catalogs,
        collect_contracts,
    );
    output.diagnostics.extend(checked.diagnostics);
    if let Some(usage) = checked.usage.get(program.root) {
        output.usage = usage.clone();
    }
    for (index, (package, usage)) in program.packages.iter().zip(&checked.usage).enumerate() {
        let path = manifest_path(&package.root);
        if package.manifest.role != PackageRole::App || root.manifest.role != PackageRole::Mod {
            // An omitted host subpath or partially imported dependency library can reference
            // package-wide asset globs or i18n keys.
            let is_dependency_library =
                index != program.root && package.manifest.role == PackageRole::Library;
            let partial_app_library = is_dependency_library
                && root.manifest.role == PackageRole::App
                && program.modules.iter().enumerate().any(|(id, module)| {
                    module.package == index && !program.emission_modules().contains(&id)
                });
            let check_unused_asset_globs =
                !program.partial_host_libraries.contains(&index) && !partial_app_library;
            output.diagnostics.extend(
                lint_manifest(&package.manifest, usage, &path)
                    .into_iter()
                    .filter(|d| {
                        (check_unused_asset_globs || d.code != "unused_asset_glob")
                            && (!is_dependency_library || d.code != "unused_i18n_key")
                    }),
            );
        }
    }
    if output
        .diagnostics
        .iter()
        .any(|d| d.severity == Severity::Error)
    {
        return output;
    }
    output.component_contracts = checked.component_contracts;
    if collect_contracts {
        output.asset_paths = checked.checked.resources.asset_paths(&program);
    }
    if root.manifest.role == PackageRole::Library {
        return output;
    }
    match emit::encode(&program, checked.checked, &root.manifest, opts) {
        Ok(artifacts) => {
            if !artifacts.mod_near_quota.is_empty() {
                output.diagnostics.extend(CompilerDiagnostic::from_lint(
                    &root.manifest.lints,
                    "mod_quota_near_default_profile",
                    manifest_path(&root.root),
                    None,
                    format!(
                        "Mod exceeds 80% of the default limits for {}",
                        artifacts.mod_near_quota.join(", ")
                    ),
                ));
            }
            if output
                .diagnostics
                .iter()
                .all(|d| d.severity != Severity::Error)
            {
                output.fretb = Some(artifacts.fretb);
                output.fretpak = artifacts.fretpak;
                output.abi_snapshot = artifacts.snapshot;
                output.host_types = artifacts.host_types;
                output.node_sources = artifacts.node_sources;
                output.row_templates = artifacts.row_templates;
                output.internal_row_entries = artifacts.internal_row_entries;
                output.icon_assets = artifacts.icon_assets;
            }
        }
        Err(error) => output.diagnostics.push(CompilerDiagnostic::error(
            error.diagnostic_code(),
            manifest_path(&root.root),
            None,
            format!("failed to encode ABI v1 bundle: {error}"),
        )),
    }
    output
}

fn manifest_path(package: &str) -> String {
    if package.is_empty() {
        MANIFEST_FILENAME.to_owned()
    } else {
        format!("{package}/{MANIFEST_FILENAME}")
    }
}
