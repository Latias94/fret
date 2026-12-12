//! Typed frontend and `@fret(1)` information-flow checks.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod body;
mod catalog;
pub(crate) mod expr;
pub(crate) mod i18n;
pub(crate) mod nodes;
mod pattern;
pub(crate) mod resources;
pub(crate) mod skin;
pub(crate) mod structure;
pub(crate) mod tokens;
pub(crate) mod types;
mod values;

use std::collections::{BTreeMap, BTreeSet};

use fret_loader::*;
use fret_syntax::{
    SyntaxKind as K, SyntaxNode, SyntaxToken,
    ast::{self, AstNode},
};

use crate::emit::{
    dag::{Constant, Dag, Expr, ExprKind},
    host_bus::HostBus,
};
use crate::{
    CompilerDiagnostic, ComponentContracts, ManifestUsageReport, PackageFs, PackageRole, Severity,
    SlotContract, SlotField, blake3_64,
    catalog::{ControlId, PackageCatalogs},
    linker::LinkedProgram,
};
use resources::Resources;
use structure::Structure;
use tokens::TokenTables;
use types::{InferencePattern, Substitution, Ty, TypeError, Types};

/// Value taint level. The discriminants are the ABI v1 taint bits.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Taint {
    /// A value containing no secrets.
    #[default]
    Public = TAINT_PUBLIC,
    /// The outer structure is public and one or more values inside it are secret.
    ContainsSecret = TAINT_CONTAINS_SECRET,
    /// An opaque secret whose value and outer structure may both be sensitive.
    OuterSecret = TAINT_OUTER_SECRET,
}

pub(crate) fn name(node: &ast::Name) -> String {
    node.segments()
        .map(|t| t.text().to_owned())
        .collect::<Vec<_>>()
        .join("::")
}

pub(crate) fn key(node: &ast::SurfaceKey) -> String {
    node.syntax().text().trim().to_owned()
}

fn string(token: SyntaxToken) -> Option<String> {
    fret_syntax::decode_string_literal(token.text())
}

fn decl_name(node: &SyntaxNode) -> String {
    ast::child::<ast::Name>(node)
        .map(|n| name(&n))
        .unwrap_or_default()
}

fn span(node: &SyntaxNode) -> Option<(u32, u32)> {
    let range = node.range();
    Some((range.start, range.end))
}

fn constant(ty: Ty, bits: u64) -> Expr {
    Expr {
        ty,
        kind: ExprKind::Constant(Constant::Bits(bits)),
    }
}

fn string_expr(value: String) -> Expr {
    Expr {
        ty: TY_STRING_ID,
        kind: ExprKind::Constant(Constant::String(value)),
    }
}

fn load(ty: Ty, opcode: u8, a: u16, b: u16) -> Expr {
    Expr {
        ty,
        kind: ExprKind::Load { opcode, a, b },
    }
}

fn binary(ty: Ty, opcode: u8, mode: u16, left: Expr, right: Expr) -> Expr {
    Expr {
        ty,
        kind: ExprKind::Binary {
            opcode,
            mode,
            left: Box::new(left),
            right: Box::new(right),
        },
    }
}

fn unary(ty: Ty, opcode: u8, mode: u16, value: Expr) -> Expr {
    Expr {
        ty,
        kind: ExprKind::Unary {
            opcode,
            mode,
            value: Box::new(value),
        },
    }
}

fn branch(ty: Ty, condition: Expr, yes: Expr, no: Expr) -> Expr {
    Expr {
        ty,
        kind: ExprKind::Branch {
            condition: Box::new(condition),
            yes: Box::new(yes),
            no: Box::new(no),
        },
    }
}

#[derive(Clone, Debug)]
struct Local {
    value: Expr,
    channel: Option<u16>,
    unbacked: bool,
    writable: bool,
}

#[derive(Clone, Debug, Default)]
struct Env {
    locals: BTreeMap<String, Local>,
    provided: BTreeSet<String>,
    subst: Substitution,
    parent_axes: body::Axes,
    secret_host_root: Option<(u32, bool)>,
    wrapped_root: Option<(u32, nodes::RootController)>,
    root_native_inputs: nodes::NativeInputs,
    node_properties: Option<nodes::NodeProperties>,
    secret_sink_node: Option<&'static str>,
    native_events: nodes::NativeEvents,
    catalog_control: Option<ControlId>,
    attached_component: Option<(u16, body::Axes)>,
}

impl Env {
    fn bind(&mut self, n: String, value: Expr) {
        if n != "_" {
            self.provided.remove(&n);
            self.locals.insert(
                n,
                Local {
                    value,
                    channel: None,
                    unbacked: false,
                    writable: false,
                },
            );
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scope {
    Component,
    Function,
    Const,
    Skin,
    Keyframes,
    Override,
    Token,
}

#[derive(Debug, Clone, Copy)]
struct Site {
    module: usize,
    owner: u16,
    scope: Scope,
    pseudo: bool,
}

impl Site {
    fn in_scope(self, scope: Scope) -> Self {
        Self { scope, ..self }
    }
    fn static_only(self) -> bool {
        !matches!(self.scope, Scope::Component | Scope::Function)
    }
    fn host_allowed(self) -> bool {
        self.scope == Scope::Component
    }
    fn with_pseudo(self) -> Self {
        Self {
            pseudo: true,
            ..self
        }
    }
}

#[derive(Debug)]
pub(crate) struct Owner {
    pub(crate) module: usize,
    pub(crate) kind: DagOwnerKind,
    pub(crate) name: String,
    pub(crate) node: SyntaxNode,
    pub(crate) entry_names: Vec<String>,
}

#[derive(Debug)]
pub(crate) struct ValueBinding {
    pub(crate) owner: u16,
    pub(crate) span: u32,
    end: u32,
    pub(crate) name: String,
    pub(crate) dag: u32,
    pub(crate) slot: Option<u16>,
}

#[derive(Debug)]
pub(crate) struct Survivor {
    pub(crate) owner: u16,
    pub(crate) stable_hash: u64,
    pub(crate) type_hash: u64,
    pub(crate) slot: u16,
}

#[derive(Debug, Default)]
pub(crate) struct Checked {
    pub(crate) types: Types,
    pub(crate) resources: Resources,
    pub(crate) tokens: TokenTables,
    pub(crate) owners: Vec<Owner>,
    pub(crate) bindings: Vec<ValueBinding>,
    pub(crate) component_calls: BTreeMap<(u16, u32), u16>,
    pub(crate) output_reads: BTreeMap<(u16, u32), BTreeMap<String, OutputRead>>,
    pub(crate) component_parameters: BTreeMap<(u16, u32), u16>,
    pub(crate) state_types: BTreeMap<(u16, u32), Ty>,
    pub(crate) loop_slots: BTreeMap<(u16, u32), [Option<u16>; 2]>,
    pub(crate) fill_arguments: BTreeMap<(u16, u32), (u16, u16)>,
    pub(crate) context_records: BTreeMap<(u16, u32), (u16, Option<u16>)>,
    pub(crate) choreography_states: BTreeMap<(u16, u32), Vec<u32>>,
    pub(crate) emit_targets: BTreeMap<(u16, u32), String>,
    pub(crate) event_bindings: BTreeMap<(u16, u32), EventBinding>,
    pub(crate) event_signatures: BTreeMap<(u16, u32), PortArguments>,
    pub(crate) named_emits: BTreeSet<(u16, u32)>,
    pub(crate) skin_ids: BTreeMap<(usize, u32), u32>,
    pub(crate) skin_luts: BTreeMap<u16, skin::SkinLut>,
    pub(crate) skin_spreads: BTreeMap<(u16, u32), u32>,
    pub(crate) survivors: Vec<Survivor>,
    pub(crate) dags: Vec<Dag>,
    pub(crate) secret_hosts: BTreeSet<(u16, u32)>,
    pub(crate) host_slot_nodes: BTreeMap<(u16, u32), String>,
    pub(crate) bus: HostBus,
    pub(crate) admission: StaticAdmissionSummary,
    pub(crate) structure: Structure,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct OutputRead {
    pub(crate) slot: u16,
    pub(crate) ty: Ty,
}

pub(crate) struct CheckOutput {
    pub(crate) checked: Checked,
    pub(crate) diagnostics: Vec<CompilerDiagnostic>,
    pub(crate) usage: Vec<ManifestUsageReport>,
    pub(crate) component_contracts: ComponentContracts,
}

struct Checker<'a> {
    program: &'a LinkedProgram,
    fs: &'a dyn PackageFs,
    profile: &'a MountProfile,
    catalogs: &'a PackageCatalogs,
    role: PackageRole,
    active_modules: Vec<usize>,
    checked: Checked,
    usage: Vec<ManifestUsageReport>,
    diagnostics: Vec<CompilerDiagnostic>,
    globals: BTreeMap<(usize, u32), Expr>,
    immutable_values: BTreeMap<u16, u32>,
    active_values: BTreeSet<(usize, u32)>,
    components: BTreeMap<ComponentSpecialization, u16>,
    native_node_inputs: BTreeMap<(u16, u32), nodes::NativeInputs>,
    secret_layout_requirements: BTreeMap<u16, (bool, bool)>,
    events: BTreeMap<(u16, String), PortArguments>,
    slots: BTreeMap<(u16, String), SlotSignature>,
    contexts: BTreeMap<(usize, u32), u16>,
    active_components: BTreeSet<(usize, u32)>,
    token_eval: Option<tokens::TokenEval>,
    token_active: BTreeSet<(usize, u32, String)>,
    next_param: u16,
    next_state: u16,
    next_context: u16,
}

type ComponentSpecialization = (
    usize,
    u32,
    Vec<Ty>,
    Option<nodes::RootController>,
    nodes::NativeInputs,
);
type PortArguments<T = Ty> = Vec<(Option<String>, T)>;

#[derive(Debug)]
pub(crate) struct EventBinding {
    pub(crate) field: u16,
    pub(crate) slot: u16,
    pub(crate) native_name: Option<String>,
}

struct SlotSignature {
    fields: PortArguments<Option<Ty>>,
    axes: body::Axes,
}

pub(crate) fn check(
    fs: &dyn PackageFs,
    program: &LinkedProgram,
    active_modules: Vec<usize>,
    role: PackageRole,
    profile: &MountProfile,
    catalogs: &PackageCatalogs,
    collect_contracts: bool,
) -> CheckOutput {
    let mut diagnostics = Vec::new();
    let structure = structure::check_structure(program, &mut diagnostics, collect_contracts);
    let mut checker = Checker::new(
        program,
        fs,
        profile,
        catalogs,
        role,
        active_modules,
        structure,
    );
    checker.diagnostics = diagnostics;
    checker.load_resources();
    checker.collect_tokens();
    checker.check_all();
    checker.check_library_dags();
    checker.check_output_cycles();
    checker.finish_resources();
    let component_contracts = checker.collect_component_contracts(collect_contracts);
    CheckOutput {
        checked: checker.checked,
        diagnostics: checker.diagnostics,
        usage: checker.usage,
        component_contracts,
    }
}

impl<'a> Checker<'a> {
    fn new(
        program: &'a LinkedProgram,
        fs: &'a dyn PackageFs,
        profile: &'a MountProfile,
        catalogs: &'a PackageCatalogs,
        role: PackageRole,
        active_modules: Vec<usize>,
        structure: Structure,
    ) -> Self {
        let skin_ids = active_modules
            .iter()
            .copied()
            .filter_map(|module| Some((module, &program.modules.get(module)?.ast)))
            .flat_map(|(module, ast)| {
                ast.skins()
                    .map(move |skin| (module, skin.syntax().range().start))
            })
            .enumerate()
            .filter_map(|(id, origin)| Some((origin, u32::try_from(id).ok()?)))
            .collect();
        Self {
            program,
            fs,
            profile,
            catalogs,
            role,
            active_modules,
            checked: Checked {
                skin_ids,
                structure,
                ..Checked::default()
            },
            usage: program
                .packages
                .iter()
                .map(|package| package.usage.clone())
                .collect(),
            diagnostics: Vec::new(),
            globals: BTreeMap::new(),
            immutable_values: BTreeMap::new(),
            active_values: BTreeSet::new(),
            components: BTreeMap::new(),
            native_node_inputs: BTreeMap::new(),
            secret_layout_requirements: BTreeMap::new(),
            events: BTreeMap::new(),
            slots: BTreeMap::new(),
            contexts: BTreeMap::new(),
            active_components: BTreeSet::new(),
            token_eval: None,
            token_active: BTreeSet::new(),
            next_param: 0,
            next_state: 0,
            next_context: 0,
        }
    }

    fn collect_component_contracts(&mut self, collect: bool) -> ComponentContracts {
        let mut contracts = std::mem::take(&mut self.checked.structure.component_contracts);
        if !collect
            || self
                .diagnostics
                .iter()
                .any(|d| d.severity == Severity::Error)
        {
            return contracts;
        }
        self.record_slot_contracts(&mut contracts, |_, owner| {
            ast::child::<ast::TypeParams>(&owner.node).is_none()
        });
        self.collect_generic_slot_contracts(&mut contracts);
        contracts
    }

    fn record_slot_contracts(
        &self,
        contracts: &mut ComponentContracts,
        include: impl Fn(u16, &Owner) -> bool,
    ) {
        for ((id, name), signature) in &self.slots {
            let Some(owner) = self
                .checked
                .owners
                .get(usize::from(*id))
                .filter(|owner| include(*id, owner))
            else {
                continue;
            };
            let fields = signature
                .fields
                .iter()
                .filter_map(|(name, ty)| {
                    Some(SlotField {
                        name: name.clone()?,
                        ty: ty.map_or_else(
                            || "<unresolved>".to_owned(),
                            |ty| self.checked.types.type_label(ty),
                        ),
                    })
                })
                .collect();
            contracts
                .entry(self.path(owner.module).to_owned())
                .or_default()
                .entry(owner.node.range().start)
                .or_default()
                .slots
                .insert(SlotContract {
                    name: name.clone(),
                    fields,
                });
        }
    }

    fn collect_generic_slot_contracts(&mut self, contracts: &mut ComponentContracts) {
        let declarations = self
            .active_modules
            .iter()
            .copied()
            .flat_map(|module| {
                self.program
                    .modules
                    .get(module)
                    .into_iter()
                    .flat_map(|source| source.ast.components())
                    .filter(|component| {
                        component.type_params().is_some()
                            && component
                                .syntax()
                                .descendants()
                                .any(|node| node.kind() == K::Slot)
                    })
                    .map(move |component| (module, component))
            })
            .collect::<Vec<_>>();
        if declarations.is_empty() {
            return;
        }
        let mut schema = Self::new(
            self.program,
            self.fs,
            self.profile,
            self.catalogs,
            self.role,
            self.active_modules.clone(),
            std::mem::take(&mut self.checked.structure),
        );
        schema.load_resources();
        schema.collect_tokens();
        schema.collect_externs();
        let owners: BTreeSet<_> = declarations
            .into_iter()
            .filter_map(|(module, component)| schema.check_generic_declaration(module, &component))
            .collect();
        schema.record_slot_contracts(contracts, |id, _| owners.contains(&id));
        self.checked.structure = schema.checked.structure;
    }

    fn check_library_dags(&mut self) {
        if self.role != PackageRole::Library
            || self
                .diagnostics
                .iter()
                .any(|d| d.severity == Severity::Error)
        {
            return;
        }
        let types = match self.checked.types.encode(BundleRole::App) {
            Ok(types) => types,
            Err(error) => {
                if let Some(package) = self.program.packages.get(self.program.root) {
                    self.diagnostics.push(CompilerDiagnostic::error(
                        error.diagnostic_code(),
                        crate::manifest_path(&package.root),
                        None,
                        format!("failed to encode library types: {error}"),
                    ));
                }
                return;
            }
        };
        let verify = |dag: &Dag| {
            crate::emit::dag::encode(
                std::slice::from_ref(dag),
                &types,
                BundleRole::App,
                self.profile.allow_mod_hdr_headroom,
            )
        };
        let limits = format!("{MAX_DAG_LEN} operations, {MAX_BRANCH_DEPTH} nested branches");
        for binding in &self.checked.bindings {
            let Some(dag) = self.checked.dags.get(binding.dag as usize) else {
                continue;
            };
            let Some(owner) = self.checked.owners.get(usize::from(binding.owner)) else {
                continue;
            };
            if let Err(error) = verify(dag) {
                self.diagnostics.push(CompilerDiagnostic::error(
                    "E611",
                    self.path(owner.module),
                    Some((binding.span, binding.end)),
                    format!(
                        "expression for `{}` cannot lower to an ABI v1 DAG ({limits}): {error}",
                        binding.name
                    ),
                ));
            }
        }
    }

    fn path(&self, module: usize) -> &str {
        self.program
            .modules
            .get(module)
            .map_or("", |m| m.path.as_str())
    }

    fn error(&mut self, site: Site, node: &SyntaxNode, code: &str, message: impl Into<String>) {
        self.diagnostics.push(CompilerDiagnostic::error(
            code,
            self.path(site.module),
            span(node),
            message,
        ));
    }

    fn lint(&mut self, site: Site, node: &SyntaxNode, rule: &str, message: impl Into<String>) {
        if let Some(lints) = self
            .program
            .modules
            .get(site.module)
            .and_then(|m| self.program.packages.get(m.package))
            .map(|p| &p.manifest.lints)
        {
            self.diagnostics.extend(CompilerDiagnostic::from_lint(
                lints,
                rule,
                self.path(site.module),
                span(node),
                message,
            ));
        }
    }

    fn type_result<T>(
        &mut self,
        result: Result<T, TypeError>,
        site: Site,
        node: &SyntaxNode,
    ) -> Option<T> {
        match result {
            Ok(value) => Some(value),
            Err(error) => {
                let message = match error {
                    TypeError::Unknown => "unknown type or invalid number of type arguments",
                    TypeError::NestedSecret => "a Secret cannot directly wrap another Secret",
                    TypeError::Cycle => "type alias or generic specialization is recursive",
                    TypeError::Capacity => "bundle local type capacity exceeded",
                };
                self.error(site, node, error.code(), message);
                None
            }
        }
    }

    fn ty(&mut self, site: Site, ast: &ast::TypeExpr, env: &Env) -> Option<Ty> {
        let result = self
            .checked
            .types
            .resolve(self.program, site.module, ast, &env.subst);
        let ty = self.type_result(result, site, ast.syntax())?;
        if self.role == PackageRole::Mod && self.checked.types.taint(ty) != Taint::Public {
            self.error(
                site,
                ast.syntax(),
                "E507",
                "secret-bearing types are forbidden in Mods",
            );
        }
        if self.checked.types.secret_inner(ty).is_some_and(|inner| {
            self.checked.types.get(inner).is_some_and(|nominal| {
                nominal.kind == NominalTypeKind::Struct && nominal.members.len() > 1
            })
        }) {
            self.lint(
                site,
                ast.syntax(),
                "overbroad_secret_struct",
                "declare Secret on individual fields when the other fields can stay public",
            );
        }
        Some(ty)
    }

    fn explicit_type_arguments(
        &mut self,
        site: Site,
        caller: &Env,
        callee: &ast::Name,
        parameters: &[String],
    ) -> Option<Substitution> {
        let Some(args) = callee
            .turbofishes()
            .next()
            .and_then(|fish| fish.arguments())
        else {
            return Some(Substitution::new());
        };
        if args.types().count() != parameters.len() {
            self.error(
                site,
                args.syntax(),
                "E201",
                "incorrect number of type arguments",
            );
            return None;
        }
        parameters
            .iter()
            .zip(args.types())
            .map(|(name, arg)| self.ty(site, &arg, caller).map(|ty| (name.clone(), ty)))
            .collect()
    }

    fn add_owner(&mut self, site: Site, syntax: &SyntaxNode, n: String) -> Option<Site> {
        let owner = u16::try_from(self.checked.owners.len()).ok();
        let Some(owner) = owner else {
            self.error(site, syntax, "W603", "too many expression owners");
            return None;
        };
        let kind = match (self.role, site.scope) {
            (PackageRole::Mod, Scope::Override) => DagOwnerKind::ModOverride,
            (PackageRole::Mod, _) => DagOwnerKind::ModSkin,
            (_, Scope::Skin | Scope::Keyframes | Scope::Token) => DagOwnerKind::AppSkin,
            _ => DagOwnerKind::AppComponent,
        };
        self.checked.owners.push(Owner {
            module: site.module,
            kind,
            name: n,
            node: syntax.clone(),
            entry_names: Vec::new(),
        });
        Some(Site { owner, ..site })
    }

    fn emit_style_value(&mut self, site: Site, node: &SyntaxNode, name: &str, value: Expr) {
        if name != "transform" {
            self.emit_value(site, node, name, value, None);
            return;
        }
        let Some(fields) = self
            .checked
            .types
            .get(value.ty)
            .filter(|ty| ty.kind == NominalTypeKind::Struct && !types::optional(value.ty))
            .map(|ty| ty.members.clone())
        else {
            self.error(site, node, "E205", "transform requires a non-null record");
            return;
        };
        for (index, (field, ty)) in fields.into_iter().enumerate() {
            let valid = match field.as_str() {
                "x" | "y" => ty == TY_LENGTH_ID,
                "rotate" => ty == TY_ANGLE_ID,
                "scale" | "scale_x" | "scale_y" => ty == TY_NUMBER_ID,
                "pivot" => self.checked.types.get(ty).is_some_and(|tuple| {
                    !types::optional(ty)
                        && tuple.kind == NominalTypeKind::Tuple
                        && tuple.members.len() == 2
                        && tuple
                            .members
                            .iter()
                            .all(|(_, ty)| matches!(*ty, TY_INT_ID | TY_NUMBER_ID | TY_RATIO_ID))
                }),
                _ => false,
            };
            if !valid {
                self.error(
                    site,
                    node,
                    "E205",
                    format!("invalid transform field `{field}`"),
                );
                return;
            }
            let Ok(index) = u16::try_from(index) else {
                return;
            };
            let expression = match &value.kind {
                ExprKind::Composite { slots } => slots
                    .iter()
                    .find_map(|(slot, value)| (*slot == index).then(|| value.clone())),
                _ => Some(Expr {
                    ty,
                    kind: ExprKind::Field {
                        receiver: Box::new(value.clone()),
                        index,
                        optional: false,
                    },
                }),
            };
            if let Some(expression) = expression {
                self.emit_value(site, node, &field, expression, None);
            }
        }
    }

    fn emit_value(
        &mut self,
        site: Site,
        node: &SyntaxNode,
        name: &str,
        expr: Expr,
        slot: Option<u16>,
    ) {
        let Some(owner) = self.checked.owners.get(usize::from(site.owner)) else {
            return;
        };
        if self
            .diagnostics
            .iter()
            .any(|d| d.severity == Severity::Error)
        {
            return;
        }
        let Ok(dag) = u32::try_from(self.checked.dags.len()) else {
            self.error(site, node, "W603", "too many expression DAGs");
            return;
        };
        self.checked.dags.push(Dag {
            owner: owner.kind,
            owner_id: site.owner,
            root: expr,
        });
        if let Some(slot) = slot
            && matches!(node.kind(), K::Let | K::Computed | K::Out)
        {
            self.immutable_values.insert(slot, dag);
        }
        self.checked.bindings.push(ValueBinding {
            owner: site.owner,
            span: node.range().start,
            end: node.range().start + node.text().trim_end().len() as u32,
            name: name.to_owned(),
            dag,
            slot,
        });
    }

    fn alloc_slot(&mut self, site: Site, node: &SyntaxNode, opcode: u8) -> Option<u16> {
        let counter = match opcode {
            OP_LOAD_PARAM => &mut self.next_param,
            OP_LOAD_CONTEXT => &mut self.next_context,
            _ => &mut self.next_state,
        };
        let id = *counter;
        if let Some(next) = id.checked_add(1) {
            *counter = next;
            Some(id)
        } else {
            self.error(site, node, "W603", "too many expression source slots");
            None
        }
    }

    fn public(
        &mut self,
        site: Site,
        node: &SyntaxNode,
        value: &Expr,
        sink: &str,
        deep: bool,
    ) -> bool {
        let taint = self.checked.types.taint(value.ty);
        if taint == Taint::OuterSecret || (deep && taint == Taint::ContainsSecret) {
            self.error(
                site,
                node,
                "E501",
                format!("a secret value cannot flow into {sink}"),
            );
            false
        } else {
            true
        }
    }
}
