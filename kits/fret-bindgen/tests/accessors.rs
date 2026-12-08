use std::sync::Arc;

use fret_bindgen::{Options, generate};
use fret_core::{UiTree, layout::ViewportMetrics};
use fret_data::{
    DataStore, SurfaceEnvironment, UiValue,
    expr::VectorChannel,
    parse_blueprint,
    patch::{EnvironmentScope, MountOptions, patch_blueprint},
};

mod generated {
    include!("fixtures/accessors.rs");
}

const SOURCE: &str = include_str!("fixtures/accessors.fret");

#[test]
fn instance_and_vector_handles_are_generated_and_work_on_the_live_store() {
    let mut options = Options::default();
    options
        .path_types
        .insert("local:Main::counter".into(), "i32".into());
    options.path_types.insert("pos[1]".into(), "f64".into());
    options.path_types.insert("pos.x".into(), "i32".into());
    options
        .path_types
        .insert("local:A::pos[0]".into(), "f64".into());
    let blueprint = parse_blueprint(SOURCE).unwrap();
    for entry in [None, Some("Main")] {
        options.entry = entry.map(str::to_owned);
        let generated = generate(&blueprint, &options).unwrap();
        assert_eq!(
            generated.code,
            include_str!("fixtures/accessors.rs").replace("\r\n", "\n")
        );
    }

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let initial = store.key("initial");
    let vector = store.key::<[f32; 3]>("pos");
    let flat = store.key("pos.x");
    let locked = store.key("locked");
    assert!(store.set_typed(initial, [1.0_f32, 2.0]));
    assert!(store.set_typed(vector, [1.0, 2.0, 3.0]));
    assert!(store.set_typed(flat, 99_i32));
    assert!(store.set_typed(locked, [4.0_f32, 5.0]));
    let mut mounted = blueprint
        .compile(&options.custom_tags)
        .unwrap()
        .mount(&mut tree, &mut store, "Main", environment(400.))
        .unwrap();
    let root = mounted.root_instance();
    let children = tree.children(tree.children(mounted.root())[0]);
    let first = mounted.instance(children[0]).unwrap();
    let second = mounted.instance(children[2]).unwrap();
    let switch = mounted.instance(children[4]).unwrap();
    let by_key = |key| {
        children
            .iter()
            .copied()
            .find(|&node| tree.key(node) == Some(key))
            .unwrap_or_else(|| {
                panic!(
                    "missing {key}; keys: {:?}",
                    children
                        .iter()
                        .map(|&node| tree.key(node))
                        .collect::<Vec<_>>()
                )
            })
    };
    let a = mounted.instance(by_key("a")).unwrap();
    let b = mounted.instance(by_key("b")).unwrap();
    let named = by_key("named");
    let scoped = tree.children(*children.last().unwrap())[0];
    use generated::{Locals, Paths};
    let paths = Paths::intern(&mut store, mounted.namespace());

    assert_eq!(paths.pos_x_channel.path(), vector.id());
    assert_eq!(paths.pos_x_channel.channel(), VectorChannel::X);
    assert_eq!(paths.pos_y.channel(), VectorChannel::Y);
    assert_eq!(paths.pos_x_channel.get(&store), Some(1.0_f32));
    assert_eq!(store.get_typed(paths.pos_x), Some(99_i32));
    assert_eq!(paths.locked_x.get(&store), Some(4.0_f32));
    assert!(paths.pos_y.set(&mut store, 3.5_f64));
    assert!(paths.pos_x_channel.set(&mut store, -2.0_f32));
    assert!(!paths.pos_x_channel.set(&mut store, f32::INFINITY));
    assert_eq!(store.get_typed(paths.pos), Some([-2.0, 3.5, 3.0]));
    assert_eq!(store.get_typed(paths.pos_x), Some(99_i32));
    let mut writer = paths.writer(&mut store);
    assert!(writer.set_pos_x_channel(2.0));
    assert_eq!(writer.get_pos_y(), Some(3.5));
    assert_eq!(writer.get_pos_x(), Some(99));
    assert_eq!(writer.get_locked_x(), Some(4.0));
    assert_eq!(writer.get_pos(), Some([2.0, 3.5, 3.0]));

    let handle = Locals::ROW_DRAFT;
    assert_ne!(handle.path(&mounted, first), handle.path(&mounted, second));
    assert_eq!(
        handle.get(&mounted, &store, first).as_deref(),
        Some("row draft")
    );
    assert!(handle.set(&mounted, &mut store, first, Arc::from("edited")));
    assert_eq!(
        handle.get(&mounted, &store, first).as_deref(),
        Some("edited")
    );
    assert_eq!(
        handle.get(&mounted, &store, second).as_deref(),
        Some("row draft")
    );
    assert_eq!(
        Locals::SWITCH_DRAFT.get(&mounted, &store, switch),
        Some(true)
    );
    assert!(Locals::COUNTER.set(&mounted, &mut store, root, 17_i32));
    assert_eq!(Locals::COUNTER.get(&mounted, &store, root), Some(17_i32));
    assert!(Locals::OFFSET_X.set(&mounted, &mut store, first, 8.0_f32));
    assert_eq!(
        mounted.get_local(&store, first, "offset"),
        Some(&UiValue::Vec2([8.0, 2.0]))
    );
    assert_eq!(
        Locals::OFFSET_X.get(&mounted, &store, second),
        Some(1.0_f32)
    );
    assert_eq!(Locals::B_CHOICE.get(&mounted, &store, b), Some(2));
    assert_eq!(Locals::A_CHOICE.get(&mounted, &store, b), None);
    assert!(!Locals::A_CHOICE.set(&mounted, &mut store, b, 99));
    assert_eq!(Locals::B_CHOICE.get(&mounted, &store, b), Some(2));
    assert!(Locals::A_CHOICE.set(&mounted, &mut store, a, 10));
    assert!(Locals::POS_X.set(&mounted, &mut store, a, 7.5_f64));
    assert_eq!(Locals::POS_X.get(&mounted, &store, a), Some(7.5_f64));
    assert_eq!(store.get_typed(paths.pos_x), Some(99_i32));
    assert!(Locals::HOST_ONLY.set(&mounted, &mut store, a, 52));
    assert_eq!(Locals::HOST_ONLY.get(&mounted, &store, a), Some(52));
    assert!(Locals::ON_HIT.set(
        &mounted,
        &mut store,
        a,
        Some(generated::ActionRef::new(Arc::from("hit")))
    ));
    assert!(Locals::ON_HIT.set(&mounted, &mut store, a, None));
    assert_eq!(Locals::ON_HIT.get(&mounted, &store, a), Some(None));
    assert_eq!(
        paths
            .token_caption
            .get(&store, &mounted)
            .and_then(UiValue::as_str),
        Some("base")
    );
    assert_eq!(
        paths
            .token_caption
            .get_at(&store, &mounted, named)
            .and_then(UiValue::as_str),
        Some("named")
    );
    assert_eq!(
        paths
            .token_caption
            .get_at(&store, &mounted, scoped)
            .and_then(UiValue::as_str),
        Some("lexical")
    );

    let mut other_tree = UiTree::new();
    let other = parse_blueprint(SOURCE)
        .unwrap()
        .compile(&options.custom_tags)
        .unwrap()
        .mount(&mut other_tree, &mut store, "Main", environment(900.))
        .unwrap();
    assert_eq!(
        paths.token_env_vw.get(&store, &mounted),
        Some(&UiValue::F64(400.))
    );
    assert_eq!(
        paths.token_env_vw.get(&store, &other),
        Some(&UiValue::F64(900.))
    );
    assert_ne!(
        paths.token_env_vw.id(&store, &mounted),
        paths.token_env_vw.id(&store, &other)
    );
    assert!(store.find_path("$env.vw").is_none());

    let a_node = by_key("a");
    let b_node = by_key("b");
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mounted,
        parse_blueprint(&SOURCE.replace("caption: \"lexical\"", "caption: \"edited theme\""))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(mounted.instance(a_node), Some(a));
    assert_eq!(mounted.instance(b_node), Some(b));
    assert_eq!(Locals::A_CHOICE.get(&mounted, &store, a), Some(10));
    assert_eq!(Locals::A_CHOICE.get(&mounted, &store, b), None);
    assert!(!Locals::A_CHOICE.set(&mounted, &mut store, b, 99));
    assert_eq!(Locals::B_CHOICE.get(&mounted, &store, b), Some(2));
    assert!(Locals::A_CHOICE.set(&mounted, &mut store, a, 11));
    assert_eq!(
        paths
            .token_caption
            .get_at(&store, &mounted, scoped)
            .and_then(UiValue::as_str),
        Some("edited theme")
    );

    let mut unrelated = DataStore::new();
    assert!(!handle.set(&mounted, &mut unrelated, first, Arc::from("wrong store")));
    mounted.unmount(&mut tree, &mut store);
    assert_eq!(handle.path(&mounted, first), None);
    assert!(!handle.set(&mounted, &mut store, first, Arc::from("retired")));
}

fn environment(width: f32) -> MountOptions {
    MountOptions {
        environment: EnvironmentScope::Initial(SurfaceEnvironment::new(
            ViewportMetrics::new([width, 600.]),
            1.,
            1.,
        )),
        ..MountOptions::default()
    }
}

#[test]
fn overrides_for_channels_reject_non_numeric_codecs() {
    let blueprint = parse_blueprint(SOURCE).unwrap();
    for (path, ty) in [("pos[0]", "bool"), ("local:A::pos[0]", "i32")] {
        let mut options = Options::default();
        options.path_types.insert(path.into(), ty.into());
        let error = generate(&blueprint, &options).unwrap_err();
        assert!(matches!(
            error,
            fret_bindgen::Error::InvalidChannelType { .. }
        ));
        assert!(error.to_string().contains(path));
    }
}

#[test]
fn a_flat_path_can_use_a_reserved_override_prefix() {
    let source = r#"@fret(1)

extern local_a_choice: Int = "local:A::choice"
template A {
    state choice: Int = 0
    box
}
"#;
    let mut options = Options::default();
    options
        .path_types
        .insert("global:local:A::choice".into(), "i32".into());
    options
        .path_types
        .insert("local:A::choice".into(), "i64".into());
    let code = generate(&parse_blueprint(source).unwrap(), &options)
        .unwrap()
        .code;
    assert!(code.contains("pub local_a_choice: ::fret_data::PathKey<i32>"));
    assert!(code.contains("pub const LOCAL_A_CHOICE: &str = \"local:A::choice\";"));
    assert!(code.contains("pub const CHOICE: ::fret_data::patch::LocalPath<i64>"));
}
