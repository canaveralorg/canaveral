use super::*;
use crate::remote_placement::submit_at;

const RESOURCES: Resources = Resources {
    cpu_millicores: 100,
    memory_bytes: 4096,
    disk_bytes: 0,
    gpu_memory_bytes: 0,
};

async fn offer_service(
    store: &SqliteStore,
    operator: Actor,
    controller: NodeActor,
    host: &Issued,
    time: PlacementTime,
    object: Object,
    name: &str,
) -> PermanentWork {
    let node = host.subject.actor();
    let image = ImageRef {
        id: Uuid::from_u128(95),
    };
    let spec = PermanentSpec {
        schema_version: 1,
        name: name.into(),
        workload: PermanentConfig::Service(ServiceSpec {
            architecture: "aarch64".into(),
            replicas: 1,
            containers: vec![ServiceContainer {
                name: "fixture".into(),
                image,
                resources: RESOURCES,
                ports: Vec::new(),
                health_check: None,
                restart_policy: RestartPolicy::Never,
                volumes: Vec::new(),
                secrets: Vec::new(),
                command: None,
                args: None,
            }],
        }),
    };
    propose(
        store,
        None,
        operator,
        Mutation::CreatePermanent {
            object,
            spec: Box::new(spec),
            manager: PermanentManager::Direct,
        },
        Some(Operation {
            id: Uuid::new_v4(),
            fingerprint: Fingerprint::of(object.id.as_bytes()),
        }),
    )
    .await
    .unwrap();
    let blob = RegistryBlob {
        digest: format!("sha256:{}", "bc".repeat(32)),
        size: 900,
        media_type: "application/vnd.oci.image.manifest.v1+json".into(),
    };
    let images = [(
        Uuid::from_u128(95),
        RegistryImageDescriptor {
            name: RegistryRepository {
                registry: "registry.example".into(),
                repository: "fixture/hello".into(),
            },
            root: blob.clone(),
            manifest: blob,
            platform: RegistryPlatform::Arm64,
        },
    )]
    .into();
    let submit = async |action| {
        submit_at(store, true, controller, action, None, time)
            .await
            .unwrap()
    };
    assert!(matches!(
        submit(RemotePlacement::ResolveImages {
            object,
            generation: 1,
            images: Some(images)
        })
        .await,
        Applied::Resource(Resource::Permanent(_))
    ));
    let ledger_revision = fixture_node(store, node.node_id)
        .await
        .cluster
        .ledger_revision;
    assert!(matches!(
        submit(RemotePlacement::Reserve {
            object,
            replica: 0,
            generation: 1,
            node,
            ledger_revision
        })
        .await,
        Applied::Resource(Resource::Node(_))
    ));
    let Applied::PermanentPermit(permit) = submit(RemotePlacement::Offer {
        object,
        replica: 0,
        generation: 1,
        node,
    })
    .await
    else {
        panic!("no service permit");
    };
    PermanentWork {
        object,
        replica: 0,
        permit,
    }
}

#[tokio::test]
async fn authenticated_project_endpoint_aliases_match_ready_sqlite_rows() {
    let RenewalFixture {
        directory,
        store,
        listener,
        authority,
        operator,
        ..
    } = RenewalFixture::start_with(CompactionOptions::default(), None, false).await;
    let endpoint = listener.local_addr().unwrap();
    let (stop, server) = serve_renewal_listener(
        listener,
        store.clone(),
        directory.path().to_owned(),
        Arc::new(renewal::Lane::new(OrdinaryRenewal::FixedEpoch)),
    );
    let trusted = [authority.certificate.clone()];
    let inventory = NodeInventory {
        platform: HostPlatform::Linux,
        architecture: "aarch64".into(),
        logical_cpus: 2,
        memory_bytes: 1 << 30,
        gpu_memory_bytes: None,
        reported_at: 1,
        disk: None,
        os_name: None,
        os_version: None,
        virtualisation: None,
        health: None,
    };
    let mesh_key = [21; 32];
    let (key, host) = tests::enrol_host(
        &store,
        operator,
        &inventory,
        endpoint,
        &trusted,
        mesh_key,
        (HostRole::Container, None),
    )
    .await;
    let node = host.subject.actor();
    let project = ProjectScope {
        organisation_id: Uuid::from_u128(91),
        project_id: Uuid::from_u128(92),
    };
    let other = ProjectScope {
        project_id: Uuid::from_u128(93),
        ..project
    };
    let version = fixture_node(&store, node.node_id).await.version;
    for (mutation, if_match) in [
        (
            Mutation::CreateOrganisation {
                organisation_id: project.organisation_id,
                name: "Alias fixture".into(),
                first_owner_id: Uuid::new_v4(),
                setup: None,
            },
            None,
        ),
        (
            Mutation::ConfigureNode {
                node,
                name: None,
                roles: None,
                budgets: Some(NodeBudgets {
                    permanent: Resources {
                        cpu_millicores: 1000,
                        memory_bytes: 1 << 20,
                        ..RESOURCES
                    },
                    ..NodeBudgets::default()
                }),
                tenancy: Some(NodeTenancy::Dedicated {
                    organisation_id: project.organisation_id,
                }),
            },
            Some(version),
        ),
        (
            Mutation::CreateProject {
                project,
                name: "Alias project".into(),
                first_owner_id: Uuid::new_v4(),
            },
            None,
        ),
        (
            Mutation::CreateProject {
                project: other,
                name: "Other project".into(),
                first_owner_id: Uuid::new_v4(),
            },
            None,
        ),
    ] {
        let applied = settle(
            &store,
            Command::V2(CommandV2 {
                actor: operator,
                at: now(),
                if_match,
                operation: Some(Operation {
                    id: Uuid::new_v4(),
                    fingerprint: Fingerprint::of(&serde_json::to_vec(&mutation).unwrap()),
                }),
                mutation,
            }),
        )
        .await;
        assert!(matches!(applied, Applied::Resource(_)), "{applied:?}");
    }

    // Commit synthetic placement evidence without starting a mesh or a container.
    publish_mesh(
        &store,
        true,
        None,
        cluster_for(&store, true).await.unwrap(),
        host.subject,
        &mesh::Request {
            nonce: Uuid::new_v4(),
            public_key: mesh_key,
            endpoint: "192.0.2.21:51820".parse().unwrap(),
            publish_new_key: true,
            previous_public: None,
            floor: None,
            applied: None,
        },
    )
    .await
    .unwrap();
    let controller = authority.node;
    let time = PlacementTime {
        boot: Uuid::from_u128(94),
        elapsed_nanos: 1,
    };
    let submit = async |action| {
        submit_at(&store, true, controller, action, None, time)
            .await
            .unwrap()
    };
    let identity_revision = fixture_node(&store, node.node_id)
        .await
        .cluster
        .identity
        .revision;
    let expires_at = placement::committed_clock(&store).await.unwrap() + 5;
    assert!(matches!(
        submit(RemotePlacement::AttestMesh {
            node,
            identity_revision,
            expires_at,
            observed: time,
        })
        .await,
        Applied::Empty
    ));
    let object = |project, id| Object {
        collection: Collection::Permanent {
            project,
            resource_kind: PermanentKind::Service,
        },
        id: Uuid::from_u128(id),
    };
    let web = offer_service(
        &store,
        operator,
        controller,
        &host,
        time,
        object(project, 96),
        "web",
    )
    .await;
    let waiting = offer_service(
        &store,
        operator,
        controller,
        &host,
        time,
        object(project, 97),
        "waiting",
    )
    .await;
    let foreign = offer_service(
        &store,
        operator,
        controller,
        &host,
        time,
        object(other, 98),
        "web",
    )
    .await;
    for work in [web, foreign] {
        for (sequence, result) in [(1, RemoteResult::Accepted), (2, RemoteResult::Started)] {
            submit(RemotePlacement::Report {
                enrolment_key: public_key(&key),
                progress: RemoteProgress {
                    work,
                    sequence,
                    result,
                },
            })
            .await;
        }
    }

    let fetch = async |request| {
        tokio::time::timeout(DEADLINE, async {
            let mut connection = connect(&[endpoint], &trusted, Some((&key, &host)))
                .await
                .unwrap();
            write_frame(
                &mut connection,
                &Request::PlacementV1 { request },
                REQUEST_LIMIT,
            )
            .await
            .unwrap();
            read_frame::<Reply>(&mut connection, placement::PROJECT_ENDPOINT_REPLY_BYTES)
                .await
                .unwrap()
        })
        .await
        .expect("project endpoint exchange timed out")
    };
    for (consumer, ready) in [(waiting, web), (foreign, foreign)] {
        let nonce = Uuid::new_v4();
        let Reply::PlacementV1 {
            reply:
                placement::Reply::ProjectEndpointsV2 {
                    nonce: echoed,
                    controller: serving,
                    recipient,
                    snapshot,
                    aliases,
                },
        } = fetch(placement::Request::ProjectEndpointsV2 { nonce, consumer }).await
        else {
            panic!("expected authenticated alias reply");
        };
        assert_eq!(
            (echoed, serving, recipient),
            (nonce, controller, host.subject)
        );
        assert_eq!(
            snapshot.project,
            consumer.object.collection.project().unwrap()
        );
        assert_eq!(aliases, BTreeMap::from([("web".into(), ready.object.id)]));
        let [row] = snapshot.endpoints.as_slice() else {
            panic!("expected one ready replica");
        };
        assert_eq!(
            (row.service_id, row.replica, row.permit),
            (ready.object.id, 0, ready.permit.id)
        );
        let (_, address) = store
            .host_project_networks(node, Some(ready))
            .await
            .unwrap();
        assert_eq!(Some(row.address), address);

        let nonce = Uuid::new_v4();
        let Reply::PlacementV1 {
            reply:
                placement::Reply::ProjectEndpoints {
                    nonce: echoed,
                    controller: serving,
                    recipient,
                    snapshot: legacy,
                },
        } = fetch(placement::Request::ProjectEndpoints { nonce, consumer }).await
        else {
            panic!("expected the existing v1 reply");
        };
        assert_eq!(
            (echoed, serving, recipient),
            (nonce, controller, host.subject)
        );
        assert_eq!(legacy, snapshot);
    }
    stop.send(()).unwrap();
    server.await.unwrap();
    Arc::try_unwrap(store)
        .ok()
        .unwrap()
        .shutdown()
        .await
        .unwrap();
}
