use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::{SmallVec, smallvec};
use smol_str::SmolStr;

use super::{CompiledModule, Template};
use crate::blueprint::{
    BlueprintEntry as Entry, BlueprintManifest, BlueprintNode as Node, ManifestEntry, Parsed,
    PropExpr, SourceSpan as Span, UiBlueprint, invalid, path_head, use_argument,
};
use crate::expr::CompiledExpr as Expr;
use crate::motion::{MarkerDependency, marker_dependencies};
use crate::value::{PathId, token_path};

#[derive(Debug, Default)]
pub(super) struct ManifestGraph {
    pub(super) bodies: Vec<ManifestBody>,
    globals: Vec<usize>,
    imports: Vec<ManifestEntry>,
}

#[derive(Debug, Default)]
pub(super) struct ManifestBody {
    template: Option<ManifestEntry>,
    sites: Vec<Site>,
    calls: Vec<Call>,
    parameters: SmallVec<[(SmolStr, Option<PathSite>); 4]>,
    implicit_parameters: bool,
}

#[derive(Debug)]
struct Site {
    entry: SiteEntry,
    default: Option<usize>,
}

#[derive(Debug)]
enum SiteEntry {
    Read(PathSite),
    Binding(PathSite),
    Write(ManifestEntry),
    Extern(ManifestEntry),
    Action(ManifestEntry),
    Asset(ManifestEntry),
}

#[derive(Debug, Clone)]
pub(super) struct PathSite {
    symbol: PathId,
    entry: ManifestEntry,
}

#[derive(Debug)]
struct Call {
    callee: Option<usize>,
    reference: ManifestEntry,
    arguments: SmallVec<[(SmolStr, Option<PathSite>); 4]>,
}

#[derive(Clone, Copy)]
struct Incoming<'a> {
    caller: usize,
    call: &'a Call,
}

type IncomingCalls<'a> = FxHashMap<usize, SmallVec<[Incoming<'a>; 2]>>;

impl ManifestGraph {
    pub(super) fn declare(
        &mut self,
        source: &UiBlueprint,
        node: &Node,
        index: usize,
        template: Option<&str>,
    ) -> Parsed<()> {
        let mut body = ManifestBody::default();
        if let Some(name) = template {
            body.template = Some(site(name, node.span));
        } else {
            self.globals.push(index);
            let declaration = match node.tag.as_str() {
                "import" => {
                    let uri = source.asset_uri(node.span, node.import_uri()?)?;
                    self.imports.push(site(uri.as_str(), node.span));
                    None
                }
                "state" | "computed" => Some(SiteEntry::Write(site(
                    source.qualified(node)?.as_ref(),
                    node.require_arg(0)?.span,
                ))),
                "extern" => Some(SiteEntry::Extern(site(
                    node.name()?,
                    node.require_arg(0)?.span,
                ))),
                "action" => Some(SiteEntry::Action(site(
                    node.name()?,
                    node.require_arg(0)?.span,
                ))),
                "keyframes" => {
                    for dependency in marker_dependencies(source, node) {
                        let entry = match dependency? {
                            MarkerDependency::Action(entry) => SiteEntry::Action(entry),
                            MarkerDependency::Asset(entry) => SiteEntry::Asset(entry),
                        };
                        body.push(entry, None);
                    }
                    None
                }
                _ => None,
            };
            if let Some(declaration) = declaration {
                body.push(declaration, None);
            }
        }
        self.bodies.push(body);
        Ok(())
    }

    fn reachable(&self, root: usize) -> Vec<usize> {
        let mut seen = FxHashSet::default();
        let mut pending: SmallVec<[_; 8]> = smallvec![root];
        while let Some(body) = pending.pop() {
            if seen.insert(body) {
                pending.extend(
                    self.bodies[body]
                        .calls
                        .iter()
                        .filter_map(|call| call.callee),
                );
            }
        }
        let mut ordered: Vec<_> = seen.into_iter().collect();
        ordered.extend(&self.globals);
        ordered.sort_unstable();
        ordered
    }

    fn incoming(
        &self,
        bodies: impl Iterator<Item = usize>,
        root: Option<usize>,
    ) -> IncomingCalls<'_> {
        let mut incoming = IncomingCalls::default();
        for caller in bodies {
            for call in &self.bodies[caller].calls {
                if let Some(callee) = call.callee.filter(|callee| Some(*callee) != root) {
                    incoming
                        .entry(callee)
                        .or_default()
                        .push(Incoming { caller, call });
                }
            }
        }
        incoming
    }
}

impl ManifestBody {
    pub(super) fn signature(&mut self, template: &[Node], forwards_rest: bool) -> Parsed<()> {
        for node in template.iter().filter(|node| node.tag == "param") {
            self.parameters.push((node.name()?.into(), None));
        }
        self.implicit_parameters = self.parameters.is_empty() && !forwards_rest;
        Ok(())
    }

    pub(super) fn parameter_node<'a>(&self, node: &'a Node) -> Option<(usize, Option<&'a Entry>)> {
        let name = (node.tag == "param").then(|| node.name().ok()).flatten()?;
        Some((
            self.parameter(name)?,
            node.arg(1).or_else(|| node.prop("default")),
        ))
    }

    pub(super) fn parameter_default(&mut self, index: usize, path: Option<PathSite>) {
        self.parameters[index].1 = path;
    }

    fn parameter(&self, name: &str) -> Option<usize> {
        self.parameters
            .iter()
            .position(|(parameter, _)| parameter == name)
    }

    fn receives(&self, name: &str) -> bool {
        self.implicit_parameters || name == "class" || self.parameter(name).is_some()
    }

    fn push(&mut self, entry: SiteEntry, default: Option<usize>) {
        self.sites.push(Site { entry, default });
    }

    pub(super) fn entry(
        &mut self,
        program: &CompiledModule,
        source: &UiBlueprint,
        entry: &Entry,
        locals: &[&str],
        default: Option<usize>,
    ) -> Parsed<()> {
        let span = entry.span;
        let field = entry.field();
        if field.starts_with("on-")
            && let Some(action) = entry.as_str()
        {
            self.push(SiteEntry::Action(site(action, span)), default);
        }
        if let PropExpr::Asset(reference) = &entry.value {
            let uri = source.asset_uri(span, reference)?;
            self.push(SiteEntry::Asset(site(uri.as_str(), span)), default);
        }
        let compiled = program.expression(entry);
        let direct = if let PropExpr::Token(name) = &entry.value {
            program.symbols.id(name)
        } else {
            compiled.and_then(Expr::direct_path)
        };
        if field.starts_with("bind:") {
            entry.need(direct, "two-way binding requires a path")?;
        }
        let paths = if let Some(path) = direct {
            smallvec![path]
        } else {
            compiled
                .into_iter()
                .flat_map(Expr::dependencies)
                .collect::<SmallVec<[_; 4]>>()
        };
        for path in paths {
            if let Some(reference) = program.manifest_path(source, path, span, locals) {
                let reference = if field.starts_with("bind:") {
                    SiteEntry::Binding(reference)
                } else {
                    SiteEntry::Read(reference)
                };
                self.push(reference, default);
            }
        }
        Ok(())
    }

    pub(super) fn call(
        &mut self,
        program: &CompiledModule,
        source: &UiBlueprint,
        callee: &str,
        node: &Node,
        locals: &[&str],
    ) -> Parsed<()> {
        let reference = site(callee, node.require_arg(0)?.span);
        let arguments = node
            .entries
            .iter()
            .filter_map(|entry| {
                let name = use_argument(entry)?;
                let target = program.manifest_direct(source, entry, locals);
                Some((name.into(), target))
            })
            .collect();
        self.calls.push(Call {
            callee: program.templates.get(callee).and_then(Template::index),
            reference,
            arguments,
        });
        Ok(())
    }
}

impl Call {
    fn argument(&self, name: &str) -> Option<&Option<PathSite>> {
        self.arguments
            .iter()
            .rfind(|(key, _)| key == name)
            .map(|(_, source)| source)
    }
}

impl Template {
    fn index(&self) -> Option<usize> {
        match self {
            Self::Source(index) | Self::Compiled(index) => Some(*index),
            Self::Checking => None,
        }
    }
}

impl CompiledModule {
    fn manifest_path(
        &self,
        source: &UiBlueprint,
        symbol: PathId,
        span: Span,
        locals: &[&str],
    ) -> Option<PathSite> {
        let name = self.symbol(symbol);
        if name.starts_with("@slot:") || !token_path(name) && locals.contains(&path_head(name)) {
            return None;
        }
        let (canonical, _) = source.path_name(span.file_id, name, |name| self.local.contains(name));
        Some(PathSite {
            symbol,
            entry: site(canonical.as_ref(), span),
        })
    }

    pub(super) fn manifest_direct(
        &self,
        source: &UiBlueprint,
        entry: &Entry,
        locals: &[&str],
    ) -> Option<PathSite> {
        let symbol = self.expression(entry)?.direct_path()?;
        self.manifest_path(source, symbol, entry.span, locals)
    }

    fn symbol(&self, path: PathId) -> &str {
        self.symbols.resolve(path).expect("compiled manifest path")
    }

    pub(super) fn reachable_manifest(&self, template: &str) -> Parsed<BlueprintManifest> {
        let root = self
            .templates
            .get(template)
            .and_then(Template::index)
            .ok_or_else(|| invalid(Span::default(), format!("unknown template `{template}`")))?;
        let reachable = self.manifest.reachable(root);
        Ok(self.describe(reachable.into_iter(), Some(root), false))
    }

    pub(super) fn document_manifest(&self) -> BlueprintManifest {
        let root = self.templates.get("Main").and_then(Template::index);
        self.describe(0..self.manifest.bodies.len(), root, true)
    }

    fn describe(
        &self,
        bodies: impl Iterator<Item = usize> + Clone,
        root: Option<usize>,
        document: bool,
    ) -> BlueprintManifest {
        let incoming = self.manifest.incoming(bodies.clone(), root);
        let mut out = BlueprintManifest {
            assets: self.manifest.imports.clone(),
            ..BlueprintManifest::default()
        };
        if document {
            out.templates.extend(
                self.manifest
                    .bodies
                    .iter()
                    .flat_map(|body| &body.calls)
                    .map(|call| call.reference.clone()),
            );
        }
        for id in bodies {
            let body = &self.manifest.bodies[id];
            let calls = incoming.get(&id).map_or(&[][..], SmallVec::as_slice);
            out.templates.extend(body.template.clone());
            for site in &body.sites {
                if let Some(default) = site.default {
                    let (name, _) = &body.parameters[default];
                    if !document
                        && (calls.is_empty()
                            || calls
                                .iter()
                                .all(|incoming| incoming.call.argument(name).is_some()))
                    {
                        continue;
                    }
                }
                match &site.entry {
                    SiteEntry::Read(path) | SiteEntry::Binding(path) => {
                        if matches!(site.entry, SiteEntry::Binding(_)) {
                            self.describe_writes(id, path, &incoming, &mut out.write_paths);
                        }
                        let name = self.symbol(path.symbol);
                        if token_path(name) || free_read(body, calls, path_head(name), site.default)
                        {
                            out.read_paths.push(path.entry.clone());
                        }
                    }
                    SiteEntry::Write(entry) => out.write_paths.push(entry.clone()),
                    SiteEntry::Extern(entry) => out.read_paths.push(entry.clone()),
                    SiteEntry::Action(entry) => out.actions.push(entry.clone()),
                    SiteEntry::Asset(entry) => out.assets.push(entry.clone()),
                }
            }
        }
        out
    }

    fn describe_writes<'a>(
        &'a self,
        body: usize,
        path: &'a PathSite,
        incoming: &IncomingCalls<'a>,
        out: &mut Vec<ManifestEntry>,
    ) {
        let Some(calls) = incoming.get(&body) else {
            out.push(path.entry.clone());
            return;
        };
        let mut pending: SmallVec<[_; 4]> = smallvec![(body, path, calls.as_slice())];
        let mut seen = FxHashSet::default();
        let mut emitted = FxHashSet::default();
        while let Some((id, path, calls)) = pending.pop() {
            if !seen.insert((id, path.symbol, path.entry.span)) {
                continue;
            }
            if calls.is_empty() {
                if emitted.insert((&path.entry.name, path.entry.span)) {
                    out.push(path.entry.clone());
                }
                continue;
            }
            for incoming_call in calls {
                match self.write_source(&self.manifest.bodies[id], incoming_call.call, path) {
                    WriteSource::Local => {}
                    WriteSource::Argument(path) => {
                        let caller = incoming_call.caller;
                        let calls = incoming.get(&caller).map_or(&[][..], SmallVec::as_slice);
                        pending.push((caller, path, calls));
                    }
                    WriteSource::Free(path) => {
                        if emitted.insert((&path.entry.name, path.entry.span)) {
                            out.push(path.entry.clone());
                        }
                    }
                }
            }
        }
    }

    fn write_source<'a>(
        &self,
        body: &'a ManifestBody,
        call: &'a Call,
        mut path: &'a PathSite,
    ) -> WriteSource<'a> {
        let mut before = body.parameters.len();
        loop {
            let name = self.symbol(path.symbol);
            let head = path_head(name);
            if token_path(name) || !body.receives(head) {
                return WriteSource::Free(path);
            }
            if let Some(argument) = call.argument(head) {
                return match argument {
                    Some(path) if head == name => WriteSource::Argument(path),
                    _ => WriteSource::Local,
                };
            }
            let Some(parameter) = body.parameter(head).filter(|index| *index < before) else {
                return WriteSource::Free(path);
            };
            let Some(default) = body.parameters[parameter]
                .1
                .as_ref()
                .filter(|_| head == name)
            else {
                return WriteSource::Local;
            };
            before = parameter;
            path = default;
        }
    }
}

enum WriteSource<'a> {
    Local,
    Argument(&'a PathSite),
    Free(&'a PathSite),
}

fn free_read(
    body: &ManifestBody,
    calls: &[Incoming<'_>],
    name: &str,
    default: Option<usize>,
) -> bool {
    if calls.is_empty() || !body.receives(name) {
        return true;
    }
    if body
        .parameter(name)
        .is_some_and(|index| index < default.unwrap_or(body.parameters.len()))
    {
        return false;
    }
    calls.iter().any(|incoming| {
        default.is_none_or(|index| incoming.call.argument(&body.parameters[index].0).is_none())
            && incoming.call.argument(name).is_none()
    })
}

fn site(name: &str, span: Span) -> ManifestEntry {
    ManifestEntry {
        name: name.into(),
        span,
    }
}
