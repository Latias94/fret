use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    fs,
    path::Path,
};

use fret_compiler::{
    CompileOptions, CompileOutput, MANIFEST_FILENAME, MemoryPackageFs, PackageRole,
    blake3_128_domain, compile_package, format_source, parse_manifest,
};
use fret_loader::{
    BundleRole, SectionKind, verify_flat_expr_dag_directory, verify_fretb_envelope,
    verify_host_bus_bindings,
};
use fret_syntax::{
    SyntaxKind,
    ast::{Actual, AstNode, Module, Property},
    decode_string_literal,
};

const REGISTRY: &str = "registries/stories";
const STORY_HEADER: &str = "// fret-story ";
const DEPENDENCIES: [(&str, &str); 5] = [
    ("@fret_ui/app", "fret-ui-app"),
    ("@fret_ui/game", "fret-ui-game"),
    ("@fret_ui/hud_recipes", "recipes/hud"),
    ("@fret_ui/icons", "fret-ui-icons"),
    ("@fret_ui/studio", "fret-ui-studio"),
];
const CONSUMER_HELPERS: [&str; 3] = [
    "app/_collections_page.fret",
    "app/_command_palette.fret",
    "app/_craft_page.fret",
];
const INTERNAL_MODULES: [&str; 3] = [
    "app/_gallery_palette.fret",
    "app/_page_styles.fret",
    "app/_themes.fret",
];

struct Story {
    path: &'static str,
    id: &'static str,
    alias: &'static str,
    title: &'static str,
    symbols: &'static [&'static str],
    viewport: [u32; 2],
    fixture: Option<&'static str>,
}

const STORIES: [Story; 23] = [
    Story {
        path: "app/collections.fret",
        id: "app.collections",
        alias: "AppCollections",
        title: "Exports and preview assets",
        symbols: &[
            "Toolbar",
            "Button",
            "Card",
            "CardFrame",
            "DataTable",
            "Pagination",
            "DataGrid",
            "EmptyState",
        ],
        viewport: [1220, 860],
        fixture: Some("app.collections"),
    },
    Story {
        path: "app/controls.fret",
        id: "app.controls",
        alias: "AppControls",
        title: "App input and choice controls",
        symbols: &[
            "Input",
            "InputGroup",
            "Autocomplete",
            "CheckboxGroup",
            "RangeSlider",
            "Stepper",
            "Toggle",
            "ToggleGroup",
            "ButtonGroup",
            "Button",
        ],
        viewport: [720, 760],
        fixture: None,
    },
    Story {
        path: "app/craft.fret",
        id: "app.craft",
        alias: "AppCraft",
        title: "Control craft and overlays",
        symbols: &[
            "Card",
            "CardFrame",
            "Button",
            "HoldButton",
            "Tabs",
            "Accordion",
            "Collapsible",
            "ProgressBar",
            "Meter",
            "Switch",
            "Spinner",
            "Popover",
            "Tooltip",
            "Menu",
            "Sheet",
            "Drawer",
            "HoverCard",
            "Alert",
            "Badge",
        ],
        viewport: [1220, 860],
        fixture: Some("app.craft"),
    },
    Story {
        path: "app/datetime.fret",
        id: "app.datetime",
        alias: "AppDateTime",
        title: "Schedule a visit",
        symbols: &[
            "Calendar",
            "CalendarBody",
            "DateField",
            "DateSegments",
            "DatePicker",
            "DateTimePicker",
            "TimePicker",
            "TimeSegments",
        ],
        viewport: [768, 640],
        fixture: None,
    },
    Story {
        path: "app/overlays.fret",
        id: "app.overlays",
        alias: "AppOverlays",
        title: "App overlays",
        symbols: &[
            "AlertDialog",
            "CommandPalette",
            "ContextMenu",
            "Button",
            "Submenu",
            "ToastViewport",
            "Toast",
            "UndoToast",
        ],
        viewport: [720, 760],
        fixture: None,
    },
    Story {
        path: "app/pin_input.fret",
        id: "app.pin-input",
        alias: "AppPinInput",
        title: "Verification code",
        symbols: &["PinInput"],
        viewport: [560, 544],
        fixture: None,
    },
    Story {
        path: "app/surfaces.fret",
        id: "app.surfaces",
        alias: "AppSurfaces",
        title: "App surfaces and feedback",
        symbols: &[
            "Breadcrumb",
            "Avatar",
            "Tag",
            "StatusIcon",
            "Kbd",
            "Carousel",
            "FileDropzone",
            "Progress",
            "SparkBar",
            "CapacityMeter",
            "Skeleton",
            "ScrollArea",
            "Empty",
        ],
        viewport: [720, 760],
        fixture: None,
    },
    Story {
        path: "app/tag_input.fret",
        id: "app.tag-input",
        alias: "AppTagInput",
        title: "Project tags",
        symbols: &["TagInput"],
        viewport: [560, 420],
        fixture: None,
    },
    Story {
        path: "app/virtual_collections.fret",
        id: "app.virtual_collections",
        alias: "AppVirtualCollections",
        title: "Windowed option lists",
        symbols: &["Combobox", "Autocomplete", "Select", "CommandPalette"],
        viewport: [480, 420],
        fixture: None,
    },
    Story {
        path: "app/workspace.fret",
        id: "app.workspace",
        alias: "AppWorkspace",
        title: "Project workspace",
        symbols: &[
            "Frame",
            "FramePanel",
            "Form",
            "Field",
            "NumberField",
            "Select",
            "Slider",
            "Fieldset",
            "Checkbox",
            "Switch",
            "Button",
            "Card",
            "TextArea",
            "Separator",
            "PasswordInput",
            "ConfirmDialog",
            "CardFrame",
            "SearchInput",
            "EmptyState",
            "Dialog",
            "SegmentedControl",
            "RadioGroup",
            "Combobox",
            "Badge",
        ],
        viewport: [1220, 990],
        fixture: Some("app.workspace"),
    },
    Story {
        path: "coexistence.fret",
        id: "coexistence",
        alias: "Coexistence",
        title: "App settings in a Studio workspace",
        symbols: &["app::Input", "app::NumberField", "studio::StatusBar"],
        viewport: [520, 240],
        fixture: None,
    },
    Story {
        path: "game/combat_and_rpg.fret",
        id: "game.combat-and-rpg",
        alias: "GameCombatAndRpg",
        title: "Combat and RPG overlays",
        symbols: &[
            "CastBar",
            "AuraStrip",
            "PromptLegend",
            "StatDiffCard",
            "TurnTimeline",
            "PartyFrame",
            "SubtitleOverlay",
            "PerfOverlay",
            "ToastQueue",
        ],
        viewport: [912, 860],
        fixture: None,
    },
    Story {
        path: "game/hud_kit_suite.fret",
        id: "game.hud-kit-suite",
        alias: "GameHudKitSuite",
        title: "Controller-backed HUD",
        symbols: &[
            "hud::ResourceBar",
            "hud::CompassBar",
            "hud::ThreatRing",
            "hud::DamageNumberPool",
            "hud::CombatFeed",
            "hud::WorldMarkerPool",
            "hud::MinimapFrame",
            "hud::NameplatePool",
            "hud::CrossHotbar",
            "hud::ChatOverlay",
            "hud::SeatModalHost",
            "hud::TouchControls",
        ],
        viewport: [1024, 816],
        fixture: None,
    },
    Story {
        path: "game/pause_menu.fret",
        id: "game.pause-menu",
        alias: "GamePauseMenu",
        title: "Pause inside a play-in-editor pane",
        symbols: &["PauseMenuShell", "HudButton"],
        viewport: [960, 360],
        fixture: None,
    },
    Story {
        path: "game/tactical_hud.fret",
        id: "game.tactical-hud",
        alias: "GameTacticalHud",
        title: "Tactical HUD",
        symbols: &[
            "Scoreboard",
            "DeathRecap",
            "ObjectiveBanner",
            "HudLabel",
            "HudProgress",
            "HudFill",
            "HudSafeFrame",
            "VitalBar",
            "ActionPromptChip",
            "InventoryGrid",
            "InventorySlotCard",
            "WorldMarkerPin",
        ],
        viewport: [800, 680],
        fixture: None,
    },
    Story {
        path: "game/transition_curtain.fret",
        id: "game.transition-curtain",
        alias: "GameTransitionCurtain",
        title: "Loading the next scene",
        symbols: &["TransitionCurtain"],
        viewport: [640, 360],
        fixture: None,
    },
    Story {
        path: "hud/mission.fret",
        id: "hud.mission",
        alias: "HudMission",
        title: "Mission HUD",
        symbols: &[
            "Hotbar",
            "DialogBox",
            "QuestTracker",
            "RadialWheel",
            "HoldAction",
            "InventoryTransfer",
            "KeybindCapture",
            "TypewriterDialog",
        ],
        viewport: [720, 920],
        fixture: None,
    },
    Story {
        path: "studio/canvas_workspace.fret",
        id: "studio.canvas_workspace",
        alias: "StudioCanvasWorkspace",
        title: "Studio canvas workspace",
        symbols: &[
            "NodeGraph",
            "TimelineEditor",
            "DopeSheet",
            "CurveEditor",
            "Vec2Row",
            "Vec4Row",
        ],
        viewport: [720, 540],
        fixture: None,
    },
    Story {
        path: "studio/editors.fret",
        id: "studio.editors",
        alias: "StudioEditors",
        title: "Studio asset and property editors",
        symbols: &[
            "AssetPickerPopover",
            "AssetPickerRow",
            "ColorPickerPopover",
            "ColorPickerPalette",
            "WorkbenchColorPicker",
            "PropertyGroup",
            "PropertyInspector",
            "WorkbenchInspector",
            "PreviewInspector",
            "PreviewAssetRow",
            "WorkbenchOutliner",
            "OutlinerRow",
            "TreeOutlinerRow",
            "WorkbenchOutlinerRow",
            "DataTable",
        ],
        viewport: [720, 820],
        fixture: None,
    },
    Story {
        path: "studio/inspector_scale.fret",
        id: "studio.inspector-scale",
        alias: "StudioInspectorScale",
        title: "Inspector text scaling",
        symbols: &["PropertyInspector", "PropertyRow"],
        viewport: [720, 480],
        fixture: None,
    },
    Story {
        path: "studio/tools.fret",
        id: "studio.tools",
        alias: "StudioTools",
        title: "Studio commands and chrome",
        symbols: &[
            "MenuBar",
            "Breadcrumb",
            "IconButton",
            "ToggleButton",
            "CommandPalette",
            "ContextMenu",
            "Submenu",
            "SplitPanel",
            "CanvasEditors",
            "DevTools",
            "DevToolsElement",
            "LogRow",
        ],
        viewport: [720, 800],
        fixture: None,
    },
    Story {
        path: "studio/vector_scrub.fret",
        id: "studio.vector-scrub",
        alias: "StudioVectorScrub",
        title: "Vector scrubbing in a narrow inspector",
        symbols: &["Vec3Row"],
        viewport: [640, 320],
        fixture: None,
    },
    Story {
        path: "studio/workspace.fret",
        id: "studio.workspace",
        alias: "StudioWorkspace",
        title: "Studio workspace",
        symbols: &[
            "DockTabBar",
            "ToolStrip",
            "TreeOutliner",
            "AssetGrid",
            "AssetTile",
            "InspectorSection",
            "Vec3Row",
            "PropertyRow",
            "ScrubNumber",
            "ColorField",
            "AssetReferenceField",
            "LogConsole",
            "StatusBar",
        ],
        viewport: [672, 560],
        fixture: Some("studio.workspace"),
    },
];
const APP_MANIFEST: &str = r#"
[package]
name = "registry_stories_app"
version = "1.0.0"
role = "app"
entry = "src/main.fret"

[dependencies]
"@fret_ui/stories" = { path = "../registries/stories" }

[exports]
"." = "src/main.fret"
"#;

fn repo_root() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
}

fn collect_files(directory: &Path, paths: &mut Vec<String>) {
    let entries = fs::read_dir(directory)
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", directory.display()));
    for entry in entries {
        let entry = entry.expect("registry directory entry");
        let path = entry.path();
        if entry.file_type().expect("registry file type").is_dir() {
            collect_files(&path, paths);
        } else {
            paths.push(
                path.strip_prefix(repo_root())
                    .expect("repository-relative path")
                    .to_str()
                    .expect("UTF-8 registry path")
                    .replace('\\', "/"),
            );
        }
    }
}

fn registry_fs() -> MemoryPackageFs {
    let mut package_fs = MemoryPackageFs::new();
    let mut paths = Vec::new();
    collect_files(&repo_root().join(REGISTRY), &mut paths);
    for (_, package) in DEPENDENCIES {
        collect_files(&repo_root().join("registries").join(package), &mut paths);
    }
    for path in paths {
        let bytes = fs::read(repo_root().join(&path))
            .unwrap_or_else(|error| panic!("failed to read {path}: {error}"));
        package_fs.insert_bytes(path, bytes);
    }
    package_fs
}

fn compile_clean(package_fs: &MemoryPackageFs, root: &str) -> CompileOutput {
    let output = compile_package(package_fs, root, None, &CompileOptions::default());
    assert!(
        output.diagnostics.is_empty(),
        "{root} compilation diagnostics:\n{:#?}",
        output.diagnostics
    );
    output
}

#[derive(Debug, PartialEq, Eq)]
enum HeaderValue {
    Number(u32),
    Text(String),
    Symbols(Vec<String>),
    Viewport([u32; 2]),
}

// The compiler's test target has no JSON dependency. Parse the catalog's closed JSON schema.
struct HeaderJson<'a>(&'a str);

impl HeaderJson<'_> {
    fn take(&mut self, token: char) -> bool {
        self.0 = self.0.trim_start_matches([' ', '\t', '\r', '\n']);
        if let Some(rest) = self.0.strip_prefix(token) {
            self.0 = rest;
            true
        } else {
            false
        }
    }

    fn expect(&mut self, token: char) -> Result<(), String> {
        self.take(token)
            .then_some(())
            .ok_or_else(|| format!("expected {token:?}"))
    }

    fn next_char(&mut self) -> Option<char> {
        let mut chars = self.0.chars();
        let ch = chars.next()?;
        self.0 = chars.as_str();
        Some(ch)
    }

    fn hex_escape(&mut self) -> Option<u16> {
        let (digits, rest) = self.0.split_at_checked(4)?;
        if !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        self.0 = rest;
        u16::from_str_radix(digits, 16).ok()
    }

    fn unicode_escape(&mut self) -> Option<char> {
        let first = self.hex_escape()?;
        let second = if (0xd800..=0xdbff).contains(&first) {
            self.0 = self.0.strip_prefix("\\u")?;
            Some(self.hex_escape()?)
        } else {
            None
        };
        char::decode_utf16(std::iter::once(first).chain(second))
            .next()?
            .ok()
    }

    fn string(&mut self) -> Result<String, String> {
        self.expect('"')?;
        let mut value = String::new();
        while let Some(ch) = self.next_char() {
            value.push(match ch {
                '"' => return Ok(value),
                '\\' => match self.next_char() {
                    Some(ch @ ('"' | '\\' | '/')) => ch,
                    Some('b') => '\u{8}',
                    Some('f') => '\u{c}',
                    Some('n') => '\n',
                    Some('r') => '\r',
                    Some('t') => '\t',
                    Some('u') => self.unicode_escape().ok_or("invalid Unicode escape")?,
                    _ => return Err("invalid JSON escape".into()),
                },
                '\0'..='\u{1f}' => return Err("unescaped control in JSON string".into()),
                _ => ch,
            });
        }
        Err("unterminated JSON string".into())
    }

    fn number(&mut self) -> Result<u32, String> {
        self.0 = self.0.trim_start_matches([' ', '\t', '\r', '\n']);
        let length = self.0.bytes().take_while(u8::is_ascii_digit).count();
        let (digits, rest) = self.0.split_at(length);
        if digits.len() > 1 && digits.starts_with('0') {
            return Err("leading zero in JSON integer".into());
        }
        self.0 = rest;
        digits
            .parse()
            .map_err(|_| "expected unsigned JSON integer".into())
    }

    fn symbols(&mut self) -> Result<Vec<String>, String> {
        self.expect('[')?;
        let mut symbols = Vec::new();
        if !self.take(']') {
            loop {
                symbols.push(self.string()?);
                if self.take(']') {
                    break;
                }
                self.expect(',')?;
            }
        }
        Ok(symbols)
    }

    fn viewport(&mut self) -> Result<[u32; 2], String> {
        self.expect('[')?;
        let width = self.number()?;
        self.expect(',')?;
        let height = self.number()?;
        self.expect(']')?;
        Ok([width, height])
    }

    fn parse(mut self) -> Result<BTreeMap<String, HeaderValue>, String> {
        self.expect('{')?;
        let mut fields = BTreeMap::new();
        loop {
            let name = self.string()?;
            self.expect(':')?;
            let value = match name.as_str() {
                "schema" => HeaderValue::Number(self.number()?),
                "title" | "fixture" => HeaderValue::Text(self.string()?),
                "symbols" => HeaderValue::Symbols(self.symbols()?),
                "viewport" => HeaderValue::Viewport(self.viewport()?),
                _ => return Err(format!("unexpected story metadata field {name:?}")),
            };
            if fields.insert(name.clone(), value).is_some() {
                return Err(format!("duplicate story metadata field {name:?}"));
            }
            if self.take('}') {
                break;
            }
            self.expect(',')?;
        }
        if !self.0.trim_matches([' ', '\t', '\r', '\n']).is_empty() {
            return Err("trailing input after JSON object".into());
        }
        Ok(fields)
    }
}

fn assert_story_metadata(json: &str, story: &Story, module: &str) {
    use HeaderValue::{Number, Symbols, Text, Viewport};

    let mut expected = BTreeMap::from([
        ("schema".into(), Number(1)),
        ("title".into(), Text(story.title.into())),
        (
            "symbols".into(),
            Symbols(story.symbols.iter().map(|&symbol| symbol.into()).collect()),
        ),
        ("viewport".into(), Viewport(story.viewport)),
    ]);
    if let Some(fixture) = story.fixture {
        expected.insert("fixture".into(), Text(fixture.into()));
    }
    let actual = HeaderJson(json)
        .parse()
        .unwrap_or_else(|error| panic!("{module}: invalid story header: {error}"));
    assert_eq!(actual, expected, "{module} story metadata");
}

fn assert_catalog_aliases(index: &Module) {
    let mut actual = BTreeMap::new();
    for reexport in index.reexports() {
        assert!(
            reexport
                .visibility()
                .is_some_and(|export| !export.is_package())
        );
        let source = reexport.source().expect("story re-export source");
        let path = decode_string_literal(source.text()).expect("story module path");
        for item in reexport
            .selection()
            .expect("story re-export selection")
            .items()
        {
            let alias = item
                .alias()
                .expect("story alias")
                .syntax()
                .text()
                .to_owned();
            let name = item.name().expect("story export name");
            assert_eq!(name.syntax().text(), "Story", "{alias} in {path}");
            assert!(
                actual.insert(alias, path.clone()).is_none(),
                "duplicate re-export in {path}"
            );
        }
    }
    let expected = STORIES
        .iter()
        .map(|story| (story.alias.to_owned(), format!("./{}", story.path)))
        .collect::<BTreeMap<_, _>>();
    assert_eq!(actual, expected, "root story aliases");
}

#[test]
fn story_inventory_exports_metadata_and_format_are_canonical() {
    let registry = repo_root().join(REGISTRY);
    let mut paths = Vec::new();
    collect_files(&registry, &mut paths);
    let actual_modules = paths
        .iter()
        .filter(|path| path.ends_with(".fret"))
        .map(|path| {
            path.strip_prefix("registries/stories/")
                .expect("story path")
        })
        .collect::<BTreeSet<_>>();
    let sources = STORIES
        .iter()
        .map(|story| (story.path, Some(story)))
        .chain(
            CONSUMER_HELPERS
                .into_iter()
                .chain(INTERNAL_MODULES)
                .chain(["index.fret"])
                .map(|path| (path, None)),
        )
        .collect::<BTreeMap<_, _>>();
    assert_eq!(sources.len(), 30);
    let expected_modules = sources
        .keys()
        .map(|path| format!("src/{path}"))
        .collect::<BTreeSet<_>>();
    assert_eq!(
        actual_modules,
        expected_modules.iter().map(String::as_str).collect()
    );

    let manifest = fs::read_to_string(registry.join(MANIFEST_FILENAME)).expect("stories manifest");
    let (manifest, _, diagnostics) = parse_manifest(&registry_fs(), REGISTRY, &manifest, None);
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    let manifest = manifest.expect("valid stories manifest");
    assert_eq!(manifest.name, "@fret_ui/stories");
    assert_eq!(manifest.role, PackageRole::Library);
    assert_eq!(manifest.version, [1, 0, 0]);
    assert_eq!(
        manifest
            .dependencies
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        DEPENDENCIES.map(|(name, _)| name)
    );
    for (name, package) in DEPENDENCIES {
        assert_eq!(
            manifest.dependencies[name].path,
            Some(format!("../{package}"))
        );
    }
    let expected_exports = STORIES
        .iter()
        .map(|story| story.path)
        .chain(CONSUMER_HELPERS)
        .chain(["index.fret"])
        .map(|path| (format!("./{path}"), format!("src/{path}")))
        .chain([(".".to_owned(), "src/index.fret".to_owned())])
        .collect();
    assert_eq!(manifest.exports, expected_exports);

    for (path, story) in sources {
        let module = format!("src/{path}");
        let source = fs::read_to_string(registry.join(&module))
            .unwrap_or_else(|error| panic!("failed to read {module}: {error}"));
        let headers = source
            .lines()
            .filter(|line| line.trim_start().starts_with(STORY_HEADER))
            .count();
        assert_eq!(
            headers,
            usize::from(story.is_some()),
            "{module} story header count"
        );
        let body = if let Some(story) = story {
            let (metadata, body) = source.split_once('\n').expect("story metadata line");
            let json = metadata
                .strip_prefix(STORY_HEADER)
                .unwrap_or_else(|| panic!("{module} must start with a story header"));
            assert_story_metadata(json, story, &module);
            assert_eq!(
                body.lines()
                    .filter(|line| line.starts_with("@story("))
                    .collect::<Vec<_>>(),
                [format!("@story(\"{}\")", story.id)],
                "{module}"
            );

            // Until the formatter follow-up preserves leading catalog comments, format the module body.
            body
        } else {
            assert!(!source.contains("@story("), "{module}");
            &source
        };
        assert!(body.starts_with("@fret(1)\n"), "{module} version header");
        for legacy in [
            "@fret-ui/",
            "@tokens",
            "@class(",
            "$(",
            "style (",
            "layer base",
            "template ",
            "padding-",
            "min-width",
            "max-width",
            "min-height",
            "max-height",
            "flex-",
            "align-items",
            "justify-content",
        ] {
            assert!(!body.contains(legacy), "legacy `{legacy}` in {module}");
        }
        let lowercase = source.to_lowercase();
        assert!(
            !lowercase.contains(concat!("om", "ega")) && !lowercase.contains("route \u{03c9}"),
            "{module} retired route name"
        );
        let formatted = format_source(&source)
            .unwrap_or_else(|error| panic!("failed to format {module}: {error}"));
        assert_eq!(formatted, source, "{module} full-file canonical formatting");

        let parsed = fret_syntax::parse(&source);
        assert!(parsed.is_ok(), "{module}: {:#?}", parsed.diagnostics());
        let ast = Module::cast(parsed.root()).expect("story module AST");
        if path == "index.fret" {
            assert_catalog_aliases(&ast);
        } else if story.is_some() {
            let component = ast
                .components()
                .find(|component| {
                    component
                        .name()
                        .is_some_and(|name| name.syntax().text() == "Story")
                })
                .unwrap_or_else(|| panic!("{module} lacks a Story component"));
            assert!(
                component
                    .visibility()
                    .is_some_and(|export| !export.is_package()),
                "{module} must export Story"
            );
        }
        for node in parsed.root().descendants() {
            let property = match node.kind() {
                SyntaxKind::Actual => Actual::cast(node).and_then(|arg| arg.key()),
                SyntaxKind::Property => Property::cast(node).and_then(|prop| prop.key()),
                _ => continue,
            };
            if let Some(key) = property {
                let name = key.syntax().text();
                assert!(
                    !matches!(name, "style" | "padding" | "width" | "height"),
                    "legacy `{name}` in {module}"
                );
            }
        }
    }
}

#[test]
fn stories_library_compiles_cleanly() {
    let output = compile_clean(&registry_fs(), REGISTRY);
    assert!(output.fretb.is_none(), "{REGISTRY} must be a library");
}

#[test]
fn all_catalog_stories_link_into_a_verified_app_bundle() {
    let mut package_fs = registry_fs();
    let mut source = String::from(
        "@fret(1)\n\
         import \"@fret_ui/stories\" as stories\n\
         import { GalleryCommandPalette } from \"@fret_ui/stories/app/_command_palette.fret\"\n\
         export component Catalog() {\n    col(w: 100vw) {\n",
    );
    for story in &STORIES {
        writeln!(source, "        stories::{}()", story.alias).expect("write harness story");
    }
    source.push_str("        GalleryCommandPalette(show_trigger: true)\n    }\n}\n");
    package_fs.insert_text("stories_app/fret.toml", APP_MANIFEST);
    package_fs.insert_text("stories_app/src/main.fret", source);

    let output = compile_clean(&package_fs, "stories_app");
    let snapshot = output.abi_snapshot.expect("story catalog App ABI");
    let bytes = output.fretb.expect("linked story catalog bundle");
    let (header, sections) = verify_fretb_envelope(
        &bytes,
        Some(snapshot.host_schema_hash),
        &CompileOptions::default().mount_profile,
        blake3_128_domain,
        |_, _| false,
    )
    .expect("verified story catalog envelope");
    assert_eq!(header.role, BundleRole::App);
    assert_eq!(header.binding_hash, snapshot.host_schema_hash);
    assert_eq!(header.presentation_hash, snapshot.presentation_hash);

    let section = |kind| {
        sections
            .iter()
            .flatten()
            .find(|section| section.kind == kind)
            .unwrap_or_else(|| panic!("missing {kind:?} section"))
            .slice(&bytes)
            .expect("verified section bytes")
    };
    let bus = verify_host_bus_bindings(section(SectionKind::HostBusBindings))
        .expect("verified story catalog host bus");
    assert!(bus.header.control_wrap_count > 0);
    let (dag_count, _) =
        verify_flat_expr_dag_directory(section(SectionKind::FlatExprDag), header.role)
            .expect("verified story catalog expression DAG directory");
    assert!(dag_count > 0);

    for story in &STORIES {
        let path = format!("{REGISTRY}/src/{}", story.path);
        assert!(
            output.node_sources.iter().any(|node| node.path == path),
            "{} did not contribute nodes to the bundle",
            story.id,
        );
    }
}
