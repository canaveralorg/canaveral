//! An in-memory storage driver for composition tests. It keeps the engine's
//! contract that the host relies on: committed floors refuse an older root,
//! a repeated operation ID replays its answer and a different call with
//! that ID is refused, a request below a floor is refused, and grow and
//! delete need an existing copy. Clones share one root, so a new driver on
//! the same root models a host restart.

use super::{VolumeCall, VolumeDriver, VolumeEffect, VolumeFault};
use canaveral_domain::{Version, VolumeEngineFloor, VolumeEngineState, VolumeEvent, VolumeRefusal};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Entry {
    generation: Version,
    epoch: Version,
    consumer: Uuid,
    size_bytes: u64,
    deleted: bool,
}

#[derive(Default)]
struct Root {
    copies: BTreeMap<(Uuid, Uuid), Entry>,
    receipts: BTreeMap<Version, (VolumeCall, VolumeEvent)>,
    calls: Vec<VolumeCall>,
}

/// A shared fake root. Each clone is another driver on the same root.
#[derive(Clone, Default)]
pub struct FakeVolumes {
    root: Arc<Mutex<Root>>,
    open: bool,
    max_logical_bytes: Option<u64>,
    floors: BTreeMap<(Uuid, Uuid), (Version, Version)>,
    deleted: BTreeSet<Uuid>,
}

impl FakeVolumes {
    fn lock(&self) -> MutexGuard<'_, Root> {
        self.root
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// A closed driver on the same root, as after a host restart.
    pub fn reopen(&self, max_logical_bytes: u64) -> Self {
        Self {
            root: Arc::clone(&self.root),
            max_logical_bytes: Some(max_logical_bytes),
            ..Self::default()
        }
    }

    /// Every call the root admitted to its receipt check, in order.
    pub fn calls(&self) -> Vec<VolumeCall> {
        self.lock().calls.clone()
    }

    /// The root's logical size of a live copy.
    pub fn size(&self, volume: Uuid, copy: Uuid) -> Option<u64> {
        self.lock()
            .copies
            .get(&(volume, copy))
            .filter(|entry| !entry.deleted)
            .map(|entry| entry.size_bytes)
    }

    /// Replace the root with an empty one, as a restore from an old backup.
    pub fn lose_root(&self) {
        *self.lock() = Root::default();
    }

    fn raise(&mut self, committed: &[VolumeEngineFloor]) {
        for floor in committed {
            if floor.deleted {
                self.deleted.insert(floor.volume_id);
            } else if let Some(epoch) = floor.answered_epoch {
                let seen = self
                    .floors
                    .entry((floor.volume_id, floor.copy_id))
                    .or_insert((floor.generation, epoch));
                *seen = (*seen).max((floor.generation, epoch));
            }
        }
    }

    fn behind(&self, root: &Root) -> bool {
        root.copies
            .iter()
            .any(|((volume, _), entry)| self.deleted.contains(volume) && !entry.deleted)
            || self.floors.iter().any(|(key, &(generation, epoch))| {
                root.copies
                    .get(key)
                    .is_none_or(|entry| (entry.generation, entry.epoch) < (generation, epoch))
            })
    }
}

impl VolumeDriver for FakeVolumes {
    fn open(&mut self, committed: &[VolumeEngineFloor]) -> Result<(), VolumeFault> {
        self.raise(committed);
        if self.behind(&self.lock()) {
            return Err(VolumeFault::Behind);
        }
        self.open = true;
        Ok(())
    }

    fn call(
        &mut self,
        call: VolumeCall,
        floor: VolumeEngineFloor,
    ) -> Result<VolumeEvent, VolumeFault> {
        if !self.open {
            return Err(VolumeFault::Closed);
        }
        self.raise(&[floor]);
        let this = &*self;
        let mut root = this.lock();
        if this.behind(&root) {
            return Err(VolumeFault::Behind);
        }
        let key = (call.volume, call.copy);
        let entry = root.copies.get(&key).copied();
        if call.effect == VolumeEffect::Observe {
            return Ok(match entry {
                None => VolumeEvent::Observed {
                    state: VolumeEngineState::Missing,
                    size_bytes: None,
                },
                Some(entry)
                    if entry.generation != call.generation
                        || call.epoch < entry.epoch
                        || (call.epoch == entry.epoch && call.consumer != entry.consumer) =>
                {
                    return Err(VolumeFault::Diverged("stale observe".into()))
                }
                Some(entry) => VolumeEvent::Observed {
                    state: if entry.deleted {
                        VolumeEngineState::Deleted
                    } else {
                        VolumeEngineState::Ready
                    },
                    size_bytes: (!entry.deleted).then_some(entry.size_bytes),
                },
            });
        }
        root.calls.push(call);
        if let Some((recorded, event)) = root.receipts.get(&call.operation_id) {
            return if *recorded == call {
                Ok(*event)
            } else {
                Err(VolumeFault::Diverged("operation conflict".into()))
            };
        }
        let admitted = !this.deleted.contains(&call.volume)
            && this.floors.get(&key).is_none_or(|&(generation, epoch)| {
                (call.generation, call.epoch) >= (generation, epoch)
            })
            && entry.is_none_or(|entry| {
                entry.generation == call.generation
                    && (call.epoch > entry.epoch
                        || (call.epoch == entry.epoch && call.consumer == entry.consumer))
            });
        if !admitted {
            return Err(VolumeFault::Diverged("stale request".into()));
        }
        let rejected = VolumeEvent::Refused {
            reason: VolumeRefusal::Rejected,
        };
        let live = entry.filter(|entry| !entry.deleted);
        let valid = |size: u64| {
            size > 0
                && size.is_multiple_of(4096)
                && this.max_logical_bytes.is_none_or(|limit| size <= limit)
        };
        let event = match (call.effect, live) {
            (VolumeEffect::Provision { size_bytes }, None) if entry.is_none() => {
                if valid(size_bytes) {
                    root.copies.insert(
                        key,
                        Entry {
                            generation: call.generation,
                            epoch: call.epoch,
                            consumer: call.consumer,
                            size_bytes,
                            deleted: false,
                        },
                    );
                    VolumeEvent::Provisioned { size_bytes }
                } else {
                    rejected
                }
            }
            (VolumeEffect::Provision { .. }, _) => rejected,
            (VolumeEffect::Grow { size_bytes }, Some(mut entry)) => {
                if valid(size_bytes) && size_bytes >= entry.size_bytes {
                    entry.size_bytes = size_bytes;
                    root.copies.insert(key, entry);
                    VolumeEvent::Grown { size_bytes }
                } else {
                    rejected
                }
            }
            (VolumeEffect::Delete, Some(mut entry)) => {
                entry.deleted = true;
                root.copies.insert(key, entry);
                VolumeEvent::Deleted
            }
            (VolumeEffect::Delete, None)
                if entry.is_none()
                    && floor.answered_epoch.is_none()
                    && !floor.attach_authorized
                    && root
                        .receipts
                        .range(..call.operation_id)
                        .any(|(_, (prior, event))| {
                            matches!(prior.effect, VolumeEffect::Provision { .. })
                                && prior.volume == call.volume
                                && prior.copy == call.copy
                                && prior.epoch == call.epoch
                                && prior.consumer == call.consumer
                                && prior.generation == call.generation
                                && *event == rejected
                        }) =>
            {
                VolumeEvent::Deleted
            }
            (VolumeEffect::Grow { .. } | VolumeEffect::Delete, None) => VolumeEvent::Refused {
                reason: VolumeRefusal::Missing,
            },
            (VolumeEffect::Observe, _) => unreachable!("observe returned above"),
        };
        root.receipts.insert(call.operation_id, (call, event));
        Ok(event)
    }
}
