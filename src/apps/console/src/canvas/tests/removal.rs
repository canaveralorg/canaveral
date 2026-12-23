use super::*;

#[test]
fn applied_connection_undo_dispatches_only_after_approval_to_its_original_provider() {
    for reverse in [false, true] {
        let (mut canvas, counter, readout) = fixture();
        let (start, end) = points();
        let (start, end) = if reverse { (end, start) } else { (start, end) };
        let line = canvas.draft_connection(start.clone(), end.clone()).unwrap();
        assert!(canvas.draft_removal(line).is_err());
        canvas.submit_connection(line).unwrap();
        assert!(canvas.draft_removal(line).is_err());
        let original = if reverse {
            readout.submission.borrow().unwrap()
        } else {
            counter.submissions.borrow()[0].0
        };
        canvas.finish_connection(original, Ok(())).unwrap();

        let canceled = canvas.draft_removal(line).unwrap();
        assert_eq!(canvas.removal_state(canceled), Some(&RemovalState::Draft));
        assert!(canvas.draft_removal(line).is_err());
        canvas.discard_removal(canceled).unwrap();
        assert!(canvas.submit_removal(canceled).is_err());
        let draft = canvas.draft_removal(line).unwrap();
        assert_ne!(draft, canceled);
        assert!(counter.removal.borrow().is_none());
        assert!(readout.removal.borrow().is_none());
        assert_eq!(canvas.connection_state(line), Some(&ConnectionState::Real));

        canvas.submit_removal(draft).unwrap();
        assert_eq!(canvas.removal_state(draft), Some(&RemovalState::Busy));
        assert!(canvas.submit_removal(draft).is_err());
        assert!(canvas.discard_removal(draft).is_err());
        assert!(canvas.draft_removal(line).is_err());
        let (owner, other) = if reverse {
            (&readout.removal, &counter.removal)
        } else {
            (&counter.removal, &readout.removal)
        };
        assert!(other.borrow().is_none());
        let (submission, previous) = owner.borrow().unwrap();
        assert_eq!(previous, original);
        assert_eq!(canvas.connection_state(line), Some(&ConnectionState::Real));
        assert!(canvas.check_connection(&start, &end).is_err());
        canvas.finish_removal(submission, Ok(())).unwrap();
        assert_eq!(canvas.connection_state(line), None);
        assert_eq!(canvas.removal_state(draft), None);
        assert!(canvas.finish_removal(submission, Ok(())).is_err());
        assert!(canvas.check_connection(&start, &end).is_ok());
    }
}

#[test]
fn changed_removal_permissions_and_provider_failure_keep_applied_line() {
    let (mut canvas, counter, readout) = fixture();
    let (start, end) = points();
    let line = canvas.draft_connection(start, end).unwrap();
    canvas.submit_connection(line).unwrap();
    canvas
        .finish_connection(counter.submissions.borrow()[0].0, Ok(()))
        .unwrap();
    counter
        .action_override
        .replace(Some((Action::Remove, None)));
    assert!(canvas.draft_removal(line).is_err());
    counter.action_override.replace(None);

    let draft = canvas.draft_removal(line).unwrap();
    let refusal = Refusal {
        reason: "Removal is disabled.".into(),
        requirement: Some("Ask for access.".into()),
    };
    readout
        .action_override
        .replace(Some((Action::Remove, Some(Err(refusal.clone())))));
    assert_eq!(canvas.submit_removal(draft), Err(refusal.clone()));
    assert_eq!(
        canvas.removal_state(draft),
        Some(&RemovalState::Failed(refusal))
    );
    assert!(counter.removal.borrow().is_none());
    assert!(readout.removal.borrow().is_none());
    assert_eq!(canvas.connection_state(line), Some(&ConnectionState::Real));
    canvas.discard_removal(draft).unwrap();

    readout.action_override.replace(None);
    let retry = canvas.draft_removal(line).unwrap();
    canvas.submit_removal(retry).unwrap();
    let (submission, _) = counter.removal.borrow().unwrap();
    let failure = Refusal::new("The provider refused removal.");
    canvas
        .finish_removal(submission, Err(failure.clone()))
        .unwrap();
    assert_eq!(
        canvas.removal_state(retry),
        Some(&RemovalState::Failed(failure))
    );
    assert!(canvas.finish_removal(submission, Ok(())).is_err());
    assert_eq!(canvas.connection_state(line), Some(&ConnectionState::Real));
    assert_eq!(canvas.visible_connections().count(), 1);
}
