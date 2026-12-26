use std::{
    cell::Cell,
    collections::{btree_map::Entry, BTreeMap, BTreeSet},
    panic::{catch_unwind, AssertUnwindSafe},
    sync::atomic::{AtomicU64, Ordering},
};

use super::{
    Action, BlockId, BlockVisual, ConnectionRequest, Port, Provider, Refusal, Registry, Zoom,
};

#[derive(Debug, Eq, PartialEq)]
pub enum BlockView {
    Known(BlockVisual),
    Unknown { kind: String },
    Failed { kind: String, refusal: Refusal },
}

enum BlockDisplay<'a> {
    Visual(&'a dyn Provider),
    Placeholder(BlockView),
}

/// A point in canvas space, independent of the viewport.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BlockPosition {
    pub x: f32,
    pub y: f32,
}

impl BlockPosition {
    fn validate(self) -> Result<(), Refusal> {
        if self.x.is_finite() && self.y.is_finite() {
            Ok(())
        } else {
            Err(Refusal::new("This block position is not finite."))
        }
    }
}

struct Block {
    kind: String,
    failed: Cell<bool>,
    position: BlockPosition,
}

impl Block {
    fn call<T>(&self, callback: impl FnOnce() -> T) -> Result<T, Refusal> {
        if !self.failed.get() {
            // Providers can use interior state. After a panic, stop asking
            // about this block and leave the other blocks available.
            if let Ok(value) = catch_unwind(AssertUnwindSafe(callback)) {
                return Ok(value);
            }
            self.failed.set(true);
        }
        Err(Refusal::new("This block's provider failed."))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Endpoint {
    pub block: BlockId,
    pub port: String,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct ConnectionId(u64);

/// Only the submitting provider is handed the identifier used to resolve
/// a busy connection. All canvases allocate from the same ID space.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SubmissionId(ConnectionId);

static NEXT_CONNECTION: AtomicU64 = AtomicU64::new(0);

fn next_connection_id() -> Result<ConnectionId, Refusal> {
    NEXT_CONNECTION
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
        .map(ConnectionId)
        .map_err(|_| Refusal::new("No connection IDs remain."))
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct RemovalDraftId(ConnectionId);

/// Only the original submitting provider receives the token for a removal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RemovalSubmissionId(RemovalDraftId);

#[derive(Debug, Eq, PartialEq)]
pub enum RemovalState {
    Draft,
    Busy,
    Failed(Refusal),
}

struct ConnectionRemoval {
    connection: ConnectionId,
    state: RemovalState,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConnectionState {
    Draft,
    Busy,
    Real,
    Failed(Refusal),
}

#[derive(Debug, Eq, PartialEq)]
pub struct Connection {
    pub start: Endpoint,
    pub end: Endpoint,
    pub state: ConnectionState,
}

struct ResolvedPort<'a> {
    block: &'a Block,
    provider: &'a dyn Provider,
    port: &'a Port,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct GroupId(pub u64);

struct Group {
    label: String,
    collapsed: bool,
}

#[derive(Debug, Eq, PartialEq)]
pub enum DisplayNode<'a> {
    Block {
        id: BlockId,
        group: Option<GroupId>,
        view: BlockView,
    },
    Group {
        id: GroupId,
        label: &'a str,
    },
}

#[derive(Debug, Eq, PartialEq)]
pub enum DisplayEndpoint<'a> {
    Port(&'a Endpoint),
    Group(GroupId),
}

#[derive(Debug, Eq, PartialEq)]
pub struct DisplayConnection<'a> {
    pub id: ConnectionId,
    pub start: DisplayEndpoint<'a>,
    pub end: DisplayEndpoint<'a>,
    pub state: &'a ConnectionState,
}

/// Local canvas state. Provider callbacks never get a reference to this state.
pub struct Canvas {
    groups: BTreeMap<GroupId, Group>,
    memberships: BTreeMap<BlockId, GroupId>,
    registry: Registry,
    blocks: BTreeMap<BlockId, Block>,
    connections: BTreeMap<ConnectionId, Connection>,
    moves: Vec<(BlockId, BlockPosition)>,
    removals: BTreeMap<RemovalDraftId, ConnectionRemoval>,
}

impl Canvas {
    pub fn new(registry: Registry) -> Self {
        Self {
            groups: BTreeMap::new(),
            memberships: BTreeMap::new(),
            registry,
            blocks: BTreeMap::new(),
            connections: BTreeMap::new(),
            moves: Vec::new(),
            removals: BTreeMap::new(),
        }
    }

    /// Record a block supplied by the app. A duplicate cannot change the
    /// owner of an existing block, including one that has active connections.
    pub fn observe_block(&mut self, id: BlockId, kind: impl Into<String>) -> Result<(), Refusal> {
        self.observe_block_at(id, kind, BlockPosition::default())
    }

    pub fn observe_block_at(
        &mut self,
        id: BlockId,
        kind: impl Into<String>,
        position: BlockPosition,
    ) -> Result<(), Refusal> {
        position.validate()?;
        let Entry::Vacant(entry) = self.blocks.entry(id) else {
            return Err(Refusal::new("This block ID already exists."));
        };
        entry.insert(Block {
            kind: kind.into(),
            failed: Cell::new(false),
            position,
        });
        Ok(())
    }

    /// Canvas-local layout. Use the block's view to decide whether to draw it.
    pub fn block_position(&self, id: BlockId) -> Option<BlockPosition> {
        self.blocks.get(&id).map(|block| block.position)
    }

    /// Commit the final position of a drag as one undoable move.
    pub fn move_block(&mut self, id: BlockId, position: BlockPosition) -> Result<(), Refusal> {
        position.validate()?;
        let block = self.movable_block(id)?;
        if block.position != position {
            let previous = std::mem::replace(&mut block.position, position);
            self.moves.push((id, previous));
        }
        Ok(())
    }

    /// Restore the most recent move. A denied undo keeps the move in history.
    pub fn undo_move(&mut self) -> Result<Option<BlockId>, Refusal> {
        let Some(&(id, previous)) = self.moves.last() else {
            return Ok(None);
        };
        self.movable_block(id)?.position = previous;
        self.moves.pop();
        Ok(Some(id))
    }

    fn movable_block(&mut self, id: BlockId) -> Result<&mut Block, Refusal> {
        self.action(id, Action::Look)?;
        self.action(id, Action::Move)?;
        Ok(self.blocks.get_mut(&id).expect("authorized block exists"))
    }

    pub fn action(&self, id: BlockId, action: Action) -> Result<(), Refusal> {
        let block = self.block(id)?;
        let provider = self.provider(block)?;
        let answer = block.call(|| provider.action(id, action))?;
        answer.unwrap_or_else(|| Err(Refusal::new("The provider gave no permission answer.")))
    }

    pub fn view(&self, id: BlockId, zoom: Zoom) -> Option<BlockView> {
        let block = self.blocks.get(&id)?;
        Some(match self.block_display(id, block)? {
            BlockDisplay::Placeholder(view) => view,
            BlockDisplay::Visual(provider) => match block.call(|| provider.visual(id, zoom)) {
                Ok(visual) => BlockView::Known(visual),
                Err(refusal) => BlockView::Failed {
                    kind: block.kind.clone(),
                    refusal,
                },
            },
        })
    }

    fn block_display<'a>(&'a self, id: BlockId, block: &'a Block) -> Option<BlockDisplay<'a>> {
        let Ok(provider) = self.provider(block) else {
            return Some(BlockDisplay::Placeholder(BlockView::Unknown {
                kind: block.kind.clone(),
            }));
        };
        match self.action(id, Action::Look) {
            Ok(()) => Some(BlockDisplay::Visual(provider)),
            Err(refusal) => block.failed.get().then(|| {
                BlockDisplay::Placeholder(BlockView::Failed {
                    kind: block.kind.clone(),
                    refusal,
                })
            }),
        }
    }

    pub fn ports(&self, id: BlockId) -> Result<&[Port], Refusal> {
        self.action(id, Action::Look)?;
        let block = self.block(id)?;
        Ok(self
            .registry
            .get(&block.kind)
            .expect("known block kind")
            .kind
            .ports)
    }

    /// Use for hover feedback, and call again when either provider's answers
    /// change. A successful check alone does not reserve a port.
    pub fn check_connection(&self, start: &Endpoint, end: &Endpoint) -> Result<(), Refusal> {
        self.validate_connection(start, end, None).map(|_| ())
    }

    /// The gesture's starting point owns submission, even when it is an input.
    pub fn draft_connection(
        &mut self,
        start: Endpoint,
        end: Endpoint,
    ) -> Result<ConnectionId, Refusal> {
        self.check_connection(&start, &end)?;
        let id = next_connection_id()?;
        self.connections.insert(
            id,
            Connection {
                start,
                end,
                state: ConnectionState::Draft,
            },
        );
        Ok(id)
    }

    pub fn submit_connection(&mut self, id: ConnectionId) -> Result<(), Refusal> {
        let connection = self.in_state(id, &ConnectionState::Draft)?;
        let result = self.submit(id, connection);
        let connection = self.connections.get_mut(&id).expect("existing draft");
        connection.state = match &result {
            Ok(()) => ConnectionState::Busy,
            Err(refusal) => ConnectionState::Failed(refusal.clone()),
        };
        result
    }

    /// A delayed or duplicate reply cannot update a finished connection.
    pub fn finish_connection(
        &mut self,
        id: SubmissionId,
        result: Result<(), Refusal>,
    ) -> Result<(), Refusal> {
        self.in_state(id.0, &ConnectionState::Busy)?;
        self.connections
            .get_mut(&id.0)
            .expect("busy connection")
            .state = match result {
            Ok(()) => ConnectionState::Real,
            Err(refusal) => ConnectionState::Failed(refusal),
        };
        Ok(())
    }

    /// Undo a local draft or dismiss a failure. Busy and real connections
    /// stay until their provider makes a change.
    pub fn discard_connection(&mut self, id: ConnectionId) -> Result<(), Refusal> {
        let Entry::Occupied(entry) = self.connections.entry(id) else {
            return Err(Refusal::new("This connection does not exist."));
        };
        if !matches!(
            entry.get().state,
            ConnectionState::Draft | ConnectionState::Failed(_)
        ) {
            return Err(Refusal::new(
                "Only a draft or failed connection can be discarded.",
            ));
        }
        entry.remove();
        Ok(())
    }

    pub fn connection_state(&self, id: ConnectionId) -> Option<&ConnectionState> {
        self.connections
            .get(&id)
            .map(|connection| &connection.state)
    }

    /// Undo of an applied connection proposes removal for explicit approval.
    pub fn draft_removal(&mut self, connection: ConnectionId) -> Result<RemovalDraftId, Refusal> {
        self.removable_connection(connection)?;
        if self.removals.values().any(|removal| {
            removal.connection == connection && !matches!(removal.state, RemovalState::Failed(_))
        }) {
            return Err(Refusal::new(
                "This connection already has a pending removal.",
            ));
        }
        let id = RemovalDraftId(next_connection_id()?);
        self.removals.insert(
            id,
            ConnectionRemoval {
                connection,
                state: RemovalState::Draft,
            },
        );
        Ok(id)
    }

    pub fn discard_removal(&mut self, id: RemovalDraftId) -> Result<(), Refusal> {
        let Entry::Occupied(entry) = self.removals.entry(id) else {
            return Err(Refusal::new("This removal does not exist."));
        };
        if entry.get().state == RemovalState::Busy {
            return Err(Refusal::new("This removal has already been submitted."));
        }
        entry.remove();
        Ok(())
    }

    pub fn removal_state(&self, id: RemovalDraftId) -> Option<&RemovalState> {
        self.removals.get(&id).map(|removal| &removal.state)
    }

    /// Explicit approval rechecks permissions before asking the original
    /// provider to remove its own submission.
    pub fn submit_removal(&mut self, id: RemovalDraftId) -> Result<(), Refusal> {
        let connection = self.removal_in_state(id, &RemovalState::Draft)?;
        let result = self.removable_connection(connection).and_then(|line| {
            let block = self.block(line.start.block)?;
            let provider = self.provider(block)?;
            block.call(|| {
                provider.submit_removal(RemovalSubmissionId(id), SubmissionId(connection))
            })?
        });
        self.removals.get_mut(&id).expect("existing removal").state = match &result {
            Ok(()) => RemovalState::Busy,
            Err(refusal) => RemovalState::Failed(refusal.clone()),
        };
        result
    }

    /// Only a successful provider reply removes the applied line.
    pub fn finish_removal(
        &mut self,
        id: RemovalSubmissionId,
        result: Result<(), Refusal>,
    ) -> Result<(), Refusal> {
        let connection = self.removal_in_state(id.0, &RemovalState::Busy)?;
        match result {
            Ok(()) => {
                self.connections.remove(&connection);
                self.removals.remove(&id.0);
            }
            Err(refusal) => {
                self.removals
                    .get_mut(&id.0)
                    .expect("existing removal")
                    .state = RemovalState::Failed(refusal);
            }
        }
        Ok(())
    }

    fn removal_in_state(
        &self,
        id: RemovalDraftId,
        state: &RemovalState,
    ) -> Result<ConnectionId, Refusal> {
        self.removals
            .get(&id)
            .filter(|removal| &removal.state == state)
            .map(|removal| removal.connection)
            .ok_or_else(|| Refusal::new("The removal is no longer in the expected state."))
    }

    fn removable_connection(&self, id: ConnectionId) -> Result<&Connection, Refusal> {
        let line = self.in_state(id, &ConnectionState::Real)?;
        for endpoint in [&line.start, &line.end] {
            self.action(endpoint.block, Action::Look)?;
            self.action(endpoint.block, Action::Remove)?;
        }
        Ok(line)
    }

    /// Failed lines disappear, while their reason remains available by ID.
    pub fn visible_connections(&self) -> impl Iterator<Item = (ConnectionId, &Connection)> {
        self.connections
            .iter()
            .filter(|(_, connection)| {
                !matches!(connection.state, ConnectionState::Failed(_))
                    && self.action(connection.start.block, Action::Look).is_ok()
                    && self.action(connection.end.block, Action::Look).is_ok()
            })
            .map(|(&id, connection)| (id, connection))
    }

    pub fn create_group(&mut self, id: GroupId, label: impl Into<String>) -> Result<(), Refusal> {
        let Entry::Vacant(entry) = self.groups.entry(id) else {
            return Err(Refusal::new("This group ID already exists."));
        };
        entry.insert(Group {
            label: label.into(),
            collapsed: false,
        });
        Ok(())
    }

    /// Record layout supplied by the app. Membership never changes the owner
    /// of a block or which provider decides whether it can be displayed.
    pub fn set_block_group(
        &mut self,
        block: BlockId,
        group: Option<GroupId>,
    ) -> Result<(), Refusal> {
        self.block(block)?;
        if let Some(group) = group {
            if !self.groups.contains_key(&group) {
                return Err(Refusal::new("This group does not exist."));
            }
            self.memberships.insert(block, group);
        } else {
            self.memberships.remove(&block);
        }
        Ok(())
    }

    pub fn set_group_collapsed(&mut self, id: GroupId, collapsed: bool) -> Result<(), Refusal> {
        self.groups
            .get_mut(&id)
            .ok_or_else(|| Refusal::new("This group does not exist."))?
            .collapsed = collapsed;
        Ok(())
    }

    /// A collapsed group has one display node if any of its members would
    /// be displayed on their own under the current provider decisions.
    pub fn display_nodes(&self, zoom: Zoom) -> impl Iterator<Item = DisplayNode<'_>> {
        let mut shown_groups = BTreeSet::new();
        self.blocks.iter().filter_map(move |(&id, block)| {
            if let Some((group_id, group)) = self.collapsed_group(id) {
                if shown_groups.contains(&group_id) {
                    return None;
                }
                self.block_display(id, block)?;
                shown_groups.insert(group_id);
                Some(DisplayNode::Group {
                    id: group_id,
                    label: &group.label,
                })
            } else {
                self.view(id, zoom).map(|view| DisplayNode::Block {
                    id,
                    group: self.memberships.get(&id).copied(),
                    view,
                })
            }
        })
    }

    /// Route visible lines to collapsed groups at display time. An internal
    /// line is hidden while both endpoints are represented by the same group.
    pub fn display_connections(&self) -> impl Iterator<Item = DisplayConnection<'_>> {
        self.visible_connections().filter_map(|(id, connection)| {
            let start = self.display_endpoint(&connection.start);
            let end = self.display_endpoint(&connection.end);
            if matches!((&start, &end), (DisplayEndpoint::Group(a), DisplayEndpoint::Group(b)) if a == b)
            {
                return None;
            }
            Some(DisplayConnection {
                id,
                start,
                end,
                state: &connection.state,
            })
        })
    }

    fn collapsed_group(&self, block: BlockId) -> Option<(GroupId, &Group)> {
        let id = *self.memberships.get(&block)?;
        let group = self
            .groups
            .get(&id)
            .expect("membership has an existing group");
        group.collapsed.then_some((id, group))
    }

    fn display_endpoint<'a>(&self, endpoint: &'a Endpoint) -> DisplayEndpoint<'a> {
        match self.collapsed_group(endpoint.block) {
            Some((id, _)) => DisplayEndpoint::Group(id),
            None => DisplayEndpoint::Port(endpoint),
        }
    }

    fn in_state(&self, id: ConnectionId, state: &ConnectionState) -> Result<&Connection, Refusal> {
        self.connections
            .get(&id)
            .filter(|connection| connection.state == *state)
            .ok_or_else(|| Refusal::new("The connection is no longer in the expected state."))
    }

    fn block(&self, id: BlockId) -> Result<&Block, Refusal> {
        self.blocks
            .get(&id)
            .ok_or_else(|| Refusal::new("This block does not exist."))
    }

    fn provider(&self, block: &Block) -> Result<&dyn Provider, Refusal> {
        self.registry
            .get(&block.kind)
            .map(|entry| entry.provider.as_ref())
            .ok_or_else(|| Refusal::new("This block kind is unavailable."))
    }

    fn port(&self, endpoint: &Endpoint) -> Result<ResolvedPort<'_>, Refusal> {
        let block = self.block(endpoint.block)?;
        let entry = self
            .registry
            .get(&block.kind)
            .ok_or_else(|| Refusal::new("This block kind is unavailable."))?;
        let port = entry
            .kind
            .ports
            .iter()
            .find(|port| port.name == endpoint.port)
            .ok_or_else(|| Refusal::new("This port does not exist."))?;
        Ok(ResolvedPort {
            block,
            provider: entry.provider.as_ref(),
            port,
        })
    }

    fn validate_connection(
        &self,
        start: &Endpoint,
        end: &Endpoint,
        except: Option<ConnectionId>,
    ) -> Result<(ResolvedPort<'_>, ResolvedPort<'_>), Refusal> {
        self.action(start.block, Action::Look)?;
        self.action(end.block, Action::Look)?;
        let from = self.port(start)?;
        let to = self.port(end)?;
        if from.port.direction == to.port.direction || from.port.kind != to.port.kind {
            return Err(Refusal::new(
                "These ports have incompatible directions or types.",
            ));
        }
        self.action(start.block, Action::ConnectFrom)?;
        self.connection_rule(start, &from, to.port, except)?;
        self.action(end.block, Action::ConnectTo)?;
        self.connection_rule(end, &to, from.port, except)?;
        if self.connections.iter().any(|(id, connection)| {
            Some(*id) != except
                && !matches!(connection.state, ConnectionState::Failed(_))
                && ((&connection.start == start && &connection.end == end)
                    || (&connection.start == end && &connection.end == start))
        }) {
            return Err(Refusal::new("These ports are already connected."));
        }
        Ok((from, to))
    }

    fn connection_rule(
        &self,
        endpoint: &Endpoint,
        local: &ResolvedPort<'_>,
        peer: &Port,
        except: Option<ConnectionId>,
    ) -> Result<(), Refusal> {
        let answer = local.block.call(|| {
            local
                .provider
                .connection(endpoint.block, local.port, peer.kind)
        })?;
        answer.unwrap_or_else(|| Err(Refusal::new("The provider gave no connection answer.")))?;
        if let Some(capacity) = local.port.capacity {
            let count = self
                .connections
                .iter()
                .filter(|(id, connection)| {
                    Some(**id) != except
                        && !matches!(connection.state, ConnectionState::Failed(_))
                        && (&connection.start == endpoint || &connection.end == endpoint)
                })
                .take(capacity.get())
                .count();
            if count == capacity.get() {
                return Err(Refusal::new("This port has reached its connection limit."));
            }
        }
        Ok(())
    }

    fn submit(&self, id: ConnectionId, connection: &Connection) -> Result<(), Refusal> {
        let (from, to) = self.validate_connection(&connection.start, &connection.end, Some(id))?;
        from.block.call(|| {
            from.provider.submit_connection(ConnectionRequest {
                id: SubmissionId(id),
                block: connection.start.block,
                port: from.port,
                peer_type: to.port.kind,
            })
        })?
    }
}
