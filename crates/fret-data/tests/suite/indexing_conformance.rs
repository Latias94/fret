use super::support;

use fret_core::UiTree;
use fret_data::{DataStore, UiValue, parse_blueprint, patch::mount_blueprint};
use support::{evaluate, output_blueprint};

const ROWS: &str = r#"
struct Row { label: String, values: List<Int> }
const rows: List<Row> = [{ label: "North", values: [7, 9] }]
"#;

#[test]
fn nested_indexes_preserve_nominal_fields_and_integer_elements() {
    assert_eq!(evaluate(ROWS, "String", "rows[0].label"), "North".into());
    assert_eq!(evaluate(ROWS, "Int", "rows[0].values[1u64]"), 9.into());
    assert_eq!(evaluate(ROWS, "Int", "-rows[0].values[0]"), (-7).into());
}

#[test]
fn integer_index_type_is_checked_including_nested_operands() {
    for index in [r#""1""#, "1.0", "false"] {
        let expression = format!("rows[0].values[{index}]");
        let error = output_blueprint(ROWS, "Int", &expression).unwrap_err();
        assert!(error.message.contains("E20"), "{expression}: {error}");
    }
}

#[test]
fn host_index_fault_clears_the_projected_output_and_a_later_valid_index_recovers() {
    let source = format!(
        r#"@fret(1)
{ROWS}
extern readonly index: u64
export component Main() {{
    out selected: Int = rows[0].values[index]
    row
}}
"#
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let index = store.key::<u64>("index");
    assert!(store.set_typed(index, 1));
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(&source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    assert_eq!(mount.output("selected"), Some(&UiValue::I64(9)));
    for (next, value) in [(u64::MAX, UiValue::Null), (0, UiValue::I64(7))] {
        assert!(store.set_typed(index, next));
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(mount.output("selected"), Some(&value));
    }
}
