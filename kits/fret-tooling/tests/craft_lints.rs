use std::{collections::BTreeSet, fs, path::Path, sync::Arc};

use fret_data::{
    asset::{AssetBytes, AssetUri, LoadOutcome, MemoryAssetProvider, PackageRoots, load_blueprint},
    parse_blueprint,
    patch::CustomTagSpec,
    schema::{PropSpec, PropType},
};
use fret_tooling::{Diagnostic, Severity, check_blueprint, standard_tags};

const DESCENDER: &str = "W130_DESCENDER_SELF_CLIP";
const ROW_TEXT: &str = "W131_ROW_TEXT_MIN_WIDTH";
const SCROLL_HEIGHT: &str = "W132_VERTICAL_SCROLL_CHILD_HEIGHT";
const CHROME: &str = "W133_FIXED_CHROME_FLEX_SHRINK";
const IMPORT: &str = "W134_UNUSED_IMPORT";
const STYLE: &str = "W135_DEAD_PRIVATE_STYLE";
const STATE_CONFLICT: &str = "W150_STATE_INDICATOR_OVERRIDE";

fn check_source(source: &str) -> Vec<Diagnostic> {
    let blueprint = parse_blueprint(source).unwrap();
    let (module, diagnostics) = check_blueprint(
        &blueprint,
        &mut MemoryAssetProvider::default(),
        &standard_tags(),
    );
    assert!(module.is_some(), "{diagnostics:?}");
    assert!(
        diagnostics
            .iter()
            .all(|item| item.severity == Severity::Warning),
        "{diagnostics:?}"
    );
    diagnostics
}

fn check_assets(
    provider: &mut MemoryAssetProvider,
    uri: &str,
    tags: &[CustomTagSpec],
) -> Vec<Diagnostic> {
    let LoadOutcome::Ready(blueprint) = load_blueprint(provider, &AssetUri::new(uri).unwrap())
        .unwrap_or_else(|error| panic!("{uri}: {error}"))
    else {
        panic!("{uri} should be ready");
    };
    let (module, diagnostics) = check_blueprint(&blueprint, provider, tags);
    assert!(module.is_some(), "{uri}: {diagnostics:?}");
    diagnostics
}

fn warnings<'a>(diagnostics: &'a [Diagnostic], code: &str) -> Vec<&'a Diagnostic> {
    diagnostics
        .iter()
        .filter(|item| item.severity == Severity::Warning && item.code == code)
        .collect()
}

#[test]
fn descender_clip_requires_all_three_winning_properties() {
    let source = r#"@fret(1)
style (.clipped) { text-box-trim: "cap-alphabetic"; clip-children: true; height: 100% }
template Main {
    row {
        min-height: 28px
        text("png") { class: "clipped" }
        text_input { class: "clipped" }
        text("no clipping") { class: "clipped"; clip-children: false }
        text("stretched") { class: "clipped"; height: auto; align-self: "stretch" }
        text("no trim") { class: "clipped"; text-box-trim: "none" }
    }
}
"#;
    let diagnostics = check_source(source);
    let hits = warnings(&diagnostics, DESCENDER);
    assert_eq!(hits.len(), 2, "{diagnostics:?}");
    for (item, tag) in hits.into_iter().zip(["text", "text_input"]) {
        assert!(item.message.contains(&format!("`{tag}`")));
        assert!(
            item.fix
                .as_deref()
                .unwrap()
                .contains("align-self: \"stretch\"")
        );
        assert_eq!(&source[item.span.start..item.span.end], "100%");
    }
}

#[test]
fn horizontal_rows_use_an_explicit_zero_min_width_for_flexible_text() {
    let source = r#"@fret(1)
style (.caption) { text-overflow: "ellipsis" }
style (.shrinks) { min-width: 0px }
template Main {
    col {
        row {
            text("truncate") { class: "caption" }
            text("wrap") { wrap: true }
            text("wrap via white space") { white-space: "pre-wrap" }
            text("truncate safely") { class: "caption shrinks" }
            text("do not wrap") { wrap: true; white-space: "nowrap" }
            text("fixed") { class: "caption"; flex-shrink: 0 }
            text("zero starting width") { class: "caption"; width: 0px; flex-grow: 1 }
            text("positioned") { class: "caption"; position: "absolute" }
            text("hidden") { class: "caption"; display: "none" }
            text("show in A11y") { class: "caption"; aria-hidden: true; min-width: 0px }
        }
        row { flex-direction: "column"; text("in a column") { class: "caption" } }
        row { display: "grid"; text("in a grid") { class: "caption" } }
    }
}
"#;
    let diagnostics = check_source(source);
    let hits = warnings(&diagnostics, ROW_TEXT);
    assert_eq!(hits.len(), 3, "{diagnostics:?}");
    for (item, label) in hits
        .into_iter()
        .zip(["truncate", "wrap", "wrap via white space"])
    {
        let node = &source[item.span.start..item.span.end];
        assert!(node.starts_with(&format!("text(\"{label}\")")), "{node}");
        assert!(item.fix.as_deref().unwrap().contains("min-width: 0px"));
    }
}

#[test]
fn scroll_child_height_uses_the_layout_parent_and_vertical_axis() {
    let source = r#"@fret(1)
style (.fill) { height: 100% }
template Main {
    col {
        scroll_view {
            box { class: "fill" }
            if (true) { box { height: 100% } }
            if (false) { box { height: 100% } }
            box { display: "contents"; box { height: 100% } }
            box { box { height: 100% } }
            box { height: 100%; position: "absolute" }
            box { height: 80% }
        }
        scroll_view { scroll-axis: "horizontal"; box { height: 100% } }
        scroll_view { scroll-axis: "both"; box { height: 100% } }
        scroll_view { scroll-mode: "never"; box { height: 100% } }
    }
}
"#;
    let diagnostics = check_source(source);
    let hits = warnings(&diagnostics, SCROLL_HEIGHT);
    assert_eq!(hits.len(), 4, "{diagnostics:?}");
    for item in hits {
        assert_eq!(&source[item.span.start..item.span.end], "100%");
        assert!(item.fix.as_deref().unwrap().contains("height"));
    }
}

#[test]
fn fixed_chrome_needs_a_nonshrinking_slot_in_vertical_flex() {
    let source = r#"@fret(1)
style (.pinned) { flex-shrink: 0 }
template Main {
    col {
        row &header { height: 32px }
        box { role: "toolbar"; height: 32px; flex-shrink: 1 }
        row &safe_toolbar { class: "pinned"; height: 32px }
        row &auto_header { min-height: 32px }
        row &filling_header { height: 50% }
        row &percent_basis_toolbar { height: 32px; flex-basis: 50% }
        row &bounded_header { height: 32px; min-height: 36px }
        box { height: 32px }
        row { box { role: "toolbar"; height: 32px } }
    }
}
"#;
    let diagnostics = check_source(source);
    let hits = warnings(&diagnostics, CHROME);
    assert_eq!(hits.len(), 2, "{diagnostics:?}");
    for (item, label) in hits.into_iter().zip(["&header", "role: \"toolbar\""]) {
        let before = source[..item.span.start].lines().last().unwrap();
        assert!(before.contains(label), "{before}");
        assert!(item.fix.as_deref().unwrap().contains("flex-shrink: 0"));
    }
}

#[test]
fn unused_imports_respect_linked_symbols_sheets_palettes_and_reexports() {
    let source = r#"@fret(1)
import "widget.fret" as widgets
import "otherwise_unused.fret" as spare
import "unused_bare.fret"
import { Discarded } from "discarded.fret"
import { Selected as Panel } from "selected.fret"
import "unaliased.fret"
import "shared_sheet.fret"
import "motion.fret"
import "setup.fret" as setup
import "named_palettes.fret"
import "shared_classes.fret"
import { Row } from "rows.fret"
export import "api.fret"
theme workbench { import "palette.fret" as colors }
template Main {
    col {
        widgets::Widget;
        Panel;
        Unaliased;
        box @animation(frames: fade, track: "fade", duration: 10ms, curve: "linear");
        text("spare::Spare") { class: "caption" }
        box @class(outline, true);
        item_list { item-view: "Row" }
    }
}
"#;
    let mut provider = MemoryAssetProvider::default();
    for (path, text) in [
        ("main.fret", source),
        ("widget.fret", "@fret(1)\nexport template Widget { box; }"),
        (
            "otherwise_unused.fret",
            "@fret(1)\nstyle (.unrelated) { color: #abc }\nexport template Spare { box { class: \"unrelated\" } }",
        ),
        (
            "unused_bare.fret",
            "@fret(1)\nexport template UnusedBare { box; }",
        ),
        (
            "discarded.fret",
            "@fret(1)\nexport template Discarded { box; }",
        ),
        (
            "selected.fret",
            "@fret(1)\nexport template Selected { box; }",
        ),
        (
            "unaliased.fret",
            "@fret(1)\nexport template Unaliased { box; }",
        ),
        (
            "shared_sheet.fret",
            "@fret(1)\nexport style (.caption) { color: #abc }",
        ),
        (
            "motion.fret",
            "@fret(1)\nexport keyframes fade { to { opacity: 1 } }",
        ),
        ("setup.fret", "@fret(1)\nimport \"settings.fret\""),
        ("settings.fret", "@fret(1)\nstate count: Int = 0"),
        (
            "named_palettes.fret",
            "@fret(1)\nexport theme custom { import \"palette.fret\" }",
        ),
        (
            "shared_classes.fret",
            "@fret(1)\nstyle (.outline) { color: #abc }\nexport template Existing { box { class: \"outline\" } }",
        ),
        ("rows.fret", "@fret(1)\nexport template Row { box; }"),
        ("api.fret", "@fret(1)\nexport template Api { box; }"),
        (
            "palette.fret",
            "@fret(1)\n@tokens { export surface.bg: Color = #abc }",
        ),
    ] {
        provider
            .insert(path, AssetBytes::Static(text.as_bytes()))
            .unwrap();
    }
    const ITEM_LIST_PROPS: &[PropSpec] = &[PropSpec::new("item-view", PropType::Text)];
    let mut tags = standard_tags();
    tags.push(
        CustomTagSpec::new("item_list", &[])
            .with_properties(ITEM_LIST_PROPS)
            .with_template_ref_props(&["item-view"]),
    );
    let diagnostics = check_assets(&mut provider, "main.fret", &tags);
    assert!(
        diagnostics
            .iter()
            .all(|item| item.severity == Severity::Warning),
        "{diagnostics:?}"
    );
    let hits = warnings(&diagnostics, IMPORT);
    assert_eq!(hits.len(), 3, "{diagnostics:?}");
    for (item, path) in hits.into_iter().zip([
        "otherwise_unused.fret",
        "unused_bare.fret",
        "discarded.fret",
    ]) {
        assert_eq!(item.uri, "main.fret");
        assert_eq!(
            &source[item.span.start..item.span.end],
            format!("\"{path}\"")
        );
        assert!(item.edits.is_empty());
    }
}

#[test]
fn private_style_diagnostics_spare_exports_and_possible_node_local_matches() {
    let source = r#"@fret(1)
style (.unused-shared) { bg: #aaa }
export style (.public) { bg: #bbb }
export(package) style (.package) { bg: #ccc }
template Main {
    param selected: Bool = false
    box @class(selected, selected) {
        style (.unused-local) { bg: #aaa }
        style (.missing, .selected) { bg: #bbb }
        style (:hover) { bg: #ccc }
    }
}
"#;
    let diagnostics = check_source(source);
    let local = warnings(&diagnostics, STYLE)
        .into_iter()
        .filter(|item| item.message.contains(".unused-local"))
        .count();
    let shared = diagnostics
        .iter()
        .filter(|item| {
            item.message
                .contains("unused file-private style `.unused-shared`")
        })
        .count();
    assert_eq!((local, shared), (1, 1), "{diagnostics:?}");
    assert!(diagnostics.iter().all(|item| {
        !item.message.contains("`.public`") && !item.message.contains("`.package`")
    }));
}

#[test]
fn official_registries_have_no_unused_import_or_private_style_warnings() {
    let registry = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../registries");
    let packages = [
        ("@fret-ui/app", "fret-ui-app"),
        ("@fret-ui/studio", "fret-ui-studio"),
        ("@fret-ui/game", "fret-ui-game"),
        ("@fret-ui/icons", "fret-ui-icons"),
        ("@fret-ui/stories", "stories"),
        ("@fret-ui/hud", "recipes/hud"),
    ];
    let mut roots = PackageRoots::new();
    for (package, _) in packages {
        roots.insert(package).unwrap();
    }
    let mut files: Vec<(String, Arc<[u8]>)> = Vec::new();
    let mut entries = Vec::new();
    for (package, path) in packages {
        let root = registry.join(path);
        let mut directories = vec![root.clone()];
        while let Some(directory) = directories.pop() {
            for entry in fs::read_dir(directory).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    directories.push(path);
                } else if path.extension().is_some_and(|ext| ext == "fret") {
                    let relative = path.strip_prefix(&root).unwrap().to_str().unwrap();
                    let uri = format!("{package}/{}", relative.replace('\\', "/"));
                    files.push((uri.clone(), Arc::from(fs::read(path).unwrap())));
                    if package != "@fret-ui/stories" {
                        entries.push(uri);
                    }
                }
            }
        }
    }
    entries.sort_unstable();
    let tags = standard_tags();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let workers = std::thread::available_parallelism()
        .map_or(4, |count| count.get().min(8))
        .min(entries.len().max(1));
    let diagnostics: Vec<_> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                let roots = roots.clone();
                let files = &files;
                let entries = &entries;
                let tags = &tags;
                let next = &next;
                scope.spawn(move || {
                    let mut provider = MemoryAssetProvider::new(roots);
                    for (uri, bytes) in files {
                        provider
                            .insert(uri, AssetBytes::Shared(Arc::clone(bytes)))
                            .unwrap();
                    }
                    let mut found = Vec::new();
                    while let Some(uri) = {
                        let idx = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        entries.get(idx)
                    } {
                        found.extend(check_assets(&mut provider, uri, tags));
                    }
                    found
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|handle| handle.join().unwrap())
            .collect()
    });
    let conflicts: BTreeSet<_> = warnings(&diagnostics, STATE_CONFLICT)
        .into_iter()
        .map(Diagnostic::compact)
        .collect();
    assert!(
        conflicts.is_empty(),
        "official registries emitted unexpected W150 state-indicator overrides:\n{}",
        conflicts.into_iter().collect::<Vec<_>>().join("\n"),
    );
    let warnings: Vec<_> = diagnostics
        .iter()
        .filter(|item| {
            matches!(
                item.code,
                IMPORT
                    | STYLE
                    | "W142_ARIA_HIDDEN_BLOCKS_PAINT"
                    | "W143_FIXED_LINE_HEIGHT_WITH_SCALABLE_FONT"
                    | "W144_FULL_WIDTH_CHILD_IN_HORIZONTAL_BOX"
                    | "W145_SELECTABLE_IN_STYLE_RULE"
                    | "W146_NODE_ONLY_PROP_IN_STYLE_RULE"
                    | "W147_PROGRESS_FRACTIONAL_VALUE"
                    | "W153_RTL_NUMERIC_DIRECTION"
            ) || item.message.starts_with("unused file-private style ")
        })
        .map(|item| item.compact())
        .collect();
    assert!(warnings.is_empty(), "{}", warnings.join("\n"));
}
