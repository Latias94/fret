use fret_core::{
    InputEvent, NodeId, UiTree,
    input::InputResponse,
    layout::{LayoutPass, ViewportMetrics},
    paint::{PaintCache, extract_draw_list},
    text::TextLayoutCache,
};
use fret_data::{
    DataStore, UiValue,
    runtime::{BundleMountOptions, FretBundle, MountedBundle},
};
use fret_render::DrawList;

struct Fixture {
    tree: UiTree,
    store: DataStore,
    mount: MountedBundle,
}

impl Fixture {
    #[track_caller]
    fn new(source: &str) -> Self {
        Self::mount(
            &FretBundle::compile_single_module(source)
                .unwrap_or_else(|error| panic!("{error}\n{source}")),
            DataStore::new(),
            BundleMountOptions::default(),
        )
    }

    #[track_caller]
    fn with_externs<const N: usize>(source: &str, values: [(&str, UiValue); N]) -> Self {
        let mut store = DataStore::new();
        let extern_paths = values.map(|(name, value)| {
            let path = store.path(name);
            assert!(store.set(path, value));
            path
        });
        let bundle = FretBundle::compile_single_module(source)
            .unwrap_or_else(|error| panic!("{error}\n{source}"));
        Self::mount(
            &bundle,
            store,
            BundleMountOptions {
                extern_paths: &extern_paths,
                ..Default::default()
            },
        )
    }

    #[track_caller]
    fn mount(bundle: &FretBundle, mut store: DataStore, options: BundleMountOptions<'_>) -> Self {
        let mut tree = UiTree::new();
        let mount = bundle
            .mount("Main", &mut tree, &mut store, options)
            .unwrap();
        Self { tree, store, mount }
    }

    fn root(&self) -> NodeId {
        self.mount.root()
    }

    #[track_caller]
    fn node(&self, handle: &str) -> NodeId {
        self.mount
            .named_node(handle)
            .unwrap_or_else(|| panic!("missing handle &{handle}"))
    }

    #[track_caller]
    fn set(&mut self, name: &str, value: impl Into<UiValue>) {
        let path = self.store.find_path(name).unwrap();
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

mod behavior;
mod interaction;
mod presentation;
mod primitives;

#[test]
fn frame_rejects_multiple_flow_children() {
    let error = FretBundle::compile_single_module(
        r#"@fret(1)
export component Main() { frame { text("a"); text("b") } }
"#,
    )
    .expect_err("frame must reject two flow children");
    assert_eq!(error.diagnostic_code(), "E301", "{error}");
}

#[test]
fn invalid_sizes_and_directives_are_rejected_before_mount() {
    for (body, code) in [
        ("row(w: clamp(40px, .fit, 20px))", "E215"),
        ("row(aspect_ratio: 0.0)", "E205"),
        ("row(display: .grid)", "E205"),
        ("row @unregistered()", "E108"),
    ] {
        let source = format!("@fret(1)\nexport component Main() {{ {body} }}");
        let error = FretBundle::compile_single_module(&source)
            .expect_err(&format!("accepted invalid source {body}"));
        assert_eq!(error.diagnostic_code(), code, "{source}\n{error}");
    }
}

#[test]
fn scroll_axis_projects_into_layout_and_content_really_scrolls() {
    use fret_core::layout::{ContainerTopology, Overflow, OverscrollBehavior};

    let mut scene = Fixture::new(
        r#"@fret(1)
export component Main() {
    col(w: 160px) {
        scroll_view &vertical(w: 70px, h: 40px) { frame &tall(w: 60px, h: 140px) }
        scroll_view &horizontal(axis: .x, overscroll: .propagate, w: 70px, h: 30px) {
            frame &wide(w: 180px, h: 20px)
        }
        scroll_view &both(axis: .both, w: 70px, h: 40px) { frame(w: 180px, h: 100px) }
    }
}
"#,
    );
    scene.layout();
    for (name, topology, x, y, overscroll) in [
        (
            "vertical",
            ContainerTopology::Col,
            Overflow::Visible,
            Overflow::Scroll,
            OverscrollBehavior::Contain,
        ),
        (
            "horizontal",
            ContainerTopology::Row,
            Overflow::Scroll,
            Overflow::Visible,
            OverscrollBehavior::Auto,
        ),
        (
            "both",
            ContainerTopology::Grid,
            Overflow::Scroll,
            Overflow::Scroll,
            OverscrollBehavior::Contain,
        ),
    ] {
        let style = scene.tree.style(scene.node(name)).unwrap();
        assert_eq!(
            (
                style.topology,
                style.overflow_x,
                style.overflow_y,
                style.overscroll_behavior
            ),
            (Some(topology), x, y, overscroll),
            "{name}"
        );
    }
    for (viewport, content, delta) in [
        ("vertical", "tall", [0.0, 35.0]),
        ("horizontal", "wide", [45.0, 0.0]),
    ] {
        let viewport = scene.node(viewport);
        let content = scene.node(content);
        let before = scene.tree.visual_bounds(content).unwrap();
        assert!(scene.tree.set_scroll_offset(viewport, delta));
        let after = scene.tree.visual_bounds(content).unwrap();
        assert_eq!([before.x - after.x, before.y - after.y], delta);
    }
}
