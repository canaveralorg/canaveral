//! In-memory fakes of the Compute ports, for tests only.

use super::media::{MediaRefusal, ResolvedBoot, VmAttachments, VmMedia};
use canaveral_domain::{
    Collection, ImageRef, NodeActor, Object, PermanentKind, PermanentProtection, PermanentWork,
    ProjectScope, ReportPermit, VmBoot, VolumeRef,
};
use canaveral_vm::{
    Architecture, Boot, BootDisk, Network, PinnedWindowsMedia, WindowsBoot, WindowsFirmware,
};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

#[derive(Default)]
struct Media {
    images: BTreeMap<Uuid, (ProjectScope, BootDisk)>,
    missing: bool,
    foreign: bool,
    digest_mismatch: bool,
    resolved: Vec<PermanentWork>,
    released: Vec<PermanentWork>,
}

/// Media keyed by image ID and project, with switches for each refusal and a
/// record of every resolve and release.
#[derive(Clone, Default)]
pub struct FakeMedia(Arc<Mutex<Media>>);

impl FakeMedia {
    /// Register `image` as verified media of `project`.
    pub fn insert(&self, project: ProjectScope, image: ImageRef) {
        let disk = BootDisk {
            base: format!("images/{}.img", image.id).into(),
            sha256: *image
                .id
                .as_bytes()
                .repeat(2)
                .first_chunk()
                .expect("32 bytes"),
        };
        self.0
            .lock()
            .unwrap()
            .images
            .insert(image.id, (project, disk));
    }

    pub fn set_missing(&self, value: bool) {
        self.0.lock().unwrap().missing = value;
    }

    pub fn set_foreign(&self, value: bool) {
        self.0.lock().unwrap().foreign = value;
    }

    pub fn set_digest_mismatch(&self, value: bool) {
        self.0.lock().unwrap().digest_mismatch = value;
    }

    /// Every execution resolved so far, in order.
    pub fn resolved(&self) -> Vec<PermanentWork> {
        self.0.lock().unwrap().resolved.clone()
    }

    /// Every release call so far, in order.
    pub fn released(&self) -> Vec<PermanentWork> {
        self.0.lock().unwrap().released.clone()
    }
}

fn pinned(name: &str) -> PinnedWindowsMedia {
    PinnedWindowsMedia {
        path: format!("windows/{name}").into(),
        sha256: [7; 32],
    }
}

impl VmMedia for FakeMedia {
    fn resolve(
        &self,
        project: ProjectScope,
        work: PermanentWork,
        boot: &VmBoot,
        architecture: Architecture,
    ) -> Result<ResolvedBoot, MediaRefusal> {
        let mut media = self.0.lock().unwrap();
        let image = match boot {
            VmBoot::Linux { image } | VmBoot::Macos { image } => image,
            VmBoot::Windows { install_media, .. } => install_media,
        };
        if media.missing {
            return Err(MediaRefusal::ImageMissing);
        }
        if media.foreign {
            return Err(MediaRefusal::ForeignProject);
        }
        let (owner, disk) = media
            .images
            .get(&image.id)
            .cloned()
            .ok_or(MediaRefusal::ImageMissing)?;
        if owner != project {
            return Err(MediaRefusal::ForeignProject);
        }
        if media.digest_mismatch {
            return Err(MediaRefusal::DigestMismatch);
        }
        let boot = match (boot, architecture) {
            (VmBoot::Linux { .. }, _) => Boot::Efi,
            (VmBoot::Macos { .. }, Architecture::Aarch64) => Boot::MacOs,
            (VmBoot::Windows { .. }, Architecture::X86_64) => {
                Boot::Windows(Box::new(WindowsBoot {
                    firmware: WindowsFirmware {
                        code: pinned("code.fd"),
                        variables_template: pinned("vars.fd"),
                        secure_boot: true,
                    },
                    installer: pinned("installer.iso"),
                    drivers: None,
                    answer: None,
                }))
            }
            _ => return Err(MediaRefusal::ArchitectureMismatch),
        };
        media.resolved.push(work);
        Ok(ResolvedBoot { disk, boot })
    }

    fn release(&self, work: PermanentWork) {
        self.0.lock().unwrap().released.push(work);
    }
}

struct Attachments {
    network: Result<Network, MediaRefusal>,
    volumes: Result<(), MediaRefusal>,
}

/// Attachments that answer `Network::Isolated` unless a refusal or another
/// network is scripted.
#[derive(Clone)]
pub struct FakeAttachments(Arc<Mutex<Attachments>>);

impl Default for FakeAttachments {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(Attachments {
            network: Ok(Network::Isolated),
            volumes: Ok(()),
        })))
    }
}

impl FakeAttachments {
    pub fn set_network(&self, network: Result<Network, MediaRefusal>) {
        self.0.lock().unwrap().network = network;
    }

    pub fn set_volumes(&self, volumes: Result<(), MediaRefusal>) {
        self.0.lock().unwrap().volumes = volumes;
    }
}

impl VmAttachments for FakeAttachments {
    fn network(&self, _: PermanentWork) -> Result<Network, MediaRefusal> {
        self.0.lock().unwrap().network.clone()
    }

    fn volumes(&self, _: PermanentWork, _: &[VolumeRef]) -> Result<(), MediaRefusal> {
        self.0.lock().unwrap().volumes
    }
}

/// A VM execution of replica 0 of VM `4000` in project `project` (of
/// organisation 1) under permit `permit`, for unit tests.
pub fn work(project: u128, permit: u64) -> PermanentWork {
    PermanentWork {
        object: Object {
            collection: Collection::Permanent {
                project: ProjectScope {
                    organisation_id: Uuid::from_u128(1),
                    project_id: Uuid::from_u128(project),
                },
                resource_kind: PermanentKind::Vm,
            },
            id: Uuid::from_u128(4000),
        },
        replica: 0,
        permit: ReportPermit {
            id: permit,
            reservation_revision: Some(1),
            protection: PermanentProtection::Local,
            node: NodeActor {
                node_id: Uuid::from_u128(101),
                incarnation: 1,
            },
            generation: 1,
        },
    }
}
