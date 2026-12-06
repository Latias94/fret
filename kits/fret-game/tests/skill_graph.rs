#![cfg(feature = "graph")]

use fret_canvas::{StrokeMesh, StrokeOptions, StrokePaint, ViewPanner};
use fret_core::NavDirection;
use fret_game::skill_graph::{SkillEdge, SkillGraphView, SkillNode, SkillNodeId};
use fret_render::{Color, Rect};

const PANE: Rect = Rect::new(0.0, 0.0, 200.0, 100.0);

fn panner() -> ViewPanner {
    ViewPanner::new(PANE, 0.5, 4.0).unwrap()
}

fn node(id: u64, position: [f32; 2]) -> SkillNode {
    SkillNode {
        id: SkillNodeId(id),
        position,
    }
}

fn edge(from: u64, to: u64) -> SkillEdge {
    SkillEdge {
        from: SkillNodeId(from),
        to: SkillNodeId(to),
    }
}

#[test]
fn navigation_uses_connected_angles_and_stable_ties() {
    let nodes = [
        node(1, [0.0, 0.0]),
        node(2, [10.0, 10.0]),
        node(3, [10.0, -10.0]),
        node(4, [20.0, -20.0]),
        node(5, [2.0, -8.0]),
        node(6, [1.0, 0.0]),
        node(7, [0.0, 0.0]),
    ];
    let connections = [edge(1, 7), edge(1, 5), edge(1, 4), edge(1, 3), edge(1, 2)];
    for reversed in [false, true] {
        let mut nodes = nodes;
        let mut edges = connections.to_vec();
        if reversed {
            nodes.reverse();
            edges.reverse();
        }
        let mut graph = SkillGraphView::new(panner(), nodes, edges).unwrap();
        assert_eq!(graph.focused(), Some(SkillNodeId(1)));
        assert_eq!(graph.navigate_stick([0.0, 0.0]), None);
        assert_eq!(graph.navigate_stick([f32::NAN, 1.0]), None);
        assert_eq!(
            graph.navigate_dpad(NavDirection::Right),
            Some(SkillNodeId(2))
        );
        assert_eq!(graph.navigate_dpad(NavDirection::Right), None);
        assert_eq!(graph.focused(), Some(SkillNodeId(2)));
        assert_eq!(
            graph.navigate_dpad(NavDirection::UpLeft),
            Some(SkillNodeId(1))
        );
        assert_eq!(graph.navigate_stick([0.5, -0.5]), Some(SkillNodeId(3)));
        assert!(graph.focus(SkillNodeId(6)));
        assert_eq!(graph.navigate_dpad(NavDirection::Left), None);
        assert!(!graph.focus(SkillNodeId(999)));
        assert_eq!(graph.focused(), Some(SkillNodeId(6)));
    }
}

#[test]
fn projected_edges_share_a_batch_and_take_host_paint() {
    let mut graph = SkillGraphView::new(
        panner(),
        [
            node(1, [-30.0, 0.0]),
            node(2, [0.0, 0.0]),
            node(3, [20.0, 10.0]),
            node(4, [1000.0, 0.0]),
            node(5, [1010.0, 0.0]),
        ],
        vec![edge(1, 2), edge(2, 3), edge(4, 5)],
    )
    .unwrap();
    assert!(graph.panner_mut().set_view([0.0, 0.0], 2.0));
    assert_eq!(graph.panner().zoom(), 2.0);
    assert_eq!(graph.screen_position(SkillNodeId(1)), Some([40.0, 50.0]));
    assert_eq!(graph.screen_position(SkillNodeId(3)), Some([140.0, 70.0]));

    let mut mesh = StrokeMesh::new();
    let options = StrokeOptions {
        width: 6.0,
        paint: StrokePaint::Solid(Color::from_linear(0.25, 0.5, 0.75, 0.5)),
        ..StrokeOptions::default()
    };
    let batch = graph
        .append_edges(&mut mesh, options, 2.0, 0.1, Some(PANE))
        .unwrap();
    assert_eq!(batch.indices, 0..mesh.indices.len() as u32);
    assert!(!batch.indices.is_empty());
    assert!(batch.bounds.contains(40.0, 50.0));
    assert!(batch.bounds.contains(140.0, 70.0));
    assert!(batch.bounds.height > 24.0);
    assert!(batch.bounds.x + batch.bounds.width < PANE.width);
    assert!(
        mesh.vertices
            .iter()
            .any(|vertex| vertex.color == [0.125, 0.25, 0.375, 0.5])
    );

    assert!(graph.panner_mut().set_view([1000.0, 0.0], 2.0));
    let far_batch = graph
        .append_edges(&mut mesh, options, 2.0, 0.1, Some(PANE))
        .unwrap();
    assert_eq!(
        far_batch.indices,
        batch.indices.end..mesh.indices.len() as u32
    );
    assert!(far_batch.bounds.contains(100.0, 50.0));
    assert!(far_batch.bounds.contains(120.0, 50.0));
    assert!(graph.panner_mut().set_view([500.0, 0.0], 2.0));
    let end = mesh.indices.len();
    assert_eq!(
        graph.append_edges(&mut mesh, options, 2.0, 0.1, Some(PANE)),
        None
    );
    assert_eq!(mesh.indices.len(), end);
}

#[test]
fn invalid_graph_data_is_rejected() {
    let nodes = [node(1, [0.0, 0.0]), node(2, [10.0, 0.0])];
    assert!(SkillGraphView::new(panner(), nodes, vec![edge(1, 3)]).is_none());
    assert!(SkillGraphView::new(panner(), nodes, vec![edge(1, 1)]).is_none());
    assert!(SkillGraphView::new(panner(), nodes, vec![edge(1, 2), edge(2, 1)]).is_none());
    assert!(SkillGraphView::new(panner(), [nodes[0], nodes[0]], vec![]).is_none());
    assert!(SkillGraphView::new(panner(), [node(1, [f32::INFINITY, 0.0])], vec![]).is_none());
    let mut empty = SkillGraphView::new(panner(), [], vec![]).unwrap();
    assert_eq!(empty.focused(), None);
    assert_eq!(empty.navigate_dpad(NavDirection::Down), None);
}
