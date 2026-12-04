use std::{collections::BTreeSet, error::Error};

use fret_data::asset::{AssetRef, AssetUri, PackageRoots};
use fret_data::{BlueprintNode, parse_native_blueprint};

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

fn record_cues(
    nodes: &[BlueprintNode],
    document: &AssetUri,
    roots: &PackageRoots,
    cues: &mut BTreeSet<AssetUri>,
) -> Result<(), Box<dyn Error>> {
    for node in nodes {
        let cue_argument = (node.tag == "cue" || node.tag.starts_with("cue-"))
            .then(|| node.arg(0))
            .flatten();
        let cue_props = node.entries.iter().filter(|entry| {
            entry
                .name
                .as_deref()
                .is_some_and(|name| name.starts_with("cue-"))
        });
        for name in cue_argument
            .into_iter()
            .chain(cue_props)
            .filter_map(|entry| entry.as_str())
        {
            cues.insert(roots.resolve_ref(document, &AssetRef::new(name)?)?);
        }
        record_cues(&node.children, document, roots, cues)?;
    }
    Ok(())
}

pub fn record_document_cues(
    bytes: &[u8],
    document: &AssetUri,
    roots: &PackageRoots,
    cues: &mut BTreeSet<AssetUri>,
) -> Result<(), Box<dyn Error>> {
    let blueprint = parse_native_blueprint(std::str::from_utf8(bytes)?)?;
    record_cues(&blueprint.declarations, document, roots, cues)
}
