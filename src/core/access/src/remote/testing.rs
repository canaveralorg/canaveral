//! The remote relay's loopback lab: a host and a control client over TLS on
//! loopback, one scripted guest, and committed state the test drives. The
//! relay's tests use it, and so do the daemon's tests that put the control
//! API in front of it.

use super::*;
use crate::{AgentConnection, TargetCheck, TargetConnector};
use base64::{engine::general_purpose::STANDARD, Engine};
use canaveral_agent_protocol as wire;
use canaveral_domain_cluster::{HostPlatform, Node, NodeCluster, NodeInventory, PublicControlCa};
use canaveral_domain_foundation::Timestamp;
use canaveral_domain_identity::{CredentialKind, Verifier};
use rcgen::{
    BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
    PublicKeyData, SanType,
};
use rustls::pki_types::PrivatePkcs8KeyDer;
use std::{
    num::NonZeroU64,
    sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst},
};
use tokio::{sync::Notify, task::JoinHandle};

pub const INSTALLATION: Uuid = Uuid::from_u128(10);
pub const CONTROL: NodeActor = NodeActor {
    node_id: Uuid::from_u128(11),
    incarnation: 1,
};
pub const HOST: NodeActor = NodeActor {
    node_id: Uuid::from_u128(12),
    incarnation: 1,
};

pub fn scope(id: u128) -> LeaseScope {
    LeaseScope {
        project: ProjectScope {
            organisation_id: Uuid::from_u128(1),
            project_id: Uuid::from_u128(2),
        },
        request_id: Uuid::from_u128(3),
        lease_id: Uuid::from_u128(id),
    }
}

pub fn identity(actor: NodeActor, issuer: &Issuer<'static, KeyPair>) -> (Node, NodeCredentials) {
    let key = KeyPair::generate().unwrap();
    let mut params = CertificateParams::default();
    params.subject_alt_names = vec![SanType::URI(
        format!(
            "urn:canaveral:node:{INSTALLATION}:{}:{}",
            actor.node_id, actor.incarnation
        )
        .try_into()
        .unwrap(),
    )];
    params.extended_key_usages = vec![
        ExtendedKeyUsagePurpose::ServerAuth,
        ExtendedKeyUsagePurpose::ClientAuth,
    ];
    let leaf = params.signed_by(&key, issuer).unwrap();
    let credentials = NodeCredentials::new(
        leaf.der().clone(),
        PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
    );
    let mut cluster = NodeCluster::default();
    cluster.roles.control = actor == CONTROL;
    cluster.identity.enrolment_public_key = Some(STANDARD.encode(key.subject_public_key_info()));
    (
        Node {
            id: actor.node_id,
            name: "Fixture node".into(),
            created_at: 0,
            version: 1,
            inventory: NodeInventory {
                platform: HostPlatform::Linux,
                architecture: "aarch64".into(),
                logical_cpus: 1,
                memory_bytes: 4096,
                gpu_memory_bytes: None,
                reported_at: 0,
                disk: None,
                os_name: None,
                os_version: None,
                virtualisation: None,
                health: None,
            },
            cluster: Box::new(cluster),
        },
        credentials,
    )
}

pub fn credentials() -> (Vec<Node>, NodeCredentials, NodeCredentials) {
    let ca_key = KeyPair::generate().unwrap();
    let mut ca_params = CertificateParams::default();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca = ca_params.self_signed(&ca_key).unwrap();
    let issuer = Issuer::new(ca_params, ca_key);
    let (mut control, control_leaf) = identity(CONTROL, &issuer);
    let (host, host_leaf) = identity(HOST, &issuer);
    control.cluster.control_ca =
        Some(PublicControlCa::from_base64(&STANDARD.encode(ca.der())).unwrap());
    let other_key = KeyPair::generate().unwrap();
    let mut other_ca = CertificateParams::default();
    other_ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let other_public = other_ca.self_signed(&other_key).unwrap();
    let other_issuer = Issuer::new(other_ca, other_key);
    let other = NodeActor {
        node_id: Uuid::from_u128(13),
        incarnation: 1,
    };
    let (mut other, _) = identity(other, &other_issuer);
    other.cluster.roles.control = true;
    other.cluster.control_ca =
        Some(PublicControlCa::from_base64(&STANDARD.encode(other_public.der())).unwrap());
    (vec![control, host, other], control_leaf, host_leaf)
}

pub struct State {
    pub nodes: Mutex<Vec<Node>>,
    pub caller: TargetGrant,
    pub clock: AtomicU64,
    pub revoked: AtomicBool,
    pub hold: AtomicU64,
    pub revoke_after_read: AtomicBool,
    pub deadline: AtomicU64,
    pub bulk_reads: AtomicU64,
    pub bulk_unavailable: AtomicBool,
    pub unavailable_bulk_reads: AtomicU64,
    pub checking: Notify,
    pub release: Notify,
}

impl State {
    pub fn new(nodes: Vec<Node>, caller: TargetGrant) -> Self {
        Self {
            nodes: Mutex::new(nodes),
            caller,
            clock: AtomicU64::new(1),
            revoked: AtomicBool::new(false),
            hold: AtomicU64::new(0),
            revoke_after_read: AtomicBool::new(false),
            deadline: AtomicU64::new(1000),
            bulk_reads: AtomicU64::new(0),
            bulk_unavailable: false.into(),
            unavailable_bulk_reads: 0.into(),
            checking: Notify::new(),
            release: Notify::new(),
        }
    }
}

impl CommittedState for State {
    fn clock(&self) -> CapabilityFuture<'_, Timestamp> {
        Box::pin(async { Ok(self.clock.fetch_add(1, SeqCst)) })
    }

    fn local_cluster(&self) -> CapabilityFuture<'_, LocalCluster> {
        Box::pin(async {
            Ok(LocalCluster {
                installation_id: INSTALLATION,
                nodes: self.nodes.lock().unwrap().clone(),
            })
        })
    }

    fn lease_target(
        &self,
        scope: LeaseScope,
        verifier: Verifier,
        check: TargetCheck,
    ) -> CapabilityFuture<'_, LeaseTarget> {
        assert_eq!(check, TargetCheck::Session, "unexpected fixture query");
        Box::pin(async move {
            if scope != self.caller.target.scope
                || !verifier.matches(self.caller.verifier)
                || self.revoked.load(SeqCst)
            {
                return Err(ErrorCode::NotFound);
            }
            Ok(self.caller.target)
        })
    }

    fn bulk_lease(
        &self,
        control: NodeActor,
        target: LeaseTarget,
        verifier: Verifier,
    ) -> CapabilityFuture<'_, std::result::Result<Timestamp, BulkLeaseRefusal>> {
        Box::pin(async move {
            assert_eq!(control, CONTROL);
            self.bulk_reads.fetch_add(1, SeqCst);
            if self.bulk_unavailable.load(SeqCst) {
                self.unavailable_bulk_reads.fetch_add(1, SeqCst);
                return Err(ErrorCode::Unavailable);
            }
            if self.hold.try_update(SeqCst, SeqCst, |n| n.checked_sub(1)) == Ok(1) {
                self.checking.notify_one();
                self.release.notified().await;
            }
            let nodes = self.nodes.lock().unwrap();
            let node = nodes.iter().find(|node| node.id == target.node.node_id);
            let deadline = self.deadline.load(SeqCst);
            let result = if target.scope != self.caller.target.scope {
                Err(BulkLeaseRefusal::WrongTenant)
            } else if target.node.node_id != self.caller.target.node.node_id {
                Err(BulkLeaseRefusal::WrongExecution)
            } else if !node.is_some_and(|node| node.cluster.incarnation == target.node.incarnation)
            {
                Err(BulkLeaseRefusal::StaleIncarnation)
            } else if node.is_some_and(|node| node.cluster.placement.fenced) {
                Err(BulkLeaseRefusal::Fenced)
            } else if self.clock.load(SeqCst) >= deadline {
                Err(BulkLeaseRefusal::Expired)
            } else if self.revoked.load(SeqCst) || !verifier.matches(self.caller.verifier) {
                Err(BulkLeaseRefusal::Revoked)
            } else {
                Ok(deadline)
            };
            if result.is_ok() && self.revoke_after_read.swap(false, SeqCst) {
                self.revoked.store(true, SeqCst);
            }
            Ok(result)
        })
    }
}

#[derive(Default)]
pub struct Guest {
    pub generation: AtomicU64,
    pub connects: AtomicU64,
    pub peer: Mutex<Option<tokio::io::DuplexStream>>,
}

impl TargetConnector for Guest {
    fn managed_agent_generation(&self, _: LeaseTarget) -> Option<NonZeroU64> {
        NonZeroU64::new(self.generation.load(SeqCst))
    }

    fn connect(&self, target: LeaseTarget) -> CapabilityFuture<'_, AgentConnection> {
        Box::pin(async move {
            self.connects.fetch_add(1, SeqCst);
            let generation = self
                .managed_agent_generation(target)
                .ok_or(ErrorCode::CapabilityUnavailable)?;
            let stream = self
                .peer
                .lock()
                .unwrap()
                .take()
                .ok_or(ErrorCode::CapabilityUnavailable)?;
            let (reader, writer) = tokio::io::split(stream);
            Ok(AgentConnection {
                generation,
                reader: Box::new(reader),
                writer: Box::new(writer),
            })
        })
    }
}

pub struct Loopback {
    pub client: Client,
    pub local: Arc<LocalCapabilityHop>,
    pub store: Arc<State>,
    /// The committed state the control client reads.
    pub control: Arc<State>,
    pub caller: TargetGrant,
    pub token: String,
    pub stop: watch::Sender<()>,
    pub host: JoinHandle<std::io::Result<()>>,
    pub service: Arc<Host>,
    pub guest: Arc<Guest>,
    pub agent: tokio::io::DuplexStream,
    pub changes: watch::Sender<()>,
}

impl Loopback {
    pub async fn start(limits: AdmissionLimits) -> Self {
        Self::start_with_accept_errors(limits, []).await
    }

    pub async fn start_with_accept_errors(
        limits: AdmissionLimits,
        failures: impl IntoIterator<Item = i32, IntoIter: Send + 'static>,
    ) -> Self {
        Self::start_with_data_limits(limits, failures, data::DataLimits::default()).await
    }

    pub async fn start_with_data_limits(
        limits: AdmissionLimits,
        failures: impl IntoIterator<Item = i32, IntoIter: Send + 'static>,
        data_limits: data::DataLimits,
    ) -> Self {
        Self::start_with_lane_limits(limits, failures, data_limits, data::DataLimits::default())
            .await
    }

    pub async fn start_with_lane_limits(
        limits: AdmissionLimits,
        failures: impl IntoIterator<Item = i32, IntoIter: Send + 'static>,
        host_data_limits: data::DataLimits,
        client_data_limits: data::DataLimits,
    ) -> Self {
        let (nodes, control_leaf, host_leaf) = credentials();
        let kind = CredentialKind::LeaseKey;
        let token = kind.generate().unwrap();
        let caller = TargetGrant::lease(
            LeaseTarget {
                scope: scope(4),
                node: HOST,
            },
            kind.verifier(&token).unwrap(),
        );
        let store = Arc::new(State::new(nodes.clone(), caller));
        let control_state = Arc::new(State::new(nodes, caller));
        let (implementation, agent) = tokio::io::duplex(8192);
        let guest = Arc::new(Guest {
            generation: 1.into(),
            peer: Mutex::new(Some(implementation)),
            ..Guest::default()
        });
        let (stop, shutdown) = watch::channel(());
        let changes = watch::channel(()).0;
        let local = LocalCapabilityHop::start(
            store.clone(),
            HOST,
            guest.clone(),
            changes.clone(),
            shutdown.clone(),
        )
        .await;
        let host = Host::new(local.clone(), host_leaf, limits)
            .unwrap()
            .with_data_limits(host_data_limits)
            .unwrap();
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let endpoint = listener.local_addr().unwrap();
        let host = Arc::new(host);
        let data_listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let data_endpoint = data_listener.local_addr().unwrap();
        let data = host.clone().serve_data(data_listener, shutdown.clone());
        let service = host.clone();
        let mut failures = failures.into_iter().peekable();
        let control = async move {
            if failures.peek().is_none() {
                host.serve(listener, shutdown).await
            } else {
                host.serve_accepting(
                    || {
                        let failure = failures.next();
                        let listener = &listener;
                        async move {
                            match failure {
                                Some(code) => Err(std::io::Error::from_raw_os_error(code)),
                                None => listener.accept().await,
                            }
                        }
                    },
                    shutdown,
                )
                .await
            }
        };
        let host = tokio::spawn(async move {
            tokio::try_join!(control, data)?;
            Ok(())
        });
        let client = Client::new(control_state.clone(), control_leaf, move |node| {
            (node == HOST).then_some(endpoint)
        })
        .with_data_endpoint(client_data_limits, move |node| {
            (node == HOST).then_some(data_endpoint)
        })
        .unwrap();
        Self {
            client,
            local,
            store,
            control: control_state,
            caller,
            token,
            stop,
            host,
            service,
            guest,
            agent,
            changes,
        }
    }

    pub async fn open_files(&mut self) -> Uuid {
        let mut socket = self.open().await;
        let binding = self.guest_hello().await;
        answer_guest(&mut self.agent, binding).await;
        let Response::Route(route) = receive(&mut socket).await else {
            panic!("expected managed route");
        };
        route.channel
    }

    pub async fn guest_hello(&mut self) -> wire::Binding {
        let wire::Message::Hello { binding, .. } = wire::receive(&mut self.agent, wire::IO_TIMEOUT)
            .await
            .unwrap()
        else {
            panic!("expected guest negotiation");
        };
        assert_eq!(binding.target, self.caller.target.scope.lease_id);
        assert_eq!(binding.generation, 1);
        binding
    }

    pub async fn open(&self) -> tokio_rustls::client::TlsStream<TcpStream> {
        let mut stream = self.client.connect(HOST).await.unwrap();
        write_frame(
            &mut stream,
            &Open {
                target: self.caller.target,
                verifier: self.caller.verifier,
                action: Action::Discover,
            },
        )
        .await
        .unwrap();
        stream
    }
}

pub async fn answer_guest(stream: &mut tokio::io::DuplexStream, binding: wire::Binding) {
    answer_guest_offer(stream, binding, true).await
}

pub async fn answer_guest_offer(
    stream: &mut tokio::io::DuplexStream,
    binding: wire::Binding,
    managed_staging: bool,
) {
    wire::send(
        stream,
        &wire::Message::Ready {
            version: wire::VERSION,
            binding,
            advertisement: contract::Advertisement {
                managed_staging,
                version: contract::VERSION,
                operations: vec![
                    contract::Operation::FilesUpload,
                    contract::Operation::FilesDownload,
                ],
                limits: contract::Limits::default(),
            },
        },
        wire::IO_TIMEOUT,
    )
    .await
    .unwrap();
}

pub(super) async fn receive(stream: &mut (impl AsyncRead + Unpin)) -> Response {
    timeout(CAPABILITY_CONNECT_TIMEOUT, read_frame(stream))
        .await
        .unwrap()
        .unwrap()
}

pub fn large_transfer_actions() -> (
    Vec<(contract::Request, contract::Reply)>,
    [contract::Request; 2],
) {
    use contract::{
        ByteRange, Bytes, Download, DownloadOpen, DownloadRead, DownloadReady, Manifest, Operation,
        Reply, Request, TransferId, TransferPosition, Upload, UploadBegin, UploadChunk,
    };

    let source = vec![23; 4 * 1024 * 1024 + 1];
    let manifest = Manifest::of(&source);
    let mut actions = vec![(
        Request::new(
            Operation::FilesUpload,
            Some(1),
            Upload::Begin(UploadBegin {
                path: "upload".into(),
                manifest: manifest.clone(),
                replace: false,
                mode: 0o600,
            }),
        )
        .unwrap(),
        Reply::from_result(Ok(TransferPosition {
            transfer: 1,
            offset: 0,
        })),
    )];
    let mut mutation = 1;
    let mut offset = 0;
    for bytes in source.chunks(contract::CHUNK_BYTES) {
        mutation += 1;
        let chunk = UploadChunk {
            transfer: 1,
            offset,
            data: Bytes::new(bytes.to_vec()).unwrap(),
        };
        offset += bytes.len() as u64;
        let position = Reply::from_result(Ok(TransferPosition {
            transfer: 1,
            offset,
        }));
        actions.push((
            Request::new(Operation::FilesUpload, Some(mutation), Upload::Chunk(chunk)).unwrap(),
            position.clone(),
        ));
        if mutation == 2 {
            actions.push((
                Request::new(
                    Operation::FilesUpload,
                    None,
                    Upload::Status(TransferId { transfer: 1 }),
                )
                .unwrap(),
                position,
            ));
        }
    }
    mutation += 1;
    let download = mutation;
    actions.push((
        Request::new(
            Operation::FilesDownload,
            Some(download),
            Download::Open(DownloadOpen {
                path: "download".into(),
            }),
        )
        .unwrap(),
        Reply::from_result(Ok(DownloadReady {
            transfer: download,
            manifest,
        })),
    ));
    let mut offset = 0;
    for bytes in source.chunks(contract::CHUNK_BYTES) {
        actions.push((
            Request::new(
                Operation::FilesDownload,
                None,
                Download::Read(DownloadRead {
                    transfer: download,
                    offset,
                    limit: contract::CHUNK_BYTES as u32,
                }),
            )
            .unwrap(),
            Reply::from_result(Ok(ByteRange {
                offset,
                data: Bytes::new(bytes.to_vec()).unwrap(),
                eof: offset + bytes.len() as u64 == source.len() as u64,
            })),
        ));
        offset += bytes.len() as u64;
    }
    let control_actions = [
        Request::new(
            Operation::FilesUpload,
            Some(mutation + 1),
            Upload::Abort(TransferId { transfer: 1 }),
        )
        .unwrap(),
        Request::new(
            Operation::FilesDownload,
            Some(mutation + 2),
            Download::Close(TransferId { transfer: download }),
        )
        .unwrap(),
    ];
    (actions, control_actions)
}

impl Loopback {
    /// Discover the caller's target through the control client: the route
    /// the host answers, with the discovery stream kept open by the caller.
    pub async fn discover(
        &mut self,
    ) -> (
        tokio_rustls::client::TlsStream<TcpStream>,
        TargetAdvertisement,
    ) {
        let mut stream = self.open().await;
        let binding = self.guest_hello().await;
        answer_guest(&mut self.agent, binding).await;
        let Response::Route(route) = receive(&mut stream).await else {
            panic!("expected route");
        };
        (stream, *route)
    }

    /// Open the caller's session on the host's own registry. The session
    /// stays open while the returned guard lives.
    pub fn local_session(&self) -> (Uuid, Box<dyn std::any::Any + Send>) {
        let session = self.local.session(self.caller, None).unwrap();
        (session.channel, Box::new(session))
    }
}
