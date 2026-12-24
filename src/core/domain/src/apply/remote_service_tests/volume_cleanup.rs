use super::*;

impl ServiceWithVolume {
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

    fn attach(&mut self) -> PermanentWork {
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
        let work = PermanentWork {
            object,
            replica: 0,
            permit: permanent::report_permit(&self.tx, object, 0)
                .unwrap()
                .unwrap(),
        };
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
        assert!(!matches!(self.cleanup(), Applied::Rejected(_)));
        assert!(permanent::report_permit(&self.tx, self.service, 0)
            .unwrap()
            .is_none());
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
