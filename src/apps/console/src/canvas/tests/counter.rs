//! Example provider. Register its descriptor and implementation together.

use super::super::{
    Action, BlockId, BlockKind, BlockVisual, ConnectionRequest, Direction, Port, PortType,
    Provider, Refusal, Registry, RemovalSubmissionId, SubmissionId, Zoom,
};
use std::{cell::RefCell, rc::Rc};

pub(super) const KIND: &str = "counter";
pub(super) const OUTPUT: &str = "total";
pub(super) const OTHER_OUTPUT: &str = "label";

type Answer = Option<Result<(), Refusal>>;
type Submission = (SubmissionId, BlockId, &'static str, PortType);

#[derive(Default)]
pub(super) struct CounterState {
    pub(super) action_override: RefCell<Option<(Action, Answer)>>,
    pub(super) rule_override: RefCell<Option<Answer>>,
    pub(super) submissions: RefCell<Vec<Submission>>,
    pub(super) removal: RefCell<Option<(RemovalSubmissionId, SubmissionId)>>,
}

pub(super) struct Counter(Rc<CounterState>);

pub(super) fn register(registry: &mut Registry) -> Rc<CounterState> {
    let state = Rc::new(CounterState::default());
    registry
        .register(
            BlockKind {
                name: KIND,
                ports: &[
                    Port {
                        name: OUTPUT,
                        kind: PortType("number"),
                        direction: Direction::Output,
                        capacity: None,
                    },
                    Port {
                        name: OTHER_OUTPUT,
                        kind: PortType("text"),
                        direction: Direction::Output,
                        capacity: None,
                    },
                ],
            },
            Counter(Rc::clone(&state)),
        )
        .unwrap();
    state
}

impl Provider for Counter {
    fn visual(&self, block: BlockId, zoom: Zoom) -> BlockVisual {
        BlockVisual {
            label: format!("Counter {}", block.0),
            detail: (zoom == Zoom::Normal).then(|| "Counting".into()),
        }
    }

    fn action(&self, _: BlockId, action: Action) -> Answer {
        match self.0.action_override.borrow().as_ref() {
            Some((target, answer)) if *target == action => answer.clone(),
            _ => Some(Ok(())),
        }
    }

    fn connection(&self, _: BlockId, _: &Port, _: PortType) -> Answer {
        self.0
            .rule_override
            .borrow()
            .clone()
            .unwrap_or(Some(Ok(())))
    }

    fn submit_connection(&self, request: ConnectionRequest<'_>) -> Result<(), Refusal> {
        self.0.submissions.borrow_mut().push((
            request.id,
            request.block,
            request.port.name,
            request.peer_type,
        ));
        Ok(())
    }

    fn submit_removal(
        &self,
        id: RemovalSubmissionId,
        original: SubmissionId,
    ) -> Result<(), Refusal> {
        self.0.removal.replace(Some((id, original)));
        Ok(())
    }
}
