use super::*;

#[derive(Default)]
pub(super) struct TxtFixture(
    Mutex<HashMap<String, Vec<Vec<u8>>>>,
    std::sync::atomic::AtomicUsize,
);

impl canaverald::HostnameTxtResolver for TxtFixture {
    fn lookup<'a>(&'a self, name: &'a str) -> canaverald::TxtLookup<'a> {
        self.1.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let records = self
            .0
            .lock()
            .unwrap()
            .get(name)
            .cloned()
            .unwrap_or_default();
        Box::pin(std::future::ready(Ok(records)))
    }
}

#[tokio::test]
async fn hostname_claim_verifies_replays_hides_and_withdraws_via_http() {
    let f = Fixture::build_with_ingress(true).await;
    ingress_cases::seed_hostnames(&f, false).await;
    let txt = Arc::new(TxtFixture::default());
    let diagnostics = Server::fixture_diagnostics::<_, false>(f.s.as_ref(), txt.clone()).await;
    let app = canaverald::build(
        refusing_ports(Arc::clone(&f.s), Some(diagnostics)),
        canaverald::ApiConfig {
            origin: "http://example.com".into(),
            secure: false,
            limits: Limits::default(),
            change_signal: canaverald::ChangeSignal::default(),
        },
        None,
    )
    .await
    .unwrap();
    let server = InProcess(hyper_util::service::TowerToHyperService::new(app));
    let operator = f.auth("operator");
    let limits = server
        .send(
            Method::GET,
            "/installation/hostname-limits",
            operator,
            None,
            None,
        )
        .await;
    limits.assert_status(200);
    assert_eq!(limits.json(), json!(HostnameLimits::default()));
    server
        .send(
            Method::PUT,
            "/installation/hostname-limits",
            operator,
            Some(limits.json()),
            None,
        )
        .await
        .assert_status(204);
    let listeners_path = format!("/nodes/{}/shared-web-listeners", f.node);
    let listeners = server
        .send(Method::GET, &listeners_path, operator, None, None)
        .await;
    listeners.assert_status(200);
    assert_eq!(
        listeners.json(),
        json!({"addresses":[ingress_cases::ADDRESS],"ports":[80,443]})
    );
    server
        .send(
            Method::PUT,
            &listeners_path,
            operator,
            Some(listeners.json()),
            None,
        )
        .await
        .assert_status(204);
    let owner = f.auth("project_owner");
    let path = format!("{}/routes/{}/hostname", f.project_path(), id(995));
    let verify_path = format!("{path}/verification");
    let body = json!({"routeGeneration":1,"nodes":[f.node]});
    let claim = server
        .send(Method::PUT, &path, owner, Some(body.clone()), None)
        .await;
    claim.assert_status(200);
    let status = claim.json();
    let generation = status["generation"].as_u64().unwrap();
    assert_eq!(status["state"], "pending");
    let certificate = json!({
        "state": "not_requested", "expiresAt": null, "lastAttemptAt": null, "failureReason": null
    });
    assert_eq!(status["certificate"], certificate);
    let read = server.send(Method::GET, &path, owner, None, None).await;
    read.assert_status(200);
    assert_eq!(read.json()["certificate"], certificate);
    let hidden = server
        .send(
            Method::GET,
            &path,
            f.auth("foreign_project_key"),
            None,
            None,
        )
        .await;
    let missing_path = format!("{}/routes/{}/hostname", f.project_path(), id(999));
    hidden.identical_missing(
        &server
            .send(
                Method::GET,
                &missing_path,
                f.auth("foreign_project_key"),
                None,
                None,
            )
            .await,
    );

    server
        .send(Method::POST, &verify_path, owner, None, None)
        .await
        .code(ErrorCode::PreconditionRequired);
    server
        .send(
            Method::POST,
            &verify_path,
            owner,
            None,
            Some(generation + 1),
        )
        .await
        .code(ErrorCode::VersionConflict);
    let operation = Uuid::new_v4();
    let mismatch = server
        .send_id(
            Method::POST,
            &verify_path,
            owner,
            None,
            Some(generation),
            operation,
        )
        .await;
    mismatch.assert_status(200);
    assert_eq!(mismatch.json()["verification"]["result"], "token_missing");
    assert_eq!(status["txtName"], "_canaveral.app-995.example.com");
    let name = format!("{}.", status["txtName"].as_str().unwrap());
    txt.0.lock().unwrap().insert(
        name,
        vec![status["txtValue"].as_str().unwrap().as_bytes().to_vec()],
    );
    let requests = txt.1.load(std::sync::atomic::Ordering::Relaxed);
    let replay = server
        .send_id(
            Method::POST,
            &verify_path,
            owner,
            None,
            Some(generation),
            operation,
        )
        .await;
    assert_eq!(replay.bytes, mismatch.bytes);
    assert_eq!(txt.1.load(std::sync::atomic::Ordering::Relaxed), requests);
    server
        .send(Method::POST, &verify_path, owner, None, Some(generation))
        .await
        .code(ErrorCode::HostnameVerificationLimited);
    assert_eq!(txt.1.load(std::sync::atomic::Ordering::Relaxed), requests);
    let at = mismatch.json()["verification"]["observedAt"]
        .as_u64()
        .unwrap();
    canaveral_domain::testing::tick_to(f.s.as_ref(), at + HOSTNAME_FAILED_PROOF_INTERVAL).await;
    let verified = server
        .send(Method::POST, &verify_path, owner, None, Some(generation))
        .await;
    verified.assert_status(200);
    assert_eq!(verified.json()["state"], "verified");
    assert_eq!(verified.json()["verification"]["result"], "matched");
    for (check, issue) in [
        (
            HostnameWrappingKeyCheck::Unavailable(HostnameWrappingKeyIssue::Missing),
            "missing",
        ),
        (HostnameWrappingKeyCheck::Present([9; 32]), ""),
        (HostnameWrappingKeyCheck::Present([8; 32]), "mismatch"),
    ] {
        assert_eq!(
            proposal(
                &f.s,
                Actor::Internal,
                Mutation::CheckHostnameWrappingKey { check },
                None,
                at
            )
            .await,
            Applied::Empty
        );
        let reply = server.send(Method::GET, &path, owner, None, None).await;
        reply.assert_status(200);
        let expected = if issue.is_empty() {
            certificate.clone()
        } else {
            json!({
                "state": "failed", "expiresAt": null, "lastAttemptAt": null,
                "failureReason": "hostname_wrapping_key_unavailable", "wrappingKeyIssue": issue
            })
        };
        assert_eq!(reply.json()["certificate"], expected);
    }
    server
        .send(Method::DELETE, &path, owner, None, Some(generation))
        .await
        .assert_status(204);
    let released = server.send(Method::GET, &path, owner, None, None).await;
    released.assert_status(200);
    assert_eq!(released.json()["state"], "released");
    let next = server
        .send(Method::PUT, &path, owner, Some(body), None)
        .await;
    next.assert_status(200);
    let next_generation = next.json()["generation"].as_u64().unwrap();
    assert!(generation < next_generation);
    let stale = server
        .send(
            Method::POST,
            &verify_path,
            owner,
            None,
            Some(next_generation),
        )
        .await;
    assert_eq!(stale.json()["verification"]["result"], "token_missing");
}

#[tokio::test]
async fn http_refuses_new_cvl_names_before_proposal_and_keeps_committed_ones() {
    let f = Fixture::build_with_ingress(true).await;
    ingress_cases::seed_hostnames(&f, false).await;
    let owner_actor = session_actor(f.auth("project_owner"));
    let route = |n| Object {
        collection: Collection::Permanent {
            project: f.project,
            resource_kind: PermanentKind::Route,
        },
        id: id(n),
    };
    let spec = |hostname: &str| PermanentSpec {
        schema_version: 1,
        name: "fixture".into(),
        workload: PermanentConfig::Route(RouteSpec {
            listener: RouteListener::Https {
                hostname: hostname.into(),
            },
            backend: RouteBackend::Service {
                service_id: id(991),
                port: "http".into(),
            },
            audience: RouteAudience::Public,
        }),
    };
    // Commands committed by 0.10.0-rc.1, which did not reserve `cvl`: a
    // create with the operation and fingerprint the API gives the same
    // request, a second route, and a pending claim on the first.
    let legacy = route(998);
    let create = Mutation::CreatePermanent {
        object: legacy,
        spec: Box::new(spec("legacy.cvl")),
        manager: PermanentManager::Direct,
    };
    let committed = Uuid::new_v4();
    let Outcome::V1(Applied::Resource(_)) =
        f.s.propose(Command::V2(CommandV2 {
            actor: owner_actor,
            at: time(),
            operation: Some(Operation {
                id: committed,
                fingerprint: Fingerprint::of(&serde_json::to_vec(&(None::<u64>, &create)).unwrap()),
            }),
            if_match: None,
            mutation: create,
        }))
        .await
        .unwrap()
    else {
        panic!("the committed legacy route did not apply")
    };
    proposal(
        &f.s,
        owner_actor,
        Mutation::CreatePermanent {
            object: route(999),
            spec: Box::new(spec("other.cvl")),
            manager: PermanentManager::Direct,
        },
        None,
        time(),
    )
    .await;
    let Applied::HostnameStatus(legacy_claim) = proposal(
        &f.s,
        owner_actor,
        Mutation::ClaimHostname {
            route: legacy,
            route_generation: 1,
            nodes: vec![f.node],
        },
        None,
        time(),
    )
    .await
    else {
        panic!("the committed legacy claim did not apply")
    };
    assert_eq!(legacy_claim.hostname, "legacy.cvl");

    let server = f.serve().await;
    let owner = f.auth("project_owner");
    let routes = format!("{}/routes", f.project_path());
    let path = |n: u128| format!("{routes}/{}", id(n));
    let body = |hostname: &str| json!({ "spec": spec(hostname) });
    let claim = json!({"routeGeneration": 1, "nodes": [f.node]});

    // New routes in the project zone, its apex and the legacy zone.
    for hostname in ["web.cvl", "CVL.", "a.b.Cvl.", "web.cnv"] {
        server
            .send(Method::PUT, &path(1001), owner, Some(body(hostname)), None)
            .await
            .code(ErrorCode::HostnameReserved);
    }
    server
        .send(Method::GET, &path(1001), owner, None, None)
        .await
        .code(ErrorCode::NotFound);
    // A retry of the committed create still gets its receipt.
    let replayed = server
        .send_id(
            Method::PUT,
            &path(998),
            owner,
            Some(body("legacy.cvl")),
            None,
            committed,
        )
        .await;
    replayed.assert_status(201);
    assert_eq!(
        replayed.json()["spec"]["workload"]["config"]["listener"]["hostname"],
        "legacy.cvl"
    );
    // A normal name is still created, and one that only contains the label.
    for (n, hostname) in [(1002, "web.example.com"), (1003, "cvl.example.com")] {
        server
            .send(Method::PUT, &path(n), owner, Some(body(hostname)), None)
            .await
            .assert_status(201);
    }

    // Edits into the zone, and edits that keep a legacy name, are refused.
    let version = |reply: Reply| {
        reply.assert_status(200);
        reply.json()["version"].as_u64().unwrap()
    };
    let public = version(
        server
            .send(Method::GET, &path(995), owner, None, None)
            .await,
    );
    server
        .send(
            Method::PATCH,
            &path(995),
            owner,
            Some(json!({"spec": {"workload": {"config": {"listener": {"hostname": "api.cvl"}}}}})),
            Some(public),
        )
        .await
        .code(ErrorCode::HostnameReserved);
    let kept = version(
        server
            .send(Method::GET, &path(999), owner, None, None)
            .await,
    );
    server
        .send(
            Method::PATCH,
            &path(999),
            owner,
            Some(json!({"spec": {"workload": {"config": {"audience": "mesh_only"}}}})),
            Some(kept),
        )
        .await
        .code(ErrorCode::HostnameReserved);
    // A new claim on a legacy route is refused; a normal claim goes ahead.
    server
        .send(
            Method::PUT,
            &format!("{}/hostname", path(999)),
            owner,
            Some(claim.clone()),
            None,
        )
        .await
        .code(ErrorCode::HostnameReserved);
    let served = server
        .send(
            Method::PUT,
            &format!("{}/hostname", path(995)),
            owner,
            Some(claim),
            None,
        )
        .await;
    served.assert_status(200);
    assert_eq!(served.json()["hostname"], "app-995.example.com");
    assert_eq!(served.json()["state"], "pending");
    // Moving a legacy route to a public name is allowed.
    server
        .send(
            Method::PATCH,
            &path(999),
            owner,
            Some(json!({"spec": {"workload": {"config": {"listener": {"hostname": "other.example.com"}}}}})),
            Some(kept),
        )
        .await
        .assert_status(200);

    // The committed legacy claim can still be withdrawn.
    let legacy_hostname = format!("{}/hostname", path(998));
    server
        .send(
            Method::DELETE,
            &legacy_hostname,
            owner,
            None,
            Some(legacy_claim.generation),
        )
        .await
        .assert_status(204);
    let released = server
        .send(Method::GET, &legacy_hostname, owner, None, None)
        .await;
    released.assert_status(200);
    assert_eq!(released.json()["state"], "released");
    assert_eq!(released.json()["hostname"], "legacy.cvl");
}

struct InProcess(hyper_util::service::TowerToHyperService<axum::Router>);

impl InProcess {
    async fn send(
        &self,
        method: Method,
        path: &str,
        auth: &Auth,
        body: Option<Value>,
        version: Option<u64>,
    ) -> Reply {
        self.send_id(method, path, auth, body, version, Uuid::new_v4())
            .await
    }

    async fn send_id(
        &self,
        method: Method,
        path: &str,
        auth: &Auth,
        body: Option<Value>,
        version: Option<u64>,
        op: Uuid,
    ) -> Reply {
        use axum::{
            body::{to_bytes, Body},
            http::Request,
        };
        let mut builder = Request::builder()
            .method(method.clone())
            .uri(format!("/api/v1{path}"))
            .header("Operation-Id", op.to_string());
        if let Some(auth) = &auth.0 {
            builder = builder.header("Authorization", auth);
        }
        if let Some(version) = version {
            builder = builder.header("If-Match", format!("\"{version}\""));
        }
        let body = if let Some(body) = body {
            builder = builder.header("Content-Type", "application/json");
            Body::from(serde_json::to_vec(&body).unwrap())
        } else {
            Body::empty()
        };
        let request = builder.body(body).unwrap();
        let response = hyper::service::Service::call(&self.0, request)
            .await
            .unwrap();
        let (parts, body) = response.into_parts();
        let reply = Reply {
            status: parts.status.as_u16(),
            headers: parts.headers,
            bytes: to_bytes(body, 1024 * 1024).await.unwrap().to_vec(),
        };
        reply.validate(&method, path);
        reply
    }
}
