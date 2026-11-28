//! Reflection-driven Inspector generator (`ADR-0006`, expanded in `P3-U2` & `P4-U2`).

use fret_core::{NodeId, NodeKind, NodeStyle, UiTree};
use fret_data::{DataStore, FieldMeta, UiSchema};
use smol_str::SmolStr;

/// Resulting inspector root and field-row bindings created from a [`UiSchema`].
#[derive(Debug, Clone)]
pub struct BuiltInspector {
    pub root: NodeId,
    pub field_nodes: Vec<(SmolStr, NodeId)>,
}

/// Builds a reflection-driven inspector subtree directly in [`UiTree`] and subscribes each field
/// row to its interned path in [`DataStore`].
pub fn build_inspector(
    tree: &mut UiTree,
    store: &mut DataStore,
    schema: &UiSchema,
) -> BuiltInspector {
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let _ = tree.set_key(root, format!("inspector:{}", schema.type_name));

    let header = tree.spawn(
        NodeKind::Text(schema.type_name.clone()),
        NodeStyle::default(),
    );
    let _ = tree.append_child(root, header);

    let mut field_nodes = Vec::with_capacity(schema.fields.len());
    for field in &schema.fields {
        let row = spawn_field_row(tree, store, field);
        let _ = tree.append_child(root, row);
        field_nodes.push((field.path.clone(), row));
    }

    BuiltInspector { root, field_nodes }
}

fn spawn_field_row(tree: &mut UiTree, store: &mut DataStore, field: &FieldMeta) -> NodeId {
    let row = tree.spawn(
        NodeKind::Box,
        NodeStyle {
            focusable: !field.read_only,
            ..Default::default()
        },
    );
    let _ = tree.set_key(row, field.path.clone());

    let label = tree.spawn(NodeKind::Text(field.label.clone()), NodeStyle::default());
    let _ = tree.append_child(row, label);

    let path_id = store.path(&field.path);
    store.subscribe(path_id, row);
    row
}

#[cfg(test)]
mod tests {
    use super::*;
    use fret_data::{FieldKind, UiValue};

    #[test]
    fn inspector_builder_binds_schema_fields_to_data_store() {
        let schema = UiSchema {
            type_name: "Transform".into(),
            fields: vec![
                FieldMeta {
                    path: "transform.position".into(),
                    label: "Position".into(),
                    category: Some("Spatial".into()),
                    kind: FieldKind::Vec3 { drag_speed: 0.1 },
                    read_only: false,
                },
                FieldMeta {
                    path: "transform.visible".into(),
                    label: "Visible".into(),
                    category: None,
                    kind: FieldKind::Bool,
                    read_only: false,
                },
            ],
        };

        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let built = build_inspector(&mut tree, &mut store, &schema);

        assert_eq!(built.field_nodes.len(), 2);

        let pos_path = store.path("transform.position");
        let dirty = store.set(pos_path, UiValue::Vec3([1.0, 2.0, 3.0]));
        assert_eq!(dirty, &[built.field_nodes[0].1]);
    }
}
