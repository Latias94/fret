use fret_core::UiTree;
use fret_data::asset::{
    AssetBytes, AssetUri, LoadOutcome, MemoryAssetProvider, PackageRoots, load_blueprint,
    load_blueprint_with_policy,
};
use fret_data::blueprint::{BlueprintError, Diagnostic, UiBlueprint};
use fret_data::{DataStore, SandboxPolicy};

const MAIN: &str = "main.fret";
const WIDGET: &str = "@acme/widgets/index.fret";
const PANEL: &str =
    "@fret(1)\nexport template Panel { box { key: \"panel\"; opacity: $(ink.opacity) } }";
const FIRST: &str = "@fret(1)\n@tokens { export ink.opacity: Number = 0.25 }";
const SECOND: &str = "@fret(1)\n@tokens { export ink.opacity: Number = 0.75 }";

fn catalog(roots: PackageRoots, files: &[(&str, &str)]) -> MemoryAssetProvider {
    let mut provider = MemoryAssetProvider::new(roots);
    for (uri, text) in files {
        provider
            .insert(uri, AssetBytes::Shared(text.as_bytes().into()))
            .unwrap();
    }
    provider
}

fn load(files: &[(&str, &str)]) -> Result<UiBlueprint, BlueprintError> {
    let mut provider = catalog(PackageRoots::new(), files);
    match load_blueprint(&mut provider, &AssetUri::new(MAIN).unwrap())? {
        LoadOutcome::Ready(source) => Ok(source),
        LoadOutcome::Pending { uris, .. } => panic!("unexpected pending assets: {uris:?}"),
    }
}

fn subject(diagnostic: &Diagnostic) -> &str {
    let span = diagnostic.span;
    std::str::from_utf8(&diagnostic.source().bytes()[span.start..span.start + span.len]).unwrap()
}

fn assert_opacity(source: UiBlueprint, themes: &[(&[&str], f32)]) {
    let program = source.compile(&[]).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = program
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let panel = tree.find_by_key(mount.root(), "panel").unwrap();
    for &(active, opacity) in themes {
        mount
            .set_themes(
                &mut tree,
                &mut store,
                active.iter().copied().map(Into::into),
            )
            .unwrap();
        assert_eq!(tree.style(panel).unwrap().opacity, opacity, "{active:?}");
    }
}

#[test]
fn named_palettes_share_the_component_alias_and_support_custom_locations() {
    let source = load(&[
        (
            MAIN,
            r#"@fret(1)
import "@acme/widgets/index.fret" as kit
theme nord { import "@acme/widgets/palettes/nord_dark.fret" as kit }
theme dawn { import "@acme/widgets/themes/amber_light.fret" as kit }
template Main { kit::Panel }
"#,
        ),
        (WIDGET, PANEL),
        ("@acme/widgets/palettes/nord_dark.fret", FIRST),
        ("@acme/widgets/themes/amber_light.fret", SECOND),
    ])
    .unwrap();
    assert_eq!(
        source
            .companion_palette_sources()
            .into_iter()
            .map(|(uri, scope)| (uri.as_str(), scope))
            .collect::<Vec<_>>(),
        [
            ("@acme/widgets/palettes/nord_dark.fret", "@acme/widgets"),
            ("@acme/widgets/themes/amber_light.fret", "@acme/widgets"),
        ]
    );
    assert_opacity(source, &[(&["nord"], 0.25), (&["dawn"], 0.75)]);
}

#[test]
fn custom_base_palette_supplies_aliased_components_in_its_package() {
    let source = load(&[
        (
            MAIN,
            r#"@fret(1)
import "@acme/widgets/themes/nord_dark.fret" as tones
import "@acme/widgets/index.fret" as kit
template Main { kit::Panel }
"#,
        ),
        (WIDGET, PANEL),
        ("@acme/widgets/themes/nord_dark.fret", FIRST),
    ])
    .unwrap();
    assert_opacity(source, &[(&[], 0.25)]);
}

#[test]
fn a_theme_can_declare_unaliased_roles_from_outside_the_themes_directory() {
    let source = load(&[
        (
            MAIN,
            r#"@fret(1)
import "@acme/widgets/index.fret" as kit
theme nord { import "@acme/widgets/palettes/nord_dark.fret" }
template Main { kit::Panel }
"#,
        ),
        (WIDGET, PANEL),
        ("@acme/widgets/palettes/nord_dark.fret", FIRST),
    ])
    .unwrap();
    assert_opacity(source, &[(&["nord"], 0.25)]);
}

#[test]
fn alias_collisions_point_to_both_alias_tokens_even_with_overlapping_exports() {
    let text = r#"@fret(1)
import "left.fret" as ui
import "right.fret" as ui
"#;
    let panel = "@fret(1)\nexport template Panel { box; }";
    let other_panel = panel.replace("Panel", "Other");
    for (right, expected, count) in [
        (other_panel.as_str(), "ambiguous import alias `ui`", 2),
        (panel, "ambiguous imported template `ui::Panel`", 4),
    ] {
        let error = load(&[(MAIN, text), ("left.fret", panel), ("right.fret", right)]).unwrap_err();
        assert_eq!(error.message, expected);
        assert_eq!(error.diagnostics.len(), count);
        assert_eq!(error.span, error.diagnostics[0].span);
        let [.., primary, other] = error.diagnostics.as_slice() else {
            panic!("expected both aliases: {error}");
        };
        assert_eq!(primary.message, "ambiguous import alias `ui`");
        assert_eq!(other.message, "other import of alias `ui`");
        assert_eq!(primary.span.start, text.rfind("ui").unwrap());
        assert_eq!(other.span.start, text.find("ui").unwrap());
        for diagnostic in [primary, other] {
            assert_eq!(diagnostic.uri.as_deref(), Some(MAIN));
            assert_eq!(subject(diagnostic), "ui");
            assert_eq!(diagnostic.suggestion, None);
        }
    }
}

#[test]
fn conflicting_companion_imports_report_both_authored_sites_until_entry_selects_a_winner() {
    let left = r#"import "@acme/widgets/themes/nord_dark.fret" as tones"#;
    let right = r#"import "@acme/widgets/themes/solarized_dark.fret" as tones"#;
    let left_text = format!("@fret(1)\n{left}\n");
    let right_text = format!("@fret(1)\n{right}\n");
    let main = r#"@fret(1)
import "left.fret"
import "right.fret"
import "@acme/widgets/index.fret" as kit
template Main { kit::Panel }
"#;
    let files = [
        ("left.fret", left_text.as_str()),
        ("right.fret", right_text.as_str()),
        ("@acme/widgets/themes/nord_dark.fret", FIRST),
        ("@acme/widgets/themes/solarized_dark.fret", SECOND),
    ];
    let read = "$(ink.opacity)";
    let compound = PANEL.replace(read, &format!("({read} + 0.25)"));
    for panel in [PANEL, &compound] {
        let error =
            load(&[&[(MAIN, main), (WIDGET, panel)], files.as_slice()].concat()).unwrap_err();
        assert_eq!(
            error.message,
            "ambiguous companion palette for token `$ink.opacity`"
        );
        let [primary, other] = error.diagnostics.as_slice() else {
            panic!("expected both imports: {error}");
        };
        assert_eq!(error.span, primary.span);
        assert_eq!(primary.message, error.message);
        assert_eq!(
            other.message,
            "other companion palette import for token `$ink.opacity`"
        );
        for (diagnostic, uri, import) in
            [(primary, "right.fret", right), (other, "left.fret", left)]
        {
            assert_eq!(diagnostic.uri.as_deref(), Some(uri));
            assert_eq!(diagnostic.span.start, "@fret(1)\n".len());
            assert_eq!(subject(diagnostic).trim_end(), import);
            assert_eq!(diagnostic.suggestion, None);
        }
    }

    let selected = main.replacen("@fret(1)", &format!("@fret(1)\n{left}"), 1);
    let source = load(
        &[
            &[(MAIN, selected.as_str()), (WIDGET, PANEL)],
            files.as_slice(),
        ]
        .concat(),
    )
    .unwrap();
    assert_opacity(source, &[(&[], 0.25)]);

    let lexical = PANEL.replace("box {", "box { @tokens { ink.opacity: 0.5 }; ");
    let source = load(&[&[(MAIN, main), (WIDGET, &lexical)], files.as_slice()].concat()).unwrap();
    assert_opacity(source, &[(&[], 0.5)]);
}

#[test]
fn path_hints_preserve_authored_paths_and_exact_replacement_ranges() {
    let mut roots = PackageRoots::new();
    roots.insert("@acme/soft-ui").unwrap();
    roots.insert("@fret-ui/app").unwrap();
    for (literal, expected, present) in [
        (
            r##"r#".././palettes/high-contrast.fret"#"##,
            ".././palettes/high_contrast.fret",
            "palettes/high_contrast.fret",
        ),
        (
            r#""@fret-ui/app/themes/high-contrast.fret""#,
            "@fret-ui/app/themes/high_contrast.fret",
            "@fret-ui/app/themes/high_contrast.fret",
        ),
        (
            r#""@acme/soft_ui/panel.fret""#,
            "@acme/soft-ui/panel.fret",
            "@acme/soft-ui/panel.fret",
        ),
    ] {
        let text = format!("@fret(1)\ntheme night {{ import {literal} as ui }}\n");
        let mut provider = catalog(
            roots.clone(),
            &[
                (MAIN, "@fret(1)\nimport \"pages/screen.fret\" as page\n"),
                ("pages/screen.fret", &text),
                (
                    present,
                    include_str!(
                        "../../../../kits/fret-ui-assets/assets/fret-ui-app/themes/high_contrast.fret"
                    ),
                ),
            ],
        );
        let error = load_blueprint(&mut provider, &AssetUri::new(MAIN).unwrap()).unwrap_err();
        assert!(
            error
                .message
                .ends_with(&format!("Did you mean {expected}?"))
        );
        let [diagnostic] = error.diagnostics.as_slice() else {
            panic!("expected one path diagnostic: {error}");
        };
        assert_eq!(diagnostic.uri.as_deref(), Some("pages/screen.fret"));
        assert_eq!(error.span, diagnostic.span);
        assert_eq!(subject(diagnostic), literal);
        assert_eq!(diagnostic.suggestion.as_deref(), Some(expected));
    }
}

#[test]
fn restricted_imports_do_not_suggest_an_ungranted_path() {
    let mut provider = catalog(
        PackageRoots::new(),
        &[
            (MAIN, "@fret(1)\nimport \"high-contrast.fret\"\n"),
            ("high_contrast.fret", FIRST),
        ],
    );
    let mut policy = SandboxPolicy::default();
    policy.allow_asset(MAIN).allow_asset("high-contrast.fret");
    let error = load_blueprint_with_policy(&mut provider, &AssetUri::new(MAIN).unwrap(), &policy)
        .unwrap_err();
    assert_eq!(error.message, "asset `high-contrast.fret` not found");
    assert_eq!(error.diagnostics[0].suggestion, None);
}
