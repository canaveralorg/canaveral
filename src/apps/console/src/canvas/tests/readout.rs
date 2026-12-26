//! A second provider consuming the shared number port type.

use super::super::{
    Action, BlockId, BlockKind, BlockVisual, ConnectionRequest, Direction, Port, PortType,
    Provider, Refusal, Registry, RemovalSubmissionId, SubmissionId, Zoom,
};
use std::{
    cell::{Cell, RefCell},
    num::NonZeroUsize,
    rc::Rc,
};

pub(super) const KIND: &str = "readout";
pub(super) const INPUT: &str = "value";
pub(super) const MULTIPLE_INPUT: &str = "values";
const PORTS: &[Port] = &[
    Port {
        name: INPUT,
        kind: PortType("number"),
        direction: Direction::Input,
        capacity: NonZeroUsize::new(1),
    },
    Port {
        name: MULTIPLE_INPUT,
        kind: PortType("number"),
        direction: Direction::Input,
        capacity: None,
    },
];

type Answer = Option<Result<(), Refusal>>;

#[derive(Default)]
pub(super) struct ReadoutState {
    pub(super) rule_override: RefCell<Option<Answer>>,
    pub(super) action_override: RefCell<Option<(Action, Answer)>>,
    pub(super) removal: RefCell<Option<(RemovalSubmissionId, SubmissionId)>>,
    pub(super) submission: RefCell<Option<SubmissionId>>,
    pub(super) panic_in_overview: Cell<bool>,
}

struct Readout(Rc<ReadoutState>);

pub(super) fn register(registry: &mut Registry) -> Rc<ReadoutState> {
    let state = Rc::new(ReadoutState::default());
    registry
        .register(
            BlockKind {
                name: KIND,
                ports: PORTS,
            },
            Readout(Rc::clone(&state)),
        )
        .unwrap();
    state
}

impl Provider for Readout {
    fn visual(&self, _: BlockId, zoom: Zoom) -> BlockVisual {
        assert!(
            zoom != Zoom::Overview || !self.0.panic_in_overview.get(),
            "readout visual failed at overview zoom"
        );
        BlockVisual {
            label: "Readout".into(),
            detail: None,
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
        self.0.submission.replace(Some(request.id));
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
