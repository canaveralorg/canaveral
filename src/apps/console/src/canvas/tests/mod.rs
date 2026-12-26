mod counter;
mod readout;
mod removal;

use super::*;
use std::{fs, path::Path};

const COUNTER: BlockId = BlockId(1);
const READOUT: BlockId = BlockId(2);
const OTHER_COUNTER: BlockId = BlockId(3);

fn endpoint(block: BlockId, port: &str) -> Endpoint {
    Endpoint {
        block,
        port: port.into(),
    }
}

fn points() -> (Endpoint, Endpoint) {
    (
        endpoint(COUNTER, counter::OUTPUT),
        endpoint(READOUT, readout::INPUT),
    )
}

fn fixture() -> (
    Canvas,
    std::rc::Rc<counter::CounterState>,
    std::rc::Rc<readout::ReadoutState>,
) {
    let mut registry = Registry::default();
    let counter = counter::register(&mut registry);
    let readout = readout::register(&mut registry);
    let mut canvas = Canvas::new(registry);
    canvas.observe_block(COUNTER, counter::KIND).unwrap();
    canvas.observe_block(READOUT, readout::KIND).unwrap();
    canvas.observe_block(OTHER_COUNTER, counter::KIND).unwrap();
    (canvas, counter, readout)
}

struct Unanswered;

impl Provider for Unanswered {
    fn visual(&self, _: BlockId, _: Zoom) -> BlockVisual {
        panic!("no visual should be requested without look permission");
    }
}

#[test]
fn registrations_refuse_duplicate_kinds_and_ambiguous_ports() {
    let mut registry = Registry::default();
    counter::register(&mut registry);
    assert_eq!(
        registry.register(
            BlockKind {
                name: counter::KIND,
                ports: &[]
            },
            Unanswered
        ),
        Err(RegistrationError::DuplicateKind(counter::KIND))
    );
    const PORT: Port = Port {
        name: "value",
        kind: PortType("number"),
        direction: Direction::Input,
        capacity: None,
    };
    assert_eq!(
        registry.register(
            BlockKind {
                name: readout::KIND,
                ports: &[PORT, PORT]
            },
            Unanswered
        ),
        Err(RegistrationError::DuplicatePort("value"))
    );
    readout::register(&mut registry);
    let mut canvas = Canvas::new(registry);
    canvas.observe_block(COUNTER, counter::KIND).unwrap();
    assert!(canvas.observe_block(COUNTER, readout::KIND).is_err());
    assert_eq!(canvas.ports(COUNTER).unwrap()[0].name, counter::OUTPUT);
    for (zoom, detail) in [
        (Zoom::Normal, Some("Counting".into())),
        (Zoom::Overview, None),
    ] {
        assert_eq!(
            canvas.view(COUNTER, zoom),
            Some(BlockView::Known(BlockVisual {
                label: "Counter 1".into(),
                detail
            }))
        );
    }
}

#[test]
fn independent_providers_submit_only_from_the_starting_point() {
    let (mut canvas, counter, readout) = fixture();
    let (start, end) = points();
    let id = canvas.draft_connection(start.clone(), end.clone()).unwrap();
    assert_eq!(canvas.connection_state(id), Some(&ConnectionState::Draft));
    assert!(counter.submissions.borrow().is_empty());
    canvas.submit_connection(id).unwrap();
    assert_eq!(canvas.connection_state(id), Some(&ConnectionState::Busy));
    assert!(canvas.submit_connection(id).is_err());
    assert!(canvas.discard_connection(id).is_err());
    assert!(readout.submission.borrow().is_none());
    let submissions = counter.submissions.borrow();
    let [(submission, block, port, peer_type)] = submissions.as_slice() else {
        panic!("the originating provider should receive exactly one submission");
    };
    assert_eq!(
        (*block, *port, *peer_type),
        (COUNTER, counter::OUTPUT, PortType("number"))
    );
    let submission = *submission;
    drop(submissions);
    let failure = Refusal::new("The change was refused.");
    canvas
        .finish_connection(submission, Err(failure.clone()))
        .unwrap();
    assert_eq!(
        canvas.connection_state(id),
        Some(&ConnectionState::Failed(failure))
    );
    assert_eq!(canvas.visible_connections().count(), 0);

    let reversed = canvas.draft_connection(end, start).unwrap();
    canvas.submit_connection(reversed).unwrap();
    let reverse_submission = readout.submission.borrow().unwrap();
    assert!(canvas.finish_connection(submission, Ok(())).is_err());
    canvas
        .finish_connection(reverse_submission, Ok(()))
        .unwrap();
    assert_eq!(
        canvas.connection_state(reversed),
        Some(&ConnectionState::Real)
    );
    assert_eq!(canvas.visible_connections().count(), 1);
    assert!(canvas
        .finish_connection(reverse_submission, Ok(()))
        .is_err());
    assert!(canvas.discard_connection(reversed).is_err());
    assert_eq!(counter.submissions.borrow().len(), 1);
}

#[test]
fn invalid_endpoints_and_port_capacity_are_checked_before_drafting() {
    let (mut canvas, counter, _) = fixture();
    let (start, end) = points();
    assert!(canvas
        .check_connection(&start, &endpoint(BlockId(99), readout::INPUT))
        .is_err());
    assert!(canvas
        .check_connection(&start, &endpoint(READOUT, "missing"))
        .is_err());
    assert!(canvas
        .check_connection(&start, &endpoint(OTHER_COUNTER, counter::OUTPUT))
        .is_err());
    assert!(canvas
        .check_connection(&endpoint(COUNTER, counter::OTHER_OUTPUT), &end)
        .is_err());

    let other_start = endpoint(OTHER_COUNTER, counter::OUTPUT);
    let draft = canvas.draft_connection(start.clone(), end.clone()).unwrap();
    assert!(canvas.check_connection(&other_start, &end).is_err());
    canvas.discard_connection(draft).unwrap();
    assert_eq!(canvas.connection_state(draft), None);
    assert!(counter.submissions.borrow().is_empty());

    let second = canvas.draft_connection(other_start, end.clone()).unwrap();
    canvas.submit_connection(second).unwrap();
    assert!(canvas.check_connection(&start, &end).is_err());
    let submission = counter.submissions.borrow()[0].0;
    canvas.finish_connection(submission, Ok(())).unwrap();
    assert!(canvas.check_connection(&start, &end).is_err());

    let unlimited = endpoint(READOUT, readout::MULTIPLE_INPUT);
    let draft = canvas
        .draft_connection(start.clone(), unlimited.clone())
        .unwrap();
    assert!(canvas.check_connection(&start, &unlimited).is_err());
    assert!(canvas.check_connection(&unlimited, &start).is_err());
    canvas.discard_connection(draft).unwrap();
    assert!(canvas.check_connection(&start, &unlimited).is_ok());
}

#[test]
fn the_first_provider_refusal_is_preserved_and_absence_refuses_either_end() {
    let (canvas, counter, readout) = fixture();
    let (start, end) = points();
    let first = Refusal {
        reason: "Output is paused.".into(),
        requirement: Some("Resume output.".into()),
    };
    let second = Refusal::new("Input is locked.");
    counter
        .rule_override
        .replace(Some(Some(Err(first.clone()))));
    readout
        .rule_override
        .replace(Some(Some(Err(second.clone()))));
    assert_eq!(canvas.check_connection(&start, &end), Err(first));

    counter.rule_override.replace(Some(None));
    assert!(canvas.check_connection(&start, &end).is_err());
    counter.rule_override.replace(None);
    assert_eq!(canvas.check_connection(&start, &end), Err(second));
    readout.rule_override.replace(Some(None));
    assert!(canvas.check_connection(&start, &end).is_err());
    readout.rule_override.replace(None);
    assert!(canvas.check_connection(&start, &end).is_ok());
}

#[test]
fn every_action_has_its_own_answer_and_missing_answers_disable_it() {
    let (canvas, counter, _) = fixture();
    let actions = [
        Action::Look,
        Action::Move,
        Action::Open,
        Action::Change,
        Action::ConnectFrom,
        Action::ConnectTo,
        Action::Remove,
    ];
    let refusal = Refusal {
        reason: "Permission required.".into(),
        requirement: Some("Ask for access.".into()),
    };
    for denied in actions {
        counter
            .action_override
            .replace(Some((denied, Some(Err(refusal.clone())))));
        for action in actions {
            assert_eq!(
                canvas.action(COUNTER, action),
                if action == denied {
                    Err(refusal.clone())
                } else {
                    Ok(())
                }
            );
        }
        counter.action_override.replace(Some((denied, None)));
        assert!(canvas.action(COUNTER, denied).is_err());
    }
}

#[test]
fn committed_moves_undo_in_order_without_changing_connections() {
    let (mut canvas, counter, _) = fixture();
    let (start, end) = points();
    let line = canvas.draft_connection(start.clone(), end.clone()).unwrap();
    canvas.submit_connection(line).unwrap();
    canvas
        .finish_connection(counter.submissions.borrow()[0].0, Ok(()))
        .unwrap();
    let initial = BlockPosition { x: 10.0, y: -2.0 };
    let placed_readout = BlockId(4);
    canvas
        .observe_block_at(placed_readout, readout::KIND, initial)
        .unwrap();
    let destination = BlockPosition { x: -12.5, y: 30.0 };

    assert_eq!(canvas.undo_move(), Ok(None));
    canvas.move_block(COUNTER, destination).unwrap();
    canvas.move_block(placed_readout, destination).unwrap();
    canvas.move_block(COUNTER, destination).unwrap();
    assert_eq!(canvas.block_position(COUNTER), Some(destination));
    assert_eq!(canvas.block_position(placed_readout), Some(destination));

    assert_eq!(canvas.undo_move(), Ok(Some(placed_readout)));
    assert_eq!(canvas.block_position(placed_readout), Some(initial));
    assert_eq!(canvas.undo_move(), Ok(Some(COUNTER)));
    assert_eq!(
        canvas.block_position(COUNTER),
        Some(BlockPosition::default())
    );
    assert_eq!(canvas.undo_move(), Ok(None));
    assert_eq!(
        canvas.visible_connections().next(),
        Some((
            line,
            &Connection {
                start,
                end,
                state: ConnectionState::Real,
            }
        ))
    );
    assert_eq!(counter.submissions.borrow().len(), 1);
}

#[test]
fn denied_or_invalid_moves_preserve_position_and_undo_history() {
    let (mut canvas, counter, _) = fixture();
    let destination = BlockPosition { x: 8.0, y: 4.0 };
    let invalid = BlockPosition {
        x: f32::NAN,
        y: 0.0,
    };
    let unknown = BlockId(9);
    assert!(canvas.move_block(unknown, destination).is_err());
    assert!(canvas
        .observe_block_at(unknown, "unknown", invalid)
        .is_err());
    assert_eq!(canvas.block_position(unknown), None);
    canvas.observe_block(unknown, "unknown").unwrap();
    assert!(canvas.move_block(unknown, destination).is_err());
    counter.action_override.replace(Some((Action::Move, None)));
    assert!(canvas.move_block(COUNTER, destination).is_err());
    assert_eq!(
        canvas.block_position(COUNTER),
        Some(BlockPosition::default())
    );
    assert_eq!(canvas.undo_move(), Ok(None));

    counter.action_override.replace(None);
    canvas.move_block(COUNTER, destination).unwrap();
    assert!(canvas.move_block(COUNTER, invalid).is_err());
    let refusal = Refusal {
        reason: "Movement was disabled.".into(),
        requirement: Some("Ask for access.".into()),
    };
    counter
        .action_override
        .replace(Some((Action::Move, Some(Err(refusal.clone())))));
    assert_eq!(canvas.undo_move(), Err(refusal));
    assert_eq!(canvas.block_position(COUNTER), Some(destination));
    counter.action_override.replace(None);
    assert_eq!(canvas.undo_move(), Ok(Some(COUNTER)));
    assert_eq!(
        canvas.block_position(COUNTER),
        Some(BlockPosition::default())
    );
    assert_eq!(canvas.undo_move(), Ok(None));
}

#[test]
fn revoking_look_blocks_move_and_undo_until_access_returns() {
    let (mut canvas, counter, _) = fixture();
    let destination = BlockPosition { x: 8.0, y: 4.0 };
    canvas.move_block(COUNTER, destination).unwrap();

    let refusal = Refusal::new("This block is no longer visible.");
    counter
        .action_override
        .replace(Some((Action::Look, Some(Err(refusal.clone())))));
    assert_eq!(canvas.action(COUNTER, Action::Move), Ok(()));
    assert_eq!(
        canvas.move_block(COUNTER, BlockPosition::default()),
        Err(refusal.clone())
    );
    assert_eq!(canvas.undo_move(), Err(refusal));
    assert_eq!(canvas.block_position(COUNTER), Some(destination));

    counter.action_override.replace(None);
    assert_eq!(canvas.undo_move(), Ok(Some(COUNTER)));
    assert_eq!(
        canvas.block_position(COUNTER),
        Some(BlockPosition::default())
    );
    assert_eq!(canvas.undo_move(), Ok(None));
}

#[test]
fn changed_answers_take_effect_during_a_gesture_and_before_submission() {
    let (mut canvas, counter, readout) = fixture();
    let (start, end) = points();
    assert!(canvas.check_connection(&start, &end).is_ok());

    counter
        .action_override
        .replace(Some((Action::ConnectFrom, None)));
    assert!(canvas.draft_connection(start.clone(), end.clone()).is_err());
    counter.action_override.replace(None);
    let id = canvas.draft_connection(start.clone(), end.clone()).unwrap();

    let refusal = Refusal::new("The input is now read only.");
    readout
        .action_override
        .replace(Some((Action::ConnectTo, Some(Err(refusal.clone())))));
    assert_eq!(canvas.submit_connection(id), Err(refusal.clone()));
    assert_eq!(
        canvas.connection_state(id),
        Some(&ConnectionState::Failed(refusal))
    );
    assert!(counter.submissions.borrow().is_empty());
    assert_eq!(canvas.visible_connections().count(), 0);

    readout.action_override.replace(None);
    let id = canvas.draft_connection(start, end).unwrap();
    readout.action_override.replace(Some((Action::Look, None)));
    assert_eq!(canvas.visible_connections().count(), 0);
    assert_eq!(canvas.view(READOUT, Zoom::Normal), None);
    assert!(canvas.ports(READOUT).is_err());
    assert!(canvas.submit_connection(id).is_err());
}

struct PanickingVisual;

impl Provider for PanickingVisual {
    fn visual(&self, _: BlockId, _: Zoom) -> BlockVisual {
        panic!("the provider failed");
    }

    fn action(&self, _: BlockId, _: Action) -> Option<Result<(), Refusal>> {
        Some(Ok(()))
    }
}

#[test]
fn missing_and_failing_providers_do_not_break_other_blocks() {
    let mut registry = Registry::default();
    let _counter = counter::register(&mut registry);
    registry
        .register(
            BlockKind {
                name: "broken",
                ports: &[],
            },
            PanickingVisual,
        )
        .unwrap();
    registry
        .register(
            BlockKind {
                name: "unanswered",
                ports: &[],
            },
            Unanswered,
        )
        .unwrap();
    let mut canvas = Canvas::new(registry);
    canvas.observe_block(COUNTER, counter::KIND).unwrap();
    canvas.observe_block(BlockId(2), "broken").unwrap();
    canvas.observe_block(BlockId(3), "unavailable").unwrap();
    canvas.observe_block(BlockId(4), "unanswered").unwrap();
    assert!(matches!(
        canvas.view(BlockId(2), Zoom::Normal),
        Some(BlockView::Failed { .. })
    ));
    assert!(canvas.action(BlockId(2), Action::Remove).is_err());
    assert_eq!(
        canvas.view(BlockId(3), Zoom::Normal),
        Some(BlockView::Unknown {
            kind: "unavailable".into()
        })
    );
    assert!(canvas.action(BlockId(3), Action::Remove).is_err());
    assert_eq!(canvas.view(BlockId(4), Zoom::Normal), None);
    assert!(matches!(
        canvas.view(COUNTER, Zoom::Normal),
        Some(BlockView::Known(_))
    ));
}

#[test]
fn engine_sources_do_not_name_application_features() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/canvas");
    let banned = [
        "api",
        "canaveral",
        "canaveral_sdk",
        "cluster",
        "compute",
        "storage",
        "networking",
        "service",
        "database",
        "simulator",
        "vm",
        "counter",
        "readout",
    ];
    for entry in fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|extension| extension != "rs") {
            continue;
        }
        let source = fs::read_to_string(&path).unwrap().to_ascii_lowercase();
        for word in
            source.split(|character: char| !character.is_ascii_alphanumeric() && character != '_')
        {
            assert!(!banned.contains(&word), "{} names {word}", path.display());
        }
    }
}

#[test]
fn collapsing_groups_projects_lines_and_preserves_original_endpoints() {
    let (mut canvas, counter, _) = fixture();
    let left = GroupId(1);
    let right = GroupId(2);
    let local_readout = BlockId(4);
    canvas.observe_block(local_readout, readout::KIND).unwrap();
    canvas.create_group(left, "Source").unwrap();
    canvas.create_group(right, "Destination").unwrap();
    canvas.set_block_group(COUNTER, Some(left)).unwrap();
    canvas.set_block_group(local_readout, Some(left)).unwrap();
    canvas.set_block_group(READOUT, Some(right)).unwrap();
    assert!(canvas.display_nodes(Zoom::Normal).any(|node| matches!(
        node,
        DisplayNode::Block { id: COUNTER, group: Some(id), .. } if id == left
    )));

    let (start, end) = points();
    let local_end = endpoint(local_readout, readout::INPUT);
    let internal = canvas
        .draft_connection(start.clone(), local_end.clone())
        .unwrap();
    let crossing = canvas.draft_connection(start.clone(), end.clone()).unwrap();
    canvas.submit_connection(crossing).unwrap();
    canvas.set_group_collapsed(left, true).unwrap();
    assert_eq!(
        canvas.display_connections().collect::<Vec<_>>(),
        [DisplayConnection {
            id: crossing,
            start: DisplayEndpoint::Group(left),
            end: DisplayEndpoint::Port(&end),
            state: &ConnectionState::Busy,
        }]
    );
    canvas.set_group_collapsed(right, true).unwrap();
    let nodes: Vec<_> = canvas.display_nodes(Zoom::Normal).collect();
    assert_eq!(nodes.len(), 3);
    assert!(nodes.contains(&DisplayNode::Group {
        id: left,
        label: "Source"
    }));
    assert!(nodes.contains(&DisplayNode::Group {
        id: right,
        label: "Destination"
    }));
    assert_eq!(
        canvas.display_connections().collect::<Vec<_>>(),
        [DisplayConnection {
            id: crossing,
            start: DisplayEndpoint::Group(left),
            end: DisplayEndpoint::Group(right),
            state: &ConnectionState::Busy,
        }]
    );
    let submission = counter.submissions.borrow()[0].0;
    canvas.finish_connection(submission, Ok(())).unwrap();
    canvas.set_group_collapsed(left, false).unwrap();
    canvas.set_group_collapsed(right, false).unwrap();
    assert_eq!(
        canvas.display_connections().collect::<Vec<_>>(),
        [
            DisplayConnection {
                id: internal,
                start: DisplayEndpoint::Port(&start),
                end: DisplayEndpoint::Port(&local_end),
                state: &ConnectionState::Draft,
            },
            DisplayConnection {
                id: crossing,
                start: DisplayEndpoint::Port(&start),
                end: DisplayEndpoint::Port(&end),
                state: &ConnectionState::Real,
            },
        ]
    );
}

#[test]
fn group_projection_respects_live_member_visibility() {
    let (mut canvas, _, readout) = fixture();
    let group = GroupId(1);
    let missing = GroupId(2);
    canvas.create_group(group, "Targets").unwrap();
    assert!(canvas.create_group(group, "Duplicate").is_err());
    assert!(canvas.set_group_collapsed(missing, true).is_err());
    assert!(canvas.set_block_group(BlockId(99), Some(group)).is_err());
    canvas.set_block_group(READOUT, Some(group)).unwrap();
    assert!(canvas.set_block_group(READOUT, Some(missing)).is_err());
    let (start, end) = points();
    let line = canvas.draft_connection(start, end).unwrap();
    canvas.set_group_collapsed(group, true).unwrap();
    assert!(canvas.display_nodes(Zoom::Normal).any(|node| node
        == DisplayNode::Group {
            id: group,
            label: "Targets"
        }));

    readout.action_override.replace(Some((Action::Look, None)));
    assert!(!canvas
        .display_nodes(Zoom::Normal)
        .any(|node| matches!(node, DisplayNode::Group { .. })));
    assert_eq!(canvas.display_connections().count(), 0);

    // Another visible member can represent the group, but the hidden
    // endpoint must still suppress its line.
    canvas.set_block_group(OTHER_COUNTER, Some(group)).unwrap();
    assert!(canvas
        .display_nodes(Zoom::Normal)
        .any(|node| matches!(node, DisplayNode::Group { .. })));
    assert_eq!(canvas.display_connections().count(), 0);
    readout.action_override.replace(None);
    assert_eq!(
        canvas.display_connections().next().unwrap().end,
        DisplayEndpoint::Group(group)
    );
    assert_eq!(canvas.connection_state(line), Some(&ConnectionState::Draft));
    canvas.set_block_group(READOUT, None).unwrap();
    assert!(
        matches!(canvas.display_connections().next().unwrap().end, DisplayEndpoint::Port(end) if end.block == READOUT)
    );
}

#[test]
fn collapsed_group_preserves_crossing_line_without_calling_member_visual() {
    let (mut canvas, _, readout) = fixture();
    let group = GroupId(1);
    canvas.create_group(group, "Targets").unwrap();
    canvas.set_block_group(READOUT, Some(group)).unwrap();
    let (start, end) = points();
    let line = canvas.draft_connection(start.clone(), end.clone()).unwrap();

    readout.panic_in_overview.set(true);
    canvas.set_group_collapsed(group, true).unwrap();
    assert!(canvas.display_nodes(Zoom::Overview).any(|node| node
        == DisplayNode::Group {
            id: group,
            label: "Targets"
        }));
    assert_eq!(
        canvas.display_connections().collect::<Vec<_>>(),
        [DisplayConnection {
            id: line,
            start: DisplayEndpoint::Port(&start),
            end: DisplayEndpoint::Group(group),
            state: &ConnectionState::Draft,
        }]
    );

    canvas.set_group_collapsed(group, false).unwrap();
    assert!(canvas.display_nodes(Zoom::Normal).any(|node| matches!(
        node,
        DisplayNode::Block {
            id: READOUT,
            view: BlockView::Known(_),
            ..
        }
    )));
    assert_eq!(
        canvas.display_connections().collect::<Vec<_>>(),
        [DisplayConnection {
            id: line,
            start: DisplayEndpoint::Port(&start),
            end: DisplayEndpoint::Port(&end),
            state: &ConnectionState::Draft,
        }]
    );
}
