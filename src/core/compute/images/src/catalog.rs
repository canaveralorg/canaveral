use crate::{
    Cache, Cancellation, Digest, Error, ImageId, MediaKind, OperationId, Origin, OriginStream,
    Revision,
};
use futures_util::stream;
use reqwest::{Client, Response, StatusCode};
use std::io;
use std::sync::Arc;
use tokio_util::io::StreamReader;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Architecture {
    X86_64,
    Arm64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Distribution {
    Ubuntu,
    Debian,
    Fedora,
}

/// Publisher install media pinned to an exact distribution, release, and architecture.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InstallImage {
    distribution: Distribution,
    version: &'static str,
    architecture: Architecture,
    url: &'static str,
    size: u64,
    sha256: &'static str,
}

/// A pinned Ubuntu Server install image. The catalog is shipped with Canaveral
/// so a publisher metadata change cannot silently change an existing selection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UbuntuImage {
    version: &'static str,
    architecture: Architecture,
    url: &'static str,
    size: u64,
    sha256: &'static str,
}

const UBUNTU_IMAGES: &[UbuntuImage] = &[
    // Digests from SHA256SUMS at each URL's parent. Byte lengths are the
    // publisher's Content-Length for the exact ISO.
    UbuntuImage {
        version: "24.04.4",
        architecture: Architecture::X86_64,
        url: "https://releases.ubuntu.com/24.04/ubuntu-24.04.4-live-server-amd64.iso",
        size: 3_405_469_696,
        sha256: "e907d92eeec9df64163a7e454cbc8d7755e8ddc7ed42f99dbc80c40f1a138433",
    },
    UbuntuImage {
        version: "24.04.4",
        architecture: Architecture::Arm64,
        url: "https://cdimage.ubuntu.com/ubuntu/releases/24.04/release/ubuntu-24.04.4-live-server-arm64.iso",
        size: 3_059_724_288,
        sha256: "9a6ce6d7e66c8abed24d24944570a495caca80b3b0007df02818e13829f27f32",
    },
    UbuntuImage {
        version: "24.04.5",
        architecture: Architecture::X86_64,
        url: "https://releases.ubuntu.com/24.04/ubuntu-24.04.5-live-server-amd64.iso",
        size: 4_080_486_400,
        sha256: "97f3d7ffb032c3eb3b23d2c8be9cc76e60c2c1f2c0146ba5ba9fe01cafae0fd8",
    },
    UbuntuImage {
        version: "24.04.5",
        architecture: Architecture::Arm64,
        url: "https://cdimage.ubuntu.com/ubuntu/releases/24.04/release/ubuntu-24.04.5-live-server-arm64.iso",
        size: 3_825_512_448,
        sha256: "f12484464c7d4d73e2167e0a7dbda1e669f8fae9bcf778dc0944937034b320cb",
    },
];

const OTHER_IMAGES: &[InstallImage] = &[
    // Debian SHA256SUMS at cdimage.debian.org/debian-cd/13.8.0/<arch>/iso-cd/.
    // Pin the primary server's delivery endpoints because its front door redirects.
    // Exact sizes come from the delivery endpoints' Content-Length.
    InstallImage {
        distribution: Distribution::Debian,
        version: "13.8.0",
        architecture: Architecture::X86_64,
        url: "https://laotzu.ftp.acc.umu.se/debian-cd/13.8.0/amd64/iso-cd/debian-13.8.0-amd64-netinst.iso",
        size: 794_820_608,
        sha256: "3770c7a54890f7574a68a8b402e553806a81d6bccfb379554caad3a9a857931e",
    },
    InstallImage {
        distribution: Distribution::Debian,
        version: "13.8.0",
        architecture: Architecture::Arm64,
        url: "https://chuangtzu.ftp.acc.umu.se/debian-cd/13.8.0/arm64/iso-cd/debian-13.8.0-arm64-netinst.iso",
        size: 737_456_128,
        sha256: "f4e05f67b5c74e3ff7b24c2a8f889960f9eb31fe0c1ac8513d27d5656958b6b3",
    },
    // Fedora releases.json and the Fedora-Server-45-1.4-<arch>-CHECKSUM
    // files next to the ISOs agree on the exact lengths and SHA-256 digests.
    InstallImage {
        distribution: Distribution::Fedora,
        version: "45-1.4",
        architecture: Architecture::X86_64,
        url: "https://dl.fedoraproject.org/pub/fedora/linux/releases/45/Server/x86_64/iso/Fedora-Server-netinst-x86_64-45-1.4.iso",
        size: 1_272_281_088,
        sha256: "a1e916f139a05955b943cf183b020780cca9c399b02b8f5ec4354c9e5c1dff1a",
    },
    InstallImage {
        distribution: Distribution::Fedora,
        version: "45-1.4",
        architecture: Architecture::Arm64,
        url: "https://dl.fedoraproject.org/pub/fedora/linux/releases/45/Server/aarch64/iso/Fedora-Server-netinst-aarch64-45-1.4.iso",
        size: 1_436_913_664,
        sha256: "311cb9fb35aa39b7df5768c0ccfef571a515d471e824af0d8cbe96de645ddfe8",
    },
];

impl UbuntuImage {
    pub fn all() -> &'static [Self] {
        UBUNTU_IMAGES
    }

    pub fn select(version: &str, architecture: Architecture) -> Option<Self> {
        Self::all()
            .iter()
            .copied()
            .find(|image| image.version == version && image.architecture == architecture)
    }

    pub fn version(self) -> &'static str {
        self.version
    }

    pub fn architecture(self) -> Architecture {
        self.architecture
    }

    pub fn url(self) -> &'static str {
        self.url
    }

    pub fn revision(self) -> Revision {
        InstallImage::from(self).revision()
    }

    /// Download the selected image through the existing project cache.
    pub async fn acquire(
        self,
        cache: &Cache,
        project: Uuid,
        operation: OperationId,
        cancellation: &Cancellation,
    ) -> Result<ImageId, Error> {
        InstallImage::from(self)
            .acquire(cache, project, operation, cancellation)
            .await
    }
}

impl From<UbuntuImage> for InstallImage {
    fn from(image: UbuntuImage) -> Self {
        Self {
            distribution: Distribution::Ubuntu,
            version: image.version,
            architecture: image.architecture,
            url: image.url,
            size: image.size,
            sha256: image.sha256,
        }
    }
}

impl InstallImage {
    pub fn all() -> impl Iterator<Item = Self> {
        UbuntuImage::all()
            .iter()
            .copied()
            .map(Self::from)
            .chain(OTHER_IMAGES.iter().copied())
    }

    pub fn select(
        distribution: Distribution,
        version: &str,
        architecture: Architecture,
    ) -> Option<Self> {
        Self::all().find(|image| {
            image.distribution == distribution
                && image.version == version
                && image.architecture == architecture
        })
    }

    pub fn distribution(self) -> Distribution {
        self.distribution
    }

    pub fn version(self) -> &'static str {
        self.version
    }

    pub fn architecture(self) -> Architecture {
        self.architecture
    }

    pub fn url(self) -> &'static str {
        self.url
    }

    pub fn revision(self) -> Revision {
        let mut digest = [0; 32];
        hex::decode_to_slice(self.sha256, &mut digest).expect("catalog contains a SHA-256 pin");
        Revision {
            digest: Digest(digest),
            size: self.size,
            media: MediaKind::InstallMedia,
        }
    }

    /// Download the selected image through the existing project cache.
    pub async fn acquire(
        self,
        cache: &Cache,
        project: Uuid,
        operation: OperationId,
        cancellation: &Cancellation,
    ) -> Result<ImageId, Error> {
        let client = Client::builder()
            .use_rustls_tls()
            .tls_built_in_root_certs(false)
            .tls_built_in_native_certs(true)
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .no_gzip()
            .no_brotli()
            .no_deflate()
            .no_zstd()
            .build()
            .map_err(|_| Error::Origin)?;
        self.acquire_from(
            cache,
            project,
            operation,
            cancellation,
            PublisherOrigin {
                client,
                image: self,
            },
        )
        .await
    }

    async fn acquire_from(
        self,
        cache: &Cache,
        project: Uuid,
        operation: OperationId,
        cancellation: &Cancellation,
        origin: impl Origin,
    ) -> Result<ImageId, Error> {
        let revision = self.revision();
        let id = ImageId::new(project, revision.digest)?;
        cache
            .fetch(id, revision, operation, Arc::new(origin), cancellation)
            .await?;
        Ok(id)
    }
}

struct PublisherOrigin {
    client: Client,
    image: InstallImage,
}

impl Origin for PublisherOrigin {
    async fn open(&self, image: ImageId, revision: Revision) -> Result<OriginStream, Error> {
        if revision != self.image.revision() || image.digest != revision.digest {
            return Err(Error::Invalid);
        }
        let response = self
            .client
            .get(self.image.url())
            .send()
            .await
            .map_err(|_| Error::Origin)?;
        publisher_stream(response, revision)
    }
}

fn publisher_stream(response: Response, revision: Revision) -> Result<OriginStream, Error> {
    if response.status() != StatusCode::OK {
        return Err(Error::Origin);
    }
    if let Some(size) = response.content_length() {
        if size > revision.size {
            return Err(Error::Oversize);
        }
        if size < revision.size {
            return Err(Error::Truncated);
        }
    }

    // Poll the response directly so dropping the cache's reader stops the transfer.
    let chunks = stream::try_unfold(response, |mut response| async move {
        response
            .chunk()
            .await
            .map(|chunk| chunk.map(|bytes| (bytes, response)))
            .map_err(io::Error::other)
    });
    Ok(Box::new(StreamReader::new(Box::pin(chunks))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Classification, Limits};

    const FIXTURE: InstallImage = InstallImage {
        distribution: Distribution::Ubuntu,
        version: "fixture",
        architecture: Architecture::Arm64,
        url: "https://example.invalid/fixture.iso",
        size: 3,
        sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
    };

    #[test]
    fn selects_pinned_ubuntu_versions_and_architectures() {
        for version in ["24.04.4", "24.04.5"] {
            let x86 = UbuntuImage::select(version, Architecture::X86_64).unwrap();
            let arm = UbuntuImage::select(version, Architecture::Arm64).unwrap();
            assert_eq!(x86.version(), version);
            assert!(x86
                .url()
                .ends_with(&format!("ubuntu-{version}-live-server-amd64.iso")));
            assert!(arm
                .url()
                .ends_with(&format!("ubuntu-{version}-live-server-arm64.iso")));
            assert_eq!(arm.architecture(), Architecture::Arm64);
            assert_ne!(x86.revision().digest, arm.revision().digest);
            assert_ne!(x86.revision().size, arm.revision().size);
            for entry in [x86, arm] {
                assert_eq!(
                    InstallImage::select(Distribution::Ubuntu, version, entry.architecture()),
                    Some(entry.into())
                );
            }
        }
        assert_eq!(UbuntuImage::all().len(), 4);
        assert!(UbuntuImage::select("24.04", Architecture::Arm64).is_none());
    }

    #[test]
    fn selects_pinned_debian_and_fedora_versions_and_architectures() {
        for (distribution, version, x86_file, arm_file, x86_size, arm_size) in [
            (
                Distribution::Debian,
                "13.8.0",
                "debian-13.8.0-amd64-netinst.iso",
                "debian-13.8.0-arm64-netinst.iso",
                794_820_608,
                737_456_128,
            ),
            (
                Distribution::Fedora,
                "45-1.4",
                "Fedora-Server-netinst-x86_64-45-1.4.iso",
                "Fedora-Server-netinst-aarch64-45-1.4.iso",
                1_272_281_088,
                1_436_913_664,
            ),
        ] {
            let x86 = InstallImage::select(distribution, version, Architecture::X86_64).unwrap();
            let arm = InstallImage::select(distribution, version, Architecture::Arm64).unwrap();
            for (image, architecture, filename, size) in [
                (x86, Architecture::X86_64, x86_file, x86_size),
                (arm, Architecture::Arm64, arm_file, arm_size),
            ] {
                assert_eq!(image.distribution(), distribution);
                assert_eq!(image.version(), version);
                assert_eq!(image.architecture(), architecture);
                assert!(image.url().starts_with("https://"));
                assert_eq!(image.url().rsplit('/').next(), Some(filename));
                assert_eq!(image.revision().size, size);
                assert_eq!(image.revision().media, MediaKind::InstallMedia);
            }
            assert_ne!(x86.revision().digest, arm.revision().digest);
        }
        assert!(
            InstallImage::select(Distribution::Debian, "45-1.4", Architecture::Arm64).is_none()
        );
        assert!(InstallImage::select(Distribution::Fedora, "45", Architecture::X86_64).is_none());
    }

    struct FixtureResponse(StatusCode, &'static [u8]);

    impl Origin for FixtureResponse {
        async fn open(&self, _: ImageId, revision: Revision) -> Result<OriginStream, Error> {
            let response = http::Response::builder()
                .status(self.0)
                .body(self.1)
                .unwrap();
            publisher_stream(response.into(), revision)
        }
    }

    #[tokio::test]
    async fn publisher_response_must_match_the_selected_pin_before_publication() {
        let (_temp, root) = crate::tests::fixture();
        let cache = Cache::create(&root, Limits::default()).unwrap();
        let project = Uuid::from_u128(42);
        let cancellation = Cancellation::default();
        for (status, body, expected) in [
            (StatusCode::FOUND, &b"abc"[..], Error::Origin),
            (StatusCode::PARTIAL_CONTENT, &b"abc"[..], Error::Origin),
            (StatusCode::OK, &b"ab"[..], Error::Truncated),
            (StatusCode::OK, &b"abcd"[..], Error::Oversize),
            (StatusCode::OK, &b"xyz"[..], Error::BadDigest),
        ] {
            assert_eq!(
                FIXTURE
                    .acquire_from(
                        &cache,
                        project,
                        OperationId::MIN,
                        &cancellation,
                        FixtureResponse(status, body),
                    )
                    .await,
                Err(expected)
            );
            assert!(cache
                .inspect()
                .unwrap()
                .observations
                .iter()
                .all(|item| item.state != Classification::Verified));
        }

        let id = FIXTURE
            .acquire_from(
                &cache,
                project,
                OperationId::MIN,
                &cancellation,
                FixtureResponse(StatusCode::OK, b"abc"),
            )
            .await
            .unwrap();
        assert_eq!(id.project, project);
        assert_eq!(id.digest, FIXTURE.revision().digest);
        assert!(cache
            .inspect()
            .unwrap()
            .observations
            .iter()
            .any(|item| item.image == Some(id) && item.state == Classification::Verified));
    }

    #[tokio::test]
    async fn publisher_cache_rejects_tampering_and_other_architecture_media() {
        let cancellation = Cancellation::default();
        let project = Uuid::from_u128(42);
        for (distribution, version) in [
            (Distribution::Debian, "13.8.0"),
            (Distribution::Fedora, "45-1.4"),
        ] {
            for (architecture, body, other_architecture_body, sha256) in [
                (
                    Architecture::X86_64,
                    &b"x86"[..],
                    &b"arm"[..],
                    "13d6a668eb0789a68e20ff5b93a5fd42981d81c14f9fb6a0756a9368b8e2037e",
                ),
                (
                    Architecture::Arm64,
                    &b"arm"[..],
                    &b"x86"[..],
                    "ddf7ff5ebd9d66ce161466c1c0262430fa04de32b0e420ee3f489e2e2112e386",
                ),
            ] {
                let (_temp, root) = crate::tests::fixture();
                let cache = Cache::create(&root, Limits::default()).unwrap();
                let image = InstallImage {
                    size: body.len() as u64,
                    sha256,
                    ..InstallImage::select(distribution, version, architecture).unwrap()
                };
                let expected_id = ImageId::new(project, image.revision().digest).unwrap();
                for bad_body in [&b"bad"[..], other_architecture_body] {
                    assert_eq!(
                        image
                            .acquire_from(
                                &cache,
                                project,
                                OperationId::MIN,
                                &cancellation,
                                FixtureResponse(StatusCode::OK, bad_body),
                            )
                            .await,
                        Err(Error::BadDigest)
                    );
                    assert!(!cache.inspect().unwrap().observations.iter().any(|item| {
                        item.image == Some(expected_id) && item.state == Classification::Verified
                    }));
                }
                assert_eq!(
                    image
                        .acquire_from(
                            &cache,
                            project,
                            OperationId::MIN,
                            &cancellation,
                            FixtureResponse(StatusCode::OK, body),
                        )
                        .await
                        .unwrap(),
                    expected_id
                );
                assert!(cache.inspect().unwrap().observations.iter().any(|item| {
                    item.image == Some(expected_id) && item.state == Classification::Verified
                }));
            }
        }
    }
}
