//! The attachment port: the local reconciler's lifecycle gate for the
//! network and other attachments of one execution.
//!
//! The reconciler asks the port to `ensure` an execution's attachments before
//! every Create or Start, and to `release` them once absence is confirmed and
//! before it commits the run as cleaned. The port carries no network
//! configuration itself; a Compute adapter that hands attachments to its
//! hypervisor may implement both this port and the workload driver.
//! Composition binds the Network adapter later. Until then the reconciler
//! uses [`FakeAttachments`], which is ready by default and scriptable in
//! tests.

use crate::workload_host::{DriverFault, Execution};
use canaveral_domain::{ErrorCode, Version};
use std::{
    collections::{BTreeMap, VecDeque},
    future::Future,
    sync::{Arc, Mutex},
};

/// Whether an execution's attachments allow a Create or Start now.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AttachmentState {
    Ready,
    /// Not ready yet; the reconciler retries on a later turn.
    Pending,
    /// Refused with an existing error code, reported as a placement block.
    Refused(ErrorCode),
}

pub trait AttachmentPort: Send + Sync {
    /// Prepare the attachments of `work`. Must be idempotent.
    fn ensure(&mut self, work: Execution) -> impl Future<Output = AttachmentState> + Send;

    /// Release the attachments of `work` after its absence is confirmed.
    /// Must be idempotent.
    fn release(&mut self, work: Execution) -> impl Future<Output = Result<(), DriverFault>> + Send;
}

/// One call the reconciler made on [`FakeAttachments`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AttachmentCall {
    Ensure(Execution),
    Release(Execution),
}

/// The most recent calls [`FakeAttachments`] keeps, so a long-running daemon
/// that uses the default port holds a bounded log.
const FAKE_LOG_LIMIT: usize = 4_096;

#[derive(Default)]
struct FakeState {
    ensure: BTreeMap<Version, AttachmentState>,
    release_faults: BTreeMap<Version, u32>,
    calls: VecDeque<AttachmentCall>,
}

impl FakeState {
    fn record(&mut self, call: AttachmentCall) {
        if self.calls.len() == FAKE_LOG_LIMIT {
            self.calls.pop_front();
        }
        self.calls.push_back(call);
    }
}

/// A scriptable attachment port with shared state: clones see the same
/// script and log. Every execution is ready and releases cleanly unless a
/// test scripts otherwise.
#[derive(Clone, Default)]
pub struct FakeAttachments(Arc<Mutex<FakeState>>);

impl FakeAttachments {
    /// Answer `state` to every later `ensure` for `work`.
    pub fn set_ensure(&self, work: Execution, state: AttachmentState) {
        self.lock().ensure.insert(work.permit.id, state);
    }

    /// Fail the next `count` releases of `work`.
    pub fn fail_release(&self, work: Execution, count: u32) {
        self.lock().release_faults.insert(work.permit.id, count);
    }

    /// Every call so far, oldest first.
    pub fn calls(&self) -> Vec<AttachmentCall> {
        self.lock().calls.iter().copied().collect()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, FakeState> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl AttachmentPort for FakeAttachments {
    async fn ensure(&mut self, work: Execution) -> AttachmentState {
        let mut state = self.lock();
        state.record(AttachmentCall::Ensure(work));
        state
            .ensure
            .get(&work.permit.id)
            .copied()
            .unwrap_or(AttachmentState::Ready)
    }

    async fn release(&mut self, work: Execution) -> Result<(), DriverFault> {
        let mut state = self.lock();
        state.record(AttachmentCall::Release(work));
        match state.release_faults.get_mut(&work.permit.id) {
            Some(count) if *count > 0 => {
                *count -= 1;
                Err(DriverFault)
            }
            _ => Ok(()),
        }
    }
}
