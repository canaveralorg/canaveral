use crate::disk::Binding;
use crate::{Digest, Error, Exposure, ImageId, OperationId, Revision};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

const MAGIC: &[u8] = b"CNVIMG02";

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) enum Request {
    Fetch(ImageId, Revision),
    Pin(ImageId, Uuid, Exposure),
    Unpin(ImageId, Uuid),
    Collect(ImageId),
}

impl Request {
    pub fn project(&self) -> Uuid {
        match self {
            Self::Fetch(id, _) | Self::Pin(id, ..) | Self::Unpin(id, _) | Self::Collect(id) => {
                id.project
            }
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Entry {
    pub id: ImageId,
    pub revision: Revision,
    pub binding: Binding,
    pub pins: BTreeSet<Uuid>,
    pub quarantine: Option<Uuid>,
}

impl Entry {
    pub fn name(&self) -> String {
        self.quarantine.map_or_else(
            || self.id.name(),
            |nonce| format!(".image-quarantine-{nonce}"),
        )
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Download {
    pub id: ImageId,
    pub revision: Revision,
    pub stage: Uuid,
    pub operations: BTreeSet<OperationId>,
    pub ready: Option<Binding>,
}

impl Download {
    pub fn request(&self) -> Request {
        Request::Fetch(self.id, self.revision)
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Deletion {
    pub id: ImageId,
    pub operation: OperationId,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Journal {
    pub entries: Vec<Entry>,
    pub downloads: Vec<Download>,
    pub deleting: Option<Deletion>,
    pub receipts: BTreeMap<Uuid, BTreeMap<OperationId, Request>>,
    pub retired: BTreeMap<Uuid, u64>,
    pub floors: Option<(u64, Digest)>,
}

impl Journal {
    pub fn encode(&self) -> Result<Vec<u8>, Error> {
        let mut bytes = MAGIC.to_vec();
        serde_json::to_writer(&mut bytes, self).map_err(|_| Error::Journal)?;
        Ok(bytes)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, Error> {
        let journal: Self =
            serde_json::from_slice(bytes.strip_prefix(MAGIC).ok_or(Error::Journal)?)
                .map_err(|_| Error::Journal)?;
        let mut keys = BTreeSet::new();
        let mut downloads = BTreeSet::new();
        if journal.entries.iter().any(|entry| {
            entry.id.project.is_nil()
                || entry.id.digest != entry.revision.digest
                || !keys.insert(entry.id)
        }) || journal.downloads.iter().any(|download| {
            download.id.project.is_nil()
                || download.id.digest != download.revision.digest
                || !downloads.insert(download.id)
                || journal.entries.iter().any(|entry| {
                    entry.id == download.id
                        && (entry.quarantine.is_none()
                            || !entry.pins.is_empty()
                            || entry.revision != download.revision)
                })
        }) || journal.receipts.iter().any(|(project, receipts)| {
            let retired = journal.retired.get(project).copied().unwrap_or(0);
            receipts
                .iter()
                .any(|(op, request)| op.get() <= retired || request.project() != *project)
        }) || journal
            .deleting
            .is_some_and(|deletion| !journal.entries.iter().any(|entry| entry.id == deletion.id))
        {
            return Err(Error::Journal);
        }
        Ok(journal)
    }

    pub fn remember(&mut self, operation: OperationId, request: Request) {
        self.receipts
            .entry(request.project())
            .or_default()
            .insert(operation, request);
    }

    pub fn finish_fetch(&mut self, work: Download, binding: Binding, quarantine: Option<Uuid>) {
        if quarantine.is_none() {
            let request = work.request();
            for op in &work.operations {
                self.remember(*op, request.clone());
            }
        }
        self.entries.retain(|entry| entry.id != work.id);
        self.entries.push(Entry {
            id: work.id,
            revision: work.revision,
            binding,
            pins: BTreeSet::new(),
            quarantine,
        });
    }

    pub fn finish_delete(&mut self, deletion: Deletion) {
        self.entries.retain(|entry| entry.id != deletion.id);
        self.remember(deletion.operation, Request::Collect(deletion.id));
        self.deleting = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Digest, MediaKind};
    use std::num::NonZeroU64;

    fn operation(id: u64) -> OperationId {
        NonZeroU64::new(id).unwrap()
    }

    fn binding(root: u128, nonce: u128, inode: u64) -> Binding {
        serde_json::from_value(serde_json::json!({
            "root": Uuid::from_u128(root),
            "nonce": Uuid::from_u128(nonce),
            "file": { "device": 7, "inode": inode },
        }))
        .unwrap()
    }

    /// Pins the bytes of the image cache journal: magic `CNVIMG02`, then the
    /// JSON payload. The format carries no checksum of its own. Changing it
    /// needs a new magic and a migration, never an edit of this constant
    /// alone.
    #[test]
    fn cnvimg02_golden() {
        const PAYLOAD: &str = include_str!("../tests/fixtures/image-journal-cnvimg02.json");
        let project = Uuid::from_u128(0x11);
        let verified = ImageId {
            project,
            digest: Digest([0xa1; 32]),
        };
        let quarantined = ImageId {
            project,
            digest: Digest([0xb2; 32]),
        };
        let verified_revision = Revision {
            digest: verified.digest,
            size: 4096,
            media: MediaKind::RawDisk,
        };
        let quarantined_revision = Revision {
            digest: quarantined.digest,
            size: 8192,
            media: MediaKind::Kernel,
        };
        let journal = Journal {
            entries: vec![
                Entry {
                    id: verified,
                    revision: verified_revision,
                    binding: binding(0x21, 0x31, 1),
                    pins: BTreeSet::from([Uuid::from_u128(0x41)]),
                    quarantine: None,
                },
                Entry {
                    id: quarantined,
                    revision: quarantined_revision,
                    binding: binding(0x21, 0x32, 2),
                    pins: BTreeSet::new(),
                    quarantine: Some(Uuid::from_u128(0x51)),
                },
            ],
            downloads: vec![Download {
                id: quarantined,
                revision: quarantined_revision,
                stage: Uuid::from_u128(0x61),
                operations: BTreeSet::from([operation(7)]),
                ready: Some(binding(0x21, 0x33, 3)),
            }],
            deleting: Some(Deletion {
                id: verified,
                operation: operation(8),
            }),
            receipts: BTreeMap::from([(
                project,
                BTreeMap::from([
                    (operation(5), Request::Fetch(verified, verified_revision)),
                    (
                        operation(6),
                        Request::Pin(verified, Uuid::from_u128(0x41), Exposure::Path),
                    ),
                ]),
            )]),
            retired: BTreeMap::from([(project, 4)]),
            floors: Some((9, Digest([0xc3; 32]))),
        };

        let encoded = journal.encode().unwrap();
        assert_eq!(&encoded[..8], b"CNVIMG02");
        assert_eq!(
            std::str::from_utf8(&encoded[8..]).unwrap(),
            PAYLOAD.trim_end()
        );

        let golden = [&b"CNVIMG02"[..], PAYLOAD.trim_end().as_bytes()].concat();
        let decoded = Journal::decode(&golden).unwrap();
        assert_eq!(format!("{decoded:?}"), format!("{journal:?}"));

        let mut predecessor = golden.clone();
        predecessor[..8].copy_from_slice(b"CNVIMG01");
        assert!(matches!(Journal::decode(&predecessor), Err(Error::Journal)));
        for length in 0..golden.len() {
            assert!(
                matches!(Journal::decode(&golden[..length]), Err(Error::Journal)),
                "a journal truncated to {length} bytes decoded"
            );
        }
    }
}
