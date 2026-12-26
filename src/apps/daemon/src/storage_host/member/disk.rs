//! The worker owns the root and never opens a store. A partial or mixed
//! floor snapshot cannot authorize a disk call.
use super::super::{
    local::{LocalVolumeDriver, LIMITS},
    VolumeDriver, FLOOR_PAGE,
};
use super::{Reply, Request, Work};
use canaveral_domain::{ErrorCode, Version, VolumeEngineFloor};
use std::path::PathBuf;
use uuid::Uuid;

pub struct MemberDisk {
    driver: LocalVolumeDriver,
    recovery: Option<Recovery>,
    after: Option<Uuid>,
    #[cfg(target_os = "linux")]
    writer_after: Option<Uuid>,
    #[cfg(target_os = "linux")]
    writer_turn: bool,
}

#[derive(Default)]
struct Recovery {
    revision: Option<Version>,
    floors: Vec<VolumeEngineFloor>,
}

impl MemberDisk {
    pub fn new(root: PathBuf) -> Self {
        Self {
            driver: LocalVolumeDriver::new(root, LIMITS),
            recovery: Some(Recovery::default()),
            after: None,
            #[cfg(target_os = "linux")]
            writer_after: None,
            #[cfg(target_os = "linux")]
            writer_turn: false,
        }
    }

    /// With the optional mount port installed, alternate disk work and
    /// writer work. Never use a partial recovery snapshot or hold a
    /// runtime lock while waiting for the controller.
    #[cfg(target_os = "linux")]
    pub async fn worker_step(
        &mut self,
        writers: Option<&super::ServiceWriters>,
        runtime: &std::sync::Mutex<canaveral_container::Runtime>,
        mut exchange: impl AsyncFnMut(Request) -> Result<Reply, ErrorCode>,
    ) -> Result<(), ErrorCode> {
        let Some(writers) = writers.filter(|_| self.recovery.is_none()) else {
            return self.step(exchange).await;
        };
        self.writer_turn = !self.writer_turn;
        if !self.writer_turn {
            return self.step(exchange).await;
        }
        let after = self.writer_after;
        let Reply::Writer { next_after, job } = exchange(Request::Writer {
            after,
            receipt: None,
        })
        .await?
        else {
            return Err(ErrorCode::VolumeNotReady);
        };
        if next_after.is_some() && next_after <= after || next_after.is_none() && job.is_some() {
            return Err(ErrorCode::VolumeNotReady);
        }
        self.writer_after = next_after;
        let Some(job) = job else { return Ok(()) };
        let receipt = writers.apply(&self.driver, runtime, &job)?;
        if !matches!(
            exchange(Request::Writer {
                after,
                receipt: Some(Box::new(receipt))
            })
            .await?,
            Reply::Reported
        ) {
            return Err(ErrorCode::VolumeNotReady);
        }
        writers.reported(&job)
    }

    /// One recovery page or one detached step. The caller runs this off
    /// the lease and queue threads, serially, through the member channel.
    pub async fn step(
        &mut self,
        mut exchange: impl AsyncFnMut(Request) -> Result<Reply, ErrorCode>,
    ) -> Result<(), ErrorCode> {
        let held = ErrorCode::VolumeNotReady;
        if let Some(recovery) = &mut self.recovery {
            let after = recovery.floors.last().map(|f| f.volume_id);
            let Reply::Floors {
                revision,
                items,
                next_after,
            } = exchange(Request::Floors { after }).await?
            else {
                return Err(held);
            };
            if recovery.revision.is_some_and(|r| r != revision)
                || items.len() > usize::from(FLOOR_PAGE)
                || !items.iter().map(|f| f.volume_id).is_sorted_by(|a, b| a < b)
                || items.first().is_some_and(|f| Some(f.volume_id) <= after)
                || next_after.is_some_and(|next| items.last().map(|f| f.volume_id) != Some(next))
            {
                *recovery = Recovery::default();
                return Err(held);
            }
            recovery.revision = Some(revision);
            recovery.floors.extend(items);
            if next_after.is_none() {
                let snapshot = std::mem::take(recovery);
                self.driver.open(&snapshot.floors).map_err(|_| held)?;
                self.recovery = None;
            }
            return Ok(());
        }
        let after = self.after;
        let Reply::Next { next_after, work } = exchange(Request::Next { after }).await? else {
            return Err(held);
        };
        if next_after.is_some() && next_after <= after {
            return Err(held);
        }
        let Some(work) = work else {
            self.after = next_after;
            return Ok(());
        };
        let Work { call, floor } = *work;
        if Some(call.volume) != next_after
            || floor.volume_id != call.volume
            || floor.copy_id != call.copy
            || floor.epoch != call.epoch
            || floor.generation != call.generation
            || floor.deleted
            || floor.attach_authorized
        {
            return Err(held);
        }
        let event = match self.driver.call(call, floor) {
            Ok(event) => event,
            Err(_) => {
                self.recovery = Some(Recovery::default());
                self.after = next_after;
                return Err(held);
            }
        };
        // A refused delete can stay pending indefinitely. Let later copies
        // progress even when a report is held or lost. The next pass replays
        // the engine receipt unless control already applied it.
        self.after = next_after;
        if !matches!(
            exchange(Request::Report { after, call, event }).await?,
            Reply::Reported
        ) {
            return Err(held);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn recovery_restarts_at_the_first_page_when_the_floor_revision_changes() {
        let floor = VolumeEngineFloor {
            volume_id: Uuid::from_u128(2),
            copy_id: Uuid::from_u128(3),
            generation: 1,
            epoch: 1,
            deleted: false,
            attach_authorized: false,
            answered_epoch: Some(1),
        };
        // A partial page must never reach the driver.
        let mut disk = MemberDisk::new(PathBuf::new());
        let first = async |request| {
            assert!(matches!(request, Request::Floors { after: None }));
            Ok(Reply::Floors {
                revision: 1,
                items: vec![floor],
                next_after: Some(floor.volume_id),
            })
        };
        disk.step(&first).await.unwrap();
        let result = disk
            .step(async |request| {
                assert!(
                    matches!(request, Request::Floors { after } if after == Some(floor.volume_id))
                );
                Ok(Reply::Floors {
                    revision: 2,
                    items: vec![],
                    next_after: None,
                })
            })
            .await;
        assert_eq!(result, Err(ErrorCode::VolumeNotReady));
        disk.step(first).await.unwrap();
    }
}
