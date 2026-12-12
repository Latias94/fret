use super::super::PathBuilder;
use super::*;

#[test]
fn wires_1000_never_spill_paths_or_grow_warmed_mesh_storage() {
    let options = StrokeOptions {
        width: 2.0,
        ..Default::default()
    };
    let mut warmed = None;
    let mut mesh = StrokeMesh::new();
    for frame in 0..24 {
        mesh.clear();
        for wire in 0..1000 {
            let x = (wire % 10) as f32 * 88.0 + 4.0;
            let y = (wire / 10) as f32 * 7.0 + 12.0;
            let shift = (frame % 8) as f32;
            let mut path = PathBuilder::new();
            path.move_to([x, y]).cubic_to(
                [x + 18.0, y - 10.0],
                [x + 38.0, y + 22.0],
                [x + 72.0, y + shift],
            );
            let path = path.build();
            assert!(!path.is_heap_allocated());
            assert!(mesh.append_path(&path, options, 1.0, 0.25, None));
        }
        let capacities = [
            mesh.vertices.capacity(),
            mesh.indices.capacity(),
            mesh.scratch.edges.capacity(),
            mesh.scratch.points.capacity(),
            mesh.scratch.runs.capacity(),
        ];
        if frame == 7 {
            warmed = Some(capacities);
        }
        if let Some(expected) = warmed {
            assert_eq!(capacities, expected);
        }
    }
}

#[test]
fn spilled_and_inline_cubic_produce_identical_vertices_and_indices() {
    let mut spilled = PathBuilder::new();
    for index in 0..8 {
        spilled.move_to([index as f32, 1.0]).line_to([0.0, 0.0]);
    }
    spilled.clear();
    let mut inline = PathBuilder::new();
    for path in [&mut inline, &mut spilled] {
        path.move_to([4.0, 12.0])
            .cubic_to([22.0, 2.0], [42.0, 34.0], [76.0, 13.0]);
    }
    assert!(!inline.as_path().is_heap_allocated());
    assert!(spilled.as_path().is_heap_allocated());
    let mesh = |path: &VectorPath| {
        let mut mesh = StrokeMesh::new();
        assert!(mesh.append_path(path, StrokeOptions::default(), 1.0, 0.25, None));
        mesh
    };
    let inline = mesh(inline.as_path());
    let spilled = mesh(spilled.as_path());
    assert_eq!(inline.vertices, spilled.vertices);
    assert_eq!(inline.indices, spilled.indices);
    assert_eq!(inline.bounds, spilled.bounds);
}
