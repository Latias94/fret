use std::sync::Arc;

use fret_data::{
    BlueprintError, SandboxPolicy, UiBlueprint, ValidationIssue,
    asset::{
        AssetBytes, AssetUri, CompositeAssetProvider, LoadOutcome, MemoryAssetProvider,
        load_blueprint_with_policy,
    },
};
use fret_syntax::{ParseLimits, SyntaxElement, SyntaxKind as Kind, SyntaxNode};
use fret_ui_assets::BuiltinAssetProvider;
use serde::Serialize;

const ENTRY: &str = "demo.fret";

pub(crate) const PARSE_LIMITS: ParseLimits = ParseLimits {
    max_bytes: 256 * 1024,
    max_depth: 64,
    max_errors: 32,
};

#[derive(Serialize)]
pub(crate) struct Diagnostic {
    start: usize,
    end: usize,
    file: Option<String>,
    code: String,
    message: String,
}

impl From<BlueprintError> for Diagnostic {
    fn from(error: BlueprintError) -> Self {
        let file = error.diagnostics.first().and_then(|d| d.uri.as_deref());
        Self {
            start: error.span.start,
            end: error.span.start + error.span.len,
            file: file.filter(|uri| *uri != ENTRY).map(str::to_owned),
            code: "Blueprint".into(),
            message: error.message,
        }
    }
}

impl From<ValidationIssue> for Diagnostic {
    fn from(issue: ValidationIssue) -> Self {
        Self {
            start: issue.span.start,
            end: issue.span.start + issue.span.len,
            file: None,
            code: format!("{:?}", issue.kind),
            message: issue.message,
        }
    }
}

#[derive(Serialize)]
pub(crate) struct Highlight {
    start: u32,
    end: u32,
    class: &'static str,
}

pub(crate) fn read(
    code: &str,
    policy: &SandboxPolicy,
    highlights: &mut Vec<Highlight>,
    highlight: bool,
) -> Result<UiBlueprint, Vec<Diagnostic>> {
    let parsed = fret_syntax::parse_with_limits(code, PARSE_LIMITS);
    if highlight {
        syntax_colors(&parsed.root(), highlights);
    }
    if !parsed.is_ok() {
        return Err(parsed
            .diagnostics()
            .iter()
            .map(|d| Diagnostic {
                start: d.range.start as usize,
                end: d.range.end as usize,
                file: None,
                code: format!("{:?}", d.code),
                message: d.message.clone(),
            })
            .collect());
    }
    let blueprint = || -> Result<_, BlueprintError> {
        let invalid_asset = |error: &dyn std::error::Error| {
            BlueprintError::new(Default::default(), error.to_string())
        };
        let mut memory = MemoryAssetProvider::default();
        memory
            .insert(ENTRY, AssetBytes::Shared(Arc::from(code.as_bytes())))
            .map_err(|error| invalid_asset(&error))?;
        let mut provider = CompositeAssetProvider::new(memory, BuiltinAssetProvider::new())
            .map_err(|error| invalid_asset(&error))?;
        let uri = AssetUri::new(ENTRY).map_err(|error| invalid_asset(&error))?;
        match load_blueprint_with_policy(&mut provider, &uri, policy)? {
            LoadOutcome::Ready(blueprint) => Ok(blueprint),
            _ => Err(BlueprintError::new(
                Default::default(),
                "Asset load pending",
            )),
        }
    };
    blueprint().map_err(|error| vec![error.into()])
}

pub(crate) fn grant_assets(policy: &mut SandboxPolicy) {
    policy.allow_asset(ENTRY);
    for package in [
        "@fret_ui/app",
        "@fret_ui/studio",
        "@fret_ui/icons",
        "@fret_ui/game",
        "@fret_ui/hud_recipes",
        "@fret_ui/stories",
    ] {
        policy
            .allow_asset(format!("{package}/fret.toml"))
            .allow_asset_prefix(format!("{package}/src"));
    }
    for path in [
        "@fret_ui/app/cues",
        "@fret_ui/app/fonts",
        "@fret_ui/app/locales",
        "@fret_ui/studio/locales",
        "@fret_ui/icons/assets",
        "@fret_ui/stories/assets",
    ] {
        policy.allow_asset_prefix(path);
    }
}

fn syntax_colors(node: &SyntaxNode, output: &mut Vec<Highlight>) {
    for element in node.children_with_tokens() {
        match element {
            SyntaxElement::Node(child) => syntax_colors(&child, output),
            SyntaxElement::Token(token) => {
                let class = match token.kind() {
                    Kind::LineComment | Kind::DocComment | Kind::BlockComment => "comment",
                    Kind::String
                    | Kind::Raw
                    | Kind::FmtOpen
                    | Kind::FmtClose
                    | Kind::FmtText
                    | Kind::FmtEscape => "string",
                    Kind::Color | Kind::NumCandidate | Kind::FmtPrecision => "literal",
                    Kind::At
                    | Kind::Amp
                    | Kind::Bind
                    | Kind::BindForward
                    | Kind::Arrow
                    | Kind::ThinArrow
                    | Kind::Dollar
                    | Kind::ColonColon
                    | Kind::QuestionDot
                    | Kind::Coalesce
                    | Kind::InterpOpen
                    | Kind::InterpClose => "operator",
                    Kind::Ident => match node.kind() {
                        Kind::Name
                        | Kind::TypeExpr
                        | Kind::Ref
                        | Kind::SelectorName
                        | Kind::TokenPath
                        | Kind::DotEnum => "name",
                        Kind::SurfaceKey => match node.parent().map(SyntaxNode::kind) {
                            Some(
                                Kind::Directive | Kind::DirectiveAttachment | Kind::DeclSuffix,
                            ) => "keyword",
                            Some(Kind::TokenPath | Kind::PartSpec | Kind::Policy) => "name",
                            _ => "property",
                        },
                        Kind::TokenKey | Kind::TrackField => "property",
                        Kind::LiteralExpr => "literal",
                        Kind::NameExpr => continue,
                        _ => "keyword",
                    },
                    _ => continue,
                };
                let range = token.range();
                output.push(Highlight {
                    start: range.start,
                    end: range.end,
                    class,
                });
            }
        }
    }
}
