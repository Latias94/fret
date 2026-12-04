use std::{borrow::Cow, collections::BTreeSet, error::Error};

use fret_data::asset::{AssetRef, AssetUri, PackageRoots};
use fret_syntax::{
    SyntaxKind as K, SyntaxNode,
    ast::{self, AstNode, Expr, Property, SurfaceKey},
};

pub fn asset_kind(relative: &str, cue: bool) -> &'static str {
    let extension = relative.rsplit_once('.').map(|(_, extension)| extension);
    match extension {
        Some("fret") => "Blueprint",
        Some("ftl") => "Localization",
        _ if cue || relative.starts_with("cues/") => "Cue",
        Some("ogg" | "wav" | "mp3" | "flac" | "cue") => "Cue",
        Some("atlas") => "Atlas",
        Some("json") if relative.ends_with(".atlas.json") || relative.ends_with("_atlas.json") => {
            "Atlas"
        }
        Some("png" | "jpeg" | "jpg" | "webp" | "svg") => "Sprite",
        _ => "Other",
    }
}

fn cue_expression(node: SyntaxNode) -> Option<Expr> {
    match node.kind() {
        K::MotionCue => ast::child(&node),
        K::DirectiveAttachment | K::StandaloneLeaf
            if ast::child::<SurfaceKey>(&node)?.syntax().text() == "cue" =>
        {
            let payload = ast::child::<ast::DirectivePayload>(&node)?;
            ast::child(payload.syntax())
        }
        K::Property => {
            let property = Property::cast(node)?;
            property
                .key()?
                .syntax()
                .text()
                .starts_with("cue-")
                .then_some(())?;
            property.binding()?.expression()
        }
        _ => None,
    }
}

// Decode a complete string token from the recovered expression.
fn string_literal(text: &str, kind: K) -> Option<Cow<'_, str>> {
    if kind == K::Raw {
        let (prefix, inner) = text.split_once('"')?;
        return Some(Cow::Borrowed(
            inner
                .strip_suffix(prefix.strip_prefix('r')?)?
                .strip_suffix('"')?,
        ));
    }
    let mut text = text.strip_prefix('"')?.strip_suffix('"')?;
    if !text.contains('\\') {
        return Some(Cow::Borrowed(text));
    }
    let mut decoded = String::with_capacity(text.len());
    while let Some((prefix, escape)) = text.split_once('\\') {
        decoded.push_str(prefix);
        let mut chars = escape.chars();
        let escape = chars.next()?;
        text = chars.as_str();
        decoded.push(match escape {
            '"' | '\\' => escape,
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            'u' => {
                let (scalar, rest) = text.strip_prefix('{')?.split_once('}')?;
                text = rest;
                char::from_u32(u32::from_str_radix(scalar, 16).ok()?)?
            }
            _ => return None,
        });
    }
    decoded.push_str(text);
    Some(Cow::Owned(decoded))
}

pub fn record_document_cues(
    bytes: &[u8],
    document: &AssetUri,
    roots: &PackageRoots,
    cues: &mut BTreeSet<AssetUri>,
) -> Result<(), Box<dyn Error>> {
    let syntax_error = |diagnostic: &fret_syntax::Diagnostic| {
        format!("{} at byte {}", diagnostic.message, diagnostic.range.start)
    };
    let parsed = fret_syntax::parse_bytes(bytes).map_err(|error| syntax_error(&error))?;
    // Packaging extracts metadata from the recovered tree. Strict checks happen
    // when the document is checked or loaded.
    for mut expression in parsed.root().descendants().filter_map(cue_expression) {
        while expression.syntax().kind() == K::ParenExpr {
            let Some(inner) = ast::child(expression.syntax()) else {
                break;
            };
            expression = inner;
        }
        if expression.syntax().kind() != K::LiteralExpr {
            continue;
        }
        let token = ast::token(expression.syntax(), K::String)
            .or_else(|| ast::token(expression.syntax(), K::Raw));
        if let Some(name) = token
            .as_ref()
            .and_then(|token| string_literal(token.text(), token.kind()))
        {
            cues.insert(roots.resolve_ref(document, &AssetRef::new(name.as_ref())?)?);
        }
    }
    Ok(())
}
