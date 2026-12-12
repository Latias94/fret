use std::collections::{BTreeMap, BTreeSet};

use fret_data::{
    UiBlueprint,
    asset::{AssetBytes, AssetProvider, AssetRef, AssetStatus, AssetUri},
    blueprint::SourceSpan,
};
use fret_syntax::{
    BuiltinDirective, SyntaxKind, TextRange,
    ast::{self, AstNode},
};

use super::{Result, hud::SHADER};

const ATLAS_ENTRY: &str = "assets/hud_atlas.png";

// This package admits one image. Its bundle-local ID is independent of the GPU texture ID.
pub(super) const ATLAS_IMAGE: u64 = 0;

#[derive(Clone)]
pub(super) struct HudBlueprint {
    pub source: UiBlueprint,
    pub cooldown_material: Option<SourceSpan>,
}

struct SourceRevision {
    rev: u64,
    bytes: AssetBytes,
    imports: Vec<AssetUri>,
    cooldown_material: Option<TextRange>,
}

impl SourceRevision {
    fn new(uri: &AssetUri, rev: u64, bytes: AssetBytes) -> Result<Self> {
        let parsed = fret_syntax::parse_bytes(bytes.as_ref())
            .map_err(|error| format!("{uri}: {}", error.message))?;
        let module = ast::Module::cast(parsed.root()).ok_or("expected a Fret module")?;
        let mut imports = Vec::new();
        for item in module.items().filter(|item| {
            matches!(
                item.syntax().kind(),
                SyntaxKind::Import | SyntaxKind::Reexport
            )
        }) {
            let token = ast::token(item.syntax(), SyntaxKind::String)
                .or_else(|| ast::token(item.syntax(), SyntaxKind::Raw));
            if let Some(path) =
                token.and_then(|token| fret_syntax::decode_string_literal(token.text()))
            {
                let dependency = uri.resolve(&AssetRef::new(&path)?)?;
                if dependency.scheme().is_some() || dependency.package_id().is_some() {
                    return Err(format!(
                        "HUD source imports must be relative to the package: {path}"
                    )
                    .into());
                }
                imports.push(dependency);
            }
        }
        Ok(Self {
            rev,
            bytes,
            imports,
            cooldown_material: cooldown_material(uri, module.syntax())?,
        })
    }
}

fn cooldown_material(
    uri: &AssetUri,
    source: &fret_syntax::SyntaxNode,
) -> Result<Option<TextRange>> {
    let literal = |expr: ast::Expr| {
        let value = ast::LiteralExpr::cast(expr.syntax().clone())?.value()?;
        fret_syntax::decode_string_literal(value.text())
    };
    let mut site = None;
    for directive in source
        .descendants()
        .filter_map(ast::DirectiveAttachment::cast)
    {
        if directive.builtin() != Some(BuiltinDirective::Material) {
            continue;
        }
        let payload = directive.payload().ok_or("missing HUD material name")?;
        let mut arguments = payload.arguments();
        let name = arguments
            .next()
            .and_then(|arg| arg.value())
            .and_then(literal);
        if name.as_deref() != Some(SHADER) {
            return Err(format!(
                "{uri}: HUD material `{}` is unavailable",
                name.as_deref().unwrap_or("<expression>")
            )
            .into());
        }
        let node = directive
            .syntax()
            .parent()
            .cloned()
            .and_then(ast::Node::cast);
        let key = node
            .as_ref()
            .and_then(|node| {
                node.actuals()?.arguments().find_map(|arg| {
                    (arg.key()?.identifier()?.text() == "key")
                        .then(|| arg.binding()?.expression())
                        .flatten()
                })
            })
            .and_then(literal);
        if key.as_deref() != Some("cooldown") || arguments.next().is_some() || site.is_some() {
            return Err(format!(
                "{uri}: {SHADER} requires one keyed cooldown node and host-supplied parameters"
            )
            .into());
        }
        site = node.map(|node| node.syntax().range());
    }
    Ok(site)
}

pub(super) struct BlueprintSources {
    root: AssetUri,
    snapshots: BTreeMap<AssetUri, SourceRevision>,
    mounted: BTreeSet<AssetUri>,
    candidate: BTreeSet<AssetUri>,
    compiled: Option<CompiledCandidate>,
}

struct CompiledCandidate {
    revisions: Vec<(AssetUri, u64)>,
    atlas: Option<AssetBytes>,
    blueprint: HudBlueprint,
}

impl BlueprintSources {
    pub(super) fn new(root: AssetUri) -> Self {
        Self {
            root,
            snapshots: BTreeMap::new(),
            mounted: BTreeSet::new(),
            candidate: BTreeSet::new(),
            compiled: None,
        }
    }

    pub(super) fn load(
        &mut self,
        assets: &mut dyn AssetProvider,
        atlas: Option<&AssetBytes>,
    ) -> Result<Option<HudBlueprint>> {
        let mut attempted = BTreeSet::new();
        let result = self.compile(assets, atlas, &mut attempted);
        for uri in self.candidate.difference(&attempted) {
            if !self.mounted.contains(uri) {
                assets.release(uri);
                self.snapshots.remove(uri);
            }
        }
        self.candidate = attempted;
        result
    }

    fn compile(
        &mut self,
        assets: &mut dyn AssetProvider,
        atlas: Option<&AssetBytes>,
        attempted: &mut BTreeSet<AssetUri>,
    ) -> Result<Option<HudBlueprint>> {
        let mut pending = vec![self.root.clone()];
        let mut ready = true;
        while let Some(uri) = pending.pop() {
            if !attempted.insert(uri.clone()) {
                continue;
            }
            if attempted.len() > 256 {
                return Err("HUD source file limit exceeded".into());
            }
            match assets.fetch(uri.as_str()) {
                AssetStatus::Ready { bytes, rev } => {
                    if self
                        .snapshots
                        .get(&uri)
                        .is_none_or(|snapshot| snapshot.rev != rev)
                    {
                        let snapshot = SourceRevision::new(&uri, rev, bytes)?;
                        self.snapshots.insert(uri.clone(), snapshot);
                    }
                    pending.extend(self.snapshots[&uri].imports.iter().rev().cloned());
                }
                AssetStatus::Pending | AssetStatus::NotFound => ready = false,
                AssetStatus::Error(error) => return Err(format!("{uri}: {error}").into()),
            }
        }
        if !ready {
            return Ok(None);
        }
        let revisions = attempted
            .iter()
            .map(|uri| (uri.clone(), self.snapshots[uri].rev))
            .collect::<Vec<_>>();
        if let Some(compiled) = &self.compiled
            && compiled.revisions == revisions
            && compiled.atlas.as_ref().map(AsRef::as_ref) == atlas.map(AsRef::as_ref)
        {
            return Ok(Some(compiled.blueprint.clone()));
        }
        let mut manifest = format!(
            "[package]\nname = 'live_hud'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/{}'\n",
            self.root.rel_path(),
        );
        let mut files = Vec::with_capacity(attempted.len() + 2);
        if let Some(atlas) = atlas {
            use std::fmt::Write;
            writeln!(manifest, "[assets]\ninclude = ['{ATLAS_ENTRY}']")?;
            files.push((ATLAS_ENTRY.into(), atlas.as_ref().to_vec()));
        }
        files.push(("fret.toml".into(), manifest.into_bytes()));
        let mut cooldown_material = None;
        for (file_id, uri) in attempted.iter().enumerate() {
            let snapshot = &self.snapshots[uri];
            if let Some(range) = snapshot.cooldown_material {
                if cooldown_material.is_some() {
                    return Err("the HUD package declares more than one cooldown material".into());
                }
                cooldown_material = Some(SourceSpan {
                    file_id: file_id as u32,
                    start: range.start as usize,
                    len: range.len() as usize,
                });
            }
            files.push((
                format!("src/{}", uri.rel_path()),
                snapshot.bytes.as_ref().to_vec(),
            ));
        }
        let source = UiBlueprint::from_package_files("", files)?;
        let blueprint = HudBlueprint {
            source,
            cooldown_material,
        };
        self.compiled = Some(CompiledCandidate {
            revisions,
            atlas: atlas.cloned(),
            blueprint: blueprint.clone(),
        });
        Ok(Some(blueprint))
    }

    pub(super) fn contains(&self, uri: &AssetUri) -> bool {
        self.mounted.contains(uri) || self.candidate.contains(uri)
    }

    pub(super) fn mounted_uris(&self) -> impl Iterator<Item = &AssetUri> {
        self.mounted.iter()
    }

    pub(super) fn commit(&mut self, assets: &mut dyn AssetProvider) {
        for uri in self.mounted.difference(&self.candidate) {
            assets.release(uri);
            self.snapshots.remove(uri);
        }
        self.mounted = std::mem::take(&mut self.candidate);
    }
}
