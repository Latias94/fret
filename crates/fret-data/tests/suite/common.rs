use fret_core::UiTree;
use fret_data::{
    DataStore,
    expr::{CompiledExpr, PathAccessError},
    parse_blueprint,
    patch::{MountedBlueprint, mount_blueprint},
};

pub(super) fn mount(source: &str, tree: &mut UiTree, store: &mut DataStore) -> MountedBlueprint {
    mount_blueprint(tree, store, parse_blueprint(source).unwrap(), "Main", None).unwrap()
}

pub(super) fn compile(source: &str) -> CompiledExpr {
    CompiledExpr::compile_expr_with_access(source, |_| Err(PathAccessError::InvalidPath))
        .unwrap_or_else(|error| panic!("{source}: {error}"))
}
