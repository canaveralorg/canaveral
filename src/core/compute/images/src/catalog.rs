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

const IMAGES: &[UbuntuImage] = &[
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

impl UbuntuImage {
    pub fn all() -> &'static [Self] {
        IMAGES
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
    image: UbuntuImage,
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

    const FIXTURE: UbuntuImage = UbuntuImage {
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
        }
        assert_eq!(UbuntuImage::all().len(), 4);
        assert!(UbuntuImage::select("24.04", Architecture::Arm64).is_none());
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
}
