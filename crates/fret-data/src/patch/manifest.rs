use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::{SmallVec, smallvec};
use smol_str::SmolStr;

use super::expand::is_rest_marker;
use super::{CompiledModule, Template, is_flow};
use crate::blueprint::{
    BlueprintEntry as Entry, BlueprintManifest, BlueprintNode as Node, ManifestEntry, Parsed,
    PropExpr, SourceSpan as Span, UiBlueprint, invalid, parameter_name, use_argument,
};
use crate::expr::{CompiledExpr as Expr, PathAccess};
use crate::motion::{MarkerDependency, marker_dependencies};
use crate::value::{PathId, token_path};

mod actions;

#[derive(Debug, Default)]
pub(super) struct ManifestGraph {
    pub(super) bodies: Vec<ManifestBody>,
    globals: Vec<usize>,
    imports: Vec<ManifestEntry>,
}

#[derive(Debug, Default)]
pub(super) struct ManifestBody {
    template: Option<ManifestEntry>,
    sites: Vec<SiteEntry>,
    calls: Vec<Call>,
    template_references: Vec<(u32, SmolStr)>,
    input_roles: Vec<ManifestEntry>,
    parameters: SmallVec<[Parameter; 4]>,
    state: FxHashMap<SmolStr, (Span, bool)>,
    forwards_rest: bool,
    rest_nodes: SmallVec<[usize; 4]>,
    action_scopes: actions::Scopes,
}

#[derive(Debug)]
enum SiteEntry {
    Value(Box<ValueSite>),
    Provider(usize, usize),
    Default(usize),
    Element(Element),
    Call(usize),
    SetTarget(PathSite),
    Write(ManifestEntry),
    Extern(ManifestEntry),
    InputSeat(ManifestEntry),
    Action(ManifestEntry),
    ActionResult(actions::Value),
    Asset(ManifestEntry),
}

#[derive(Debug, Clone)]
pub(super) struct PathSite {
    symbol: PathId,
    entry: ManifestEntry,
    scope: actions::LexicalScope,
}

#[derive(Debug)]
struct Call {
    callee: Option<usize>,
    reference: ManifestEntry,
    arguments: Vec<Property>,
    slot_aliases: FxHashMap<SmolStr, Vec<(SmolStr, SmolStr)>>,
    rest: bool,
    scope: Option<usize>,
}

impl Call {
    fn slot_export<'a>(&'a self, slot: &str, name: &'a str) -> Option<&'a str> {
        let Some(aliases) = self.slot_aliases.get(slot) else {
            return Some(name);
        };
        if let Some((export, _)) = aliases.iter().find(|(_, alias)| alias == name) {
            return Some(export);
        }
        (!aliases.iter().any(|(export, _)| export == name)).then_some(name)
    }
}

#[derive(Debug)]
struct Parameter {
    name: SmolStr,
    default: Option<ValueSite>,
}

#[derive(Debug)]
struct Element {
    tag: SmolStr,
    properties: Vec<Property>,
    rest: bool,
}

#[derive(Debug)]
struct Property {
    entry: Entry,
    value: ValueSite,
}

#[derive(Debug)]
struct ValueSite {
    paths: SmallVec<[PathSite; 1]>,
    direct: bool,
    forward: Option<SmallVec<[Option<PathAccess<PathId>>; 2]>>,
    action: Option<actions::Value>,
    asset: Option<ManifestEntry>,
}

impl ValueSite {
    fn direct(&self) -> Option<&PathSite> {
        self.paths.first().filter(|_| self.direct)
    }

    fn is_empty(&self) -> bool {
        self.paths.is_empty() && self.asset.is_none() && self.action.is_none()
    }

    fn path(&self, access: PathAccess<PathId>) -> Option<&PathSite> {
        self.paths
            .iter()
            .find(|path| path.symbol == access.base && path.entry.channel == access.channel)
    }
}

#[derive(Clone, Copy)]
struct Incoming {
    caller: usize,
    index: usize,
}

type IncomingCalls = FxHashMap<usize, SmallVec<[Incoming; 2]>>;

#[derive(Clone, Copy)]
enum ManifestScope {
    Entry(usize),
    SourceDocument(Option<usize>),
    Document,
}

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
            body.input_role(node);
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
                        body.sites.push(entry);
                    }
                    None
                }
                _ => None,
            };
            if let Some(declaration) = declaration {
                body.sites.push(declaration);
            }
        }
        self.bodies.push(body);
        Ok(())
    }

    fn reachable(&self, program: &CompiledModule, root: usize) -> Vec<usize> {
        let mut seen = FxHashSet::default();
        let mut pending: SmallVec<[_; 8]> = smallvec![root];
        while let Some(body) = pending.pop() {
            if seen.insert(body) {
                let body = &self.bodies[body];
                pending.extend(body.calls.iter().filter_map(|call| call.callee));
                pending.extend(body.template_references.iter().filter_map(|(file, name)| {
                    let index = program.scoped_template_index(*file, name)?;
                    program
                        .entry_template_spellings
                        .contains_key(&index)
                        .then_some(index)
                }));
            }
        }
        let mut ordered: Vec<_> = seen.into_iter().collect();
        ordered.extend(&self.globals);
        ordered.sort_unstable();
        ordered
    }

    fn incoming(&self, bodies: impl Iterator<Item = usize>, root: Option<usize>) -> IncomingCalls {
        let mut incoming = IncomingCalls::default();
        for caller in bodies {
            for (index, call) in self.bodies[caller].calls.iter().enumerate() {
                if let Some(callee) = call.callee.filter(|callee| Some(*callee) != root) {
                    incoming
                        .entry(callee)
                        .or_default()
                        .push(Incoming { caller, index });
                }
            }
        }
        incoming
    }
}

impl ManifestBody {
    fn input_role(&mut self, node: &Node) {
        if let Some(entry) = node.prop("@input-seat")
            && let Some(role) = entry.as_str()
        {
            self.input_roles.push(site(role, entry.span));
            self.sites.push(SiteEntry::InputSeat(site(
                &format!("$input.{role}.device"),
                entry.span,
            )));
        }
    }

    pub(super) fn choreography_assets(&mut self, source: &UiBlueprint, node: &Node) -> Parsed<()> {
        for entry in crate::motion::choreography::cue_dependencies(source, node) {
            self.sites.push(SiteEntry::Asset(entry?));
        }
        Ok(())
    }

    pub(super) fn signature(&mut self, template: &[Node], forwards_rest: bool) -> Parsed<()> {
        for node in template.iter().filter(|node| node.tag == "param") {
            self.parameters.push(Parameter {
                name: node.name()?.into(),
                default: None,
            });
        }
        for node in template
            .iter()
            .filter(|node| matches!(node.tag.as_str(), "state" | "computed" | "out"))
        {
            self.state
                .insert(node.name()?.into(), (node.span, node.tag == "state"));
        }
        self.forwards_rest = forwards_rest;
        if forwards_rest {
            self.index_rest_nodes(template);
        }
        Ok(())
    }

    fn index_rest_nodes(&mut self, nodes: &[Node]) {
        for node in nodes {
            if matches!(
                node.tag.as_str(),
                "if" | "else-if" | "else" | "match" | "match-arm"
            ) {
                self.index_rest_nodes(&node.children);
            } else if node.entries.iter().any(is_rest_marker) {
                // This address identifies a node only during the manifest's compilation.
                self.rest_nodes.push(std::ptr::from_ref(node).addr());
            }
        }
    }

    fn take_rest_marker(&mut self, node: &Node) -> bool {
        let address = std::ptr::from_ref(node).addr();
        if let Some(index) = self.rest_nodes.iter().position(|&site| site == address) {
            self.rest_nodes.swap_remove(index);
            return true;
        }
        false
    }

    pub(super) fn parameter_node<'a>(&self, node: &'a Node) -> Option<(usize, Option<&'a Entry>)> {
        let name = (node.tag == "param").then(|| node.name().ok()).flatten()?;
        Some((
            self.parameter(name)?,
            node.arg(1).or_else(|| node.prop("default")),
        ))
    }

    fn parameter(&self, name: &str) -> Option<usize> {
        let name = parameter_name(name);
        self.parameters
            .iter()
            .position(|parameter| parameter.name == name)
    }

    fn receives(&self, name: &str) -> bool {
        self.parameter(name).is_some()
    }

    pub(super) fn action(&mut self, name: &str, span: Span) {
        self.sites.push(SiteEntry::Action(site(name, span)));
    }

    pub(super) fn set_target(
        &mut self,
        program: &CompiledModule,
        source: &UiBlueprint,
        entry: &Entry,
        locals: &[&str],
    ) -> Parsed<()> {
        let access = entry.need(
            program.expression(entry).and_then(Expr::path_access),
            "expected a writable path",
        )?;
        if let Some(path) = self.reference(program, source, access, entry.span, locals) {
            self.sites.push(SiteEntry::SetTarget(path));
        }
        Ok(())
    }

    fn reference(
        &self,
        program: &CompiledModule,
        source: &UiBlueprint,
        access: PathAccess<PathId>,
        span: Span,
        locals: &[&str],
    ) -> Option<PathSite> {
        let name = program.symbol(access.base);
        if matches!(
            name.split_once(':').map(|(prefix, _)| prefix),
            Some("@slot" | "@slot_has_output" | "@provided" | "@connected" | "@local_route")
        ) || name == "$self.checked"
            || name.starts_with('&')
        {
            return None;
        }
        let (canonical, _) =
            source.path_name(span.file_id, name, |name| program.local.contains(name));
        Some(PathSite {
            symbol: access.base,
            entry: ManifestEntry {
                channel: access.channel,
                ..site(canonical.as_ref(), span)
            },
            scope: self.action_scopes.capture(name, locals),
        })
    }

    pub(super) fn entry(
        &mut self,
        program: &CompiledModule,
        source: &UiBlueprint,
        entry: &Entry,
        locals: &[&str],
        default: Option<usize>,
    ) -> Parsed<()> {
        let value = self.value(program, source, entry, locals, default.is_some())?;
        if let Some(index) = default {
            self.parameters[index].default = Some(value);
            self.sites.push(SiteEntry::Default(index));
        } else if !value.is_empty() {
            self.sites.push(SiteEntry::Value(Box::new(value)));
        }
        Ok(())
    }

    fn value(
        &self,
        program: &CompiledModule,
        source: &UiBlueprint,
        entry: &Entry,
        locals: &[&str],
        traces_action: bool,
    ) -> Parsed<ValueSite> {
        let span = entry.span;
        let asset = match &entry.value {
            PropExpr::Asset(reference) => {
                Some(site(source.asset_uri(span, reference)?.as_str(), span))
            }
            _ => None,
        };
        let compiled = program.expression(entry);
        let forward = compiled
            .filter(|_| {
                entry
                    .annotation
                    .as_deref()
                    .is_some_and(|value| value.starts_with("@forward:"))
            })
            .map(|expression| {
                expression
                    .coalesce_spine()
                    .enumerate()
                    .map(|(index, (head, suffix))| {
                        head.path_access().filter(|access| {
                            access.channel.is_none() || index != 0 && suffix.is_none()
                        })
                    })
                    .collect()
            });
        let direct = if let PropExpr::Token(name) = &entry.value {
            program.symbols.id(name).map(PathAccess::whole)
        } else {
            compiled.and_then(Expr::path_access)
        };
        if entry.field().starts_with("bind:") {
            entry.need(direct, "two-way binding requires a path")?;
        }
        let reference = |path| self.reference(program, source, path, span, locals);
        let paths = if let Some(path) = direct {
            reference(path).into_iter().collect()
        } else {
            compiled
                .into_iter()
                .flat_map(Expr::path_accesses)
                .filter_map(reference)
                .collect()
        };
        let action = if traces_action {
            self.action_value(program, source, entry, locals)?
        } else {
            None
        };
        Ok(ValueSite {
            paths,
            direct: direct.is_some(),
            forward,
            action,
            asset,
        })
    }

    pub(super) fn node_entries(
        &mut self,
        program: &CompiledModule,
        source: &UiBlueprint,
        node: &Node,
        locals: &[&str],
        parameter: Option<(usize, Option<&Entry>)>,
        in_template: bool,
    ) -> Parsed<()> {
        self.input_role(node);
        if in_template && let Some(tag) = program.custom_tag(&node.tag) {
            for &property in tag.template_ref_props {
                if let Some(entry) = node
                    .entries
                    .iter()
                    .rfind(|entry| parameter_name(entry.field()) == property)
                    && let PropExpr::Literal(crate::UiValue::Str(name)) = &entry.value
                {
                    self.template_references
                        .push((entry.span.file_id, SmolStr::new(name.as_ref())));
                }
            }
        }
        if in_template && !is_flow(&node.tag) && super::expand::projected_content(node) {
            let rest = self.take_rest_marker(node);
            let mut properties = Vec::new();
            for entry in &*node.entries {
                if entry.field() == "when" {
                    self.entry(program, source, entry, locals, None)?;
                    continue;
                }
                let event = super::style::prop_name(&node.tag, entry.field())
                    .0
                    .starts_with("on-");
                properties.push(Property {
                    entry: entry.clone(),
                    value: self.value(program, source, entry, locals, event)?,
                });
            }
            if rest || properties.iter().any(|property| !property.value.is_empty()) {
                self.sites.push(SiteEntry::Element(Element {
                    tag: node.tag.clone(),
                    properties,
                    rest,
                }));
            }
        } else {
            for entry in &*node.entries {
                if in_template && node.tag == "use" && use_argument(entry).is_some() {
                    continue;
                }
                let default = parameter.and_then(|(index, value)| {
                    value
                        .filter(|value| std::ptr::eq(*value, entry))
                        .map(|_| index)
                });
                self.entry(program, source, entry, locals, default)?;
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
    ) -> Parsed<usize> {
        let reference = site(source.qualified(node)?.as_ref(), node.require_arg(0)?.span);
        let arguments = node
            .entries
            .iter()
            .filter(|entry| use_argument(entry).is_some())
            .map(|entry| {
                Ok(Property {
                    entry: entry.clone(),
                    value: self.value(program, source, entry, locals, true)?,
                })
            })
            .collect::<Parsed<_>>()?;
        let index = self.calls.len();
        let rest = self.take_rest_marker(node);
        let mut slot_aliases = FxHashMap::default();
        for slot in node.children.iter().filter(|node| node.slot_input()) {
            let aliases = slot
                .entries
                .iter()
                .filter_map(|entry| {
                    Some((
                        SmolStr::new(entry.field().strip_prefix("@slot-import:")?),
                        SmolStr::new(entry.as_str()?),
                    ))
                })
                .collect::<Vec<_>>();
            if !aliases.is_empty() {
                slot_aliases.insert(SmolStr::new(slot.name()?), aliases);
            }
        }
        self.calls.push(Call {
            callee: program.templates.get(callee).and_then(Template::index),
            reference,
            arguments,
            slot_aliases,
            rest,
            scope: self.action_scopes.active_frame(),
        });
        self.sites.push(SiteEntry::Call(index));
        Ok(index)
    }
}

impl Template {
    pub(super) fn index(&self) -> Option<usize> {
        match self {
            Self::Source(index) | Self::Compiled(index) => Some(*index),
            Self::Checking => None,
        }
    }
}

impl CompiledModule {
    pub(super) fn check_entry_context(&self, template: &str) -> Parsed<()> {
        if let Some(index) = self.templates.get(template).and_then(Template::index) {
            self.manifest.check_entry_context(index)?;
        }
        Ok(())
    }

    fn symbol(&self, path: PathId) -> &str {
        self.symbols.resolve(path).expect("compiled manifest path")
    }

    pub(super) fn reachable_manifest(&self, template: &str) -> Parsed<BlueprintManifest> {
        if !self.is_entry_template(template) {
            return Err(invalid(
                Span::default(),
                format!("unknown template `{template}`"),
            ));
        }
        #[cfg(feature = "source")]
        if self.bundle.is_some() {
            let mut manifest = self.document_manifest();
            let span = self.bundle_entries[template];
            manifest
                .templates
                .retain(|entry| entry.name == template && entry.span == span);
            return Ok(manifest);
        }
        let root = self
            .templates
            .get(template)
            .and_then(Template::index)
            .ok_or_else(|| invalid(Span::default(), format!("unknown template `{template}`")))?;
        let reachable = self.manifest.reachable(self, root);
        Ok(self.describe(reachable.into_iter(), ManifestScope::Entry(root)))
    }

    #[cfg(feature = "source")]
    pub(super) fn document_manifest(&self) -> BlueprintManifest {
        if self.bundle.is_some() {
            let mut manifest =
                crate::blueprint::source_compile::document_capabilities(&self.source);
            for (name, &span) in &self.bundle_entries {
                if !manifest
                    .templates
                    .iter()
                    .any(|entry| entry.name == *name && entry.span == span)
                {
                    manifest.templates.push(crate::blueprint::ManifestEntry {
                        name: name.clone(),
                        span,
                        channel: None,
                        instance_local: false,
                        local_declaration: None,
                    });
                }
            }
            return manifest;
        }
        let root = self.templates.get("Main").and_then(Template::index);
        self.describe(
            0..self.manifest.bodies.len(),
            ManifestScope::SourceDocument(root),
        )
    }

    /// Describes every compiled template, its default invocation, and all global declarations.
    pub fn manifest_all(&self) -> Result<BlueprintManifest, crate::BlueprintError> {
        #[cfg(feature = "source")]
        if self.bundle.is_some() {
            return Ok(self.document_manifest());
        }
        Ok(self.describe(0..self.manifest.bodies.len(), ManifestScope::Document))
    }

    fn describe(
        &self,
        bodies: impl Iterator<Item = usize> + Clone,
        scope: ManifestScope,
    ) -> BlueprintManifest {
        let incoming = self.manifest.incoming(
            bodies.clone(),
            match scope {
                ManifestScope::Entry(root) => Some(root),
                _ => None,
            },
        );
        let mut trace = actions::Trace::new(self, &incoming, scope);
        let mut out = BlueprintManifest {
            assets: self.manifest.imports.clone(),
            ..BlueprintManifest::default()
        };
        if matches!(scope, ManifestScope::SourceDocument(_)) {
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
            out.templates.extend(body.template.clone());
            out.input_roles.extend_from_slice(&body.input_roles);
            for site in &body.sites {
                trace.describe(id, site, &mut out);
            }
        }
        out
    }
}

fn site(name: &str, span: Span) -> ManifestEntry {
    ManifestEntry {
        name: name.into(),
        span,
        channel: None,
        instance_local: false,
        local_declaration: None,
    }
}
