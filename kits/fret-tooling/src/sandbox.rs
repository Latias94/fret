//! Static authored-source admission checks for `fret check --sandbox`.

use fret_data::{
    SandboxPolicy, SandboxTags, UiBlueprint, patch::CustomTagSpec, schema::BUILTIN_TAGS,
};
use fret_syntax::{
    SyntaxKind as K, SyntaxNode,
    ast::{self, AstNode},
};

use crate::{ByteSpan, Diagnostic, RelatedSpan, Source, catalog, semantic::bytes};

/// Counts authored nodes, skins and potential blur requests in the verified source graph.
/// Each linked source contributes once, regardless of the number of imports that reference it.
pub fn preflight(
    blueprint: &UiBlueprint,
    tags: &[CustomTagSpec],
    policy: &SandboxPolicy,
    uri: &str,
) -> Vec<Diagnostic> {
    let sources = blueprint.source_snapshots.iter().filter_map(|snapshot| {
        let text = std::str::from_utf8(snapshot.bytes()).ok()?;
        Some(Source::new(
            snapshot.uri().map_or(uri, |uri| uri.as_str()),
            text,
        ))
    });
    preflight_sources(sources, tags, policy)
}

/// Applies the same policy to manifest-backed sources with their physical URIs.
pub fn preflight_sources(
    sources: impl IntoIterator<Item = Source>,
    tags: &[CustomTagSpec],
    policy: &SandboxPolicy,
) -> Vec<Diagnostic> {
    let mut diagnostics = Vec::new();
    let mut modules = Vec::new();
    for source in sources {
        let parsed = fret_syntax::parse(source.text());
        let root = parsed.root();
        let mut counts = [Count::default(); 3];
        for node in root.descendants() {
            let span = bytes(node.range());
            match node.kind() {
                K::Node => {
                    counts[0].add(span);
                    if let Some(name) = ast::child::<ast::Name>(&node).and_then(|name| {
                        name.segments().next().map(|token| token.text().to_owned())
                    }) && let Some(tag) = BUILTIN_TAGS.iter().find(|tag| tag.tag == name)
                    {
                        require(
                            &mut diagnostics,
                            &source,
                            span,
                            policy,
                            tag.sandbox_tag,
                            &name,
                        );
                    }
                }
                K::Skin | K::WhenBlock => counts[1].add(span),
                K::Actual | K::Property if key(&node).as_deref() == Some("backdrop_blur") => {
                    // Count any expression that could request a blur.
                    if !ast::child::<ast::Expr>(&node).is_some_and(|expr| {
                        matches!(expr.syntax().text().trim(), "0" | "0px" | "0dp")
                    }) {
                        counts[2].add(span);
                    }
                }
                K::WrapsClause => {
                    if let Some(controller) = ast::child::<ast::Name>(&node) {
                        let segments: Vec<_> = controller.segments().collect();
                        if let [namespace, key] = segments.as_slice()
                            && namespace.text() == "headless"
                        {
                            let name = key.text();
                            let tag = tags.iter().find(|tag| {
                                catalog::runtime_controller_key(tag.tag).eq_ignore_ascii_case(name)
                            });
                            require(
                                &mut diagnostics,
                                &source,
                                span,
                                policy,
                                tag.map_or(SandboxTags::NONE, |tag| tag.sandbox_tag),
                                name,
                            );
                        }
                    }
                }
                K::Directive | K::DirectiveAttachment
                    if node.text().trim_start().starts_with("@material(") =>
                {
                    require(
                        &mut diagnostics,
                        &source,
                        span,
                        policy,
                        SandboxTags::CUSTOM,
                        "material",
                    );
                }
                _ => {}
            }
        }
        modules.push((source, counts));
    }
    for (index, (name, code, limit)) in [
        ("node", "E070_SANDBOX_NODES", policy.limits.max_nodes),
        (
            "skin rule",
            "E071_SANDBOX_RULES",
            policy.limits.max_style_rules,
        ),
        (
            "backdrop blur",
            "E072_SANDBOX_BLURS",
            policy.limits.gpu.max_backdrop_blurs as usize,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        diagnostics.extend(quota(&modules, index, name, code, limit));
    }
    diagnostics
}

fn key(node: &SyntaxNode) -> Option<String> {
    let key = ast::child::<ast::SurfaceKey>(node)?;
    Some(key.syntax().text().trim().to_owned())
}

#[derive(Clone, Copy, Default)]
struct Count {
    total: usize,
    first: ByteSpan,
}

impl Count {
    fn add(&mut self, span: ByteSpan) {
        if self.total == 0 {
            self.first = span;
        }
        self.total = self.total.saturating_add(1);
    }
}

fn require(
    diagnostics: &mut Vec<Diagnostic>,
    source: &Source,
    span: ByteSpan,
    policy: &SandboxPolicy,
    tag: SandboxTags,
    name: &str,
) {
    if tag == SandboxTags::NONE || policy.allowed_tags | tag != policy.allowed_tags {
        diagnostics.push(Diagnostic::at_source(
            source,
            span,
            "E073_SANDBOX_CAPABILITY",
            format!("`{name}` is not allowed by the sandbox policy"),
        ));
    }
}

fn quota(
    modules: &[(Source, [Count; 3])],
    index: usize,
    name: &str,
    code: &'static str,
    limit: usize,
) -> Option<Diagnostic> {
    let mut counts: Vec<_> = modules
        .iter()
        .filter_map(|(source, counts)| {
            let count = counts[index];
            (count.total != 0).then_some((source, count))
        })
        .collect();
    let total = counts.iter().fold(0usize, |total, (_, count)| {
        total.saturating_add(count.total)
    });
    if total <= limit {
        return None;
    }
    counts.sort_by_key(|(source, count)| (std::cmp::Reverse(count.total), source.uri()));
    let (source, count) = counts[0];
    let mut diagnostic = Diagnostic::at_source(
        source,
        count.first,
        code,
        format!("sandbox {name} limit of {limit} exceeded ({total})"),
    );
    diagnostic
        .related_spans
        .extend(
            counts
                .into_iter()
                .take(3)
                .map(|(source, count)| RelatedSpan {
                    uri: source.uri().to_owned(),
                    span: count.first,
                    message: format!("{} authored {name} contributions", count.total),
                }),
        );
    Some(diagnostic)
}
