#![cfg(not(target_arch = "wasm32"))]

use std::time::Duration;

use fret_a11y::{
    Accessibility, GraftTarget,
    accesskit::{NodeId as AccessId, Role, TreeId},
};
use fret_base::TreeRow;
use fret_core::{InputEvent, KeyCode, KeyStroke, layout::Direction, text::TextLayoutCache};
use fret_data::{
    DataStore, UiValue,
    asset::{
        AssetBytes, AssetUri, CompositeAssetProvider, LoadOutcome, MemoryAssetProvider,
        load_blueprint,
    },
    i18n::{L10nRequest, Localizer},
};
use fret_test::FretTester;
use fret_ui_assets::BuiltinAssetProvider;

const SOURCE: &[u8] = br#"
@fret(1)
import "@fret-ui/app/components/field.fret" as app
import "@fret-ui/studio/components/tree_outliner.fret" as studio
import "@fret-ui/studio/themes/dark.fret"
theme dark @theme(palette: "dark") {
    import "@fret-ui/app/themes/dark.fret" as app
}

extern field_label: String
state samples: Int = 8
state selection: String = "scene"
action rename(Object) = "scene.rename"

template Main {
    box @theme(apply: "dark") {
        width: 400px
        flex-direction: "column"
        app::NumberField(label: field_label, value: samples)
        studio::TreeOutliner(selection <=> selection, selection_mode: "single") {
            on rename(request) => emit rename(request)
        }
    }
}
"#;

struct Catalog {
    locale: &'static str,
    messages: &'static [(&'static str, &'static str)],
}

impl Localizer for Catalog {
    fn revision(&self) -> u64 {
        0
    }

    fn locale(&self) -> &str {
        self.locale
    }

    fn direction(&self) -> Direction {
        Direction::Ltr
    }

    fn format(&self, request: &L10nRequest<'_>, out: &mut String) -> bool {
        let Some((_, pattern)) = self.messages.iter().find(|(key, _)| *key == request.key) else {
            return false;
        };
        if let Some((prefix, suffix)) = pattern.split_once("{label}") {
            let mut args = request.args();
            let Some(("label", UiValue::Str(label))) = args.next() else {
                return false;
            };
            assert!(args.next().is_none(), "{}", request.key);
            out.push_str(prefix);
            out.push_str(label);
            out.push_str(suffix);
        } else {
            assert_eq!(request.args().len(), 0, "{}", request.key);
            out.push_str(pattern);
        }
        true
    }
}

fn mount_controls(store: DataStore) -> FretTester {
    let uri = "official_l10n.fret";
    let mut memory = MemoryAssetProvider::default();
    memory.insert(uri, AssetBytes::Static(SOURCE)).unwrap();
    let mut assets = CompositeAssetProvider::new(memory, BuiltinAssetProvider::new()).unwrap();
    let LoadOutcome::Ready(blueprint) =
        load_blueprint(&mut assets, &AssetUri::new(uri).unwrap()).unwrap()
    else {
        panic!("official assets must be available synchronously");
    };
    FretTester::mount_with_store(
        blueprint,
        "Main",
        (400.0, 240.0),
        fret_base::CONTROL_TAGS,
        store,
    )
    .unwrap()
}

#[test]
fn mounted_controls_republish_accessible_names_on_locale_changes() {
    let mut store = DataStore::new();
    let field_label = store.path("field_label");
    assert!(store.set(field_label, "Samples".into()));
    let mut ui = mount_controls(store);
    let root = ui.root();
    let outline = ui.tree.find_by_key(root, "outline").unwrap();
    let control = ui.base.control(outline).unwrap();
    let mut child = TreeRow::new("camera", "Camera");
    child.parent = Some("scene".into());
    ui.base
        .set_tree_view_rows(
            &mut ui.tree,
            &mut ui.store,
            control,
            [TreeRow::new("scene", "Scene"), child],
        )
        .unwrap();
    ui.pump(Duration::ZERO).unwrap();

    let row = ui
        .base
        .tree_view(control)
        .unwrap()
        .row_node("scene")
        .unwrap();
    let fold = ui.tree.find_by_key(row, "fold").unwrap();
    let [toggle] = ui.tree.children(fold) else {
        panic!("expected a disclosure trigger");
    };
    let editor = ui.tree.find_by_key(row, "rename").unwrap();
    let targets = [
        (
            ui.tree.find_by_key(root, "number_decrease").unwrap(),
            Role::Button,
        ),
        (
            ui.tree.find_by_key(root, "number_increase").unwrap(),
            Role::Button,
        ),
        (*toggle, Role::Button),
        (editor, Role::TextInput),
    ]
    .map(|(node, role)| (AccessId(ui.tree.semantics_id(node)), role));

    assert!(ui.tree.set_focus_in(root, outline));
    assert!(
        ui.dispatch(InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Function(2), Default::default()),
            repeat: false,
        })
        .consumed
    );
    ui.pump(Duration::ZERO).unwrap();

    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let mut text = TextLayoutCache::new();
    let mut assert_names = |ui: &FretTester, targets: &[(AccessId, Role)], names: &[&str]| {
        let update = bridge
            .update(
                &ui.tree,
                root,
                &mut text,
                GraftTarget {
                    tree_id: TreeId::ROOT,
                    scale: 1.0,
                },
            )
            .pop()
            .expect("an accessibility update");
        for (&(id, role), &expected) in targets.iter().zip(names) {
            let actual = update
                .nodes
                .iter()
                .find_map(|(key, node)| (*key == id).then_some(node))
                .unwrap_or_else(|| panic!("missing accessibility update for {expected}"));
            assert_eq!(actual.role(), role, "{expected}");
            assert_eq!(actual.label(), Some(expected));
        }
    };

    assert_eq!(ui.tree.focused(), Some(editor));
    assert_names(
        &ui,
        &targets,
        &[
            "Decrease value",
            "Increase value",
            "Expand or collapse",
            "Object name",
        ],
    );

    for (catalog, expected) in [
        (
            Catalog {
                locale: "fr",
                messages: &[
                    ("fret-ui-app-number-field-decrease", "Diminuer {label}"),
                    ("fret-ui-app-number-field-increase", "Augmenter {label}"),
                    (
                        "fret-ui-studio-tree-outliner-toggle",
                        "Développer ou réduire",
                    ),
                    ("fret-ui-studio-tree-outliner-rename", "Nom de l’objet"),
                ],
            },
            [
                "Diminuer Samples",
                "Augmenter Samples",
                "Développer ou réduire",
                "Nom de l’objet",
            ],
        ),
        (
            Catalog {
                locale: "de",
                messages: &[
                    ("fret-ui-app-number-field-increase", "{label} erhöhen"),
                    ("fret-ui-studio-tree-outliner-toggle", "Auf- oder zuklappen"),
                ],
            },
            [
                "Decrease value",
                "Samples erhöhen",
                "Auf- oder zuklappen",
                "Object name",
            ],
        ),
    ] {
        let locale = catalog.locale;
        ui.store.set_localizer(Some(Box::new(catalog)));
        ui.pump(Duration::ZERO).unwrap();
        assert_eq!(ui.tree.root_locale(), Some(locale));
        assert_eq!(ui.tree.focused(), Some(editor));
        assert_names(&ui, &targets, &expected);
    }

    assert!(ui.store.set(field_label, "Iterations".into()));
    ui.pump(Duration::ZERO).unwrap();
    assert_names(&ui, &targets[1..2], &["Iterations erhöhen"]);
}
