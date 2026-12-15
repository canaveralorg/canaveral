//! The control API in front of the remote relay, as the daemon composes it:
//! the session registry shared with the host listener, and the control client
//! that reaches a guest on another host. The relay itself runs in the Access
//! crate's loopback lab.

use super::*;
use canaveral_capability as contract;
use canaveral_domain_access::remote::testing::{large_transfer_actions, Loopback, CONTROL};
use canaveral_domain_access::remote::{
    AdmissionLimits, Client as ControlClient, LocalCapabilityHop, Refusal,
};
use canaveral_domain_access::{RefusingConnector, CAPABILITY_CONNECT_TIMEOUT};
use canaverald::{CapabilityCall, FileTransferRoute};
use std::sync::atomic::Ordering::SeqCst;

#[tokio::test]
async fn control_api_discovers_remote_guest_and_prepares_only_file_operations() {
    let mut lab = Loopback::start(AdmissionLimits::default()).await;
    let (local_channel, _local) = lab.local_session();
    let (_stream, route) = lab.discover().await;
    assert_eq!(
        route.file_transfer_route,
        Some(FileTransferRoute::ManagedAgent)
    );
    assert_eq!(
        route.advertisement.operations,
        vec![
            contract::Operation::FilesUpload,
            contract::Operation::FilesDownload
        ],
    );
    assert_eq!(route.channel, local_channel);
    assert_eq!(
        lab.client
            .prepare(lab.caller, route.channel, contract::Operation::FilesUpload)
            .await,
        Ok(())
    );
    assert_eq!(
        lab.client
            .prepare(lab.caller, route.channel, contract::Operation::CommandsRun)
            .await,
        Err(Refusal::UnsupportedOperation)
    );
    assert_eq!(
        lab.client
            .prepare(lab.caller, Uuid::nil(), contract::Operation::FilesUpload)
            .await,
        Err(Refusal::WrongExecution)
    );

    let http = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let address = http.local_addr().unwrap();
    let control_local = LocalCapabilityHop::start(
        lab.control.clone(),
        CONTROL,
        Arc::new(RefusingConnector),
        watch::channel(()).0,
        lab.stop.subscribe(),
    )
    .await;
    let router = channel_router(
        ApiConfig {
            origin: format!("http://{address}"),
            secure: false,
            limits: Limits::default(),
            change_signal: ChangeSignal::default(),
        },
        control_local,
        lab.client,
    )
    .await
    .unwrap();
    let mut shutdown = lab.stop.subscribe();
    let api = tokio::spawn(async move {
        axum::serve(http, router)
            .with_graceful_shutdown(async move {
                let _ = shutdown.changed().await;
            })
            .await
    });
    let job = lab.caller.target.scope;
    let url = format!("http://{address}/api/v1/organisations/{}/projects/{}/ephemeral-requests/{}/leases/{}/capabilities",
        job.project.organisation_id, job.project.project_id, job.request_id, job.lease_id);
    let response = reqwest::Client::builder()
        .no_proxy()
        .timeout(CAPABILITY_CONNECT_TIMEOUT)
        .build()
        .unwrap()
        .get(url)
        .header("Authorization", format!("LeaseKey {}", lab.token))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<TargetAdvertisement>()
        .await
        .unwrap();
    assert_eq!(response.channel, route.channel);
    assert_eq!(
        response.file_transfer_route,
        Some(FileTransferRoute::ManagedAgent)
    );
    lab.guest.generation.store(2, SeqCst);
    assert_eq!(lab.guest.connects.load(SeqCst), 1);
    lab.stop.send_replace(());
    api.await.unwrap().unwrap();
    lab.host.await.unwrap().unwrap();
}

#[tokio::test]
async fn public_websocket_transfers_large_files_and_reports_uncertain_publish() {
    use contract::{Operation, Reply, Request, TransferId, Upload};
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Message};

    let mut lab = Loopback::start(AdmissionLimits::default()).await;
    lab.store.deadline.store(100_000, SeqCst);
    let (_discovery, _) = lab.discover().await;

    let http = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let address = http.local_addr().unwrap();
    let local = LocalCapabilityHop::start(
        lab.control.clone(),
        CONTROL,
        Arc::new(RefusingConnector),
        watch::channel(()).0,
        lab.stop.subscribe(),
    )
    .await;
    let router = channel_router(
        ApiConfig {
            origin: format!("http://{address}"),
            secure: false,
            limits: Limits::default(),
            change_signal: ChangeSignal::default(),
        },
        local,
        lab.client,
    )
    .await
    .unwrap();
    let mut stop = lab.stop.subscribe();
    let api = tokio::spawn(async move {
        axum::serve(http, router)
            .with_graceful_shutdown(async move {
                let _ = stop.changed().await;
            })
            .await
    });
    let job = lab.caller.target.scope;
    let base = format!(
        "{address}/api/v1/organisations/{}/projects/{}/ephemeral-requests/{}/leases/{}",
        job.project.organisation_id, job.project.project_id, job.request_id, job.lease_id
    );
    let authorization = format!("LeaseKey {}", lab.token);
    let status = reqwest::Client::builder()
        .no_proxy()
        .timeout(CAPABILITY_CONNECT_TIMEOUT)
        .build()
        .unwrap()
        .get(format!("http://{base}/capabilities"))
        .header("Authorization", &authorization)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<TargetAdvertisement>()
        .await
        .unwrap();
    assert_eq!(
        status.file_transfer_route,
        Some(FileTransferRoute::ManagedAgent)
    );
    assert_eq!(
        status.advertisement.operations,
        vec![Operation::FilesUpload, Operation::FilesDownload]
    );
    assert!(!status.advertisement.managed_staging);

    let mut upgrade = format!("ws://{base}/capability-stream")
        .into_client_request()
        .unwrap();
    upgrade
        .headers_mut()
        .insert("authorization", authorization.parse().unwrap());
    upgrade.headers_mut().insert(
        "sec-websocket-protocol",
        "canaveral.capability.v1".parse().unwrap(),
    );
    let (mut socket, _) = timeout(
        CAPABILITY_CONNECT_TIMEOUT,
        tokio_tungstenite::connect_async(upgrade),
    )
    .await
    .unwrap()
    .unwrap();

    let (mut actions, [abort, close]) = large_transfer_actions();
    let finish = Request::new(
        Operation::FilesUpload,
        abort.mutation,
        Upload::Finish(TransferId { transfer: 1 }),
    )
    .unwrap();
    actions.push((finish.clone(), Reply::Error(contract::Error::Io)));
    actions.push((close, Reply::from_result(Ok(contract::Empty {}))));
    let (finished, mut reported) = tokio::sync::oneshot::channel();
    let client = async {
        for (request, expected) in actions
            .iter()
            .map(|(request, reply)| (request, reply))
            .chain(std::iter::once((
                &finish,
                &Reply::Error(contract::Error::Io),
            )))
        {
            let frame = serde_json::to_string(&CapabilityCall {
                channel: status.channel,
                request: request.clone(),
            })
            .unwrap();
            socket.send(Message::Text(frame.into())).await.unwrap();
            let reply = loop {
                match socket.next().await.unwrap().unwrap() {
                    Message::Text(text) => {
                        break serde_json::from_str::<serde_json::Value>(&text).unwrap()
                    }
                    Message::Ping(_) | Message::Pong(_) => {}
                    other => panic!("unexpected public response: {other:?}"),
                }
            };
            match expected {
                Reply::Ok(value) => {
                    assert_eq!(reply, serde_json::json!({"type": "result", "value": value}))
                }
                Reply::Error(contract::Error::Io) => {
                    assert_eq!(reply["type"], "problem");
                    assert_eq!(reply["problem"]["code"], "capability_publish_uncertain");
                }
                _ => panic!("unexpected test fixture reply"),
            }
        }
        finished.send(()).unwrap();
        let _ = socket.close(None).await;
    };
    let guest = async {
        for (expected, reply) in &actions {
            let (id, request) = loop {
                match wire::receive(&mut lab.agent, wire::IO_TIMEOUT)
                    .await
                    .unwrap()
                {
                    wire::Message::Request { id, request } => break (id, request),
                    wire::Message::Ping { nonce } => wire::send(
                        &mut lab.agent,
                        &wire::Message::Pong { nonce },
                        wire::IO_TIMEOUT,
                    )
                    .await
                    .unwrap(),
                    _ => panic!("expected file operation"),
                }
            };
            assert_eq!(&request, expected);
            wire::send(
                &mut lab.agent,
                &wire::Message::Reply {
                    id,
                    reply: reply.clone(),
                },
                wire::IO_TIMEOUT,
            )
            .await
            .unwrap();
        }
        loop {
            tokio::select! {
                message = wire::receive(&mut lab.agent, wire::IO_TIMEOUT) => match message.unwrap() {
                    wire::Message::Ping { nonce } => wire::send(
                        &mut lab.agent, &wire::Message::Pong { nonce }, wire::IO_TIMEOUT,
                    ).await.unwrap(),
                    _ => panic!("a publication retry entered the guest again"),
                },
                result = &mut reported => {
                    result.unwrap();
                    break;
                }
            }
        }
    };
    timeout(Duration::from_secs(60), async {
        tokio::join!(client, guest);
    })
    .await
    .unwrap();
    lab.stop.send_replace(());
    api.await.unwrap().unwrap();
    lab.host.await.unwrap().unwrap();
}

/// The control API built on the session registry shared with the host
/// listener, as the daemon composes it. Capability routes read no store.
async fn channel_router(
    config: ApiConfig,
    local: Arc<LocalCapabilityHop>,
    client: ControlClient,
) -> std::result::Result<axum::Router, ErrorCode> {
    let ports = ApiPorts {
        store: Arc::new(MemoryStore::default()),
        diagnostics: None,
        capabilities: CapabilityPorts::Channel {
            client,
            local: local.clone(),
        },
    };
    canaverald::build(ports, config, local.shutdown.clone()).await
}
