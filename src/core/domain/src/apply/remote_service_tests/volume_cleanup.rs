use super::*;

fn volume_page(after: Option<Uuid>, enrolment_key: &str, time: PlacementTime) -> QueryKind {
    QueryKind::RemoteVolumeWork {
        after,
        enrolment_key: enrolment_key.into(),
        controller: CONTROL,
        time,
    }
}

impl ServiceWithVolume {
    fn volume_work(&self) -> Option<RemoteVolumeWork> {
        let View::RemoteVolumeWork { step, .. } = read_as(
            &self.tx,
            Actor::Node(SECOND),
            volume_page(None, HOST_KEY, SAMPLE),
        )
        .unwrap() else {
            panic!("missing service volume page")
        };
        step.map(|step| *step)
    }

    fn on_host(&mut self, seq: u64, mutation: Mutation) -> Applied {
        run(
            &mut self.tx,
            command(Actor::Node(SECOND), seq, None, mutation),
        )
    }

    fn copy(&self) -> VolumeCopy {
        let View::VolumeCopy {
            copy: Some(copy), ..
        } = read_as(
            &self.tx,
            Actor::Node(SECOND),
            QueryKind::VolumeCopy {
                object: self.volume,
            },
        )
        .unwrap()
        else {
            panic!("missing service volume")
        };
        *copy
    }

    fn begin(&mut self, seq: u64, operation: VolumeOperation) -> Applied {
        let copy = self.copy();
        self.on_host(
            seq,
            Mutation::BeginVolumeOperation {
                object: self.volume,
                copy_id: copy.id,
                generation: 1,
                epoch: copy.epoch,
                operation,
            },
        )
    }

    fn report_volume(&mut self, seq: u64, event: VolumeEvent) -> Applied {
        let copy = self.copy();
        let pending = copy.dispatch.unwrap();
        self.on_host(
            seq,
            Mutation::ReportVolume {
                object: self.volume,
                report: VolumeReport {
                    operation_id: pending.operation_id,
                    copy_id: copy.id,
                    generation: pending.generation,
                    epoch: pending.epoch,
                    sequence: copy.observed_sequence + 1,
                    consumer: pending.consumer,
                    event,
                },
            },
        )
    }

    fn offer(&mut self) -> PermanentWork {
        let object = self.service;
        resource_reply(remote(
            &mut self.tx,
            CONTROL,
            RemotePlacement::ResolveImages {
                object,
                generation: 1,
                images: Some(images()),
            },
        ));
        assert_eq!(place_replica(&mut self.tx, object, 0), SECOND);
        PermanentWork {
            object,
            replica: 0,
            permit: permanent::report_permit(&self.tx, object, 0)
                .unwrap()
                .unwrap(),
        }
    }

    fn attach(&mut self) -> PermanentWork {
        let work = self.offer();
        assert_eq!(
            self.on_host(7, Mutation::GrantVolumeAttachments { work }),
            Applied::Empty
        );
        let attach = self.begin(
            8,
            VolumeOperation::Attach {
                exposure: VolumeExposure::Path,
            },
        );
        assert!(matches!(attach, Applied::VolumeDispatch(_)), "{attach:?}");
        assert!(matches!(
            self.report_volume(9, VolumeEvent::Attached),
            Applied::Resource(Resource::Volume(_))
        ));
        attest(&mut self.tx, SECOND);
        assert_eq!(dispatch(&self.tx, SECOND, None).0.unwrap().work, work);
        assert_eq!(
            self.begin(10, VolumeOperation::Detach),
            Applied::Rejected(ErrorCode::VolumeNotReady)
        );
        work
    }

    fn cleanup(&mut self) -> Applied {
        let offer = RemotePlacement::Offer {
            object: self.service,
            replica: 0,
            generation: 1,
            node: SECOND,
        };
        remote(&mut self.tx, CONTROL, offer)
    }

    fn finish(&mut self, work: PermanentWork) {
        assert!(self.volume_work().is_none());
        assert_eq!(self.cleanup(), Applied::Empty);
        // A lost reply can prompt another cleanup before detach starts.
        assert_eq!(self.cleanup(), Applied::Empty);
        let View::PermanentExecution(view) = read_as(
            &self.tx,
            Actor::Node(SECOND),
            QueryKind::PermanentExecution {
                object: self.service,
                replica: 0,
            },
        )
        .unwrap() else {
            panic!("no execution")
        };
        assert_eq!(view.permit, Some(work.permit));
        assert!(!view.runnable);
        assert_eq!(view.granted_volumes, [self.volume]);
        assert!(view.runs.iter().any(|run| run.work == work && run.retiring));
        assert!(matches!(
            crate::container::plan_visit(&view, None, 0),
            crate::container::VisitAction::CleanupOffer { permit, .. } if permit == work.permit
        ));
        assert_eq!(self.copy().attachment.unwrap().work, work);
        assert!(dispatch(&self.tx, SECOND, None).0.is_none());
        attest(&mut self.tx, SECOND);
        assert!(
            matches!(self.volume_work(), Some(RemoteVolumeWork::Release {
            work: owner, copies,
        }) if owner == work && copies.len() == 1 && copies[0].object == self.volume)
        );
        let result = self.begin(15, VolumeOperation::Detach);
        let Applied::VolumeDispatch(detach) = result else {
            panic!("detach blocked: {result:?}")
        };
        assert_eq!(detach.consumer, Some(work));
        let proof = detach.proof_id.unwrap();
        assert_eq!(
            self.report_volume(16, VolumeEvent::Detached { proof_id: None }),
            Applied::Rejected(ErrorCode::VolumeReportStale)
        );
        assert_eq!(self.cleanup(), Applied::Empty);
        assert_eq!(self.copy().attachment.unwrap().work, work);
        assert_eq!(
            permanent::report_permit(&self.tx, self.service, 0).unwrap(),
            Some(work.permit)
        );
        assert!(matches!(
            self.report_volume(
                17,
                VolumeEvent::Detached {
                    proof_id: Some(proof)
                }
            ),
            Applied::Resource(Resource::Volume(_))
        ));
        assert!(self.copy().attachment.is_none());
        attest(&mut self.tx, SECOND);
        assert!(self.volume_work().is_none());
        assert!(!matches!(self.cleanup(), Applied::Rejected(_)));
        assert!(permanent::report_permit(&self.tx, self.service, 0)
            .unwrap()
            .is_none());
    }
}

#[test]
fn placed_service_explains_its_volume_wait_until_attachment_is_confirmed() {
    let mut f = service_with_volume();
    let work = f.offer();
    let check = |f: &ServiceWithVolume, message: Option<&str>| {
        let stored = permanent::row(&f.tx, f.service).ok().unwrap();
        for query in [
            QueryKind::Get(Subject::Object(f.service)),
            QueryKind::ServiceOutput(f.service),
        ] {
            let View::Resource(Resource::Permanent(value)) =
                read_as(&f.tx, f.owner, query).unwrap()
            else {
                panic!("expected service status")
            };
            assert_eq!(value.version, stored.version);
            assert_eq!(
                value.replica_steps[0].remote_placement,
                RemotePlacementStep::Placed {
                    node_id: SECOND.node_id
                }
            );
            let waits: Vec<_> = value
                .conditions
                .iter()
                .filter(|c| c.kind == PermanentConditionType::VolumeNotReady)
                .map(|c| (c.reason.as_str(), c.message.as_deref()))
                .collect();
            assert_eq!(
                waits,
                message.map(|m| ("volume_not_ready", Some(m))).as_slice()
            );
        }
        assert_eq!(permanent::row(&f.tx, f.service).ok().unwrap(), stored);
    };
    assert_eq!(
        f.on_host(7, Mutation::GrantVolumeAttachments { work }),
        Applied::Empty
    );
    let waiting = Some("Replica 0 is waiting for its assigned node to confirm volume attachment.");
    check(&f, waiting);
    let enrolled = fixture_node(&f.tx, SECOND);
    let mut local = enrolled.clone();
    local.cluster.roles.control = true;
    put_node(&mut f.tx, local);
    check(&f, None);
    put_node(&mut f.tx, enrolled);
    assert!(matches!(
        f.begin(
            8,
            VolumeOperation::Attach {
                exposure: VolumeExposure::Path,
            },
        ),
        Applied::VolumeDispatch(_)
    ));
    let pending = f.copy();
    assert!(matches!(
        f.on_host(
            9,
            Mutation::RefreshPermanentVolumes {
                object: work.object,
                replica: work.replica,
            }
        ),
        Applied::Resource(Resource::Permanent(_))
    ));
    check(&f, waiting);
    let later = maintenance::clock(&f.tx).unwrap().at + 5;
    maintenance::advance(&mut f.tx, later).unwrap();
    check(
        &f,
        Some("Replica 0 is waiting for contact with the node that holds its volume."),
    );
    assert!(f.volume_work().is_none());
    attest(&mut f.tx, SECOND);
    check(&f, waiting);
    assert_eq!(f.copy(), pending);
    assert!(matches!(
        f.report_volume(10, VolumeEvent::Attached),
        Applied::Resource(Resource::Volume(_))
    ));
    check(&f, None);
    assert_eq!(dispatch(&f.tx, SECOND, None).0.unwrap().work, work);
    let accepted = RemotePlacement::Report {
        progress: RemoteProgress {
            work,
            sequence: 1,
            result: RemoteResult::Accepted,
        },
        enrolment_key: HOST_KEY.into(),
    };
    assert_eq!(remote(&mut f.tx, CONTROL, accepted), Applied::Empty);
    check(&f, None);
}

#[test]
fn service_volume_pages_require_the_enrolled_owner_and_fresh_admission() {
    let mut f = service_with_volume();
    let work = f.offer();
    let host = Actor::Node(SECOND);
    assert_eq!(f.volume_work(), Some(RemoteVolumeWork::Grant { work }));
    assert!(f.copy().attachment.is_none());
    assert!(dispatch(&f.tx, SECOND, None).0.is_none());
    assert_eq!(
        read_as(&f.tx, host, volume_page(None, "wrong", SAMPLE)),
        Err(ErrorCode::PermanentReportAuthority)
    );
    assert_eq!(
        read_as(&f.tx, f.owner, volume_page(None, HOST_KEY, SAMPLE)),
        Err(ErrorCode::Unauthenticated)
    );
    let end = Ok(View::RemoteVolumeWork {
        step: None,
        next_after: None,
    });
    assert_eq!(
        read_as(
            &f.tx,
            Actor::Node(HOST),
            volume_page(None, HOST_KEY, SAMPLE)
        ),
        end
    );
    let expired = PlacementTime {
        elapsed_nanos: SAMPLE.elapsed_nanos + 5_000_000_000,
        ..SAMPLE
    };
    let Ok(View::RemoteVolumeWork {
        step: None,
        next_after: Some(cursor),
    }) = read_as(&f.tx, host, volume_page(None, HOST_KEY, expired))
    else {
        panic!("expired admission should skip one run")
    };
    assert_eq!(
        read_as(&f.tx, host, volume_page(Some(cursor), HOST_KEY, SAMPLE)),
        end
    );
    let mut node = fixture_node(&f.tx, SECOND);
    node.cluster.placement.fenced = true;
    put_node(&mut f.tx, node);
    assert_eq!(
        read_as(&f.tx, host, volume_page(None, HOST_KEY, SAMPLE)),
        Err(ErrorCode::PermanentReportAuthority)
    );
}

#[test]
fn id_only_service_skips_new_grants_but_can_release_an_existing_one() {
    let mut f = service_with_destinations(&[None]);
    let work = f.offer();
    assert!(f.volume_work().is_none());
    assert_eq!(
        f.on_host(7, Mutation::GrantVolumeAttachments { work }),
        Applied::Empty
    );
    assert!(f.volume_work().is_none());
    let version = permanent::row(&f.tx, f.service).ok().unwrap().version;
    resource_reply(run(
        &mut f.tx,
        command(
            f.owner,
            8,
            Some(version),
            Mutation::DeletePermanent { object: f.service },
        ),
    ));
    assert!(f.volume_work().is_none());
    assert_eq!(f.cleanup(), Applied::Empty);
    attest(&mut f.tx, SECOND);
    assert!(matches!(f.volume_work(), Some(RemoteVolumeWork::Release {
        work: owner, copies,
    }) if owner == work && copies.len() == 1 && copies[0].object == f.volume));
}

#[test]
fn volume_work_prepares_the_whole_set_and_releases_only_remaining_grants_after_edit() {
    let mut f = service_with_destinations(&[Some("/data"), Some("/cache")]);
    let work = f.offer();
    assert_eq!(f.volume_work(), Some(RemoteVolumeWork::Grant { work }));
    assert_eq!(
        f.on_host(11, Mutation::GrantVolumeAttachments { work }),
        Applied::Empty
    );
    let Some(RemoteVolumeWork::Prepare {
        work: owner,
        copies,
    }) = f.volume_work()
    else {
        panic!("no preparation after grant");
    };
    assert_eq!(owner, work);
    assert_eq!(copies.len(), 2);
    let attach = VolumeOperation::Attach {
        exposure: VolumeExposure::Path,
    };
    for (i, &copy) in copies.iter().enumerate() {
        assert!(dispatch(&f.tx, SECOND, None).0.is_none());
        assert_eq!(
            f.volume_work(),
            Some(RemoteVolumeWork::Prepare {
                work,
                copies: copies.clone()
            })
        );
        f.apply_volume_step(12 + 2 * i as u64, copy, attach);
    }
    assert!(f.volume_work().is_none());
    assert_eq!(dispatch(&f.tx, SECOND, None).0.unwrap().work, work);

    // Remove both attachments before the offer is accepted. The old
    // permit's cleanup still needs both, regardless of the new spec.
    let mut value = permanent::row(&f.tx, f.service).ok().unwrap();
    let PermanentConfig::Service(service) = &mut value.spec.workload else {
        unreachable!()
    };
    service.containers[0].volumes.clear();
    let edited = resource_reply(run(
        &mut f.tx,
        command(
            f.owner,
            16,
            Some(value.version),
            Mutation::EditPermanent {
                object: f.service,
                manager: PermanentManager::Direct,
                patch: serde_json::to_value(value.spec).unwrap(),
            },
        ),
    ));
    assert!(edited.generation > work.generation());
    attest(&mut f.tx, SECOND);
    assert!(f.volume_work().is_none());
    assert_eq!(f.cleanup(), Applied::Empty);
    for (i, &copy) in copies.iter().enumerate() {
        let expected = RemoteVolumeWork::Release {
            work,
            copies: copies[i..].to_vec(),
        };
        assert_eq!(f.volume_work(), Some(expected));
        f.apply_volume_step(17 + 2 * i as u64, copy, VolumeOperation::Detach);
    }
    assert!(f.volume_work().is_none());
    assert!(!matches!(f.cleanup(), Applied::Rejected(_)));
    assert!(permanent::report_permit(&f.tx, f.service, 0)
        .unwrap()
        .is_none());
}

impl ServiceWithVolume {
    fn apply_volume_step(&mut self, seq: u64, copy: ServiceVolumeCopy, operation: VolumeOperation) {
        let result = self.on_host(
            seq,
            Mutation::BeginVolumeOperation {
                object: copy.object,
                copy_id: copy.copy_id,
                generation: copy.generation,
                epoch: copy.epoch,
                operation,
            },
        );
        let Applied::VolumeDispatch(pending) = result else {
            panic!("{result:?}")
        };
        let (sequence, event) = match operation {
            VolumeOperation::Attach { .. } => (2, VolumeEvent::Attached),
            VolumeOperation::Detach => (
                3,
                VolumeEvent::Detached {
                    proof_id: pending.proof_id,
                },
            ),
            _ => unreachable!(),
        };
        let result = self.on_host(
            seq + 1,
            Mutation::ReportVolume {
                object: copy.object,
                report: VolumeReport {
                    operation_id: pending.operation_id,
                    copy_id: copy.copy_id,
                    generation: pending.generation,
                    epoch: pending.epoch,
                    sequence,
                    consumer: pending.consumer,
                    event,
                },
            },
        );
        assert!(
            matches!(result, Applied::Resource(Resource::Volume(_))),
            "{result:?}"
        );
        attest(&mut self.tx, SECOND);
    }
}

#[test]
fn refused_launch_keeps_the_permit_until_its_volume_detaches() {
    for (uncertain, reason) in [
        (false, RemoteRefusal::NoExecutor),
        (false, RemoteRefusal::ExecutorRefused),
        (true, RemoteRefusal::ExecutorRefused),
    ] {
        let mut f = service_with_volume();
        let work = f.attach();
        let report = |sequence, result| RemotePlacement::Report {
            progress: RemoteProgress {
                work,
                sequence,
                result,
            },
            enrolment_key: HOST_KEY.into(),
        };
        assert_eq!(
            remote(&mut f.tx, CONTROL, report(1, RemoteResult::Accepted)),
            Applied::Empty
        );
        assert_eq!(
            f.begin(11, VolumeOperation::Detach),
            Applied::Rejected(ErrorCode::VolumeNotReady)
        );
        if uncertain {
            assert!(!matches!(
                remote(&mut f.tx, CONTROL, report(2, RemoteResult::Unknown)),
                Applied::Rejected(_)
            ));
            assert_eq!(f.cleanup(), Applied::Empty);
            assert!(f.volume_work().is_none());
            assert_eq!(
                f.begin(12, VolumeOperation::Detach),
                Applied::Rejected(ErrorCode::VolumeNotReady)
            );
        }
        resource_reply(remote(
            &mut f.tx,
            CONTROL,
            report(
                if uncertain { 3 } else { 2 },
                RemoteResult::Refused { reason },
            ),
        ));
        f.finish(work);
    }
}

#[test]
fn withdrawn_offer_keeps_the_permit_until_its_volume_detaches() {
    let mut f = service_with_volume();
    let work = f.attach();
    let version = permanent::row(&f.tx, f.service).ok().unwrap().version;
    resource_reply(run(
        &mut f.tx,
        command(
            f.owner,
            11,
            Some(version),
            Mutation::DeletePermanent { object: f.service },
        ),
    ));
    f.finish(work);
}
