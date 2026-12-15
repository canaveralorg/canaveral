//! Image resolution for the control placement loop: the project-scoped
//! import catalogue that resolves a service's images, and the bounded pool
//! of lookups the loop runs in the background. The loop reaches a resolver
//! only through its image port, a function from a project and a service
//! specification to an optional lookup (see `step_with_resolver`).

use crate::{local, local_cli::Failure, private_file};
use canaveral_container::registry::{
    PullError, PullLimits, RegistryClient, RegistryCredentials, RegistryLogin, RegistryProject,
    RegistryReference,
};
use canaveral_domain::*;
use serde::Deserialize;
use std::{
    collections::{BTreeMap, HashMap},
    future::Future,
    io::Read,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    task::{AbortHandle, Id, JoinSet},
    time::Instant,
};
use uuid::Uuid;

pub(super) const MAX_IMAGE_LOOKUPS: usize = 4;
pub(super) const IMAGE_LOOKUP_TIMEOUT: Duration = Duration::from_secs(8);
pub(super) const IMAGE_RETRY_INITIAL: Duration = Duration::from_secs(4);
pub(super) const IMAGE_RETRY_CAP: Duration = Duration::from_secs(60);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Import {
    project: ProjectScope,
    image_id: Uuid,
    reference: String,
}

struct Anonymous(RegistryProject);

impl RegistryCredentials for Anonymous {
    fn bearer_login(
        &self,
        project: RegistryProject,
        _: &str,
        _: &str,
        _: &url::Url,
    ) -> Result<Option<RegistryLogin>, PullError> {
        if project != self.0 {
            return Err(PullError::Authentication);
        }
        Ok(None)
    }
}

/// A project-scoped import catalogue supplied on the control process.
#[derive(Clone)]
pub(crate) struct ImportCatalogue {
    pub(super) imports: Arc<BTreeMap<(ProjectScope, Uuid), RegistryReference>>,
    staging: PathBuf,
    #[cfg(all(test, target_os = "linux", feature = "native-host-fixture"))]
    pub(crate) fixture_ca: Option<Vec<u8>>,
}

impl ImportCatalogue {
    pub(crate) fn open(path: &Path, state: &Path) -> Result<Self, Failure> {
        let mut bytes = Vec::new();
        const LIMIT: u64 = 512 * 1024;
        let file = private_file::open_private(path, false)
            .map_err(|_| local("could not open private registry import catalogue"))?;
        if file.metadata().map_or(true, |metadata| {
            metadata.uid() != rustix::process::geteuid().as_raw()
        }) {
            return Err(local(
                "registry import catalogue must belong to the daemon user",
            ));
        }
        file.take(LIMIT + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| local("could not read registry import catalogue"))?;
        if bytes.len() as u64 > LIMIT {
            return Err(local("registry import catalogue exceeds its limit"));
        }
        let rows: Vec<Import> = serde_json::from_slice(&bytes)
            .map_err(|_| local("invalid registry import catalogue"))?;
        let mut imports = BTreeMap::new();
        for row in rows {
            if !row.reference.contains("@sha256:")
                || row.project.organisation_id.is_nil()
                || row.project.project_id.is_nil()
            {
                return Err(local(
                    "registry import requires a project and digest-pinned reference",
                ));
            }
            let reference = RegistryReference::parse(&row.reference)
                .map_err(|_| local("invalid registry import reference"))?;
            if row.image_id.is_nil()
                || imports
                    .insert((row.project, row.image_id), reference)
                    .is_some()
            {
                return Err(local("invalid or duplicate registry import binding"));
            }
        }
        let staging = state.join("registry-resolution");
        private_file::private_state_dir(&staging)
            .map_err(|_| local("could not open private registry resolution directory"))?;
        Ok(Self {
            imports: Arc::new(imports),
            staging,
            #[cfg(all(test, target_os = "linux", feature = "native-host-fixture"))]
            fixture_ca: None,
        })
    }

    fn client(&self, scope: RegistryProject) -> Result<RegistryClient, PullError> {
        let anonymous = std::sync::Arc::new(Anonymous(scope));
        #[cfg(all(test, target_os = "linux", feature = "native-host-fixture"))]
        if let Some(ca) = &self.fixture_ca {
            return RegistryClient::native_fixture(
                scope,
                anonymous,
                self.staging.clone(),
                PullLimits::default(),
                Some(ca),
            );
        }
        RegistryClient::new(
            scope,
            anonymous,
            self.staging.clone(),
            PullLimits::default(),
        )
    }

    pub(super) async fn resolve(
        &self,
        project: ProjectScope,
        spec: &ServiceSpec,
    ) -> Result<ServiceImages, Failure> {
        let scope = RegistryProject {
            organisation: project
                .organisation_id
                .try_into()
                .map_err(|_| local("invalid registry project identity"))?,
            project: project
                .project_id
                .try_into()
                .map_err(|_| local("invalid registry project identity"))?,
        };
        let client = self
            .client(scope)
            .map_err(|_| local("registry resolver is unavailable"))?;
        let mut pinned = BTreeMap::new();
        for container in &spec.containers {
            if pinned.contains_key(&container.image.id) {
                continue;
            }
            let reference = self
                .imports
                .get(&(project, container.image.id))
                .ok_or_else(|| local("service image has no project import binding"))?;
            let resolved = client
                .resolve_for_architecture(reference, &spec.architecture)
                .await
                .map_err(|_| local("registry resolution unconfirmed"))?;
            pinned.insert(container.image.id, RegistryImageDescriptor::from(&resolved));
        }
        Ok(pinned)
    }
}

pub(super) async fn bounded_image_lookup(
    lookup: impl Future<Output = Option<ServiceImages>>,
) -> Option<ServiceImages> {
    tokio::time::timeout(IMAGE_LOOKUP_TIMEOUT, lookup)
        .await
        .ok()
        .flatten()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct ImageWork {
    pub(super) object: Object,
    pub(super) generation: Version,
    // A scale-only edit preserves the generation but still resets retry pacing.
    pub(super) replicas: u16,
}

pub(super) struct ImageRetry {
    work: ImageWork,
    pub(super) delay: Duration,
    ready_at: Instant,
    seen: bool,
}

#[derive(Default)]
pub(super) struct ImageResolutions {
    pub(super) tasks: JoinSet<Option<ServiceImages>>,
    active: HashMap<Id, (ImageWork, AbortHandle)>,
    pub(super) retries: BTreeMap<Object, ImageRetry>,
}

impl ImageResolutions {
    pub(super) fn eligible(&mut self, work: ImageWork) -> bool {
        let ready = self.retries.get_mut(&work.object).is_none_or(|retry| {
            retry.seen = true;
            retry.work != work || Instant::now() >= retry.ready_at
        });
        if self
            .retries
            .get(&work.object)
            .is_some_and(|retry| retry.work != work)
        {
            self.retries.remove(&work.object);
        }
        let mut already_active = false;
        for (running, handle) in self.active.values() {
            if running.object == work.object {
                already_active = true;
                if *running != work {
                    handle.abort();
                }
            }
        }
        ready && !already_active && self.tasks.len() < MAX_IMAGE_LOOKUPS
    }

    pub(super) fn spawn(
        &mut self,
        work: ImageWork,
        lookup: impl Future<Output = Option<ServiceImages>> + Send + 'static,
    ) {
        let handle = self.tasks.spawn(lookup);
        self.active.insert(handle.id(), (work, handle));
    }

    pub(super) fn finish(&mut self) -> Option<(ImageWork, Option<ServiceImages>)> {
        while let Some(joined) = self.tasks.try_join_next_with_id() {
            let (id, images) = match joined {
                Ok((id, images)) => (id, images),
                Err(error) if error.is_cancelled() => {
                    self.active.remove(&error.id());
                    continue;
                }
                Err(error) => {
                    tracing::warn!(task = %error.id(), "service image resolution task failed");
                    (error.id(), None)
                }
            };
            let (work, _) = self.active.remove(&id).expect("tracked image lookup");
            return Some((work, images));
        }
        None
    }

    pub(super) fn forget(&mut self, object: Object) {
        self.retries.remove(&object);
        for (work, handle) in self.active.values() {
            if work.object == object {
                handle.abort();
            }
        }
    }

    pub(super) fn failed(&mut self, work: ImageWork) {
        let delay = self
            .retries
            .get(&work.object)
            .filter(|retry| retry.work == work)
            .map_or(IMAGE_RETRY_INITIAL, |retry| {
                (2 * retry.delay).min(IMAGE_RETRY_CAP)
            });
        self.retries.insert(
            work.object,
            ImageRetry {
                work,
                delay,
                ready_at: Instant::now() + delay,
                seen: true,
            },
        );
    }

    pub(super) fn end_scan(&mut self) {
        // Deleted services no longer appear in scans. Retain only retry
        // state seen on this pass or created by a completion during it.
        self.retries
            .retain(|_, retry| std::mem::take(&mut retry.seen));
    }
}
