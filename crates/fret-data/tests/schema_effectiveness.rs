use std::collections::BTreeSet;

use fret_core::{
    InputEvent, NodeId, UiTree,
    input::InputResponse,
    layout::{LayoutPass, ViewportMetrics},
    paint::{PaintCache, extract_draw_list},
    text::TextLayoutCache,
};
use fret_data::{
    DataStore, UiValue, parse_blueprint,
    patch::{MountOptions, MountedBlueprint, TagSpec},
    schema::{BUILTIN_TAGS, GENERAL_PROPS, PATTERNED_PROPS, property_kind},
};
use fret_render::DrawList;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Property {
    General(&'static str),
    Tag(&'static str, &'static str),
    Pattern(&'static str),
}

#[derive(Default)]
struct Coverage(BTreeSet<Property>);

impl Coverage {
    #[track_caller]
    fn record(&mut self, property: Property) {
        assert!(self.0.insert(property), "duplicate probe for {property:?}");
    }

    fn general(&mut self, names: &[&'static str]) {
        for name in names {
            self.record(Property::General(name));
        }
    }

    fn pattern(&mut self, family: &'static str, tag: &str, example: &str) {
        let prefix = family.strip_suffix('*').expect("patterned property");
        assert!(
            example
                .strip_prefix(prefix)
                .is_some_and(|suffix| !suffix.is_empty())
        );
        let spec = PATTERNED_PROPS
            .iter()
            .find(|spec| spec.name == family)
            .unwrap();
        assert_eq!(
            property_kind(tag, example, &[]),
            Some(spec.kind),
            "{example}"
        );
        self.record(Property::Pattern(family));
    }

    fn assert_complete(self) {
        let expected: BTreeSet<_> = GENERAL_PROPS
            .iter()
            .map(|prop| Property::General(prop.name))
            .chain(BUILTIN_TAGS.iter().flat_map(|tag| {
                tag.properties()
                    .map(|prop| Property::Tag(tag.tag, prop.name))
            }))
            .chain(
                PATTERNED_PROPS
                    .iter()
                    .map(|prop| Property::Pattern(prop.name)),
            )
            .collect();
        let missing: Vec<_> = expected.difference(&self.0).collect();
        let obsolete: Vec<_> = self.0.difference(&expected).collect();
        assert!(
            missing.is_empty() && obsolete.is_empty(),
            "schema entries without a probe: {missing:?}\nprobes without a schema entry: {obsolete:?}"
        );
    }
}

struct Fixture {
    tree: UiTree,
    store: DataStore,
    mount: MountedBlueprint,
}

impl Fixture {
    fn new(source: &str) -> Self {
        Self::mount(source, DataStore::new(), &[], MountOptions::default())
    }

    fn mount(source: &str, mut store: DataStore, tags: &[TagSpec], options: MountOptions) -> Self {
        let mut tree = UiTree::new();
        let module = parse_blueprint(source)
            .and_then(|document| document.compile(tags))
            .unwrap_or_else(|error| panic!("{error}\n{source}"));
        let mount = module
            .mount(&mut tree, &mut store, "Main", options)
            .unwrap_or_else(|error| panic!("{error}\n{source}"));
        Self { tree, store, mount }
    }

    fn styled(tag: &str, attrs: &str, name: &str, value: &str) -> Self {
        Self::new(&format!(
            r#"
@fret(1)

style ({tag}.probe) {{
    {name}: {value}
}}
template Main {{
    {tag} {{
        class: "probe"
        {attrs}
    }}
}}
"#
        ))
    }

    fn root(&self) -> NodeId {
        self.mount.root()
    }

    fn node(&self) -> NodeId {
        self.tree.children(self.root())[0]
    }

    fn find(&self, key: &str) -> NodeId {
        self.tree
            .find_by_key(self.root(), key)
            .unwrap_or_else(|| panic!("missing node {key}"))
    }

    fn set(&mut self, name: &str, value: impl Into<UiValue>) {
        let path = self.store.path(name);
        assert!(
            self.store.set(path, value.into()),
            "failed to update {name}"
        );
        self.mount.flush(&mut self.tree, &mut self.store).unwrap();
    }

    fn dispatch(&mut self, event: InputEvent) -> InputResponse {
        self.tree.dispatch(self.root(), event, Default::default())
    }

    fn layout(&mut self) {
        self.tree
            .layout(LayoutPass::new(ViewportMetrics::new([240.0, 160.0])));
    }

    fn draw(&self) -> DrawList {
        let mut list = DrawList::new();
        extract_draw_list(
            &self.tree,
            self.root(),
            &mut TextLayoutCache::new(),
            &mut PaintCache::new(),
            1.0,
            &mut list,
        );
        list
    }
}

macro_rules! observe_fields {
    ($fixture:expr, $observe:expr; $( $name:literal: $value:expr => $field:ident $([$index:literal])? = $expected:expr; )+) => {{
        let mut fixture = $fixture;
        $(
            let sample = fixture($name, $value);
            let observe = $observe;
            assert_eq!(observe(&sample).$field$([$index])?, $expected, "{}", $name);
        )+
    }};
}

mod schema_effectiveness {
    pub(super) mod behavior;
    pub(super) mod interaction;
    pub(super) mod presentation;
    pub(super) mod primitives;
}

#[test]
fn every_schema_property_reaches_its_consumer() {
    let mut coverage = Coverage::default();
    schema_effectiveness::presentation::check(&mut coverage);
    schema_effectiveness::primitives::check(&mut coverage);
    schema_effectiveness::behavior::check(&mut coverage);
    schema_effectiveness::interaction::check(&mut coverage);
    coverage.assert_complete();
}

#[test]
fn contextual_property_grammar_reports_invalid_forms() {
    for (source, diagnostic) in [
        (
            r#"@fret(1); template Main { text { value: "Label"; selectable: enabled } }"#,
            "`selectable` requires a literal boolean",
        ),
        (
            r#"@fret(1); template Main { custom @material(7, params: {invalid: 1}) }"#,
            "invalid material field alias",
        ),
        (
            r#"@fret(1); template Main { box { animation: "fade" } }"#,
            "motion declarations belong in style blocks",
        ),
        (
            "@fret(1); style (box) { @transition(opacity, 100) } template Main { box }",
            "invalid numeric spelling",
        ),
    ] {
        let error = match parse_blueprint(source).and_then(|document| document.compile(&[])) {
            Ok(_) => panic!("accepted invalid authoring: {source}"),
            Err(error) => error,
        };
        assert!(error.to_string().contains(diagnostic), "{source}\n{error}");
    }
}

#[test]
fn enum_keywords_are_validated_at_the_authoring_boundary() {
    let scene = Fixture::new(
        r#"
@fret(1)

style (box) {
    flex-wrap: "wrap"
}
template Main {
    box {
        flex-wrap: "nowrap"
    }
}
"#,
    );
    assert_eq!(
        scene.tree.style(scene.node()).unwrap().flex_wrap,
        fret_core::layout::FlexWrap::NoWrap,
    );

    for (name, value) in [
        ("flex-wrap", "no-wrap"),
        ("align-items", "bottom-left"),
        ("cursor", "not-a-cursor"),
        ("role", "tree-item"),
    ] {
        for source in [
            format!("@fret(1); template Main {{ box {{ {name}: {value:?} }} }}"),
            format!("@fret(1); style (box) {{ {name}: {value:?} }} template Main {{ box; }}"),
        ] {
            let module = parse_blueprint(&source).unwrap().compile(&[]).unwrap();
            let error = module
                .mount(
                    &mut UiTree::new(),
                    &mut DataStore::new(),
                    "Main",
                    MountOptions::default(),
                )
                .unwrap_err();
            assert!(error.message.contains(name), "{source}\n{error}");
        }
    }
}

#[test]
fn builtin_scroll_view_defaults_to_vertical_scroll_without_custom_tags() {
    use fret_core::layout::Overflow;
    let compiled = parse_blueprint(
        r#"
@fret(1)

template Main {
    scroll_view
    scroll_view
    scroll_view {
        scroll-axis: "horizontal"
    }
}
"#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = compiled
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let axes: Vec<_> = tree
        .children(mount.root())
        .iter()
        .map(|&node| {
            let style = tree.style(node).unwrap();
            [style.overflow_x, style.overflow_y]
        })
        .collect();
    assert_eq!(
        axes,
        [
            [Overflow::Visible, Overflow::Scroll],
            [Overflow::Visible, Overflow::Scroll],
            [Overflow::Scroll, Overflow::Visible],
        ]
    );
}
