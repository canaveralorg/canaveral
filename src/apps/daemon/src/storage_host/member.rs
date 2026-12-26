//! Local volume work for an enrolled worker. Only the existing placement
//! connection carries these messages. Node identity comes from its peer
//! certificate. Hosts cannot submit store commands or filesystem paths.
use super::{StorageHostError, StorageStep, VolumeAuthority, VolumeCall, FLOOR_PAGE};
use canaveral_domain::{
    volume_engine_id, ErrorCode, LocalVolumeCursor, NodeActor, Object, PlacementTime, QueryKind,
    Store, Version, View, VolumeEngineFloor, VolumeEvent, VolumePlacement,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod disk;
#[cfg(target_os = "linux")]
pub use super::service::enrolled::ServiceWriters;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use disk::MemberDisk;
mod writer;
pub use super::service::WriterJob;
pub use writer::WriterReceipt;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Floors {
        after: Option<Uuid>,
    },
    Next {
        after: Option<Uuid>,
    },
    Writer {
        after: Option<Uuid>,
        receipt: Option<Box<WriterReceipt>>,
    },
    Report {
        after: Option<Uuid>,
        call: VolumeCall,
        event: VolumeEvent,
    },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Reply {
    Floors {
        revision: Version,
        items: Vec<VolumeEngineFloor>,
        next_after: Option<Uuid>,
    },
    Next {
        next_after: Option<Uuid>,
        work: Option<Box<Work>>,
    },
    Writer {
        next_after: Option<Uuid>,
        job: Option<Box<WriterJob>>,
    },
    Reported,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Work {
    call: VolumeCall,
    floor: VolumeEngineFloor,
}

/// Constructed by the placement handler after authenticating the peer.
pub struct Member<'a> {
    pub controller: NodeActor,
    pub host: NodeActor,
    pub enrolment_key: &'a str,
    pub organisation_id: Uuid,
}

fn unavailable(_: StorageHostError) -> ErrorCode {
    ErrorCode::Unavailable
}

impl Member<'_> {
    async fn admitted(
        &self,
        store: &impl Store,
        time: PlacementTime,
        cursor: Option<LocalVolumeCursor>,
    ) -> Result<(Option<Object>, Option<LocalVolumeCursor>), ErrorCode> {
        let control = VolumeAuthority {
            node: self.controller,
        };
        let query = QueryKind::EnrolledVolumeCandidate {
            host: self.host,
            enrolment_key: self.enrolment_key.into(),
            organisation_id: self.organisation_id,
            time,
            cursor,
        };
        match control.read(store, query).await.map_err(unavailable)?? {
            View::LocalVolumeCandidate { object, next } => Ok((object, next)),
            _ => Err(ErrorCode::Unavailable),
        }
    }

    /// The caller retains the allocation cursor on control. The worker
    /// advances independently through its own opaque floor IDs.
    pub async fn serve(
        &self,
        store: &impl Store,
        request: Request,
        cursor: &mut Option<LocalVolumeCursor>,
        now: impl Fn() -> Result<PlacementTime, ErrorCode>,
        notify: impl Fn(),
    ) -> Result<Reply, ErrorCode> {
        let (pin, next) = self.admitted(store, now()?, *cursor).await?;
        let owner = VolumeAuthority { node: self.host };
        let after = match request {
            Request::Writer { after, receipt } => {
                return self
                    .writer(store, after, receipt.as_deref(), now, notify)
                    .await;
            }
            Request::Floors { after } => {
                let query = QueryKind::VolumeEngineFloors {
                    after,
                    limit: FLOOR_PAGE,
                };
                let View::VolumeEngineFloors(page) =
                    owner.read(store, query).await.map_err(unavailable)??
                else {
                    return Err(ErrorCode::Unavailable);
                };
                return Ok(Reply::Floors {
                    revision: page.revision,
                    items: page.items,
                    next_after: page.next_after,
                });
            }
            Request::Next { after } => {
                // A worker asks for a step only after opening its own root
                // against one consistent revision of all its floors.
                if let Some(object) = pin {
                    let control = VolumeAuthority {
                        node: self.controller,
                    };
                    if matches!(
                        control
                            .allocate(store, object, self.host)
                            .await
                            .map_err(unavailable)?,
                        StorageStep::Allocated { .. }
                    ) {
                        notify();
                    }
                }
                *cursor = next;
                after
            }
            Request::Report { after, .. } => after,
        };
        // Repeat the scan on report. Never accept a project, volume key,
        // mutation or caller-supplied sequence number from the worker.
        let View::VolumeScan { object, next_after } = owner
            .read(store, QueryKind::VolumeScan { after })
            .await
            .map_err(unavailable)??
        else {
            return Err(ErrorCode::Unavailable);
        };
        let skip = || match request {
            Request::Next { .. } => Ok(Reply::Next {
                next_after,
                work: None,
            }),
            _ => Err(ErrorCode::VolumeReportAuthority),
        };
        let Some(object) = object else { return skip() };
        if Some(volume_engine_id(object)) != next_after
            || object.collection.project().map(|p| p.organisation_id) != Some(self.organisation_id)
        {
            return skip();
        }
        let Ok(candidate) = owner.detached(store, object).await.map_err(unavailable)? else {
            return skip();
        };
        if candidate.volume.spec.placement
            != (VolumePlacement::Local {
                node_id: self.host.node_id,
            })
            || candidate
                .copy
                .dispatch
                .is_some_and(|d| d.consumer.is_some())
        {
            return skip();
        }
        if matches!(request, Request::Report { .. }) && candidate.copy.dispatch.is_none() {
            return Err(ErrorCode::VolumeReportAuthority);
        }
        self.admitted(store, now()?, None).await?;
        let Ok(job) = owner
            .dispatch(store, candidate)
            .await
            .map_err(unavailable)?
        else {
            return skip();
        };
        if job.dispatch.consumer.is_some() || job.floor.attach_authorized {
            return Err(ErrorCode::VolumeReportAuthority);
        }
        match request {
            Request::Next { .. } => {
                self.admitted(store, now()?, None).await?;
                Ok(Reply::Next {
                    next_after,
                    work: Some(Box::new(Work {
                        call: job.call,
                        floor: job.floor,
                    })),
                })
            }
            Request::Report { call, event, .. } if job.call == call => {
                match owner.report(store, job, event).await.map_err(unavailable)? {
                    StorageStep::Reported { .. } => {
                        notify();
                        Ok(Reply::Reported)
                    }
                    StorageStep::Rejected(code) => Err(code),
                    _ => Err(ErrorCode::VolumeNotReady),
                }
            }
            _ => Err(ErrorCode::VolumeReportAuthority),
        }
    }
}
