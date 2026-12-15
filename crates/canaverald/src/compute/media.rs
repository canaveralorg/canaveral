//! The two ports Compute reads before a VM launch: verified boot media from
//! Storage and the network and volume attachments from Network and Storage.
//! The real adapters are bound by composition; `compute::fake` holds
//! in-memory fakes.

use canaveral_domain::{PermanentWork, ProjectScope, VmBoot, VolumeRef};
use canaveral_vm::{Architecture, Boot, BootDisk, Network};

/// Verified boot media for one project and one execution. The paths are
/// only valid for the execution they were resolved for.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResolvedBoot {
    pub disk: BootDisk,
    pub boot: Boot,
}

/// Resolves the image a committed VM boots from into verified local media.
pub trait VmMedia: Send + Sync {
    /// Resolve `boot` for `work` in `project`. The answer must belong to
    /// `project` and match the image's pinned digest and `architecture`.
    fn resolve(
        &self,
        project: ProjectScope,
        work: PermanentWork,
        boot: &VmBoot,
        architecture: Architecture,
    ) -> Result<ResolvedBoot, MediaRefusal>;

    /// Release whatever `resolve` holds for `work`. Releasing twice, or an
    /// execution that never resolved, is harmless.
    fn release(&self, work: PermanentWork);
}

/// The network and volume attachments of one VM execution.
pub trait VmAttachments: Send + Sync {
    fn network(&self, work: PermanentWork) -> Result<Network, MediaRefusal>;
    fn volumes(&self, work: PermanentWork, volumes: &[VolumeRef]) -> Result<(), MediaRefusal>;
}

/// Why Compute refuses to build a launchable VM spec.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MediaRefusal {
    /// The image is not available on this host.
    ImageMissing,
    /// The image belongs to another project.
    ForeignProject,
    /// The local media does not match the image's pinned digest.
    DigestMismatch,
    /// The media cannot boot the requested architecture.
    ArchitectureMismatch,
    /// Volumes and secrets wait for Storage grants.
    AttachedInputsUnsupported,
    /// The committed spec has no valid host shape.
    InvalidShape,
    /// The port cannot answer now.
    Unavailable,
}

impl MediaRefusal {
    /// A stable snake_case name for logs and refusals.
    pub fn code(self) -> &'static str {
        match self {
            Self::ImageMissing => "compute_image_missing",
            Self::ForeignProject => "compute_image_foreign_project",
            Self::DigestMismatch => "compute_image_digest_mismatch",
            Self::ArchitectureMismatch => "compute_architecture_mismatch",
            Self::AttachedInputsUnsupported => "compute_attached_inputs_unsupported",
            Self::InvalidShape => "compute_invalid_vm_shape",
            Self::Unavailable => "compute_media_unavailable",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compute::fake::{work, FakeMedia};
    use canaveral_domain::ImageRef;
    use uuid::Uuid;

    fn project(n: u128) -> ProjectScope {
        ProjectScope {
            organisation_id: Uuid::from_u128(1),
            project_id: Uuid::from_u128(n),
        }
    }

    #[test]
    fn refusal_codes_are_stable_and_distinct() {
        let all = [
            MediaRefusal::ImageMissing,
            MediaRefusal::ForeignProject,
            MediaRefusal::DigestMismatch,
            MediaRefusal::ArchitectureMismatch,
            MediaRefusal::AttachedInputsUnsupported,
            MediaRefusal::InvalidShape,
            MediaRefusal::Unavailable,
        ];
        let codes: std::collections::BTreeSet<_> = all.iter().map(|r| r.code()).collect();
        assert_eq!(codes.len(), all.len());
        assert_eq!(
            MediaRefusal::AttachedInputsUnsupported.code(),
            "compute_attached_inputs_unsupported"
        );
        assert!(codes.iter().all(|code| code.starts_with("compute_")));
    }

    #[test]
    fn media_resolves_only_for_its_own_project_and_digest() {
        let image = ImageRef {
            id: Uuid::from_u128(9),
        };
        let media = FakeMedia::default();
        media.insert(project(2), image);
        let boot = VmBoot::Linux { image };
        let work = work(2, 1);
        assert!(media
            .resolve(project(2), work, &boot, Architecture::Aarch64)
            .is_ok());
        assert_eq!(
            media.resolve(project(3), work, &boot, Architecture::Aarch64),
            Err(MediaRefusal::ForeignProject)
        );
        let missing = VmBoot::Linux {
            image: ImageRef {
                id: Uuid::from_u128(10),
            },
        };
        assert_eq!(
            media.resolve(project(2), work, &missing, Architecture::Aarch64),
            Err(MediaRefusal::ImageMissing)
        );
        media.set_digest_mismatch(true);
        assert_eq!(
            media.resolve(project(2), work, &boot, Architecture::Aarch64),
            Err(MediaRefusal::DigestMismatch)
        );
        media.set_digest_mismatch(false);
        media.set_foreign(true);
        assert_eq!(
            media.resolve(project(2), work, &boot, Architecture::Aarch64),
            Err(MediaRefusal::ForeignProject)
        );
        media.set_foreign(false);
        media.set_missing(true);
        assert_eq!(
            media.resolve(project(2), work, &boot, Architecture::Aarch64),
            Err(MediaRefusal::ImageMissing)
        );
        media.release(work);
        assert_eq!(media.released(), vec![work]);
    }

    #[test]
    fn a_macos_boot_on_x86_64_is_refused_by_the_media_port() {
        let image = ImageRef {
            id: Uuid::from_u128(9),
        };
        let media = FakeMedia::default();
        media.insert(project(2), image);
        let macos = VmBoot::Macos { image };
        assert_eq!(
            media.resolve(project(2), work(2, 1), &macos, Architecture::X86_64),
            Err(MediaRefusal::ArchitectureMismatch)
        );
        assert_eq!(
            media
                .resolve(project(2), work(2, 1), &macos, Architecture::Aarch64)
                .map(|resolved| resolved.boot),
            Ok(Boot::MacOs)
        );
    }
}
