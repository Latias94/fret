use fret_core::UiTree;
use fret_data::{
    BlueprintError, DataStore, UiBlueprint, UiValue, parse_blueprint, patch::mount_blueprint,
};

pub fn output_blueprint(
    prelude: &str,
    ty: &str,
    expression: &str,
) -> Result<UiBlueprint, BlueprintError> {
    parse_blueprint(&format!(
        "@fret(1)\n{prelude}\nexport component Main() {{\n    out result: {ty} = {expression}\n    row\n}}\n"
    ))
}

pub fn evaluate(prelude: &str, ty: &str, expression: &str) -> UiValue {
    let blueprint = output_blueprint(prelude, ty, expression)
        .unwrap_or_else(|err| panic!("{expression}: {err:#?}"));
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
    mount.output("result").unwrap().clone()
}
