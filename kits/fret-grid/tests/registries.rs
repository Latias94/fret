use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use fret_core::{
    CueId, CueTrigger, HapticKind, InputEvent, KeyCode, KeyStroke, NodeId, PointerButton,
    PointerId, PseudoState, UiAction, UiTree,
    behaviors::{Layer, LayerKind},
    input::PointerPhase,
    layout::Direction,
    semantics::{SemanticsActions, SemanticsFlags, SemanticsRole},
    text::{Blob, GenericFamily},
};
use fret_data::{
    BlueprintDraft, BlueprintNode, DataStore, MountId, PathOrigin, PropExpr, SandboxPolicy,
    UiBlueprint, UiValue,
    asset::{AssetBytes, AssetProvider, AssetStatus, AssetUri, LoadOutcome, load_blueprint},
    parse_blueprint,
    patch::{CustomTagSpec, MountOptions},
};
use fret_grid::{Cell, DATA_GRID_TAG, GridItem, GridMounts, GridSlot};
use fret_render::Color;
use fret_table::{DATA_TABLE_TAG, Tables};
use fret_test::golden::{GoldenRenderer, GoldenTolerance, match_golden};
use fret_test::{Finder, FretTester, check_a11y_invariants};

const TAGS: [CustomTagSpec; 2] = [DATA_TABLE_TAG, DATA_GRID_TAG];
const MONO: &[u8] = include_bytes!("../../fret-test/tests/fixtures/FiraMono-subset.ttf");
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
    let _ = store.set(path, UiValue::List(items.into_iter().collect()));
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
        match load_blueprint(self, &uri).unwrap_or_else(|error| panic!("{name}: {error}")) {
            LoadOutcome::Ready(blueprint) => blueprint,
            LoadOutcome::Pending { uris, .. } => panic!("{name}: pending imports {uris:?}"),
        }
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

fn is_hex_color(value: &str) -> bool {
    value.match_indices('#').any(|(start, _)| {
        let len = value[start + 1..]
            .bytes()
            .take_while(u8::is_ascii_hexdigit)
            .count();
        matches!(len, 3 | 4 | 6 | 8)
            && value
                .as_bytes()
                .get(start + 1 + len)
                .is_none_or(|byte| !byte.is_ascii_alphanumeric())
    })
}

fn tokenized_metric(value: &PropExpr, group: &str) -> bool {
    let token = |value: &str| {
        value
            .strip_prefix('$')
            .is_some_and(|name| name.starts_with(group) && TOKENS.contains(&name))
    };
    match value {
        PropExpr::Token(value) => token(value),
        PropExpr::Literal(UiValue::I64(0)) if group == "space." => true,
        PropExpr::Binding(value) | PropExpr::Expression(value) if group != "font." => {
            let expr = value
                .trim()
                .trim_start_matches('{')
                .trim_end_matches('}')
                .trim();
            if let Some((name, factor)) = expr.split_once(['*', '/']) {
                token(name.trim()) && factor.trim().parse::<f64>().is_ok_and(f64::is_finite)
            } else {
                token(expr)
            }
        }
        _ => false,
    }
}

fn check_references<'a>(node: &'a BlueprintNode, used: &mut BTreeSet<&'a str>, in_style: bool) {
    for entry in node.entries.iter() {
        let field = entry
            .name
            .as_deref()
            .or(in_style.then_some(node.tag.as_str()));
        if let Some(field) = field {
            let group = match field.split('-').next().unwrap() {
                "padding" | "margin" | "gap" => Some("space."),
                "radius" => Some("radius."),
                _ if field == "font-family" => Some("font."),
                _ if field == "font-size" => Some("font.size-"),
                _ => None,
            };
            if let Some(group) = group {
                assert!(
                    tokenized_metric(&entry.value, group),
                    "{field} must use a {group} token at {:?}",
                    entry.span
                );
            }
        }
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
            PropExpr::Binding(source) | PropExpr::Expression(source) => assert!(
                !is_hex_color(source),
                "visual color in an expression must come from a token at {:?}",
                entry.span
            ),
            PropExpr::Literal(UiValue::Str(text)) => assert!(
                !is_hex_color(text),
                "literal visual color must come from a token at {:?}",
                entry.span
            ),
            _ => {}
        }
    }
    for child in &node.children {
        check_references(child, used, node.tag == "style");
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
            let source = std::str::from_utf8(bytes).unwrap();
            assert!(
                !source.contains("fret-app-"),
                "{kind}/{file} uses the old class prefix"
            );
            let blueprint =
                parse_blueprint(source).unwrap_or_else(|error| panic!("{kind}/{file}: {error}"));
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
                    check_references(node, &mut used, false);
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

fn key(tester: &mut FretTester, key: KeyCode) {
    tester.dispatch(InputEvent::KeyDown {
        stroke: KeyStroke {
            physical_key: None,
            key,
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
            .active_prop(&tester.store, node.id, "studio-label")
            .filter(|value| value.as_str().is_some_and(|label| !label.is_empty()))
        {
            let mut metadata = tester
                .tree
                .authored_semantics(node.id)
                .cloned()
                .unwrap_or_default();
            metadata.label = Some(label.as_ref().into());
            tester
                .tree
                .node_mut(node.id)
                .and_then(|mut node| node.set_semantics(Some(metadata)))
                .unwrap();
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
        tester
            .tree
            .node_mut(field.id)
            .and_then(|mut node| node.set_semantics(Some(metadata)))
            .unwrap();
    }
}

fn validate_actions(tester: &mut FretTester, scope: NodeId) {
    let root = tester.root();
    let mut count = 0;
    for node in tester
        .snapshot()
        .nodes
        .into_iter()
        .filter(|node| node.semantics.actions.contains(SemanticsActions::ACTIVATE))
    {
        assert!(tester.tree.activate_semantic(root, node.id));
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

fn assert_trigger(tester: &FretTester, actions: &[UiAction], node: NodeId, name: &str) {
    assert!(
        matches!(actions, [UiAction::Trigger { source, action, .. }]
        if *source == node && tester.store.action_interner().resolve(*action) == Some(name)),
        "expected {name} from {node:?}, received {actions:?}"
    );
}

fn check_pointer_cue(tester: &mut FretTester, label: &str, action: &str, uri: &str) -> NodeId {
    let finder = Finder::Label(label).and(Finder::Role(SemanticsRole::Button));
    let [node] = finder.find(&tester.snapshot()).try_into().unwrap();
    tester.click(&finder, true).unwrap();
    let output = tester.take_output();
    assert_trigger(tester, &output.actions, node, action);
    let [cue] = output.cues.as_slice() else {
        panic!("unexpected cues: {:?}", output.cues)
    };
    assert_eq!((cue.source, cue.trigger), (node, CueTrigger::Click));
    assert_eq!(cue.cue, CueId(uri.into()));
    assert_eq!(cue.haptic, HapticKind::Light);
    node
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

fn revision(
    pack: &mut Pack,
    theme: &str,
    [width, height]: [u32; 2],
    prefix: &str,
    aliased: bool,
) -> UiBlueprint {
    let (alias, namespace) = if aliased {
        (r#" as="ui""#, "ui::")
    } else {
        ("", "")
    };
    let source = format!(
        r#"
import "{prefix}themes/{theme}.fret"{alias}
import "{prefix}gallery.fret"{alias}
template "Fixture" {{
    box id="viewport" width={width} height={height} bg=${namespace}surface.base padding=${namespace}space.lg {{
        use "{namespace}Gallery" id="gallery"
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
        let key = mounted_path(tester, &format!("${token}"));
        assert_eq!(tester.store.origin(key), Some(PathOrigin::Token));
        assert!(!matches!(tester.store.get(key), None | Some(UiValue::Null)));
    }
}

fn mount_gallery(blueprint: UiBlueprint, size: [u32; 2], rtl: bool) -> FretTester {
    mount_gallery_with_options(blueprint, size, rtl, MountOptions::default())
}

fn mount_gallery_with_options(
    blueprint: UiBlueprint,
    size: [u32; 2],
    rtl: bool,
    options: MountOptions,
) -> FretTester {
    let mut tester = FretTester::mount_with_options(
        blueprint,
        "Fixture",
        (size[0] as f32, size[1] as f32),
        &TAGS,
        gallery_data(),
        options,
    )
    .unwrap();
    register_mono(&mut tester);
    if rtl {
        tester
            .tree
            .set_root_language(Direction::Rtl, Some("ar".into()));
    }
    tester.pump(Duration::ZERO).unwrap();
    associate_text_fields(&mut tester);
    check_a11y_invariants(&tester.snapshot()).unwrap();
    tester
}

const APP_SIZE: [u32; 2] = [1024, 900];
const STUDIO_SIZE: [u32; 2] = [672, 560];
const MENU_CUE: &str = "@fret-ui/app/cues/menu-select";

#[test]
fn slider_and_select_scoped_styles_pass_sandbox_and_binding_generation() {
    let mut pack = Pack::read("app");
    pack.replace(
        "controls.fret",
        r#"
        import "@fret-ui/app/themes/light.fret"
        import "@fret-ui/app/components/slider.fret"
        import "@fret-ui/app/components/select.fret"
        template Main {
            use "Slider" label="Level" stops="{levels}" value="{level}"
            use "Select" label="Mode" open=#true options="{modes}" value="{mode}"
        }
    "#
        .into(),
    );
    let source = pack.load("controls.fret");
    let manifest = source.extract_manifest().unwrap();
    let expected = ["level", "levels", "mode", "modes"];
    let reads: BTreeSet<_> = manifest
        .read_paths
        .iter()
        .filter(|entry| !entry.name.starts_with('$'))
        .map(|entry| entry.name.as_str())
        .collect();
    assert_eq!(reads, BTreeSet::from(expected));
    let bindings = fret_bindgen::generate(&source, &Default::default()).unwrap();
    assert!(
        expected
            .iter()
            .all(|path| bindings.contains(&format!("\"{path}\"")))
    );
    assert!(
        ["stop", "option", "value"]
            .into_iter()
            .all(|name| !bindings.contains(&format!("\"{name}\"")))
    );

    let id = MountId("mod.controls".into());
    let mut policy = SandboxPolicy::for_mount(id.clone());
    for path in expected {
        policy.allow_read(path);
    }
    for asset in [
        "@fret-ui/app/themes/light.fret",
        "@fret-ui/app/components/slider.fret",
        "@fret-ui/app/components/select.fret",
        "@fret-ui/app/cues/click",
    ] {
        policy.allow_asset(asset);
    }
    // The sandbox requires the caller's action namespace when a registry is vendored into a mod.
    for component in ["slider", "select"] {
        let name = format!("components/{component}.fret");
        let source = std::str::from_utf8(&pack.assets[&name].0).unwrap();
        pack.replace(&name, source.replace("fret-ui-app.", "mod.controls."));
    }
    for action in [
        "mod.controls.slider.set",
        "mod.controls.select.toggle",
        "mod.controls.select.choose",
    ] {
        policy.allow_action(action, Default::default());
    }
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let level = store.key::<i64>("level");
    let _ = store.set_typed(level, 2);
    set_list(&mut store, "levels", [1, 2, 3].map(UiValue::I64));
    let mode = store.path("mode");
    let _ = store.set(mode, text("B"));
    set_list(&mut store, "modes", ["A", "B"].map(text));
    BlueprintDraft::new(pack.load("controls.fret"))
        .mount(&mut tree, &mut store, "Main", Some(id), &policy)
        .unwrap();
}

#[test]
fn registries_preserve_live_nodes_and_focus_on_reload() {
    for (kind, size) in [("app", APP_SIZE), ("studio", STUDIO_SIZE)] {
        let mut pack = Pack::read(kind);
        let prefix = format!("@fret-ui/{kind}/");
        let blueprint = revision(&mut pack, "light", size, &prefix, false);
        let mut tester = mount_gallery_with_options(
            blueprint.clone(),
            size,
            false,
            MountOptions {
                track_changes: true,
                ..Default::default()
            },
        );
        all_components_are_live(&pack, &tester, &blueprint);
        let root = keyed(&tester, "viewport");
        let mut tables = Tables::default();
        let mut grids = GridMounts::default();
        tester
            .sync_mount(|tree, store, mount, delta| {
                tables.apply_delta(tree, store, Some(mount), &delta, |_, _| {});
                assert!(
                    grids
                        .apply_delta(tree, store, mount, &delta, |_, _| {})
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

        key(&mut tester, KeyCode::Tab);
        let focus = tester.tree.focused().unwrap();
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
        let theme_file = "themes/light.fret".to_owned();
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
        let updated = revision(&mut pack, "light", size, &prefix, false);
        tester
            .reload(updated)
            .unwrap_or_else(|error| panic!("{kind} reload: {error}"));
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
    }
}

fn mounted_path(tester: &FretTester, name: &str) -> fret_data::PathId {
    tester
        .store
        .find_path(&tester.mounted().unwrap().namespace().qualify(name))
        .unwrap()
}

fn token(tester: &FretTester, name: &str) -> Color {
    let path = mounted_path(tester, name);
    let Some(UiValue::Color(color)) = tester.store.get(path) else {
        panic!("missing color token {name}")
    };
    *color
}

#[test]
fn app_bindings_focus_dismissal_and_cues_keep_their_contracts() {
    let mut pack = Pack::read("app");
    let source = revision(&mut pack, "light", APP_SIZE, "@fret-ui/app/", false);
    let manifest = source.extract_manifest().unwrap();
    for name in ["stop", "option", "value"] {
        assert!(
            !manifest.read_paths.iter().any(|entry| entry.name == name),
            "leaked {name}"
        );
    }
    let mut tester = mount_gallery(source, APP_SIZE, false);
    let apply = check_pointer_cue(
        &mut tester,
        "Apply settings",
        "fret-ui-app.button.activate",
        "@fret-ui/app/cues/click",
    );
    tester
        .tree
        .set_pseudo_state(apply, PseudoState::DISABLED, true);
    tester.pump(Duration::ZERO).unwrap();
    assert_eq!(
        tester.tree.style(apply).unwrap().background,
        token(&tester, "$surface.elevated")
    );
    let root = tester.root();
    assert!(!tester.tree.activate_semantic(root, apply));

    let field = Finder::Key("input").and(Finder::Role(SemanticsRole::TextInput));
    tester.click(&field, true).unwrap();
    let path = mounted_path(&tester, "project_name");
    let input = tester.tree.focused().unwrap();
    tester.dispatch(InputEvent::TextCommit("X".into()));
    let output = tester.take_output();
    assert!(output.actions.iter().any(|action| matches!(action, UiAction::SetPath { source, path: write, mode: fret_core::EditMode::Absolute(value), .. }
        if *source == input && *write == path && value.as_str().is_some_and(|text| text.contains('X')))));
    assert!(output.cues.is_empty());
    tester.pump(Duration::ZERO).unwrap();

    let archive = keyed(&tester, "menu-option-disabled");
    let disabled = tester.tree.semantic_node(archive).unwrap();
    assert_eq!(disabled.label.as_deref(), Some("Archive"));
    assert!(disabled.flags.contains(SemanticsFlags::DISABLED));
    assert!(disabled.actions.is_empty());
    let duplicate = check_pointer_cue(
        &mut tester,
        "Duplicate",
        "fret-ui-app.menu.select",
        MENU_CUE,
    );
    assert_eq!(
        tester
            .mounted()
            .unwrap()
            .active_prop(&tester.store, duplicate, "app-key"),
        Some(text("duplicate"))
    );

    let panel = keyed(&tester, "menu-panel");
    let mut layer = Layer::new(panel, LayerKind::Menu).with(|layer| {
        layer.block_shortcuts = true;
    });
    tester.tree.open_layer(tester.root(), layer).unwrap();
    assert_eq!(tester.tree.focused(), Some(duplicate));
    for expected in ["Export", "Duplicate", "Export"] {
        key(&mut tester, KeyCode::Tab);
        let focused = tester.tree.focused().unwrap();
        let semantics = tester.tree.semantic_node(focused).unwrap();
        assert_eq!(semantics.label.as_deref(), Some(expected));
        assert!(
            tester
                .tree
                .pseudo_state(focused)
                .contains(PseudoState::FOCUS_VISIBLE)
        );
    }
    tester.take_output();
    key(&mut tester, KeyCode::Escape);
    let output = tester.take_output();
    assert_trigger(&tester, &output.actions, panel, "fret-ui-app.menu.dismiss");
    assert!(tester.tree.layers().contains(panel));
    assert!(tester.tree.close_layer(panel));
    layer.dismiss_on_escape = true;
    layer.dismiss_on_backdrop = true;
    layer.dismiss_on_blur = true;
    tester.tree.open_layer(tester.root(), layer).unwrap();
    tester.dispatch(PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, [1.0, 1.0]));
    let output = tester.take_output();
    assert_trigger(&tester, &output.actions, panel, "fret-ui-app.menu.dismiss");
    assert!(output.cues.is_empty());
    assert!(!tester.tree.layers().contains(panel));
}

#[test]
fn studio_scrub_routes_the_pointer_and_marks_pointer_focus() {
    let mut pack = Pack::read("studio");
    let source = revision(&mut pack, "light", STUDIO_SIZE, "@fret-ui/studio/", false);
    let mut tester = mount_gallery(source, STUDIO_SIZE, false);
    check_pointer_cue(
        &mut tester,
        "−  Inspector",
        "fret-ui-studio.inspector.toggle",
        "@fret-ui/studio/cues/click",
    );
    let handle = Finder::Key("handle").and(Finder::Label("EV"));
    let [node] = handle.find(&tester.snapshot()).try_into().unwrap();
    tester.click(&handle, true).unwrap();
    let output = tester.take_output();
    assert_trigger(&tester, &output.actions, node, "fret-ui-studio.scrub.begin");
    let exposed_key = |id| {
        tester
            .mounted()
            .unwrap()
            .active_prop(&tester.store, id, "studio-key")
    };
    assert_eq!(exposed_key(node), Some(text("exposure")));
    let field = tester
        .snapshot()
        .nodes
        .into_iter()
        .find(|node| {
            node.semantics.role == SemanticsRole::TextInput
                && exposed_key(node.id) == Some(text("exposure"))
        })
        .unwrap()
        .id;
    let bounds = tester.tree.visual_bounds(field).unwrap();
    let point = [
        bounds.x + bounds.width / 2.0,
        bounds.y + bounds.height / 2.0,
    ];
    for event in [
        PointerPhase::Down(PointerButton::Primary),
        PointerPhase::Up(PointerButton::Primary),
    ] {
        assert_eq!(
            tester.dispatch(event.at(PointerId::Mouse, point)).target,
            Some(field)
        );
    }
    tester.pump(Duration::ZERO).unwrap();
    assert_eq!(tester.tree.focused(), Some(field));
    assert!(
        !tester
            .tree
            .pseudo_state(field)
            .contains(PseudoState::FOCUS_VISIBLE)
    );
    assert_eq!(
        tester.tree.style(field).unwrap().border_color,
        token(&tester, "$border.focus")
    );
    tester.dispatch(InputEvent::TextCommit("7".into()));
    key(&mut tester, KeyCode::Enter);
    let exposure = mounted_path(&tester, "studio_exposure");
    let output = tester.take_output();
    assert!(output.actions.iter().any(
        |action| matches!(action, UiAction::SetPath { source, path, .. }
        if *source == field && *path == exposure)
    ));
}

#[test]
fn app_grid_keeps_its_viewport_when_switching_to_matrix_bands() {
    let mut pack = Pack::read("app");
    pack.replace(
        "matrix.fret",
        r#"
        import "@fret-ui/app/themes/light.fret"
        import "@fret-ui/app/components/data_grid.fret"
        template Main {
            use "DataGrid" viewport_height=40 row_heights="{rows}" column_widths="{columns}"
        }
    "#
        .into(),
    );
    let mut tester = FretTester::mount_with_options(
        pack.load("matrix.fret"),
        "Main",
        (120.0, 48.0),
        &TAGS,
        DataStore::new(),
        MountOptions {
            track_changes: true,
            ..Default::default()
        },
    )
    .unwrap();
    tester.pump(Duration::ZERO).unwrap();
    let mut grids = GridMounts::default();
    tester
        .sync_mount(|tree, store, mount, delta| {
            assert!(
                grids
                    .apply_delta(tree, store, mount, &delta, |_, _| {})
                    .is_empty()
            );
        })
        .unwrap();
    let viewport = keyed(&tester, "data-grid-viewport");
    assert!(grids.get(viewport).is_some());
    set_list(&mut tester.store, "rows", [12, 18].map(UiValue::I64));
    set_list(&mut tester.store, "columns", [24, 32, 40].map(UiValue::I64));
    tester.pump(Duration::ZERO).unwrap();
    tester
        .sync_mount(|tree, store, mount, delta| {
            assert!(delta.removed.is_empty() && delta.spawned.is_empty());
            assert!(
                grids
                    .apply_delta(tree, store, mount, &delta, |_, _| {})
                    .is_empty()
            );
        })
        .unwrap();
    assert_eq!(keyed(&tester, "data-grid-viewport"), viewport);
    let grid = grids.get_mut(viewport).unwrap();
    assert_eq!(grid.content_size(), [96.0, 30.0]);
    grid.set_viewport([120.0, 40.0]).unwrap();
    grid.insert_cell(
        Cell::new(1, 2),
        GridItem {
            key: 7,
            value: text("Preview"),
        },
    )
    .unwrap();
    let plan = grid
        .sync_nodes(&mut tester.tree, viewport, &[], |_, _| {})
        .unwrap();
    assert_eq!(plan.tiles.len(), 6);
    let cell = grid.node(GridSlot::Item(7)).unwrap();
    assert_eq!(tester.tree.parent(cell), Some(viewport));
}

#[test]
fn copied_subdirectory_and_namespaced_imports_match_package_imports() {
    for (kind, size) in [("app", APP_SIZE), ("studio", STUDIO_SIZE)] {
        let prefix = format!("@fret-ui/{kind}/");
        let mut baseline = None;
        for (folder, alias) in [
            (prefix.as_str(), false),
            ("ui/", false),
            (prefix.as_str(), true),
            ("ui/", true),
        ] {
            let mut pack = Pack::read(kind);
            if folder == "ui/" {
                pack.assets = pack
                    .assets
                    .into_iter()
                    .map(|(file, asset)| (format!("ui/{file}"), asset))
                    .collect();
            }
            let source = revision(&mut pack, "light", size, folder, alias);
            assert!(source.dependencies.iter().all(|dep| {
                dep.uri.as_str() == "fixture.fret" || dep.uri.as_str().starts_with(folder)
            }));
            let manifest = source.extract_manifest().unwrap();
            let templates: Vec<_> = manifest
                .templates
                .iter()
                .map(|entry| {
                    entry
                        .name
                        .strip_prefix("ui::")
                        .unwrap_or(&entry.name)
                        .to_owned()
                })
                .collect();
            let cues: BTreeSet<_> = manifest
                .assets
                .iter()
                .filter(|entry| entry.name.contains("/cues/") || entry.name.starts_with("cues/"))
                .map(|entry| entry.name.clone())
                .collect();
            let mut tester = mount_gallery(source, size, false);
            let fingerprint = tester.draw_list().fingerprint();
            if kind == "app" {
                assert!(cues.contains(MENU_CUE));
                check_pointer_cue(
                    &mut tester,
                    "Duplicate",
                    "fret-ui-app.menu.select",
                    MENU_CUE,
                );
            }
            let result = (templates, cues, fingerprint);
            if let Some(expected) = &baseline {
                assert_eq!(&result, expected, "{folder}, alias={alias}");
            } else {
                baseline = Some(result);
            }
        }
    }
}

#[test]
fn studio_outliner_indentation_follows_the_theme_spacing() {
    let mut pack = Pack::read("studio");
    let mut tester = mount_gallery(
        revision(&mut pack, "light", STUDIO_SIZE, "", false),
        STUDIO_SIZE,
        false,
    );
    let labels = ["Scene root", "Camera Rig"];
    let buttons = labels.map(|label| {
        let [node] = Finder::Label(label)
            .and(Finder::Role(SemanticsRole::Button))
            .find(&tester.snapshot())
            .try_into()
            .unwrap();
        node
    });
    let indent = |tester: &FretTester| {
        let [root, child] = buttons.map(|id| tester.tree.visual_bounds(id).unwrap().x);
        child - root
    };
    assert_eq!(indent(&tester), 12.0);
    let theme = "themes/light.fret";
    let source = std::str::from_utf8(&pack.assets[theme].0).unwrap();
    pack.replace(theme, source.replace("space.xl 12", "space.xl 19"));
    tester
        .reload(revision(&mut pack, "light", STUDIO_SIZE, "", false))
        .unwrap();
    tester.pump(Duration::ZERO).unwrap();
    assert_eq!(indent(&tester), 19.0);
}

fn compare_goldens(kind: &'static str, size: [u32; 2], cases: &[(&str, &str, bool)]) {
    let mut renderer = GoldenRenderer::new().unwrap();
    let mut pack = Pack::read(kind);
    let prefix = format!("@fret-ui/{kind}/");
    for &(case, theme, rtl) in cases {
        let source = revision(&mut pack, theme, size, &prefix, false);
        let tester = mount_gallery(source, size, rtl);
        let glyphs = tester.draw_list().glyphs();
        assert!(!glyphs.is_empty());
        assert!(
            glyphs.iter().all(|glyph| glyph.key.glyph_id != 0),
            "{kind}/{case} contains a .notdef glyph"
        );
        let capture = renderer.capture(&tester, size).unwrap();
        assert!(capture.stats.draw_calls > 0 && capture.stats.glyph_instances > 0);
        match_golden(
            &path(&format!("../fret-test/tests/goldens/{kind}-{case}.png")),
            &capture.image,
            GoldenTolerance {
                max_channel_delta: 2,
                max_differing_pixels: 32,
            },
        )
        .unwrap();
    }
}

#[test]
#[cfg_attr(
    not(feature = "registry-goldens"),
    ignore = "requires a native GPU adapter"
)]
fn app_goldens_use_srgb_without_missing_glyphs() {
    compare_goldens(
        "app",
        APP_SIZE,
        &[
            ("light", "light", false),
            ("dark", "dark", false),
            ("rtl", "light", true),
            ("high-contrast", "high-contrast", false),
        ],
    );
}

#[test]
#[cfg_attr(
    not(feature = "registry-goldens"),
    ignore = "requires a native GPU adapter"
)]
fn studio_goldens_use_srgb() {
    compare_goldens(
        "studio",
        STUDIO_SIZE,
        &[
            ("light", "light", false),
            ("dark", "dark", false),
            ("rtl", "light", true),
        ],
    );
}
