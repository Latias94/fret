//! Hostless package resolution, module visibility, and Mod interface linking.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};

use fret_syntax::ast::{self, AstNode};
use fret_syntax::{BuiltinDirective, SyntaxKind as K, SyntaxNode, decode_string_literal};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{
    CompilerDiagnostic, DependencySpec, LOCKFILE_FILENAME, MANIFEST_FILENAME, ManifestUsageReport,
    PackageFs, PackageManifest, PackageRole, SemVer, SemVerRange, Severity, WorkspaceManifest,
    blake3_64, normalize_contained_path, parse_manifest, parse_module_source, parse_semver,
};

#[derive(Debug)]
pub(crate) struct LinkOutput {
    pub(crate) program: Option<LinkedProgram>,
    pub(crate) diagnostics: Vec<CompilerDiagnostic>,
}

#[derive(Debug)]
pub(crate) struct LinkedProgram {
    pub(crate) root: usize,
    pub(crate) packages: Vec<LinkedPackage>,
    pub(crate) modules: Vec<LinkedModule>,
    scopes: Vec<Scope>,
    facades: Vec<BTreeMap<String, usize>>,
    imports: Vec<Vec<ImportEdge>>,
    emission: Vec<usize>,
    pub(crate) partial_host_libraries: FxHashSet<usize>,
}

#[derive(Debug)]
pub(crate) struct LinkedPackage {
    pub(crate) root: String,
    pub(crate) manifest: PackageManifest,
    pub(crate) usage: ManifestUsageReport,
    pub(crate) entry: Option<usize>,
    pub(crate) target: Option<usize>,
}

#[derive(Debug)]
pub(crate) struct LinkedModule {
    pub(crate) package: usize,
    pub(crate) path: String,
    pub(crate) ast: ast::Module,
}

/// A named declaration at its origin, after resolving import and re-export aliases.
#[derive(Clone, Debug)]
pub(crate) struct Symbol {
    pub(crate) module: usize,
    pub(crate) node: SyntaxNode,
}

impl Symbol {
    fn identity(&self) -> (usize, u32) {
        (self.module, self.node.range().start)
    }
}

type Scope = BTreeMap<String, Binding>;

#[derive(Clone, Debug)]
struct Binding {
    visibility: Visibility,
    value: BindingValue,
}

#[derive(Clone, Debug)]
enum BindingValue {
    Symbol(Symbol),
    Namespace(usize),
}

impl BindingValue {
    fn same_origin(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Symbol(a), Self::Symbol(b)) => a.identity() == b.identity(),
            (Self::Namespace(a), Self::Namespace(b)) => a == b,
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Visibility {
    Private,
    Package,
    Public,
}

impl Visibility {
    fn of(node: &SyntaxNode) -> Self {
        match ast::child::<ast::PackageVisibility>(node) {
            Some(visibility) if visibility.is_package() => Self::Package,
            Some(_) => Self::Public,
            None => Self::Private,
        }
    }
}

impl LinkedProgram {
    /// Resolves a local or `::`-qualified name. A namespace with a single visible token schema
    /// also resolves to that schema, as in `$hud.panel`.
    pub(crate) fn resolve(&self, module: usize, name: &str) -> Option<&Symbol> {
        self.lookup(module, name, Some(self.modules.get(module)?.package), true)
    }

    /// Returns the namespace alias bound in `from` that directly imports `target`, if any.
    pub(crate) fn namespace_alias(&self, from: usize, target: usize) -> Option<&str> {
        self.scopes
            .get(from)?
            .iter()
            .find_map(|(name, binding)| match binding.value {
                BindingValue::Namespace(module) if module == target => Some(name.as_str()),
                _ => None,
            })
    }

    /// Returns the explicitly exposed module for `.` or a `./subpath` manifest key.
    pub(crate) fn exported_module(&self, package: usize, subpath: &str) -> Option<usize> {
        self.facades.get(package)?.get(subpath).copied()
    }

    /// Iterates public declaration bindings, including the visible names of re-exports.
    pub(crate) fn module_exports(&self, module: usize) -> impl Iterator<Item = (&str, &Symbol)> {
        self.scopes
            .get(module)
            .into_iter()
            .flatten()
            .filter_map(|(name, binding)| match &binding.value {
                BindingValue::Symbol(symbol) if binding.visibility == Visibility::Public => {
                    Some((name.as_str(), symbol))
                }
                _ => None,
            })
    }

    /// Resolves a public symbol exposed through the package's `[exports]` modules.
    /// An unqualified name shared by different declarations in the facade is ambiguous.
    pub(crate) fn resolve_package_export(&self, package: usize, name: &str) -> Option<&Symbol> {
        self.lookup_facade(self.facades.get(package)?.values().copied(), name)
    }

    /// Resolves an override target through the target App's public entry and package facade.
    /// Imported aliases are accepted when their declaration is exposed by that App.
    pub(crate) fn resolve_mod_component(&self, module: usize, name: &str) -> Option<&Symbol> {
        let package = self.modules.get(module)?.package;
        let target = self.packages.get(package)?.target?;
        let entry = self.packages.get(target)?.entry;
        if let Some(symbol) = self.resolve(module, name) {
            let roots = entry
                .into_iter()
                .chain(self.facades.get(target)?.values().copied());
            return (symbol.node.kind() == K::Component && self.exposes(roots, symbol))
                .then_some(symbol);
        }
        let symbol = match entry.and_then(|entry| self.lookup(entry, name, None, false)) {
            Some(symbol) => symbol,
            None => self.resolve_package_export(target, name)?,
        };
        (symbol.node.kind() == K::Component).then_some(symbol)
    }

    /// Reports whether an enum declaration originated in a different package instance.
    pub(crate) fn is_external_enum(&self, from_module: usize, symbol: &Symbol) -> bool {
        symbol.node.kind() == K::Enum
            && self
                .modules
                .get(from_module)
                .zip(self.modules.get(symbol.module))
                .is_some_and(|(from, origin)| from.package != origin.package)
    }

    /// Modules reached from the root entry/facade by ordinary imports, dependencies first.
    /// A Mod's target App and modules reached solely via its interface are excluded.
    pub(crate) fn emission_modules(&self) -> &[usize] {
        &self.emission
    }

    pub(crate) fn source_links(&self) -> BTreeMap<String, crate::SourceModuleLink> {
        self.modules
            .iter()
            .zip(&self.imports)
            .map(|(module, imports)| {
                let package = &self.packages[module.package];
                (
                    module.path.clone(),
                    crate::SourceModuleLink {
                        package: package.manifest.name.clone(),
                        package_root: package.root.clone(),
                        imports: imports
                            .iter()
                            .filter_map(|edge| {
                                Some((
                                    import_path(&edge.node)?,
                                    self.modules[edge.module].path.clone(),
                                ))
                            })
                            .collect(),
                    },
                )
            })
            .collect()
    }

    fn lookup_facade(
        &self,
        modules: impl IntoIterator<Item = usize>,
        name: &str,
    ) -> Option<&Symbol> {
        let mut matches = modules
            .into_iter()
            .filter_map(|module| self.lookup(module, name, None, false));
        let first = matches.next()?;
        matches
            .all(|other| other.identity() == first.identity())
            .then_some(first)
    }

    fn exposes(&self, roots: impl IntoIterator<Item = usize>, symbol: &Symbol) -> bool {
        let mut pending: Vec<_> = roots.into_iter().collect();
        let mut visited = FxHashSet::default();
        while let Some(module) = pending.pop() {
            if !visited.insert(module) {
                continue;
            }
            if self
                .module_exports(module)
                .any(|(_, candidate)| candidate.identity() == symbol.identity())
            {
                return true;
            }
            pending.extend(
                self.scopes[module]
                    .values()
                    .filter_map(|binding| match binding {
                        Binding {
                            visibility: Visibility::Public,
                            value: BindingValue::Namespace(namespace),
                        } => Some(*namespace),
                        _ => None,
                    }),
            );
        }
        false
    }

    fn lookup(
        &self,
        mut module: usize,
        name: &str,
        caller: Option<usize>,
        mut local: bool,
    ) -> Option<&Symbol> {
        let mut segments = name.split("::").peekable();
        while let Some(segment) = segments.next() {
            let binding = self.scopes.get(module)?.get(segment)?;
            if !local && binding.visibility < self.import_visibility(module, caller) {
                return None;
            }
            match (&binding.value, segments.peek()) {
                (BindingValue::Symbol(symbol), None) => return Some(symbol),
                (BindingValue::Symbol(_), Some(_)) => return None,
                (BindingValue::Namespace(namespace), None) => {
                    return self.only_token_schema(*namespace, caller);
                }
                (BindingValue::Namespace(namespace), Some(_)) => {
                    module = *namespace;
                    local = false;
                }
            }
        }
        None
    }

    fn import_visibility(&self, module: usize, caller: Option<usize>) -> Visibility {
        if caller == Some(self.modules[module].package) {
            Visibility::Package
        } else {
            Visibility::Public
        }
    }

    fn only_token_schema(&self, module: usize, caller: Option<usize>) -> Option<&Symbol> {
        let visibility = self.import_visibility(module, caller);
        let mut schemas = self.scopes[module].values().filter_map(|binding| {
            if let BindingValue::Symbol(symbol) = &binding.value
                && binding.visibility >= visibility
                && symbol.node.kind() == K::Tokens
            {
                return Some(symbol);
            }
            None
        });
        let first = schemas.next()?;
        schemas
            .all(|schema| schema.identity() == first.identity())
            .then_some(first)
    }
}

#[derive(Debug)]
struct ImportEdge {
    node: SyntaxNode,
    module: usize,
}

#[derive(Debug)]
struct Workspace {
    root: String,
    manifest: WorkspaceManifest,
}

struct Linker<'a> {
    fs: &'a dyn PackageFs,
    workspace: Option<Workspace>,
    program: LinkedProgram,
    package_ids: FxHashMap<String, Option<usize>>,
    dependencies: Vec<BTreeMap<String, usize>>,
    module_ids: FxHashMap<(usize, String), Option<usize>>,
    diagnostics: Vec<CompilerDiagnostic>,
}

pub(crate) fn link(
    fs: &dyn PackageFs,
    package_root: &str,
    workspace: Option<&WorkspaceManifest>,
) -> LinkOutput {
    link_with_hash(fs, package_root, workspace, blake3_64)
}

fn link_with_hash(
    fs: &dyn PackageFs,
    package_root: &str,
    workspace: Option<&WorkspaceManifest>,
    hash: fn(&[u8]) -> u64,
) -> LinkOutput {
    let Some(root) = normalized_path(fs, "", package_root) else {
        return LinkOutput {
            program: None,
            diagnostics: vec![CompilerDiagnostic::error(
                "E604",
                package_root,
                None,
                "invalid package root path",
            )],
        };
    };
    let mut diagnostics = Vec::new();
    let workspace = find_workspace(fs, &root, workspace, &mut diagnostics);
    let mut linker = Linker {
        fs,
        workspace,
        program: LinkedProgram {
            root: 0,
            packages: Vec::new(),
            modules: Vec::new(),
            scopes: Vec::new(),
            facades: Vec::new(),
            imports: Vec::new(),
            emission: Vec::new(),
            partial_host_libraries: FxHashSet::default(),
        },
        package_ids: FxHashMap::default(),
        dependencies: Vec::new(),
        module_ids: FxHashMap::default(),
        diagnostics,
    };
    if !linker
        .diagnostics
        .iter()
        .any(|diag| diag.severity == Severity::Error)
        && let Some(root) = linker.load_package(&root)
    {
        linker.program.root = root;
        linker.load_dependencies();
        linker.check_package_cycles();
        linker.load_modules();
        if let Some(order) = linker.module_order() {
            linker.collect_emission_modules(&order);
            linker.bind_modules(&order);
            linker.check_roles();
            linker.check_diamonds();
            linker.check_collisions(hash);
        }
    }
    let failed = linker
        .diagnostics
        .iter()
        .any(|diag| diag.severity == Severity::Error);
    LinkOutput {
        program: (!failed).then_some(linker.program),
        diagnostics: linker.diagnostics,
    }
}

impl Linker<'_> {
    fn load_package(&mut self, root: &str) -> Option<usize> {
        if let Some(id) = self.package_ids.get(root) {
            return *id;
        }
        let workspace = self.workspace.as_ref().map(|ws| &ws.manifest);
        let (manifest, diagnostics) = read_manifest(self.fs, root, workspace);
        self.diagnostics.extend(diagnostics);
        let id = manifest.map(|manifest| {
            let id = self.program.packages.len();
            self.program.packages.push(LinkedPackage {
                root: root.to_owned(),
                manifest,
                usage: ManifestUsageReport::default(),
                entry: None,
                target: None,
            });
            self.dependencies.push(BTreeMap::new());
            self.program.facades.push(BTreeMap::new());
            id
        });
        self.package_ids.insert(root.to_owned(), id);
        id
    }

    fn load_dependencies(&mut self) {
        let mut package = 0;
        while let Some(current) = self.program.packages.get(package) {
            let root = current.root.clone();
            let declarations = current.manifest.dependencies.clone();
            let target = current.manifest.mod_target.clone();
            for (name, spec) in &declarations {
                if target.as_ref().is_some_and(|target| name == &target.target) {
                    continue;
                }
                if let Some(dependency) = self.load_dependency(&root, name, Some(spec), None) {
                    self.dependencies[package].insert(name.clone(), dependency);
                }
            }
            if let Some(target) = target
                && let Some(host) = self.load_dependency(
                    &root,
                    &target.target,
                    declarations.get(&target.target),
                    Some(target.target_version),
                )
            {
                self.program.packages[package].target = Some(host);
                if declarations.contains_key(&target.target) {
                    self.program.packages[package]
                        .usage
                        .used_dependencies
                        .insert(target.target);
                }
            }
            package += 1;
        }
    }

    fn load_dependency(
        &mut self,
        root: &str,
        name: &str,
        spec: Option<&DependencySpec>,
        target_range: Option<SemVerRange>,
    ) -> Option<usize> {
        if !is_package_id(name) {
            self.manifest_error(root, "E603", format!("invalid package ID `{name}`"));
            return None;
        }
        let workspace_spec = self
            .workspace
            .as_ref()
            .and_then(|ws| ws.manifest.dependencies.get(name));
        let inherits =
            spec.is_some_and(|spec| spec.workspace) || target_range.is_some() && spec.is_none();
        let effective = if inherits { workspace_spec } else { spec }.cloned();
        if spec.is_some_and(|spec| spec.workspace) && effective.is_none() {
            self.manifest_error(
                root,
                "E603",
                format!("dependency `{name}` is missing from `[workspace.dependencies]`"),
            );
            return None;
        }
        let required = effective.as_ref().and_then(|spec| spec.version.as_deref());
        let path = if let Some(path) = effective.as_ref().and_then(|spec| spec.path.as_deref()) {
            let base = self
                .workspace
                .as_ref()
                .filter(|_| inherits)
                .map_or(root, |ws| &ws.root);
            if let Some(path) = relative_path(self.fs, base, path) {
                path
            } else {
                self.manifest_error(
                    root,
                    "E604",
                    format!("invalid or escaping dependency path `{path}`"),
                );
                return None;
            }
        } else {
            let Some(path) = self.find_dependency(root, name, required, target_range) else {
                let code = if target_range.is_some() {
                    "E609"
                } else {
                    "E603"
                };
                self.manifest_error(
                    root,
                    code,
                    format!(
                        "cannot resolve a compatible package `{name}` in the supplied filesystem"
                    ),
                );
                return None;
            };
            path
        };
        let id = self.load_package(&path)?;
        let manifest = &self.program.packages[id].manifest;
        if manifest.name != name {
            self.manifest_error(
                root,
                "E603",
                format!(
                    "dependency `{name}` resolves to package `{}`",
                    manifest.name
                ),
            );
        } else if !compatible_version(manifest.version, required, target_range) {
            self.manifest_error(
                root,
                "E609",
                format!("resolved version of `{name}` does not satisfy its dependency requirement"),
            );
        }
        let (allowed, role_name) = if target_range.is_some() {
            (PackageRole::App, "app")
        } else {
            (PackageRole::Library, "library")
        };
        if self.program.packages[id].manifest.role != allowed {
            self.manifest_error(
                root,
                "E507",
                format!("package `{name}` must have role `{role_name}` on this dependency edge"),
            );
        }
        Some(id)
    }

    fn find_dependency(
        &self,
        root: &str,
        name: &str,
        required: Option<&str>,
        target_range: Option<SemVerRange>,
    ) -> Option<String> {
        let mut candidates = BTreeSet::new();
        if let Some(ws) = &self.workspace {
            for member in &ws.manifest.members {
                if let Some(path) = normalized_path(self.fs, &ws.root, member) {
                    candidates.insert(path);
                }
            }
        }
        if let Some(path) = relative_path(self.fs, parent_path(root).unwrap_or(root), name) {
            candidates.insert(path);
        }
        let workspace = self.workspace.as_ref().map(|ws| &ws.manifest);
        let role = if target_range.is_some() {
            PackageRole::App
        } else {
            PackageRole::Library
        };
        candidates
            .into_iter()
            .filter_map(|path| {
                let loaded;
                let manifest = if let Some(id) = self.package_ids.get(&path) {
                    &self.program.packages[(*id)?].manifest
                } else {
                    (loaded, _) = read_manifest(self.fs, &path, workspace);
                    loaded.as_ref()?
                };
                (manifest.name == name
                    && compatible_version(manifest.version, required, target_range))
                .then_some((
                    manifest.role == role,
                    manifest.version,
                    std::cmp::Reverse(path),
                ))
            })
            .max()
            .map(|(_, _, path)| path.0)
    }

    fn manifest_error(&mut self, root: &str, code: &str, message: impl Into<String>) {
        self.diagnostics.push(CompilerDiagnostic::error(
            code,
            join_path(root, MANIFEST_FILENAME),
            None,
            message,
        ));
    }

    fn check_package_cycles(&mut self) {
        let edges: Vec<Vec<_>> = self
            .dependencies
            .iter()
            .zip(&self.program.packages)
            .map(|(dependencies, package)| {
                dependencies
                    .values()
                    .copied()
                    .chain(package.target)
                    .collect()
            })
            .collect();
        if let Err((from, to)) = dependency_order(&edges) {
            let package = &self.program.packages[from];
            let target = &self.program.packages[to];
            self.diagnostics.push(CompilerDiagnostic::error(
                "E602",
                join_path(&package.root, MANIFEST_FILENAME),
                None,
                format!(
                    "cyclic dependency from package `{}` to `{}`",
                    package.manifest.name, target.manifest.name
                ),
            ));
        }
    }

    fn load_modules(&mut self) {
        for package in 0..self.program.packages.len() {
            let manifest = &self.program.packages[package].manifest;
            let entry = manifest.entry.clone();
            let exports = manifest.exports.clone();
            if let Some(entry) = entry {
                self.program.packages[package].entry = self.load_module(package, &entry);
            }
            for (subpath, relative) in exports {
                if subpath != "."
                    && normalized_export_key(subpath.strip_prefix("./").unwrap_or_default())
                        .as_ref()
                        != Some(&subpath)
                {
                    let root = &self.program.packages[package].root;
                    self.diagnostics.push(CompilerDiagnostic::error(
                        "E603",
                        join_path(root, MANIFEST_FILENAME),
                        None,
                        format!("`[exports]` key `{subpath}` must be a normalized subpath"),
                    ));
                } else if let Some(module) = self.load_module(package, &relative) {
                    self.program.facades[package].insert(subpath, module);
                }
            }
        }
        let mut from = 0;
        while let Some(module) = self.program.modules.get(from) {
            let ast = module.ast.clone();
            for item in ast
                .items()
                .filter(|item| matches!(item.syntax().kind(), K::Import | K::Reexport))
            {
                let node = item.syntax();
                if let Some(path) = import_path(node)
                    && let Some(module) = self.resolve_import(from, node, &path)
                {
                    self.program.imports[from].push(ImportEdge {
                        node: node.clone(),
                        module,
                    });
                }
            }
            from += 1;
        }
    }

    fn load_module(&mut self, package: usize, relative: &str) -> Option<usize> {
        let root = &self.program.packages[package].root;
        let path = join_path(root, relative);
        let key = (package, path.clone());
        if let Some(index) = self.module_ids.get(&key) {
            return *index;
        }
        let module = if relative_path(self.fs, root, relative).is_none() {
            self.diagnostics.push(CompilerDiagnostic::error(
                "E604",
                &path,
                None,
                "module path crosses an escaping symlink",
            ));
            None
        } else if let Some(bytes) = self.fs.read_bytes(&path) {
            match String::from_utf8(bytes) {
                Ok(source) => {
                    let (parsed, diagnostics) = parse_module_source(&path, &source);
                    self.diagnostics.extend(diagnostics);
                    ast::Module::cast(parsed.root())
                }
                Err(error) => {
                    let offset =
                        u32::try_from(error.utf8_error().valid_up_to()).unwrap_or(u32::MAX);
                    self.diagnostics.push(CompilerDiagnostic::error(
                        "E101",
                        &path,
                        Some((offset, offset.saturating_add(1))),
                        "source contains invalid UTF-8",
                    ));
                    None
                }
            }
        } else {
            self.diagnostics.push(CompilerDiagnostic::error(
                "E603",
                &path,
                None,
                "source module is missing",
            ));
            None
        };
        let index = module.map(|ast| {
            let index = self.program.modules.len();
            self.program
                .modules
                .push(LinkedModule { package, path, ast });
            self.program.scopes.push(Scope::new());
            self.program.imports.push(Vec::new());
            index
        });
        self.module_ids.insert(key, index);
        index
    }

    fn resolve_import(&mut self, from: usize, node: &SyntaxNode, path: &str) -> Option<usize> {
        let module = &self.program.modules[from];
        let package = &self.program.packages[module.package];
        if path.starts_with('/') || !valid_path(path) {
            self.diagnostics.push(source_error(
                module,
                node,
                "E604",
                format!("invalid import path `{path}`"),
            ));
            return None;
        }
        if path.starts_with("./") || path.starts_with("../") {
            let source_root = join_path(&package.root, "src");
            let relative = module
                .path
                .strip_prefix(&source_root)
                .and_then(|rest| rest.strip_prefix('/'));
            let relative_dir = relative.and_then(parent_path);
            let normalized = relative_dir.and_then(|directory| {
                let normalized =
                    normalize_contained_path(self.fs, &source_root, directory, path).ok()?;
                relative_path(self.fs, &join_path(&source_root, directory), path)?;
                Some(join_path("src", &normalized))
            });
            if let Some(relative) = normalized {
                let loaded = self.load_module(module.package, &relative);
                if loaded.is_none() {
                    self.diagnostics.push(source_error(
                        &self.program.modules[from],
                        node,
                        "E603",
                        format!("cannot load relative import `{path}`"),
                    ));
                }
                return loaded;
            }
            self.diagnostics.push(source_error(module, node, "E604", format!("relative import `{path}` escapes the package `src` directory or crosses an escaping symlink")));
            return None;
        }

        let Some((name, subpath)) = split_import_path(path) else {
            self.diagnostics.push(source_error(
                module,
                node,
                "E603",
                format!("invalid package import `{path}`"),
            ));
            return None;
        };
        let from_package = module.package;
        let ordinary = self.dependencies[from_package].get(name).copied();
        let target = package
            .target
            .filter(|&id| self.program.packages[id].manifest.name == name);
        let Some(dependency) = ordinary.or(target) else {
            self.diagnostics.push(source_error(
                module,
                node,
                "E603",
                format!("package `{name}` is neither a declared dependency nor the Mod target"),
            ));
            return None;
        };
        if ordinary.is_some() {
            self.program.packages[from_package]
                .usage
                .used_dependencies
                .insert(name.to_owned());
        }
        let exported = self.program.exported_module(dependency, &subpath);
        if exported.is_none() {
            self.diagnostics.push(source_error(
                module,
                node,
                "E603",
                format!("`{path}` is missing from the package's `[exports]`"),
            ));
        }
        exported
    }

    fn module_order(&mut self) -> Option<Vec<usize>> {
        let edges: Vec<Vec<_>> = self
            .program
            .imports
            .iter()
            .map(|imports| imports.iter().map(|edge| edge.module).collect())
            .collect();
        match dependency_order(&edges) {
            Ok(order) => Some(order),
            Err((from, to)) => {
                if let Some(edge) = self.program.imports[from]
                    .iter()
                    .find(|edge| edge.module == to)
                {
                    let origin = &self.program.modules[from];
                    let target = &self.program.modules[to].path;
                    self.diagnostics.push(source_error(
                        origin,
                        &edge.node,
                        "E602",
                        format!("cyclic import of `{target}`"),
                    ));
                }
                None
            }
        }
    }

    fn module_closure(&self, package: usize) -> FxHashSet<usize> {
        let root = &self.program.packages[package];
        let mut reached = FxHashSet::default();
        let mut pending: Vec<_> = root
            .entry
            .into_iter()
            .chain(self.program.facades[package].values().copied())
            .collect();
        while let Some(module) = pending.pop() {
            if Some(self.program.modules[module].package) != root.target && reached.insert(module) {
                pending.extend(self.program.imports[module].iter().map(|edge| edge.module));
            }
        }
        reached
    }

    fn collect_emission_modules(&mut self, dependency_order: &[usize]) {
        let emitted = self.module_closure(self.program.root);
        self.program.emission = dependency_order
            .iter()
            .copied()
            .filter(|module| emitted.contains(module))
            .collect();
        if let Some(target) = self.program.packages[self.program.root].target {
            let host_libraries: FxHashSet<_> = self
                .module_closure(target)
                .into_iter()
                .map(|id| self.program.modules[id].package)
                .filter(|&package| {
                    self.program.packages[package].manifest.role == PackageRole::Library
                })
                .collect();
            self.program.partial_host_libraries = self
                .program
                .modules
                .iter()
                .enumerate()
                .filter(|(id, module)| {
                    host_libraries.contains(&module.package) && !emitted.contains(id)
                })
                .map(|(_, module)| module.package)
                .collect();
        }
    }

    fn bind_modules(&mut self, order: &[usize]) {
        for &module in order {
            let current = &self.program.modules[module];
            let mut scope = Scope::new();
            for item in current.ast.items() {
                let node = item.syntax();
                for name in declaration_names(node) {
                    let value = BindingValue::Symbol(Symbol {
                        module,
                        node: node.clone(),
                    });
                    insert_binding(
                        current,
                        node,
                        name,
                        Visibility::of(node),
                        value,
                        &mut scope,
                        &mut self.diagnostics,
                    );
                }
            }
            for edge in &self.program.imports[module] {
                bind_import(
                    &self.program,
                    current,
                    edge,
                    &mut scope,
                    &mut self.diagnostics,
                );
            }
            self.program.scopes[module] = scope;
        }
    }

    fn check_roles(&mut self) {
        let mod_bundle = self.program.packages[self.program.root].manifest.role == PackageRole::Mod;
        let emitted: FxHashSet<_> = self.program.emission_modules().iter().copied().collect();
        for (id, module) in self.program.modules.iter().enumerate() {
            let role = self.program.packages[module.package].manifest.role;
            let mod_rules = role == PackageRole::Mod || mod_bundle && emitted.contains(&id);
            for item in module.ast.items() {
                let node = item.syntax();
                let kind = node.kind();
                if kind == K::ModOverride && role != PackageRole::Mod {
                    self.diagnostics.push(source_error(
                        module,
                        node,
                        "E507",
                        "`@mod override` requires a Mod package",
                    ));
                    continue;
                }
                if mod_rules && !mod_declaration(node) {
                    self.diagnostics.push(source_error(
                        module,
                        node,
                        "E507",
                        format!("`{kind:?}` is forbidden in the Mod emission closure"),
                    ));
                    continue;
                }
                if mod_rules {
                    if let Some(emit) = keyframe_emit(node) {
                        self.diagnostics.push(source_error(
                            module,
                            &emit,
                            "E504",
                            "Mod keyframes cannot emit an action",
                        ));
                    }
                    if let Some(expr) =
                        ast::PureAlias::cast(node.clone()).and_then(|alias| alias.expression())
                        && !constant_expression(&self.program, id, expr)
                    {
                        self.diagnostics.push(source_error(
                            module,
                            node,
                            "E507",
                            "Mod top-level `let` requires a constant expression",
                        ));
                    }
                }
                if mod_rules && matches!(kind, K::Skin | K::ModOverride) {
                    check_skin_motion(&self.program, id, node, &mut self.diagnostics);
                }
                if let Some(component) =
                    ast::ModOverride::cast(node.clone()).and_then(|item| item.component())
                    && self.program.packages[module.package].target.is_some()
                    && self
                        .program
                        .resolve_mod_component(id, &name_text(&component))
                        .is_none()
                {
                    self.diagnostics.push(source_error(
                        module,
                        component.syntax(),
                        "E412",
                        "override component is not public in the target App",
                    ));
                }
            }
        }
    }

    fn check_diamonds(&mut self) {
        let root = self.program.root;
        self.check_diamond_from(root);
        if let Some(target) = self.program.packages[root].target {
            self.check_diamond_from(target);
        }
    }

    fn check_diamond_from(&mut self, root: usize) {
        let mut pending = vec![root];
        let mut visited = FxHashSet::default();
        let mut exports = BTreeMap::new();
        let mut conflicts = BTreeSet::new();
        while let Some(id) = pending.pop() {
            if !visited.insert(id) {
                continue;
            }
            let package = &self.program.packages[id];
            let [major, ..] = package.manifest.version;
            for (subpath, &module) in &self.program.facades[id] {
                for (name, binding) in &self.program.scopes[module] {
                    if binding.visibility != Visibility::Public {
                        continue;
                    }
                    let key = (package.manifest.name.as_str(), subpath, name);
                    let (previous, other) =
                        *exports.entry(key).or_insert((major, package.root.as_str()));
                    if previous != major && conflicts.insert(key) {
                        self.diagnostics.push(CompilerDiagnostic::error(
                            "E615", join_path(&self.program.packages[root].root, MANIFEST_FILENAME), None,
                            format!("package `{}` has incompatible major versions {previous} and {major} exporting `{subpath}::{name}` from `{other}` and `{}`", package.manifest.name, package.root),
                        ));
                    }
                }
            }
            pending.extend(self.dependencies[id].values().rev().copied());
        }
    }

    fn check_collisions(&mut self, hash: fn(&[u8]) -> u64) {
        let mut symbols = vec![BTreeMap::new(); self.program.packages.len()];
        for (id, module) in self.program.modules.iter().enumerate() {
            let package = &self.program.packages[module.package];
            let relative = module
                .path
                .strip_prefix(&join_path(&package.root, ""))
                .unwrap_or(&module.path);
            let exported = &mut symbols[module.package];
            for (name, binding) in &self.program.scopes[id] {
                if binding.visibility == Visibility::Private {
                    continue;
                }
                let qualified = format!("{}::{name}", relative.trim_start_matches('/'));
                let digest = hash(qualified.as_bytes());
                match exported.entry(digest) {
                    std::collections::btree_map::Entry::Vacant(entry) => {
                        entry.insert(qualified);
                    }
                    std::collections::btree_map::Entry::Occupied(entry)
                        if entry.get() != &qualified =>
                    {
                        self.diagnostics.push(CompilerDiagnostic::error(
                            "E616", &module.path, None,
                            format!("exported symbols `{}` and `{qualified}` have the same BLAKE3_64 hash", entry.get()),
                        ));
                    }
                    std::collections::btree_map::Entry::Occupied(_) => {}
                }
            }
        }
    }
}

fn import_path(node: &SyntaxNode) -> Option<String> {
    let token = ast::token(node, K::String).or_else(|| ast::token(node, K::Raw))?;
    decode_string_literal(token.text())
}

fn source_error(
    module: &LinkedModule,
    node: &SyntaxNode,
    code: &str,
    message: impl Into<String>,
) -> CompilerDiagnostic {
    let span = node.range();
    CompilerDiagnostic::error(code, &module.path, Some((span.start, span.end)), message)
}

fn bind_import(
    program: &LinkedProgram,
    from: &LinkedModule,
    edge: &ImportEdge,
    scope: &mut Scope,
    diagnostics: &mut Vec<CompilerDiagnostic>,
) {
    let node = &edge.node;
    let visibility = Visibility::of(node);
    let required = program.import_visibility(edge.module, Some(from.package));
    let origin = &program.scopes[edge.module];
    if let Some(selection) = ast::child::<ast::ImportList>(node) {
        for item in selection.items() {
            let Some(name) = item.name().map(|name| name_text(&name)) else {
                continue;
            };
            let alias = item
                .alias()
                .map_or_else(|| name.clone(), |alias| name_text(&alias));
            let Some(binding) = origin
                .get(&name)
                .filter(|binding| binding.visibility >= required)
            else {
                diagnostics.push(source_error(
                    from,
                    item.syntax(),
                    "E603",
                    format!("`{name}` is not exported at the required visibility"),
                ));
                continue;
            };
            if visibility == Visibility::Public
                && matches!(&binding.value, BindingValue::Symbol(symbol) if matches!(symbol.node.kind(), K::Extern | K::Action))
            {
                diagnostics.push(source_error(
                    from,
                    item.syntax(),
                    "E109",
                    format!("host binding `{name}` requires `export(package)`"),
                ));
            } else if visibility > binding.visibility {
                diagnostics.push(source_error(
                    from,
                    item.syntax(),
                    "E603",
                    format!("re-export of `{name}` exceeds its declared visibility"),
                ));
            } else {
                insert_binding(
                    from,
                    item.syntax(),
                    alias,
                    visibility,
                    binding.value.clone(),
                    scope,
                    diagnostics,
                );
            }
        }
    } else if let Some(alias) = ast::child::<ast::Name>(node) {
        insert_binding(
            from,
            node,
            name_text(&alias),
            visibility,
            BindingValue::Namespace(edge.module),
            scope,
            diagnostics,
        );
    } else {
        // A bare import opens the source scope at the requested visibility. In a public
        // re-export this can only forward bindings that were already public.
        for (name, binding) in origin
            .iter()
            .filter(|(_, binding)| binding.visibility >= required.max(visibility))
        {
            insert_binding(
                from,
                node,
                name.clone(),
                visibility,
                binding.value.clone(),
                scope,
                diagnostics,
            );
        }
    }
}

fn insert_binding(
    module: &LinkedModule,
    node: &SyntaxNode,
    name: String,
    visibility: Visibility,
    value: BindingValue,
    scope: &mut Scope,
    diagnostics: &mut Vec<CompilerDiagnostic>,
) {
    match scope.entry(name) {
        std::collections::btree_map::Entry::Vacant(entry) => {
            entry.insert(Binding { visibility, value });
        }
        std::collections::btree_map::Entry::Occupied(mut entry)
            if entry.get().value.same_origin(&value) =>
        {
            let binding = entry.get_mut();
            binding.visibility = binding.visibility.max(visibility);
        }
        std::collections::btree_map::Entry::Occupied(entry) => {
            diagnostics.push(source_error(
                module,
                node,
                "E207",
                format!("duplicate module binding `{}`", entry.key()),
            ));
        }
    }
}

fn name_text(name: &ast::Name) -> String {
    name.segments()
        .map(|token| token.text().to_owned())
        .collect::<Vec<_>>()
        .join("::")
}

fn declaration_names(node: &SyntaxNode) -> Vec<String> {
    match node.kind() {
        K::PureAlias => ast::child::<ast::LetPattern>(node).map_or_else(Vec::new, |pattern| {
            pattern
                .syntax()
                .descendants()
                .filter_map(ast::LocalBind::cast)
                .filter_map(|local| local.identifier().map(|name| name.text().to_owned()))
                .collect()
        }),
        K::Tokens => ast::children::<ast::Name>(node)
            .map(|name| name_text(&name))
            .collect(),
        K::Enum
        | K::Struct
        | K::TypeAlias
        | K::Theme
        | K::Component
        | K::Skin
        | K::Keyframes
        | K::ConstDecl
        | K::ContextDecl
        | K::FnDecl
        | K::Extern
        | K::Action
        | K::State
        | K::Computed
        | K::Keymap => ast::child::<ast::Name>(node)
            .map(|name| name_text(&name))
            .into_iter()
            .collect(),
        _ => Vec::new(),
    }
}

fn mod_declaration(node: &SyntaxNode) -> bool {
    matches!(
        node.kind(),
        K::Import
            | K::Reexport
            | K::ConstDecl
            | K::PureAlias
            | K::TypeAlias
            | K::Enum
            | K::Struct
            | K::FnDecl
            | K::Tokens
            | K::Theme
            | K::Keyframes
            | K::Skin
            | K::ModOverride
    ) && !node.descendants().any(|node| node.kind() == K::Ref)
}

fn keyframe_emit(node: &SyntaxNode) -> Option<SyntaxNode> {
    let keyframes = ast::Keyframes::cast(node.clone())?;
    keyframes
        .frames()
        .find_map(|frame| frame.emissions().next().map(|emit| emit.syntax().clone()))
}

fn check_skin_motion(
    program: &LinkedProgram,
    module: usize,
    node: &SyntaxNode,
    diagnostics: &mut Vec<CompilerDiagnostic>,
) {
    for directive in node
        .descendants()
        .filter_map(ast::DirectiveAttachment::cast)
    {
        if directive.builtin() != Some(BuiltinDirective::Animation) {
            continue;
        }
        let Some(payload) = directive.payload() else {
            continue;
        };
        let frames = payload
            .arguments()
            .find(|arg| {
                arg.key()
                    .and_then(|key| key.identifier())
                    .is_some_and(|key| key.text() == "frames")
            })
            .and_then(|arg| arg.value());
        if frames.is_some_and(|expr| {
            expr.syntax()
                .descendants()
                .filter_map(ast::NameExpr::cast)
                .filter_map(|expr| expr.name())
                .filter_map(|name| program.resolve(module, &name_text(&name)))
                .any(|keyframes| keyframe_emit(&keyframes.node).is_some())
        }) {
            diagnostics.push(source_error(
                &program.modules[module],
                directive.syntax(),
                "E504",
                "skins and Mod overrides cannot use keyframes that emit actions",
            ));
        }
    }
}

fn constant_expression(program: &LinkedProgram, module: usize, expr: ast::Expr) -> bool {
    let mut pending = vec![(module, expr)];
    let mut checked = FxHashSet::default();
    while let Some((module, expr)) = pending.pop() {
        for node in expr.syntax().descendants() {
            match node.kind() {
                K::NameExpr => {
                    let Some(name) = ast::child::<ast::Name>(&node).map(|name| name_text(&name))
                    else {
                        return false;
                    };
                    if is_match_binding(&node, &name) {
                        continue;
                    }
                    let Some(symbol) = program.resolve(module, &name) else {
                        return false;
                    };
                    let value = match symbol.node.kind() {
                        K::ConstDecl | K::PureAlias => ast::child::<ast::Expr>(&symbol.node),
                        _ => None,
                    };
                    let Some(value) = value else { return false };
                    if checked.insert(symbol.identity()) {
                        pending.push((symbol.module, value));
                    }
                }
                K::CallExpr => {
                    if !ast::child::<ast::Name>(&node).is_some_and(|name| {
                        let name = name_text(&name);
                        is_constant_prelude(&name) && program.resolve(module, &name).is_none()
                    }) {
                        return false;
                    }
                }
                K::Ref | K::Query | K::FmtString => return false,
                _ => {}
            }
        }
    }
    true
}

fn is_match_binding(node: &SyntaxNode, name: &str) -> bool {
    std::iter::successors(node.parent(), |node| node.parent())
        .filter(|parent| parent.kind() == K::ValueArm)
        .filter_map(ast::child::<ast::Pattern>)
        .any(|pattern| {
            pattern
                .syntax()
                .descendants()
                .filter_map(ast::LocalBind::cast)
                .any(|local| local.identifier().is_some_and(|token| token.text() == name))
        })
}

fn is_constant_prelude(name: &str) -> bool {
    matches!(
        name,
        "min"
            | "max"
            | "clamp"
            | "abs"
            | "round"
            | "floor"
            | "ceil"
            | "lerp"
            | "inverse_lerp"
            | "remap"
            | "ratio"
            | "sin"
            | "cos"
            | "atan2"
            | "len"
            | "linear_rgba"
            | "srgba"
            | "oklch"
            | "with_alpha"
            | "mix_color"
            | "linear_gradient"
            | "radial_gradient"
            | "conic_gradient"
            | "rich"
            | "span"
            | "repeat"
            | "minmax"
            | "fit_content"
            | "flex_fit"
            | "fr"
            | "pct"
    )
}

fn dependency_order(edges: &[Vec<usize>]) -> Result<Vec<usize>, (usize, usize)> {
    #[derive(Clone, Copy)]
    enum Visit {
        New,
        Active,
        Done,
    }
    let mut visits = vec![Visit::New; edges.len()];
    let mut order = Vec::with_capacity(edges.len());
    let mut stack = Vec::new();
    for (node, children) in edges.iter().enumerate() {
        if !matches!(visits[node], Visit::New) {
            continue;
        }
        visits[node] = Visit::Active;
        stack.push((node, children.iter()));
        while let Some((node, children)) = stack.last_mut() {
            if let Some(&child) = children.next() {
                match visits[child] {
                    Visit::New => {
                        visits[child] = Visit::Active;
                        stack.push((child, edges[child].iter()));
                    }
                    Visit::Active => return Err((*node, child)),
                    Visit::Done => {}
                }
            } else {
                visits[*node] = Visit::Done;
                order.push(*node);
                stack.pop();
            }
        }
    }
    Ok(order)
}

fn find_workspace(
    fs: &dyn PackageFs,
    root: &str,
    supplied: Option<&WorkspaceManifest>,
    diagnostics: &mut Vec<CompilerDiagnostic>,
) -> Option<Workspace> {
    let ancestors = || std::iter::successors(Some(root), |path| parent_path(path));
    for ancestor in ancestors() {
        let manifest_path = join_path(ancestor, MANIFEST_FILENAME);
        if !fs.is_symlink_escape(&manifest_path)
            && let Some(source) = fs.read_utf8(&manifest_path)
        {
            let (_, workspace, errors) = parse_manifest(fs, ancestor, &source, supplied);
            if let Some(workspace) = workspace {
                if ancestor != root {
                    diagnostics.extend(errors);
                }
                return Some(Workspace {
                    root: ancestor.to_owned(),
                    manifest: supplied.cloned().unwrap_or(workspace),
                });
            }
            if !errors.is_empty()
                && toml::from_str::<toml::Table>(&source)
                    .map_or(true, |table| table.contains_key("workspace"))
            {
                if ancestor != root {
                    diagnostics.extend(errors);
                }
                return None;
            }
        }
    }
    let supplied = supplied?;
    let base = ancestors()
        .find(|ancestor| {
            supplied
                .members
                .iter()
                .any(|member| relative_path(fs, ancestor, member).as_deref() == Some(root))
        })
        .unwrap_or_else(|| parent_path(root).unwrap_or(root));
    Some(Workspace {
        root: base.to_owned(),
        manifest: supplied.clone(),
    })
}

fn read_manifest(
    fs: &dyn PackageFs,
    root: &str,
    workspace: Option<&WorkspaceManifest>,
) -> (Option<PackageManifest>, Vec<CompilerDiagnostic>) {
    let path = join_path(root, MANIFEST_FILENAME);
    if let Some(entries) = fs.list_dir(root) {
        for required in [MANIFEST_FILENAME, LOCKFILE_FILENAME] {
            if let Some(entry) = entries
                .iter()
                .filter(|entry| *entry != required && entry.eq_ignore_ascii_case(required))
                .min()
            {
                return (
                    None,
                    vec![CompilerDiagnostic::error(
                        "E601",
                        join_path(root, entry),
                        None,
                        format!("filename must be exact lowercase `{required}`"),
                    )],
                );
            }
        }
    }
    if fs.is_symlink_escape(&path) {
        return (
            None,
            vec![CompilerDiagnostic::error(
                "E604",
                path,
                None,
                "manifest crosses an escaping symlink",
            )],
        );
    }
    let Some(source) = fs.read_utf8(&path) else {
        return (
            None,
            vec![CompilerDiagnostic::error(
                "E601",
                path,
                None,
                "could not read exact lowercase `fret.toml`",
            )],
        );
    };
    let (manifest, _, mut diagnostics) = parse_manifest(fs, root, &source, workspace);
    if let Some(manifest) = &manifest
        && !is_package_id(&manifest.name)
    {
        diagnostics.push(CompilerDiagnostic::error(
            "E608",
            &path,
            None,
            format!("invalid `[package] name` `{}`", manifest.name),
        ));
    }
    if manifest.is_none() && diagnostics.is_empty() {
        diagnostics.push(CompilerDiagnostic::error(
            "E608",
            &path,
            None,
            "manifest is missing `[package]`",
        ));
    }
    (manifest, diagnostics)
}

fn compatible_version(
    version: SemVer,
    required: Option<&str>,
    target_range: Option<SemVerRange>,
) -> bool {
    required.is_none_or(|requirement| matches_version(version, requirement))
        && target_range.is_none_or(|range| (range.min..range.max_excl).contains(&version))
}

fn matches_version(version: SemVer, requirement: &str) -> bool {
    requirement.split(',').all(|clause| {
        let clause = clause.trim();
        if clause == "*" {
            return true;
        }
        let op_end = clause
            .find(|ch: char| !matches!(ch, '<' | '>' | '=' | '^' | '~'))
            .unwrap_or(clause.len());
        let Some((op, spelling)) = clause.split_at_checked(op_end) else {
            return false;
        };
        let spelling = spelling.trim();
        let components = spelling.split('.').count();
        if let Some(prefix) = spelling
            .strip_suffix(".*")
            .or_else(|| spelling.strip_suffix(".x"))
        {
            return matches!(op, "" | "=") && version_prefix(version, prefix);
        }
        let base = if components == 1 {
            spelling.parse::<u16>().ok().map(|major| [major, 0, 0])
        } else {
            parse_semver(spelling)
        };
        let Some(base) = base else { return false };
        match op {
            ">=" => version >= base,
            "<=" => version <= base,
            ">" => version > base,
            "<" => version < base,
            "=" => version.get(..components) == base.get(..components),
            "~" => {
                version >= base
                    && version[0] == base[0]
                    && (components == 1 || version[1] == base[1])
            }
            "" | "^" => {
                version >= base
                    && version[0] == base[0]
                    && (base[0] != 0
                        || components == 1
                        || version[1] == base[1]
                            && (base[1] != 0 || components == 2 || version[2] == base[2]))
            }
            _ => false,
        }
    })
}

fn version_prefix(version: SemVer, prefix: &str) -> bool {
    if let Some((major, minor)) = prefix.split_once('.') {
        matches!((major.parse::<u16>(), minor.parse::<u16>()), (Ok(major), Ok(minor)) if [major, minor] == [version[0], version[1]])
    } else {
        prefix.parse() == Ok(version[0])
    }
}

fn valid_path(path: &str) -> bool {
    !path.contains(['\\', ':']) && !path.chars().any(char::is_control)
}

fn parent_path(path: &str) -> Option<&str> {
    if path.is_empty() || path == "/" {
        None
    } else if let Some((parent, _)) = path.rsplit_once('/') {
        Some(if parent.is_empty() { "/" } else { parent })
    } else {
        Some("")
    }
}

fn join_path(root: &str, tail: &str) -> String {
    if root.is_empty() || root == "/" || tail.is_empty() {
        format!("{root}{tail}")
    } else {
        format!("{root}/{tail}")
    }
}

fn relative_path(fs: &dyn PackageFs, base: &str, path: &str) -> Option<String> {
    if path.starts_with('/') || path.is_empty() {
        return None;
    }
    normalized_path(fs, base, path)
}

fn normalized_path(fs: &dyn PackageFs, base: &str, path: &str) -> Option<String> {
    if !valid_path(path) {
        return None;
    }
    let mut normalized = if path.starts_with('/') {
        "/".to_owned()
    } else {
        base.to_owned()
    };
    let mut parts = normalized.split('/').filter(|part| !part.is_empty());
    let rooted = normalized.starts_with('/');
    let mut prefix = if rooted {
        "/".to_owned()
    } else {
        String::new()
    };
    if fs.is_symlink_escape(&prefix) {
        return None;
    }
    for part in &mut parts {
        prefix = join_path(&prefix, part);
        if fs.is_symlink_escape(&prefix) {
            return None;
        }
    }
    for part in path.split('/') {
        match part {
            "" | "." => continue,
            ".." => normalized.truncate(parent_path(&normalized)?.len()),
            part => normalized = join_path(&normalized, part),
        }
        if fs.is_symlink_escape(&normalized) {
            return None;
        }
    }
    Some(normalized)
}

fn is_package_id(name: &str) -> bool {
    fn segment(name: &str) -> bool {
        !name.is_empty()
            && name
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-'))
    }
    if let Some(scoped) = name.strip_prefix('@') {
        scoped
            .split_once('/')
            .is_some_and(|(scope, package)| segment(scope) && segment(package))
    } else {
        segment(name)
    }
}

fn split_import_path(path: &str) -> Option<(&str, String)> {
    let name = if path.starts_with('@') {
        let (_, after_scope) = path.split_once('/')?;
        let end = after_scope
            .find('/')
            .map_or(path.len(), |at| path.len() - after_scope.len() + at);
        path.get(..end)?
    } else {
        path.split('/').next()?
    };
    if !is_package_id(name) {
        return None;
    }
    let tail = path.strip_prefix(name)?;
    let subpath = if tail.is_empty() {
        ".".to_owned()
    } else {
        normalized_export_key(tail.strip_prefix('/')?)?
    };
    Some((name, subpath))
}

fn normalized_export_key(path: &str) -> Option<String> {
    if path.starts_with('/') || !valid_path(path) {
        return None;
    }
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    (!parts.is_empty()).then(|| format!("./{}", parts.join("/")))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::MemoryPackageFs;

    fn source(fs: &mut MemoryPackageFs, path: &str, body: &str) {
        fs.insert_text(path, format!("@fret(1)\n{body}"));
    }

    fn package(
        fs: &mut MemoryPackageFs,
        root: &str,
        name: &str,
        role: &str,
        version: &str,
        tables: &str,
        body: &str,
    ) {
        fs.insert_text(
            join_path(root, MANIFEST_FILENAME),
            format!(
                "[package]\nname = {name:?}\nrole = {role:?}\nversion = {version:?}\nentry = 'src/main.fret'\n{tables}"
            ),
        );
        source(fs, &join_path(root, "src/main.fret"), body);
    }

    fn app(fs: &mut MemoryPackageFs, tables: &str, body: &str) {
        package(fs, "app", "app", "app", "1.0.0", tables, body);
    }

    fn linked(output: LinkOutput) -> LinkedProgram {
        assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
        output.program.expect("linked program")
    }

    fn rejected(output: LinkOutput, code: &str) -> CompilerDiagnostic {
        assert!(
            output.program.is_none(),
            "accepted with diagnostics {:?}",
            output.diagnostics
        );
        output
            .diagnostics
            .iter()
            .find(|diag| diag.code == code && diag.severity == Severity::Error)
            .unwrap_or_else(|| panic!("missing {code} in {:?}", output.diagnostics))
            .clone()
    }

    #[test]
    fn links_scoped_facades_and_reexports_with_nominal_origins_and_dependency_usage() {
        let mut fs = MemoryPackageFs::new();
        app(
            &mut fs,
            "[dependencies]\n'@ui/game' = { path = '../game' }\nunused = { path = '../unused' }\n",
            r##"
import "@ui/game" as game
import { Shade as Tone } from r#"@ui/game/facades/../palette"#
import { Local } from "./nested/view.fret"
"##,
        );
        package(
            &mut fs,
            "game",
            "@ui/game",
            "library",
            "1.2.0",
            "[exports]\n'.' = 'src/main.fret'\n'./palette' = 'src/palette.fret'\n",
            r#"
export import "./palette.fret"
export import "./palette.fret" as palette
"#,
        );
        package(
            &mut fs,
            "unused",
            "unused",
            "library",
            "1.0.0",
            "",
            "const silent: Int = 7\n",
        );
        source(
            &mut fs,
            "game/src/palette.fret",
            "export enum Shade { Dark, Light }\nexport tokens Colors as colors { ink: Color = #fff }\nexport(package) enum Hidden { Case }\n",
        );
        source(
            &mut fs,
            "app/src/nested/view.fret",
            "export(package) { Local } from \"../local.fret\"\n",
        );
        source(
            &mut fs,
            "app/src/local.fret",
            "export(package) enum Local { Case }\n",
        );

        let program = linked(link(&fs, "app/./", None));
        let root = &program.packages[program.root];
        let entry = root.entry.unwrap();
        let tone = program.resolve(entry, "Tone").unwrap();
        assert_eq!(program.modules[tone.module].path, "game/src/palette.fret");
        assert_eq!(
            program
                .resolve(entry, "game::palette::Shade")
                .unwrap()
                .identity(),
            tone.identity()
        );
        assert_eq!(
            program.resolve(entry, "game::Shade").unwrap().identity(),
            tone.identity()
        );
        assert!(program.is_external_enum(entry, tone));
        assert!(!program.is_external_enum(entry, program.resolve(entry, "Local").unwrap()));
        assert_eq!(
            program.resolve(entry, "game").unwrap().node.kind(),
            K::Tokens
        );
        assert_eq!(
            program.resolve(entry, "game::colors").unwrap().node.kind(),
            K::Tokens
        );
        assert!(program.resolve(entry, "game::palette::Hidden").is_none());
        assert_eq!(
            root.usage.used_dependencies,
            BTreeSet::from(["@ui/game".to_owned()])
        );
        assert!(
            !program
                .emission_modules()
                .iter()
                .any(|&id| program.modules[id].path.starts_with("unused/"))
        );
    }

    #[test]
    fn private_module_paths_and_undeclared_packages_do_not_bypass_the_facade() {
        let mut fs = MemoryPackageFs::new();
        package(
            &mut fs,
            "game",
            "@ui/game",
            "library",
            "1.0.0",
            "[exports]\n'./types' = 'src/main.fret'\n",
            "export enum Kind { A }\n",
        );
        source(
            &mut fs,
            "game/src/private.fret",
            "export enum Hidden { A }\n",
        );
        for import in [
            "@ui/game",
            "@ui/game/src/private.fret",
            "@ui/game/../types",
            "@ui/game/types.fret",
            "@ui/game/types/",
        ] {
            app(
                &mut fs,
                "[dependencies]\n'@ui/game' = { path = '../game' }\n",
                &format!("import {import:?}\n"),
            );
            // A trailing separator only normalizes a non-empty subpath.
            if import.ends_with('/') {
                linked(link(&fs, "app", None));
            } else {
                let diag = rejected(link(&fs, "app", None), "E603");
                assert_eq!(diag.path, "app/src/main.fret");
                assert!(diag.span.is_some());
            }
        }
        app(&mut fs, "", "import \"@ui/game/types\"\n");
        rejected(link(&fs, "app", None), "E603");
    }

    #[test]
    fn named_imports_and_reexports_cannot_widen_visibility() {
        let mut fs = MemoryPackageFs::new();
        source(
            &mut fs,
            "game/src/types.fret",
            "export(package) enum Shared { A }\nenum Private { A }\n",
        );
        package(
            &mut fs,
            "game",
            "game",
            "library",
            "1.0.0",
            "[exports]\n'.' = 'src/main.fret'\n",
            "export(package) import { Shared } from \"./types.fret\"\n",
        );
        app(
            &mut fs,
            "[dependencies]\ngame = { path = '../game' }\n",
            "import { Shared } from \"game\"\n",
        );
        assert_eq!(
            rejected(link(&fs, "app", None), "E603").path,
            "app/src/main.fret"
        );
        for statement in [
            "export { Shared } from",
            "export import { Shared } from",
            "import { Private } from",
        ] {
            source(
                &mut fs,
                "game/src/main.fret",
                &format!("{statement} \"./types.fret\"\n"),
            );
            assert_eq!(
                rejected(link(&fs, "game", None), "E603").path,
                "game/src/main.fret"
            );
        }
    }

    #[test]
    fn distinguishes_module_cycles_from_declared_package_cycles() {
        let mut fs = MemoryPackageFs::new();
        app(&mut fs, "", "import \"./nested/a.fret\"\n");
        source(
            &mut fs,
            "app/src/nested/a.fret",
            "export import \".././main.fret\" as root\n",
        );
        let module_cycle = rejected(link(&fs, "app", None), "E602");
        assert_eq!(module_cycle.path, "app/src/nested/a.fret");
        assert!(module_cycle.span.is_some());

        let mut fs = MemoryPackageFs::new();
        for (root, dependency) in [("one", "two"), ("two", "one")] {
            package(
                &mut fs,
                root,
                root,
                "library",
                "1.0.0",
                &format!("[dependencies]\n{dependency} = {{ path = '../{dependency}/./' }}\n"),
                "",
            );
        }
        let package_cycle = rejected(link(&fs, "one", None), "E602");
        assert_eq!(package_cycle.path, "two/fret.toml");
        assert!(package_cycle.span.is_none());
    }

    #[test]
    fn iterative_graph_order_handles_deep_chains_and_back_edges() {
        let count = 20_000;
        let mut chain: Vec<_> = (1..count).map(|next| vec![next]).collect();
        chain.push(Vec::new());
        let order = dependency_order(&chain).unwrap();
        assert_eq!(order.len(), count);
        assert_eq!(order.first(), Some(&(count - 1)));
        assert_eq!(order.last(), Some(&0));
        chain.last_mut().unwrap().push(1);
        assert_eq!(dependency_order(&chain), Err((count - 1, 1)));
    }

    #[test]
    fn rejects_relative_traversal_and_symlinks_even_before_parent_cancellation() {
        let mut fs = MemoryPackageFs::new();
        fs.mark_symlink_escape("app/src/hop");
        for import in [
            "../private.fret",
            "./nested/../../src/main.fret",
            "./hop/child.fret",
            "./hop/../safe.fret",
            "/app/src/main.fret",
            "./sub\\safe.fret",
        ] {
            app(&mut fs, "", &format!("import {import:?}\n"));
            let diag = rejected(link(&fs, "app", None), "E604");
            assert_eq!(diag.path, "app/src/main.fret");
            assert!(diag.span.is_some());
        }
        app(&mut fs, "", "import \"./nested/../safe.fret\"\n");
        source(
            &mut fs,
            "app/src/safe.fret",
            "export const value: Int = 0\n",
        );
        let program = linked(link(&fs, "/app", None));
        assert_eq!(program.packages[program.root].root, "/app");
        assert!(
            program
                .modules
                .iter()
                .any(|module| module.path == "/app/src/safe.fret")
        );
        fs.mark_symlink_escape("app/src");
        rejected(link(&fs, "app", None), "E604");
    }

    #[test]
    fn diamonds_compare_public_facade_names_across_major_versions() {
        let mut fs = MemoryPackageFs::new();
        app(
            &mut fs,
            "[dependencies]\nleft = { path = '../left' }\nright = { path = '../right' }\n",
            "",
        );
        for (branch, common) in [("left", "common_one"), ("right", "common_two")] {
            package(
                &mut fs,
                branch,
                branch,
                "library",
                "1.0.0",
                &format!("[dependencies]\ncommon = {{ path = '../{common}' }}\n"),
                "",
            );
        }
        let facade = "[exports]\n'.' = 'src/main.fret'\n";
        package(
            &mut fs,
            "common_one",
            "common",
            "library",
            "1.0.0",
            facade,
            "export enum Paint { A }\n",
        );
        package(
            &mut fs,
            "common_two",
            "common",
            "library",
            "2.0.0",
            facade,
            "export { Color as Paint } from \"./types.fret\"\n",
        );
        source(
            &mut fs,
            "common_two/src/types.fret",
            "export enum Color { B }\n",
        );
        let collision = rejected(link(&fs, "app", None), "E615");
        assert!(collision.message.contains("common"));
        assert!(collision.message.contains("Paint"));

        source(
            &mut fs,
            "common_two/src/main.fret",
            "export { Color as Shade } from \"./types.fret\"\nexport(package) enum Paint { B }\n",
        );
        linked(link(&fs, "app", None));
        package(
            &mut fs,
            "common_two",
            "common",
            "library",
            "1.3.0",
            facade,
            "export enum Paint { B }\n",
        );
        linked(link(&fs, "app", None));
    }

    #[test]
    fn exported_hash_collisions_use_real_hashes_except_in_the_private_test_seam() {
        let mut fs = MemoryPackageFs::new();
        app(
            &mut fs,
            "[dependencies]\nextra = { path = '../extra' }\n",
            "export enum First { A }\nenum Private { B }\n",
        );
        package(
            &mut fs,
            "extra",
            "extra",
            "library",
            "1.0.0",
            "",
            "export enum Another { A }\n",
        );
        linked(link_with_hash(&fs, "app", None, |_| 7));

        source(
            &mut fs,
            "app/src/main.fret",
            "export enum First { A }\nexport { Second } from \"./second.fret\"\n",
        );
        source(&mut fs, "app/src/second.fret", "export enum Second { B }\n");
        linked(link(&fs, "app", None));
        let collision = rejected(link_with_hash(&fs, "app", None, |_| 7), "E616");
        assert!(collision.message.contains("src/main.fret::First"));
        assert!(collision.message.contains("src/main.fret::Second"));
    }

    #[test]
    fn library_host_bindings_stay_package_visible_through_forwarding() {
        let mut fs = MemoryPackageFs::new();
        let facade = "[exports]\n'.' = 'src/main.fret'\n";
        for statement in ["export extern x: Int", "export action done()"] {
            package(
                &mut fs, "library", "library", "library", "1.0.0", facade, statement,
            );
            rejected(link(&fs, "library", None), "E109");
        }
        source(
            &mut fs,
            "library/src/host.fret",
            "export(package) extern x: Int\nexport(package) action done()\n",
        );
        source(
            &mut fs,
            "library/src/main.fret",
            "export(package) { x, done } from \"./host.fret\"\n",
        );
        linked(link(&fs, "library", None));
        source(
            &mut fs,
            "library/src/main.fret",
            "export { x, done } from \"./host.fret\"\n",
        );
        rejected(link(&fs, "library", None), "E109");
    }

    #[test]
    fn workspace_members_and_inherited_paths_use_the_workspace_root() {
        let mut fs = MemoryPackageFs::new();
        fs.insert_text("ws/fret.toml", "[workspace]\nmembers = ['apps/app', 'libs/color_one', 'libs/color_two']\n[workspace.dependencies]\nextra = { path = 'libs/extra' }\n");
        package(
            &mut fs,
            "ws/apps/app",
            "app",
            "app",
            "1.0.0",
            "[dependencies]\ncolor = '^1.0'\nextra = { workspace = true }\n",
            "import { Shade } from \"color\"\nimport { Shape } from \"extra\"\n",
        );
        let facade = "[exports]\n'.' = 'src/main.fret'\n";
        package(
            &mut fs,
            "ws/libs/color_one",
            "color",
            "library",
            "1.4.0",
            facade,
            "export enum Shade { Light }\n",
        );
        package(
            &mut fs,
            "ws/libs/color_two",
            "color",
            "library",
            "2.0.0",
            facade,
            "export enum Shade { Dark }\n",
        );
        package(
            &mut fs,
            "ws/libs/extra",
            "extra",
            "library",
            "1.0.0",
            facade,
            "export enum Shape { Square }\n",
        );
        let program = linked(link(&fs, "ws/apps/app", None));
        let entry = program.packages[program.root].entry.unwrap();
        let shade = program.resolve(entry, "Shade").unwrap();
        assert_eq!(
            program.modules[shade.module].path,
            "ws/libs/color_one/src/main.fret"
        );
        assert_eq!(program.packages.len(), 3);
        assert_eq!(
            program.packages[program.root].usage.used_dependencies.len(),
            2
        );

        let (_, supplied, diagnostics) =
            parse_manifest(&fs, "ws", &fs.read_utf8("ws/fret.toml").unwrap(), None);
        assert!(diagnostics.is_empty());
        fs.insert_text("ws/fret.toml", "");
        linked(link(&fs, "ws/apps/app", supplied.as_ref()));
    }

    const MOD: &str = "[mod]\ntarget = 'host'\ntarget_version = '>=1.0, <2.0'\n";

    fn mod_fs() -> MemoryPackageFs {
        let mut fs = MemoryPackageFs::new();
        package(
            &mut fs,
            "host",
            "host",
            "app",
            "1.0.0",
            "[exports]\n'.' = 'src/main.fret'\n",
            "export component Card() { text(\"Hi\") as export part label }\n",
        );
        fs
    }

    #[test]
    fn finds_compatible_workspace_mod_target_and_accepts_a_pinned_locator() {
        let mut fs = MemoryPackageFs::new();
        let workspace = WorkspaceManifest {
            members: ["patch", "hosts/one", "hosts/two"]
                .map(str::to_owned)
                .into(),
            ..WorkspaceManifest::default()
        };
        for (root, version) in [("hosts/one", "1.5.0"), ("hosts/two", "2.0.0")] {
            package(
                &mut fs,
                root,
                "host",
                "app",
                version,
                "",
                "export component Card() {}\n",
            );
        }
        package(
            &mut fs,
            "patch",
            "patch",
            "mod",
            "1.0.0",
            MOD,
            "@mod override Card {}\n",
        );
        let program = linked(link(&fs, "patch", Some(&workspace)));
        let target = program.packages[program.root].target.unwrap();
        assert_eq!(program.packages[target].root, "hosts/one");
        assert_eq!(
            program.emission_modules(),
            &[program.packages[program.root].entry.unwrap()]
        );

        for (path, allowed) in [("../hosts/one", true), ("../hosts/two", false)] {
            let tables = format!("{MOD}[dependencies]\nhost = {{ path = '{path}' }}\n");
            package(
                &mut fs,
                "patch",
                "patch",
                "mod",
                "1.0.0",
                &tables,
                "@mod override Card {}\n",
            );
            if allowed {
                let pinned = linked(link(&fs, "patch", None));
                assert!(
                    pinned.packages[pinned.root]
                        .usage
                        .used_dependencies
                        .contains("host")
                );
            } else {
                rejected(link(&fs, "patch", None), "E609");
            }
        }
    }

    #[test]
    fn mod_projection_emits_ordinary_library_modules_only() {
        let mut fs = mod_fs();
        let root_export = "[exports]\n'.' = 'src/main.fret'\n";
        package(
            &mut fs,
            "host",
            "host",
            "app",
            "1.0.0",
            &format!(
                "{root_export}[dependencies]\nhost_lib = {{ path = '../host_lib' }}\nshared = {{ path = '../shared' }}\n"
            ),
            "export { Card } from \"host_lib\"\nimport \"shared/controls\" as controls\nextern session: Int\naction close()\n",
        );
        package(
            &mut fs,
            "host_lib",
            "host_lib",
            "library",
            "1.0.0",
            root_export,
            "export component Card() { text(\"Hi\") as export part label }\n",
        );
        package(
            &mut fs,
            "shared",
            "shared",
            "library",
            "1.0.0",
            &format!("{root_export}'./controls' = 'src/controls.fret'\n"),
            "export tokens Colors { ink: Color = #aaa }\n",
        );
        source(
            &mut fs,
            "shared/src/controls.fret",
            "export component Unused() { text(\"Hi\") }\n",
        );
        package(
            &mut fs,
            "paint",
            "paint",
            "mod",
            "1.0.0",
            &format!("{MOD}[dependencies]\nshared = {{ path = '../shared' }}\n"),
            r#"
import { Card as HostCard } from "host"
import "shared" as shared
@mod override HostCard { part label { color: $shared.ink } }
"#,
        );
        let program = linked(link(&fs, "paint", None));
        let root = &program.packages[program.root];
        let entry = root.entry.unwrap();
        assert_eq!(program.packages[root.target.unwrap()].root, "host");
        let card = program.resolve_mod_component(entry, "HostCard").unwrap();
        assert_eq!(program.modules[card.module].path, "host_lib/src/main.fret");
        assert_eq!(
            program
                .resolve_mod_component(entry, "Card")
                .unwrap()
                .identity(),
            card.identity()
        );
        assert!(program.resolve_mod_component(entry, "Unused").is_none());
        let emitted: Vec<_> = program
            .emission_modules()
            .iter()
            .map(|&module| program.modules[module].path.as_str())
            .collect();
        assert_eq!(emitted, ["shared/src/main.fret", "paint/src/main.fret"]);
        assert_eq!(
            root.usage.used_dependencies,
            BTreeSet::from(["shared".to_owned()])
        );

        source(
            &mut fs,
            "paint/src/main.fret",
            "import \"shared/controls\" as controls\n",
        );
        assert_eq!(
            rejected(link(&fs, "paint", None), "E507").path,
            "shared/src/controls.fret"
        );
    }

    #[test]
    fn role_matrix_checks_edges_and_mod_declarations() {
        let mut fs = mod_fs();
        for body in [
            "component Card() {}",
            "extern x: Int",
            "action notify()",
            "state x: Int = 0",
            "computed x: Int = 0",
            "context x: Int",
            "keymap {}",
            "@story(\"dev\")",
            "const x: Handle = &host",
        ] {
            package(&mut fs, "paint", "paint", "mod", "1.0.0", MOD, body);
            assert_eq!(
                rejected(link(&fs, "paint", None), "E507").path,
                "paint/src/main.fret",
                "{body}"
            );
        }
        app(&mut fs, "[dependencies]\nhost = { path = '../host' }\n", "");
        assert_eq!(
            rejected(link(&fs, "app", None), "E507").path,
            "app/fret.toml"
        );
        app(&mut fs, "", "@mod override Card {}\n");
        assert_eq!(
            rejected(link(&fs, "app", None), "E507").path,
            "app/src/main.fret"
        );
        package(&mut fs, "paint", "paint", "mod", "1.0.0", MOD, "");
        package(&mut fs, "host", "host", "library", "1.0.0", "", "");
        assert_eq!(
            rejected(link(&fs, "paint", None), "E507").path,
            "paint/fret.toml"
        );
        package(&mut fs, "host", "host", "app", "2.0.0", "", "");
        assert_eq!(
            rejected(link(&fs, "paint", None), "E609").path,
            "paint/fret.toml"
        );
    }

    #[test]
    fn mod_constant_aliases_allow_lexical_match_bindings_and_reject_dynamic_reads() {
        let mut fs = mod_fs();
        package(
            &mut fs,
            "paint",
            "paint",
            "mod",
            "1.0.0",
            MOD,
            "const base: Int = 2\nlet (x, y) = (base, 3)\nlet choice = match x { value => max(value, y) }\n",
        );
        let program = linked(link(&fs, "paint", None));
        let entry = program.packages[program.root].entry.unwrap();
        assert_eq!(
            program.resolve(entry, "y").unwrap().node.kind(),
            K::PureAlias
        );
        for body in [
            "let x = $view.hud_scale",
            "let x = t(\"caption\")",
            "const x: Number = $view.hud_scale\nlet y = x",
        ] {
            source(&mut fs, "paint/src/main.fret", body);
            rejected(link(&fs, "paint", None), "E507");
        }
    }

    #[test]
    fn mod_motion_rejects_emits_in_owned_or_imported_keyframes() {
        let mut fs = mod_fs();
        package(
            &mut fs,
            "paint",
            "paint",
            "mod",
            "1.0.0",
            MOD,
            "keyframes pulse { from { emit ping() } }\n",
        );
        rejected(link(&fs, "paint", None), "E504");
        source(
            &mut fs,
            "paint/src/main.fret",
            "keyframes pulse { from { emit: 0; opacity: 1.0 } }\n",
        );
        linked(link(&fs, "paint", None));

        source(
            &mut fs,
            "host/src/main.fret",
            "export component Card() { text(\"Hi\") as export part label }\naction ping()\nexport keyframes pulse { from { emit ping() } }\n",
        );
        source(
            &mut fs,
            "paint/src/main.fret",
            r#"
import "host" as target
@mod override target::Card {
    part label { @animation(frames: (target::pulse), duration: 15ms, track: "pulse") }
}
"#,
        );
        assert_eq!(
            rejected(link(&fs, "paint", None), "E504").path,
            "paint/src/main.fret"
        );
    }
}
