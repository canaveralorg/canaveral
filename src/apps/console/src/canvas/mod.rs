//! The Console's in-memory canvas. Register each block kind once, then give
//! the canvas the registry and the blocks it should display. Providers receive
//! their own block IDs and, for connections, only the other port's type.

mod graph;
mod provider;

pub use graph::{
    BlockPosition, BlockView, Canvas, Connection, ConnectionId, ConnectionState, Endpoint,
    RemovalDraftId, RemovalState, RemovalSubmissionId, SubmissionId,
};
pub use provider::{
    Action, BlockId, BlockKind, BlockVisual, ConnectionRequest, Direction, Port, PortType,
    Provider, Refusal, RegistrationError, Registry, Zoom,
};

pub use graph::{DisplayConnection, DisplayEndpoint, DisplayNode, GroupId};

#[cfg(test)]
mod tests;
