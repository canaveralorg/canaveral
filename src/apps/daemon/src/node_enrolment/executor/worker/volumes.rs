//! Detached local copies never block the executor's supervision loop.
use super::*;
use canaverald::member_volumes::{MemberDisk, Reply, Request};

#[derive(Default)]
pub(super) struct Sweep {
    job: Option<std::thread::JoinHandle<Option<MemberDisk>>>,
    disk: Option<MemberDisk>,
    next: Option<std::time::Instant>,
}

impl Sweep {
    pub(super) fn idle(&self) -> bool {
        self.job.is_none()
    }

    pub(super) fn poll(&mut self, host: &Host, stopping: bool) -> Result<(), Failure> {
        let Some(root) = &host.settings.volume_root else {
            return Ok(());
        };
        if self.job.as_ref().is_some_and(|job| job.is_finished()) {
            self.disk = self.job.take().unwrap().join().ok().flatten();
        }
        let now = std::time::Instant::now();
        if stopping || !self.idle() || self.next.is_some_and(|next| now < next) {
            return Ok(());
        }
        self.next = Some(now + Duration::from_secs(1));
        let mut disk = self
            .disk
            .take()
            .unwrap_or_else(|| MemberDisk::new(root.clone()));
        let host = host.clone();
        self.job = Some(
            threads::spawn("host-local-volumes", move || {
                if let Err(code) = host
                    .io
                    .block_on(disk.step(async |request| host.volume_exchange(request).await))
                {
                    tracing::debug!(?code, "local volume work is held");
                }
                disk
            })
            .map_err(engine_unavailable)?,
        );
        Ok(())
    }
}

impl Drop for Sweep {
    fn drop(&mut self) {
        if let Some(job) = self.job.take() {
            let _ = job.join();
        }
    }
}

impl Host {
    async fn volume_exchange(&self, action: Request) -> Result<Reply, ErrorCode> {
        let member = self.member().map_err(|_| ErrorCode::Unavailable)?;
        let (subject, key) = member
            .local_identity()
            .map_err(|_| ErrorCode::InvalidCredentials)?;
        if subject != self.queue.subject {
            return Err(ErrorCode::InvalidCredentials);
        }
        member::volume_exchange(&member, &key, self.settings.organisation, action).await
    }
}
