use std::time::Duration;

use fret_a11y::{
    Accessibility, GraftTarget,
    accesskit::{Role, TreeId},
};
use fret_base::{PartId, RowKey, TreeRow};
use fret_core::{InputEvent, KeyCode, KeyStroke, NodeId, layout::Direction, text::TextLayoutCache};
use fret_data::{
    DataStore, UiValue,
    i18n::{L10nRequest, Localizer},
};
use fret_test::FretTester;

const SOURCE: &[u8] = br#"@fret(1)

import "@fret_ui/app/components/field.fret" as app

import "@fret_ui/studio/components/tree_outliner.fret" as studio

import { studio_dark } from "@fret_ui/studio/themes/dark.fret"

import { dark } from "@fret_ui/app/themes/dark.fret"

extern field_label: String

state samples: Number? = 8.0

state selection: List<RowKey> = [1u64]

action rename(key: RowKey, label: String) = "scene.rename"

export component Main() {
    col(w: 400px) @theme(apply: dark) {
        app::NumberField(label: field_label, value <=> samples)
        studio::TreeOutliner(selection <=> selection, view_height: 144px) {
            on rename(key: key, label: label) => emit rename(key, label)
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
    let blueprint = crate::package_fixtures::fixture(std::str::from_utf8(SOURCE).unwrap());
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
    let scene = RowKey::Uint(1);
    let mut child = TreeRow::new_typed(2_u64, "Camera");
    child.parent = Some(scene.clone());
    ui.base
        .set_tree_view_rows_by_key(
            &mut ui.tree,
            &mut ui.store,
            control,
            [TreeRow::new_typed(scene.clone(), "Scene"), child],
        )
        .unwrap();
    ui.pump(Duration::ZERO).unwrap();

    let view = ui.base.tree_view(control).unwrap();
    assert!(view.row_node_by_key(&scene).is_some());
    let row_part = |part| {
        ui.tree
            .node_ids()
            .find(|&node| {
                view.row_typed_key(node) == Some(&scene)
                    && ui
                        .base
                        .part_owner(node)
                        .is_some_and(|owner| owner.part == PartId(part))
            })
            .unwrap_or_else(|| panic!("missing Scene row part {part}"))
    };
    let toggle = row_part("trigger");
    let editor = row_part("input");
    let targets = [
        (
            ui.tree.find_by_key(root, "number_decrease").unwrap(),
            Role::Button,
        ),
        (
            ui.tree.find_by_key(root, "number_increase").unwrap(),
            Role::Button,
        ),
        (toggle, Role::Button),
        (editor, Role::TextInput),
    ];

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
    let mut assert_names = |ui: &FretTester, targets: &[(NodeId, Role)], names: &[&str]| {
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
        for (&(node, role), &expected) in targets.iter().zip(names) {
            let id = bridge.published_id(node).unwrap();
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
