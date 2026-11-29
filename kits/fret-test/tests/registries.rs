#![cfg(feature = "golden")]

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use fret_core::{
    InputEvent, NodeId, PseudoState, UiAction,
    input::{CueTrigger, KeyCode, KeyStroke},
    layout::Direction,
    semantics::{SemanticsActions, SemanticsRole},
    text::{Blob, GenericFamily},
};
use fret_data::{
    BlueprintNode, DataStore, PathOrigin, PropExpr, UiBlueprint, UiValue,
    asset::{AssetBytes, AssetProvider, AssetStatus, AssetUri, load_blueprint},
    parse_blueprint,
    patch::CustomTagSpec,
};
use fret_grid::{DATA_GRID_TAG, GridMounts};
use fret_table::{DATA_TABLE_TAG, Tables};
use fret_test::{
    Finder, FretTester, check_a11y_invariants,
    golden::{GoldenRenderer, GoldenTolerance, match_golden},
};

const TAGS: [CustomTagSpec; 2] = [DATA_TABLE_TAG, DATA_GRID_TAG];
const MONO: &[u8] = include_bytes!("fixtures/FiraMono-subset.ttf");
const TOKENS: [&str; 36] = [
    "surface.base",
    "surface.raised",
    "surface.elevated",
    "surface.overlay",
    "surface.input",
    "text.primary",
    "text.secondary",
    "text.muted",
    "text.disabled",
    "text.on-accent",
    "accent.primary",
    "accent.hover",
    "accent.active",
    "accent.subtle",
    "border.subtle",
    "border.default",
    "border.strong",
    "border.focus",
    "status.info",
    "status.success",
    "status.warning",
    "status.danger",
    "space.xs",
    "space.sm",
    "space.md",
    "space.lg",
    "space.xl",
    "radius.sm",
    "radius.md",
    "radius.lg",
    "radius.pill",
    "font.ui",
    "font.mono",
    "font.size-sm",
    "font.size-md",
    "font.size-lg",
];
const APP_FILES: [&str; 18] = [
    "button",
    "badge",
    "card",
    "field",
    "checkbox",
    "switch",
    "slider",
    "select",
    "dialog",
    "popover",
    "tooltip",
    "menu",
    "tabs",
    "accordion",
    "toast",
    "command_palette",
    "data_table",
    "data_grid",
];
const STUDIO_FILES: [&str; 10] = [
    "inspector_section",
    "property_row",
    "scrub_number",
    "vec3_row",
    "tree_outliner",
    "asset_grid",
    "log_console",
    "dock_tab_bar",
    "tool_strip",
    "status_bar",
];

fn path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(name)
}

fn root() -> PathBuf {
    path("../../registries")
}

fn text(value: &str) -> UiValue {
    UiValue::Str(Arc::from(value))
}

fn record(values: impl IntoIterator<Item = (&'static str, UiValue)>) -> UiValue {
    UiValue::Object(Arc::new(
        values
            .into_iter()
            .map(|(key, value)| (key.into(), value))
            .collect(),
    ))
}

fn set_list(store: &mut DataStore, name: &str, items: impl IntoIterator<Item = UiValue>) {
    let path = store.path(name);
    store.set(path, UiValue::List(items.into_iter().collect()));
}

fn gallery_data() -> DataStore {
    let mut store = DataStore::new();
    set_list(
        &mut store,
        "gallery.scale_stops",
        [25, 50, 75, 100].map(UiValue::I64),
    );
    set_list(
        &mut store,
        "gallery.quality_options",
        ["Draft", "Balanced", "High"].map(text),
    );
    set_list(
        &mut store,
        "gallery.menu_items",
        [
            ("duplicate", "Duplicate", "D", false),
            ("export", "Export", "E", false),
            ("archive", "Archive", "A", true),
        ]
        .map(|(id, label, shortcut, disabled)| {
            record([
                ("id", text(id)),
                ("label", text(label)),
                ("shortcut", text(shortcut)),
                ("disabled", UiValue::Bool(disabled)),
            ])
        }),
    );
    set_list(
        &mut store,
        "gallery.tabs",
        [
            (
                "overview",
                "Overview",
                "Inspect the current project and its recent exports.",
            ),
            ("history", "History", "Review changes to your workspace."),
        ]
        .map(|(id, label, content)| {
            record([
                ("id", text(id)),
                ("label", text(label)),
                ("content", text(content)),
            ])
        }),
    );
    set_list(
        &mut store,
        "gallery.accordion",
        [
            (
                "preview",
                "Export options",
                "PNG previews use the current display profile.",
            ),
            (
                "metadata",
                "Metadata",
                "The project name is added to exported previews.",
            ),
        ]
        .map(|(id, label, content)| {
            record([
                ("id", text(id)),
                ("label", text(label)),
                ("content", text(content)),
            ])
        }),
    );
    set_list(
        &mut store,
        "gallery.exports",
        [
            ("review", "Review.png", "Ready"),
            ("draft", "Draft.jpeg", "Saved"),
        ]
        .map(|(id, name, status)| {
            record([
                ("id", text(id)),
                (
                    "cells",
                    UiValue::List(
                        [
                            record([("id", text("name")), ("label", text(name))]),
                            record([("id", text("status")), ("label", text(status))]),
                        ]
                        .into(),
                    ),
                ),
            ])
        }),
    );
    set_list(
        &mut store,
        "gallery.dock_tabs",
        [
            ("scene", "Scene", true, "Close Scene"),
            ("timeline", "Timeline", false, ""),
        ]
        .map(|(id, label, closable, close_label)| {
            record([
                ("id", text(id)),
                ("label", text(label)),
                ("closable", UiValue::Bool(closable)),
                ("close_label", text(close_label)),
            ])
        }),
    );
    set_list(
        &mut store,
        "gallery.tools",
        [("move", "Move"), ("rotate", "Rotate"), ("scale", "Scale")]
            .map(|(id, label)| record([("id", text(id)), ("label", text(label))])),
    );
    set_list(
        &mut store,
        "gallery.outliner",
        [
            ("scene", "Scene root", 0, true, "Collapse Scene root"),
            ("camera", "Camera Rig", 1, false, ""),
            ("key", "Key light", 1, false, ""),
            ("stage", "Stage", 1, false, ""),
        ]
        .map(|(id, label, depth, expandable, toggle_label)| {
            record([
                ("id", text(id)),
                ("label", text(label)),
                ("depth", UiValue::I64(depth)),
                ("expandable", UiValue::Bool(expandable)),
                ("expanded", UiValue::Bool(true)),
                ("toggle_label", text(toggle_label)),
            ])
        }),
    );
    set_list(
        &mut store,
        "gallery.log",
        [
            ("one", "09:41:02", "info", "Info", "Scene loaded"),
            ("two", "09:41:03", "warning", "Warn", "Texture pack offline"),
            ("three", "09:41:04", "info", "Info", "Using local preview"),
        ]
        .map(|(id, time, level, level_label, message)| {
            record([
                ("id", text(id)),
                ("time", text(time)),
                ("level", text(level)),
                ("level_label", text(level_label)),
                ("message", text(message)),
            ])
        }),
    );
    store
}

struct Pack {
    assets: BTreeMap<String, (Arc<[u8]>, u64)>,
    kind: &'static str,
}

impl Pack {
    fn read(kind: &'static str) -> Self {
        let mut pack = Self {
            assets: BTreeMap::new(),
            kind,
        };
        let folder = root().join(format!("fret-ui-{kind}"));
        for file in [folder.join("index.fret"), folder.join("gallery.fret")]
            .into_iter()
            .chain(["themes", "components"].into_iter().flat_map(|directory| {
                fs::read_dir(folder.join(directory))
                    .unwrap()
                    .map(|file| file.unwrap().path())
            }))
        {
            if file
                .extension()
                .is_some_and(|extension| extension == "fret")
            {
                let relative = file
                    .strip_prefix(&folder)
                    .unwrap()
                    .components()
                    .map(|part| part.as_os_str().to_str().unwrap())
                    .collect::<Vec<_>>()
                    .join("/");
                pack.assets
                    .insert(relative, (fs::read(&file).unwrap().into(), 1));
            }
        }
        pack
    }

    fn relative<'a>(&self, uri: &'a str) -> Option<&'a str> {
        if uri.starts_with('@') {
            uri.strip_prefix("@fret-ui/")?
                .strip_prefix(self.kind)?
                .strip_prefix('/')
        } else {
            Some(uri)
        }
    }

    fn replace(&mut self, relative: &str, source: String) {
        let rev = self.assets.get(relative).map_or(1, |(_, rev)| rev + 1);
        self.assets
            .insert(relative.into(), (source.into_bytes().into(), rev));
    }

    fn load(&mut self, name: &str) -> UiBlueprint {
        let uri = AssetUri::new(name).unwrap();
        load_blueprint(self, &uri)
            .unwrap_or_else(|error| panic!("{name}: {error}"))
            .unwrap()
    }
}

impl AssetProvider for Pack {
    fn fetch(&mut self, uri: &str) -> AssetStatus {
        let Some((bytes, rev)) = self.relative(uri).and_then(|uri| self.assets.get(uri)) else {
            return AssetStatus::NotFound;
        };
        AssetStatus::Ready {
            bytes: AssetBytes::Shared(Arc::clone(bytes)),
            rev: *rev,
        }
    }

    fn revision(&self, uri: &str) -> Option<u64> {
        Some(self.assets.get(self.relative(uri)?)?.1)
    }
}

fn check_references<'a>(node: &'a BlueprintNode, used: &mut BTreeSet<&'a str>) {
    for entry in node.entries.iter() {
        match &entry.value {
            PropExpr::Token(token) => {
                let name = token.trim_start_matches('$');
                assert!(
                    TOKENS.contains(&name),
                    "unknown visual token {name} at {:?}",
                    entry.span
                );
                used.insert(name);
            }
            PropExpr::Literal(UiValue::Color(_)) => {
                panic!("visual color must come from a token: {:?}", entry.span)
            }
            PropExpr::Literal(UiValue::Str(text))
                if text.starts_with('#')
                    && matches!(text.len(), 4 | 5 | 7 | 9)
                    && text[1..].bytes().all(|byte| byte.is_ascii_hexdigit()) =>
            {
                panic!(
                    "literal visual color must come from a token: {:?}",
                    entry.span
                )
            }
            _ => {}
        }
    }
    for child in &node.children {
        check_references(child, used);
    }
}

#[test]
fn catalogs_parse_every_file_and_declare_exact_canonical_tokens() {
    let expected: BTreeSet<_> = TOKENS.into_iter().collect();
    for (kind, files, themes) in [
        (
            "app",
            APP_FILES.as_slice(),
            ["light", "dark", "high-contrast"].as_slice(),
        ),
        (
            "studio",
            STUDIO_FILES.as_slice(),
            ["light", "dark"].as_slice(),
        ),
    ] {
        let mut pack = Pack::read(kind);
        assert_eq!(pack.assets.len(), 2 + files.len() + themes.len());
        for (file, (bytes, _)) in &pack.assets {
            let blueprint = parse_blueprint(std::str::from_utf8(bytes).unwrap())
                .unwrap_or_else(|error| panic!("{kind}/{file}: {error}"));
            if file.starts_with("themes/") {
                let [decl] = blueprint.declarations.as_slice() else {
                    panic!("one tokens block in {file}")
                };
                assert_eq!(decl.tag, "tokens");
                assert_eq!(decl.children.len(), TOKENS.len());
                let names = decl
                    .children
                    .iter()
                    .map(|token| token.tag.as_str())
                    .collect::<BTreeSet<_>>();
                assert_eq!(names, expected, "{kind}/{file}");
            } else {
                let mut used = BTreeSet::new();
                for node in &blueprint.declarations {
                    check_references(node, &mut used);
                }
                if file.starts_with("components/") {
                    assert!(!used.is_empty(), "{kind}/{file}");
                }
            }
        }
        let catalog = pack.load(&format!("@fret-ui/{kind}/index.fret"));
        assert_eq!(catalog.dependencies.len(), files.len() + 1);
        for file in files {
            assert!(catalog.dependencies.iter().any(
                |asset| asset.uri.as_str() == format!("@fret-ui/{kind}/components/{file}.fret")
            ));
        }
        for entry in catalog.extract_manifest().unwrap().read_paths {
            if let Some(token) = entry.name.strip_prefix('$') {
                assert!(
                    TOKENS.contains(&token),
                    "unknown token {token} in an expression"
                );
            }
        }
    }
}

fn tab(tester: &mut FretTester) {
    tester.dispatch(InputEvent::KeyDown {
        stroke: KeyStroke {
            key: KeyCode::Tab,
            modifiers: Default::default(),
        },
        repeat: false,
    });
}

fn associate_text_fields(tester: &mut FretTester) {
    let snapshot = tester.snapshot();
    for node in &snapshot.nodes {
        if let Some(UiValue::Str(label)) = tester
            .mounted()
            .unwrap()
            .active_prop(node.id, "studio-label")
            .filter(|value| value.as_str().is_some_and(|label| !label.is_empty()))
        {
            let mut metadata = tester
                .tree
                .authored_semantics(node.id)
                .cloned()
                .unwrap_or_default();
            metadata.label = Some(label.as_ref().into());
            tester.tree.set_semantics(node.id, Some(metadata));
        }
    }
    for field in snapshot
        .nodes
        .iter()
        .filter(|node| node.semantics.role == SemanticsRole::TextInput)
    {
        let label = snapshot
            .nodes
            .iter()
            .find(|node| node.parent == field.parent && node.semantics.role == SemanticsRole::Text)
            .unwrap_or_else(|| panic!("text field {:?} needs a visible sibling label", field.key));
        let mut metadata = tester
            .tree
            .authored_semantics(field.id)
            .cloned()
            .unwrap_or_default();
        metadata.labelled_by = Some(label.id);
        tester.tree.set_semantics(field.id, Some(metadata));
    }
}

fn validate_actions(tester: &mut FretTester, scope: NodeId) {
    let mut count = 0;
    for node in tester
        .snapshot()
        .nodes
        .into_iter()
        .filter(|node| node.semantics.actions.contains(SemanticsActions::ACTIVATE))
    {
        assert!(tester.tree.activate_semantic(node.id));
        let output = tester.take_output();
        let [UiAction::Trigger { source, action, .. }] = output.actions.as_slice() else {
            panic!("{:?} emitted {:?}", node.key, output.actions);
        };
        assert_eq!(*source, node.id);
        assert!(
            tester
                .store
                .action_interner()
                .resolve(*action)
                .unwrap()
                .starts_with("fret-ui-")
        );
        assert!(
            output.cues.is_empty(),
            "semantic activation is not a pointer cue"
        );
        count += 1;
    }
    assert!(count > 0, "{scope:?} is missing an interactive component");
}

fn check_pointer_cue(tester: &mut FretTester, label: &str, expected_action: &str) {
    let finder = Finder::Label(label).and(Finder::Role(SemanticsRole::Button));
    let [node] = finder.find(&tester.snapshot()).try_into().unwrap();
    tester.click(&finder, true).unwrap();
    let output = tester.take_output();
    assert!(
        matches!(output.actions.as_slice(), [UiAction::Trigger { source, action, .. }]
        if *source == node && tester.store.action_interner().resolve(*action) == Some(expected_action))
    );
    assert!(
        output
            .cues
            .iter()
            .any(|cue| cue.source == node && cue.trigger == CueTrigger::Click)
    );
}

fn register_mono(tester: &mut FretTester) {
    let fonts = tester.text_cache().font_collection_mut();
    let registered = fonts.register_fonts(Blob::new(Arc::new(MONO)), None);
    assert_eq!(registered.len(), 1);
    fonts.set_generic_families(
        GenericFamily::Monospace,
        registered.into_iter().map(|(id, _)| id),
    );
}

fn keyed(tester: &FretTester, key: &str) -> NodeId {
    let [node] = Finder::Key(key)
        .find(&tester.snapshot())
        .try_into()
        .unwrap_or_else(|found: Vec<_>| panic!("expected one {key}, found {found:?}"));
    node
}

fn revision(pack: &mut Pack, theme: &str, width: u32, height: u32, package: bool) -> UiBlueprint {
    let prefix = if package {
        format!("@fret-ui/{}/", pack.kind)
    } else {
        String::new()
    };
    let source = format!(
        r#"
import "{prefix}themes/{theme}.fret"
import "{prefix}gallery.fret"
template "Fixture" {{
    box id="viewport" width={width} height={height} bg=$surface.base padding=$space.lg {{
        use "Gallery"
    }}
}}
"#
    );
    pack.replace("fixture.fret", source);
    pack.load("fixture.fret")
}

fn all_components_are_live(pack: &Pack, tester: &FretTester, blueprint: &UiBlueprint) {
    let mut active_sources = BTreeSet::new();
    let mounted = tester.mounted().unwrap();
    for node in &tester.snapshot().nodes {
        if let Some(span) = mounted.source_span(node.id) {
            active_sources.insert(span.file_id);
        }
    }
    for dep in &blueprint.dependencies {
        let uri = pack.relative(dep.uri.as_str()).unwrap();
        if uri.starts_with("components/") {
            assert!(
                active_sources.contains(&dep.file_id),
                "no live nodes for {uri}"
            );
        }
    }
    for token in TOKENS {
        let key = tester.store.find_path(&format!("${token}")).unwrap();
        assert_eq!(tester.store.origin(key), Some(PathOrigin::Token));
        assert!(!matches!(tester.store.get(key), None | Some(UiValue::Null)));
    }
}

#[test]
fn app_and_studio_render_and_reload_under_light_dark_and_rtl() {
    let mut renderer = GoldenRenderer::new().unwrap();
    for kind in ["app", "studio"] {
        let mut pack = Pack::read(kind);
        let size = if kind == "app" {
            [1024, 900]
        } else {
            [672, 560]
        };
        let cases = if kind == "app" { 4 } else { 3 };
        for (case, theme, rtl) in [
            ("light", "light", false),
            ("dark", "dark", false),
            ("rtl", "light", true),
            ("high-contrast", "high-contrast", false),
        ]
        .into_iter()
        .take(cases)
        {
            let blueprint = revision(&mut pack, theme, size[0], size[1], true);
            let mut tester = FretTester::mount_with_store(
                blueprint.clone(),
                "Fixture",
                (size[0] as f32, size[1] as f32),
                &TAGS,
                gallery_data(),
            )
            .unwrap_or_else(|error| panic!("{kind}/{case}: {error}"));
            register_mono(&mut tester);
            if rtl {
                tester
                    .tree
                    .set_root_language(Direction::Rtl, Some("ar".into()));
            }
            tester.pump(Duration::ZERO).unwrap();
            associate_text_fields(&mut tester);
            all_components_are_live(&pack, &tester, &blueprint);
            let root = keyed(&tester, "viewport");
            let mut tables = Tables::default();
            let mut grids = GridMounts::default();
            tester
                .sync_mount(|tree, mounted, delta| {
                    tables.apply_delta(tree, Some(mounted), &delta, |_, _| {});
                    assert!(
                        grids
                            .apply_delta(tree, mounted, &delta, |_, _| {})
                            .is_empty()
                    );
                })
                .unwrap();
            if kind == "app" {
                assert!(tables.get(keyed(&tester, "data-table-viewport")).is_some());
            }
            let grid = if kind == "app" {
                "data-grid-viewport"
            } else {
                "grid"
            };
            assert!(grids.get(keyed(&tester, grid)).is_some());
            tester.pump(Duration::ZERO).unwrap();
            check_a11y_invariants(&tester.snapshot())
                .unwrap_or_else(|failed| panic!("{kind}/{case}: {failed:#?}"));
            let capture = renderer.capture(&tester, size).unwrap();
            assert!(capture.stats.draw_calls > 0 && capture.stats.glyph_instances > 0);
            match_golden(
                &path(&format!("tests/goldens/{kind}-{case}.png")),
                &capture.image,
                GoldenTolerance {
                    max_channel_delta: 2,
                    max_differing_pixels: 32,
                },
            )
            .unwrap();

            if kind == "app" {
                check_pointer_cue(&mut tester, "Apply settings", "fret-ui-app.button.activate");
            } else {
                check_pointer_cue(
                    &mut tester,
                    "−  Inspector",
                    "fret-ui-studio.inspector.toggle",
                );
            }
            tab(&mut tester);
            let focus = tester.tree.focused().unwrap();
            tester.pump(Duration::ZERO).unwrap();
            assert!(
                tester
                    .tree
                    .pseudo_state(focus)
                    .contains(PseudoState::FOCUS_VISIBLE)
            );
            validate_actions(&mut tester, root);
            let active_spans: Vec<_> = tester
                .snapshot()
                .nodes
                .into_iter()
                .filter_map(|node| {
                    let span = tester.mounted()?.source_span(node.id)?;
                    let asset = blueprint.dependencies.get(span.file_id as usize)?;
                    pack.relative(asset.uri.as_str())?
                        .starts_with("components/")
                        .then_some((node.id, span))
                })
                .collect();
            let edited_files: Vec<_> = pack
                .assets
                .iter()
                .filter(|(file, _)| file.starts_with("components/"))
                .map(|(file, (bytes, _))| {
                    (
                        file.clone(),
                        format!("// Reloaded\n{}", std::str::from_utf8(bytes).unwrap()),
                    )
                })
                .collect();
            for (file, updated) in edited_files {
                pack.replace(&file, updated);
            }
            let theme_file = format!("themes/{theme}.fret");
            let theme_source = std::str::from_utf8(&pack.assets[&theme_file].0)
                .unwrap()
                .to_owned();
            let old_background = tester.tree.style(root).unwrap().background;
            pack.replace(
                &theme_file,
                theme_source
                    .lines()
                    .map(|line| {
                        if line.trim_start().starts_with("surface.base ") {
                            r##"    surface.base "#010203""##.to_owned()
                        } else {
                            line.to_owned()
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
            let updated = revision(&mut pack, theme, size[0], size[1], true);
            tester
                .reload(updated)
                .unwrap_or_else(|error| panic!("{kind}/{case} reload: {error}"));
            tester.pump(Duration::ZERO).unwrap();
            assert_eq!(keyed(&tester, "viewport"), root);
            assert_eq!(tester.tree.focused(), Some(focus));
            assert_ne!(tester.tree.style(root).unwrap().background, old_background);
            for (id, before) in active_spans {
                let after = tester
                    .mounted()
                    .unwrap()
                    .source_span(id)
                    .expect("component node survived reload");
                assert_eq!(after.file_id, before.file_id);
                assert_eq!(after.start, before.start + "// Reloaded\n".len());
            }
            assert!(tester.take_output().actions.is_empty());
            check_a11y_invariants(&tester.snapshot()).unwrap();
            tester.check_retained_paint().unwrap();
            pack.replace(&theme_file, theme_source);
        }
        let package = revision(&mut pack, "light", 672, 560, true);
        let copied = revision(&mut pack, "light", 672, 560, false);
        let template_names = |blueprint: &UiBlueprint| {
            blueprint
                .extract_manifest()
                .unwrap()
                .templates
                .into_iter()
                .map(|entry| entry.name)
                .collect::<Vec<_>>()
        };
        assert_eq!(template_names(&package), template_names(&copied));
        let mut package =
            FretTester::mount_with_store(package, "Fixture", (672.0, 560.0), &TAGS, gallery_data())
                .unwrap();
        let mut copied =
            FretTester::mount_with_store(copied, "Fixture", (672.0, 560.0), &TAGS, gallery_data())
                .unwrap();
        register_mono(&mut package);
        register_mono(&mut copied);
        package.pump(Duration::ZERO).unwrap();
        copied.pump(Duration::ZERO).unwrap();
        assert_eq!(
            package.draw_list().fingerprint(),
            copied.draw_list().fingerprint()
        );
    }
}
