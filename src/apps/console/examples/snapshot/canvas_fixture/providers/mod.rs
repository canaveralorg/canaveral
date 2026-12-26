use super::*;

#[path = "../../../../src/canvas/tests/counter.rs"]
pub(super) mod counter;
#[path = "../../../../src/canvas/tests/readout.rs"]
pub(super) mod readout;

pub(crate) fn sample(connected: bool) -> Canvas {
    let mut registry = Registry::default();
    let counter_state = counter::register(&mut registry);
    readout::register(&mut registry);
    let (source, target) = (BlockId(1), BlockId(2));
    let mut graph = Canvas::new(registry);
    graph
        .observe_block_at(source, counter::KIND, BlockPosition { x: 32., y: 48. })
        .unwrap();
    graph
        .observe_block_at(target, readout::KIND, BlockPosition { x: 248., y: 48. })
        .unwrap();
    if connected {
        let line = graph
            .draft_connection(
                Endpoint {
                    block: source,
                    port: counter::OUTPUT.into(),
                },
                Endpoint {
                    block: target,
                    port: readout::INPUT.into(),
                },
            )
            .unwrap();
        graph.submit_connection(line).unwrap();
        graph
            .finish_connection(counter_state.submissions.borrow()[0].0, Ok(()))
            .unwrap();
    }
    graph
}
