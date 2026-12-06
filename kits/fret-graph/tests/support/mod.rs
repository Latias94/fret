use fret_core::{Modifiers, PointerButton, PointerId, TransactionSink};
use fret_graph::{
    GraphController, GraphInput, GraphPoint, GraphTransaction, GraphValidator, SelectionTool,
    geometry::world_to_screen,
};

pub const MOUSE: PointerId = PointerId::Mouse;

pub fn screen(graph: &GraphController, point: GraphPoint) -> GraphPoint {
    world_to_screen(graph.view(), point)
}

pub fn press(position: GraphPoint) -> GraphInput {
    GraphInput::Press {
        pointer: MOUSE,
        button: PointerButton::Primary,
        position,
        modifiers: Modifiers::default(),
        space_held: false,
        selection_tool: SelectionTool::Marquee,
    }
}

pub fn movement(position: GraphPoint) -> GraphInput {
    GraphInput::Move {
        pointer: MOUSE,
        position,
    }
}

pub fn release(position: GraphPoint) -> GraphInput {
    GraphInput::Release {
        pointer: MOUSE,
        button: PointerButton::Primary,
        position,
    }
}

pub fn send<S: TransactionSink<GraphTransaction, Rejection = &'static str>>(
    graph: &mut GraphController,
    input: GraphInput,
    validator: &dyn GraphValidator,
    sink: &mut S,
) {
    assert!(graph.handle_input(input, validator, sink).unwrap());
}
