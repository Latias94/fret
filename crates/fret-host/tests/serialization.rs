use fret_render::{Corners, MaterialId, NineSliceInsets, Rect, UvRect};

#[test]
fn render_values_round_trip_with_named_geometry_and_material_identity() {
    let source = serde_json::json!({
        "material": 7,
        "bounds": {"x": -1.5, "y": 4.0, "width": 25.0, "height": 32.0},
        "corners": {"top_left": 1.0, "top_right": 2.0, "bottom_right": 3.0, "bottom_left": 4.0},
        "slices": {"left": 2.0, "right": 3.0, "top": 4.0, "bottom": 5.0, "inset_scale": 2.0},
        "uv": {"u0": 0.25, "v0": 0.0, "u1": 0.75, "v1": 1.0},
    });
    let material: MaterialId = serde_json::from_value(source["material"].clone()).unwrap();
    let bounds: Rect = serde_json::from_value(source["bounds"].clone()).unwrap();
    let corners: Corners = serde_json::from_value(source["corners"].clone()).unwrap();
    let slices: NineSliceInsets = serde_json::from_value(source["slices"].clone()).unwrap();
    let uv: UvRect = serde_json::from_value(source["uv"].clone()).unwrap();
    assert_eq!(material, MaterialId(7));
    assert_eq!(bounds, Rect::new(-1.5, 4.0, 25.0, 32.0));
    assert_eq!(corners.bottom_right, 3.0);
    assert_eq!(
        [slices.left, slices.right, slices.top, slices.bottom],
        [2.0, 3.0, 4.0, 5.0]
    );
    assert_eq!(slices.inset_scale, 2.0);
    assert_eq!([uv.u0, uv.v0, uv.u1, uv.v1], [0.25, 0.0, 0.75, 1.0]);
    assert_eq!(
        serde_json::json!({"material": material, "bounds": bounds, "corners": corners, "slices": slices, "uv": uv}),
        source
    );
}
