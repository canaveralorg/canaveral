use std::{collections::BTreeMap, num::NonZeroUsize};

use super::{RemovalSubmissionId, SubmissionId};

/// A canvas-local identity supplied by the code that populates the canvas.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct BlockId(pub u64);

/// Shared vocabulary for connections. Providers using the same name must
/// agree on its meaning. No conversion between different types is implicit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PortType(pub &'static str);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Direction {
    Input,
    Output,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Port {
    pub name: &'static str,
    pub kind: PortType,
    pub direction: Direction,
    /// None means unlimited. Drafts and busy connections reserve capacity.
    pub capacity: Option<NonZeroUsize>,
}

/// Names identify kinds across all providers, and ports within a kind.
pub struct BlockKind {
    pub name: &'static str,
    pub ports: &'static [Port],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    Look,
    Move,
    Open,
    Change,
    ConnectFrom,
    ConnectTo,
    Remove,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Zoom {
    Normal,
    Overview,
}

#[derive(Debug, Eq, PartialEq)]
pub struct BlockVisual {
    pub label: String,
    pub detail: Option<String>,
}

/// A displayable explanation for a disabled action or failed change.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Refusal {
    pub reason: String,
    pub requirement: Option<String>,
}

impl Refusal {
    pub fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            requirement: None,
        }
    }
}

/// The request goes only to the provider that owns the starting point. Use
/// its ID to report success or failure after the real change is decided.
pub struct ConnectionRequest<'a> {
    pub id: SubmissionId,
    pub block: BlockId,
    pub port: &'a Port,
    pub peer_type: PortType,
}

pub trait Provider {
    fn visual(&self, block: BlockId, zoom: Zoom) -> BlockVisual;

    /// The answer affects the canvas affordance. The operation must still
    /// be checked by the authority that applies it.
    fn action(&self, _block: BlockId, _action: Action) -> Option<Result<(), Refusal>> {
        None
    }

    fn connection(
        &self,
        _block: BlockId,
        _port: &Port,
        _peer_type: PortType,
    ) -> Option<Result<(), Refusal>> {
        None
    }

    /// An accepted request is busy until the provider reports its outcome.
    fn submit_connection(&self, _request: ConnectionRequest<'_>) -> Result<(), Refusal> {
        Err(Refusal::new("This provider cannot submit a connection."))
    }

    /// Ask the provider to remove its own earlier submission. Only the
    /// provider's confirmation can remove the connection from the canvas.
    fn submit_removal(
        &self,
        _id: RemovalSubmissionId,
        _original: SubmissionId,
    ) -> Result<(), Refusal> {
        Err(Refusal::new("This provider cannot remove a connection."))
    }
}

pub(super) struct Registration {
    pub(super) kind: BlockKind,
    pub(super) provider: Box<dyn Provider>,
}

#[derive(Debug, Eq, PartialEq)]
pub enum RegistrationError {
    DuplicateKind(&'static str),
    InvalidKind,
    InvalidPort(&'static str),
    DuplicatePort(&'static str),
}

/// Assemble this during initialization. A canvas takes ownership of it so a
/// registered kind cannot change underneath an existing draft.
#[derive(Default)]
pub struct Registry(BTreeMap<&'static str, Registration>);

impl Registry {
    pub fn register(
        &mut self,
        kind: BlockKind,
        provider: impl Provider + 'static,
    ) -> Result<(), RegistrationError> {
        if kind.name.is_empty() || kind.name.trim() != kind.name {
            return Err(RegistrationError::InvalidKind);
        }
        if self.0.contains_key(kind.name) {
            return Err(RegistrationError::DuplicateKind(kind.name));
        }
        for (index, port) in kind.ports.iter().enumerate() {
            if port.name.is_empty()
                || port.name.trim() != port.name
                || port.kind.0.is_empty()
                || port.kind.0.trim() != port.kind.0
            {
                return Err(RegistrationError::InvalidPort(port.name));
            }
            if kind.ports[..index]
                .iter()
                .any(|other| other.name == port.name)
            {
                return Err(RegistrationError::DuplicatePort(port.name));
            }
        }
        self.0.insert(
            kind.name,
            Registration {
                kind,
                provider: Box::new(provider),
            },
        );
        Ok(())
    }

    pub(super) fn get(&self, name: &str) -> Option<&Registration> {
        self.0.get(name)
    }
}
