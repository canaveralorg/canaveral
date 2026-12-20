use super::{resources::Page, Api, Failure};
use canaveral_sdk::{
    types::{
        PermanentManager, PermanentManagerDirect, PermanentManagerStack, PlacementBlockReason,
        RemotePlacementStep, RouteResource, RouteSpec, ServiceResource, ServiceSpec, VmResource,
        VmSpec, VolumeResource,
    },
    Body, Call, GetServiceOptions, GetServiceOutput, WatchKind, WatchScope,
};
use clap::{Subcommand, ValueEnum};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use uuid::Uuid;

#[derive(Clone, Copy, ValueEnum)]
pub(super) enum Kind {
    Vm,
    Service,
    Route,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Vm => "vm",
            Self::Service => "service",
            Self::Route => "route",
        }
    }
}

/// Each kind of resource has operations of its own.
macro_rules! of_kind {
    ($kind:expr, $client:expr, $vm:ident, $service:ident, $route:ident, $arguments:tt) => {
        match $kind {
            Kind::Vm => $client.$vm $arguments.untyped(),
            Kind::Service => $client.$service $arguments.untyped(),
            Kind::Route => $client.$route $arguments.untyped(),
        }
    };
}

#[derive(Subcommand)]
pub(super) enum Command {
    Create {
        id: Uuid,
        #[arg(long)]
        spec: PathBuf,
    },
    List(Page),
    Show {
        id: Uuid,
    },
    /// Read the current container tails for a service.
    Logs {
        id: Uuid,
    },
    Edit {
        id: Uuid,
        #[arg(long)]
        version: u64,
        #[arg(long)]
        spec: PathBuf,
    },
    Delete {
        id: Uuid,
        #[arg(long)]
        version: u64,
    },
    Adopt {
        id: Uuid,
        #[arg(long)]
        version: u64,
        #[arg(long)]
        stack: Uuid,
    },
    Release {
        id: Uuid,
        #[arg(long)]
        version: u64,
    },
    /// Read the next matching watch event or checkpoint.
    Watch {
        #[arg(long, allow_hyphen_values = true)]
        cursor: Option<String>,
    },
}

pub(super) fn read_spec(path: &Path) -> Result<Value, Failure> {
    use std::io::Read;
    let file =
        std::fs::File::open(path).map_err(|_| crate::local("could not read resource spec"))?;
    let mut buffer = Vec::new();
    file.take(16 * 1024 + 1)
        .read_to_end(&mut buffer)
        .map_err(|_| crate::local("could not read resource spec"))?;
    if buffer.len() > 16 * 1024 {
        return Err(crate::local("resource spec exceeds 16 KiB"));
    }
    serde_json::from_slice(&buffer).map_err(|_| crate::local("invalid resource spec"))
}

impl Command {
    pub(super) async fn run(
        self,
        api: &Api,
        org: Uuid,
        project: Uuid,
        kind: Kind,
    ) -> Result<Value, Failure> {
        let client = &api.client;
        let service = |id, output| {
            let output = Some(output);
            client.get_service(org, project, id, GetServiceOptions { output })
        };
        let manage = |id, version, manager: PermanentManager| -> Call {
            let body = json!({"manager": manager});
            of_kind!(
                kind,
                client,
                manage_vm,
                manage_service,
                manage_route,
                (org, project, id, version, Body::raw(body))
            )
        };
        let list = matches!(&self, Self::List(_));
        let call = match self {
            Self::Create { id, spec } => {
                let value = read_spec(&spec)?;
                if !spec_known(kind, &value) {
                    return Err(Failure::Api(super::Refusal::invalid_request()));
                }
                let body = json!({"spec": value});
                of_kind!(
                    kind,
                    client,
                    create_vm,
                    create_service,
                    create_route,
                    (org, project, id, Body::raw(body))
                )
            }
            Self::List(page) => of_kind!(
                kind,
                client,
                list_vms,
                list_services,
                list_routes,
                (org, project, page.into())
            ),
            Self::Show { id } => match kind {
                Kind::Vm => client.get_vm(org, project, id).untyped(),
                Kind::Service => service(id, GetServiceOutput::LastExit).untyped(),
                Kind::Route => client.get_route(org, project, id).untyped(),
            },
            Self::Logs { id } => {
                if !matches!(kind, Kind::Service) {
                    return Err(crate::local("logs are available for services"));
                }
                let response = api.send(service(id, GetServiceOutput::Running)).await?;
                validate_output(&response)?;
                validate_resource(&response, "service")?;
                let logs = response
                    .get("replicaOutput")
                    .filter(|output| output.is_array())
                    .ok_or(Failure::Network)?;
                return Ok(logs.clone());
            }
            Self::Edit { id, version, spec } => {
                let body = json!({"spec": read_spec(&spec)?});
                of_kind!(
                    kind,
                    client,
                    edit_vm,
                    edit_service,
                    edit_route,
                    (org, project, id, version, Body::raw(body))
                )
            }
            Self::Delete { id, version } => {
                of_kind!(
                    kind,
                    client,
                    delete_vm,
                    delete_service,
                    delete_route,
                    (org, project, id, version)
                )
            }
            Self::Adopt { id, version, stack } => manage(
                id,
                version,
                PermanentManager::Stack(PermanentManagerStack {
                    id: stack,
                    kind: "stack".into(),
                }),
            ),
            Self::Release { id, version } => manage(
                id,
                version,
                PermanentManager::Direct(PermanentManagerDirect {
                    kind: "direct".into(),
                }),
            ),
            Self::Watch { cursor } => return watch(api, kind.name(), org, project, cursor).await,
        };
        let response = api.send(call).await?;
        validate_response(&response, kind, list)?;
        if matches!(kind, Kind::Service) {
            validate_output(&response)?;
        }
        Ok(response)
    }
}

/// The next change of this kind or checkpoint.
pub(super) async fn watch(
    api: &Api,
    kind: &str,
    organisation_id: Uuid,
    project_id: Uuid,
    cursor: Option<String>,
) -> Result<Value, Failure> {
    let scope = WatchScope::Project {
        organisation_id,
        project_id,
    };
    let client = api.client.with_credentials(api.session()?);
    // The API refuses a watch when it connects or, for example when the
    // cursor expires or access ends, in a frame before it closes the stream.
    let refused =
        |error: canaveral_sdk::Error| super::refusal(&error).map_or(Failure::Network, Failure::Api);
    let mut watch = client.watch_once(scope, cursor).await.map_err(refused)?;
    let next = async {
        while let Some(message) = watch.next().await {
            let message = message.map_err(refused)?;
            let matches = message.subject.is_some_and(|subject| subject.kind == kind);
            if message.kind == WatchKind::Checkpoint || matches {
                if message.kind == WatchKind::Upsert {
                    validate_resource(&message.body["resource"], kind)?;
                }
                return Ok(message.body);
            }
        }
        Err(Failure::Network)
    };
    tokio::time::timeout(Duration::from_secs(10), next)
        .await
        .map_err(|_| Failure::Network)?
}

/// Whether a spec to write decodes into the spec type of its kind, names that
/// kind and has no field the type does not declare. The API checks the rest.
fn spec_known(kind: Kind, value: &Value) -> bool {
    match kind {
        Kind::Vm => super::decode_known::<VmSpec>(value).map(|spec| spec.workload.kind),
        Kind::Service => super::decode_known::<ServiceSpec>(value).map(|spec| spec.workload.kind),
        Kind::Route => super::decode_known::<RouteSpec>(value).map(|spec| spec.workload.kind),
    }
    .is_some_and(|workload| workload == kind.name())
}

fn validate_resource(value: &Value, kind: &str) -> Result<(), Failure> {
    fn read<T: DeserializeOwned>(value: &Value) -> Result<T, Failure> {
        serde_json::from_value(value.clone()).map_err(|_| Failure::Network)
    }
    let workload = match kind {
        "volume" => {
            serde_json::from_value::<VolumeResource>(value.clone())
                .map_err(|_| crate::local("invalid volume response"))?;
            return Ok(());
        }
        "vm" => read::<VmResource>(value)?.spec.workload.kind,
        "service" => {
            let resource = read::<ServiceResource>(value)?;
            if !resource
                .replica_steps
                .iter()
                .flatten()
                .all(|step| placement_step_known(&step.remote_placement))
            {
                return Err(Failure::Network);
            }
            resource.spec.workload.kind
        }
        "route" => read::<RouteResource>(value)?.spec.workload.kind,
        _ => return Err(Failure::Network),
    };
    if workload != kind {
        return Err(Failure::Network);
    }
    Ok(())
}

/// Whether a replica's placement step is one that the API defines, so that
/// `service show` never prints a state or reason it cannot explain.
fn placement_step_known(step: &RemotePlacementStep) -> bool {
    match step {
        RemotePlacementStep::Pending(pending) => pending.state == "pending",
        RemotePlacementStep::Placed(placed) => placed.state == "placed",
        RemotePlacementStep::Blocked(blocked) => {
            blocked.state == "blocked"
                && !matches!(blocked.reason, PlacementBlockReason::Unknown(_))
        }
    }
}

fn validate_output(value: &Value) -> Result<(), Failure> {
    if let Some(output) = value.get("replicaOutput") {
        if !output.as_array().is_some_and(|replicas| {
            replicas
                .iter()
                .all(super::output::members_have_known_fields)
        }) {
            return Err(Failure::Network);
        }
        let entries: Vec<super::output::ReplicaOutput> =
            serde_json::from_value(output.clone()).map_err(|_| Failure::Network)?;
        for entry in entries {
            if let super::output::Tail::Running { members }
            | super::output::Tail::Exited { members } = entry.tail
            {
                if !members.iter().all(super::output::member_is_safe) {
                    return Err(Failure::Network);
                }
            }
        }
    }
    Ok(())
}

fn validate_response(value: &Value, kind: Kind, list: bool) -> Result<(), Failure> {
    if list {
        let items = value.get("items").ok_or(Failure::Network)?;
        for resource in items.as_array().ok_or(Failure::Network)? {
            validate_resource(resource, kind.name())?;
        }
        for field in ["nextCursor", "watchCursor"] {
            if !value
                .get(field)
                .is_some_and(|cursor| cursor.is_null() || cursor.is_string())
            {
                return Err(Failure::Network);
            }
        }
        Ok(())
    } else {
        validate_resource(value, kind.name())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn logs_command_escapes_untrusted_service_output() {
        let parsed = crate::cli::Args::try_parse_from([
            "canaverald",
            "permanent",
            "--organisation",
            "00000000-0000-0000-0000-000000000001",
            "--project",
            "00000000-0000-0000-0000-000000000002",
            "service",
            "logs",
            "00000000-0000-0000-0000-000000000003",
        ]);
        assert!(parsed.is_ok());
        let mut response = json!({"replicaOutput":[{"replica":0, "state":"exited", "members":[
            {"member":"web", "stdout":{"text":"", "truncated":false},
                "stderr":{"text":"\x1b[2J\u{009b}0merror", "truncated":true}}
        ]}, {"replica":1, "state":"output_busy"}]});
        assert!(validate_output(&response).is_err());
        response["replicaOutput"][0]["members"][0]["stderr"]["text"] =
            json!("\\u{1b}[2J\\u{9b}0merror");
        validate_output(&response).unwrap();
        assert_eq!(
            response["replicaOutput"][0]["members"][0]["stderr"]["text"],
            "\\u{1b}[2J\\u{9b}0merror"
        );
        assert_eq!(
            response["replicaOutput"][0]["members"][0]["stderr"]["truncated"],
            true
        );
        assert_eq!(response["replicaOutput"][1]["state"], "output_busy");
        let mut extra = response.clone();
        extra["replicaOutput"][0]["members"][0]["extra"] = json!("\x1b[2J");
        assert!(validate_output(&extra).is_err());
        let mut raw = response.clone();
        raw["replicaOutput"][0]["members"][0]["stdout"]["raw"] = json!("\x1b[2J");
        assert!(validate_output(&raw).is_err());
    }

    #[test]
    fn cli_requires_resource_id_and_validates_known_response_types() {
        let mut args = vec![
            "canaverald",
            "permanent",
            "--organisation",
            "00000000-0000-0000-0000-000000000001",
            "--project",
            "00000000-0000-0000-0000-000000000002",
            "route",
            "create",
            "--spec",
            "fixture.json",
        ];
        assert!(super::super::Args::try_parse_from(&args).is_err());
        args.push("00000000-0000-0000-0000-000000000003");
        assert!(super::super::Args::try_parse_from(args).is_ok());
        // URL-safe base64 cursors may begin with '-'.
        assert!(super::super::Args::try_parse_from([
            "canaverald",
            "permanent",
            "--organisation",
            "00000000-0000-0000-0000-000000000001",
            "--project",
            "00000000-0000-0000-0000-000000000002",
            "vm",
            "watch",
            "--cursor",
            "-fixture",
        ])
        .is_ok());
        let id = Uuid::from_u128(1);
        let mut body = json!({
            "id": id, "project":{"organisationId":id,"projectId":id}, "version":1,"generation":1,
            "state":"desired","managedBy":{"kind":"direct","future":1},"drift":null,"observed":[],"conditions":[],
            "spec":{"schemaVersion":1,"name":"fixture","workload":{"kind":"route","config":{
                "listener":{"kind":"tcp","port":8080,"future":1},
                "backend":{"kind":"service","serviceId":id,"port":"web"},"audience":"mesh_only"}}},
            "items":true
        });
        assert!(validate_response(&body, Kind::Route, false).is_ok());
        body["spec"]["workload"]["config"]["listener"]["port"] = json!("8080");
        assert!(matches!(
            validate_response(&body, Kind::Route, false),
            Err(Failure::Network)
        ));
    }

    fn response_fixture(workload: Value) -> Value {
        let id = Uuid::from_u128(1);
        json!({
            "id": id, "project":{"organisationId":id,"projectId":id},
            "version":1,"generation":1,"state":"desired",
            "managedBy":{"kind":"stack","id":id},"drift":{"kind":"direct"},
            "observed":[{"permitId":1,"replica":0,"generation":1,"sequence":1,
                "state":"ready","exits":0,"restarts":0,"stopEvidence":null}],
            "conditions":[{"type":"not_ready","reason":"replica_unready","message":"pending","choices":["retry"]}],
            "spec":{"schemaVersion":1,"name":"fixture","workload":workload},
        })
    }

    fn zero_resources() -> Value {
        json!({"cpuMillicores":0,"memoryBytes":0,"diskBytes":0,"gpuMemoryBytes":0})
    }

    fn vm_fixture(boot: Value) -> Value {
        let reference = json!({"id":Uuid::from_u128(2)});
        json!({"kind":"vm","config":{"architecture":"aarch64",
            "resources":zero_resources(),"boot":boot,
            "volumes":[reference],"secrets":[reference]}})
    }

    fn add_field_at_each_level(value: &mut Value) {
        match value {
            Value::Object(object) => {
                for value in object.values_mut() {
                    add_field_at_each_level(value);
                }
                object.insert("firmwareVersion".into(), json!("future"));
            }
            Value::Array(values) => values.iter_mut().for_each(add_field_at_each_level),
            _ => {}
        }
    }

    #[test]
    fn service_show_prints_each_replica_placement_step_and_reason() {
        let reference = json!({"id":Uuid::from_u128(2)});
        let mut shown = response_fixture(json!({"kind":"service","config":{
            "architecture":"aarch64","replicas":3,"containers":[{"name":"web","image":reference,
            "resources":zero_resources(),"ports":[],"healthCheck":null,
            "restartPolicy":"on_failure","volumes":[],"secrets":[]}]}}));
        let node = Uuid::from_u128(7);
        shown["replicaSteps"] = json!([
            {"replica":0,"remotePlacement":{"state":"placed","nodeId":node}},
            {"replica":1,"remotePlacement":{"state":"blocked","reason":"insufficient_budget"}},
            {"replica":2,"remotePlacement":{"state":"pending"}},
        ]);
        shown["conditions"] = json!([{"type":"placement_blocked",
            "reason":"insufficient_budget","message":"Replica 1"}]);
        // `service show` prints the validated response as it came.
        assert!(validate_response(&shown, Kind::Service, false).is_ok());
        let parsed: ServiceResource = serde_json::from_value(shown.clone()).unwrap();
        use canaveral_sdk::types::{
            RemotePlacementStepBlocked, RemotePlacementStepPending, RemotePlacementStepPlaced,
        };
        use RemotePlacementStep::*;
        assert_eq!(
            parsed
                .replica_steps
                .clone()
                .unwrap()
                .into_iter()
                .map(|step| (step.replica, step.remote_placement))
                .collect::<Vec<_>>(),
            [
                (
                    0,
                    Placed(RemotePlacementStepPlaced {
                        node_id: node,
                        state: "placed".into()
                    })
                ),
                (
                    1,
                    Blocked(RemotePlacementStepBlocked {
                        reason: PlacementBlockReason::InsufficientBudget,
                        state: "blocked".into()
                    })
                ),
                (
                    2,
                    Pending(RemotePlacementStepPending {
                        state: "pending".into()
                    })
                ),
            ]
        );
        assert_eq!(serde_json::to_value(&parsed).unwrap(), shown);
        for bad in [
            json!({"state":"blocked","reason":"no_such_reason"}),
            json!({"state":"placed"}),
        ] {
            let mut wrong = shown.clone();
            wrong["replicaSteps"][1]["remotePlacement"] = bad;
            assert!(matches!(
                validate_response(&wrong, Kind::Service, false),
                Err(Failure::Network)
            ));
        }
    }

    #[test]
    fn all_permanent_cli_responses_accept_additive_fields_at_each_level() {
        let reference = json!({"id":Uuid::from_u128(2)});
        let service = json!({"kind":"service","config":{"architecture":"aarch64","replicas":1,
            "containers":[{"name":"web","image":reference,"resources":zero_resources(),
                "ports":[{"name":"http","port":8080}],"healthCheck":{"port":"http","intervalSeconds":10,
                "timeoutSeconds":1,"failureThreshold":3},"restartPolicy":"on_failure",
                "volumes":[reference],"secrets":[reference]}]}});
        let mut client = service.clone();
        client["config"]["containers"][0]["command"] = json!(["/bin/wget"]);
        client["config"]["containers"][0]["args"] = json!(["-q", "-O-", "http://svc.cvl:8080/"]);
        let route = |listener, backend| {
            json!({"kind":"route","config":{
            "listener":listener,"backend":backend,"audience":"mesh_only"}})
        };
        for (kind, workload, known_field) in [
            (
                Kind::Vm,
                vm_fixture(json!({"platform":"linux","image":reference})),
                "/boot/image/id",
            ),
            (
                Kind::Vm,
                vm_fixture(json!({"platform":"macos","image":reference})),
                "/boot/image/id",
            ),
            (
                Kind::Vm,
                vm_fixture(
                    json!({"platform":"windows","installMedia":reference,"uefi":true,"vtpm":true}),
                ),
                "/boot/uefi",
            ),
            (
                Kind::Service,
                service,
                "/containers/0/healthCheck/timeoutSeconds",
            ),
            (Kind::Service, client, "/containers/0/args"),
            (
                Kind::Route,
                route(
                    json!({"kind":"https","hostname":"example.test"}),
                    json!({"kind":"service","serviceId":Uuid::from_u128(3),"port":"http"}),
                ),
                "/backend/serviceId",
            ),
            (
                Kind::Route,
                route(
                    json!({"kind":"tcp","port":80}),
                    json!({"kind":"environment","requestId":Uuid::from_u128(3),"port":80}),
                ),
                "/backend/port",
            ),
        ] {
            let mut resource = response_fixture(workload);
            assert!(spec_known(kind, &resource["spec"]));
            add_field_at_each_level(&mut resource);
            assert!(validate_response(&resource, kind, false).is_ok());
            let mut page = json!({"items":[resource],"nextCursor":null,"watchCursor":"0"});
            page["future"] = json!(true);
            assert!(validate_response(&page, kind, true).is_ok());
            assert!(!spec_known(kind, &resource["spec"]));
            *resource
                .pointer_mut(&format!("/spec/workload/config{known_field}"))
                .unwrap() = json!({});
            assert!(matches!(
                validate_response(&resource, kind, false),
                Err(Failure::Network)
            ));
        }
    }

    #[tokio::test]
    async fn cli_edit_preserves_future_intent_and_surfaces_the_conflict_etag() {
        use axum::{
            http::{HeaderMap, StatusCode},
            routing::get,
            Json, Router,
        };
        let id = Uuid::from_u128(1);
        let path = format!("/api/v1/organisations/{id}/projects/{id}/vms/{id}");
        let mut fixture =
            response_fixture(vm_fixture(json!({"platform":"linux","image":{"id":id}})));
        add_field_at_each_level(&mut fixture);
        let shown = fixture.clone();
        let routes = Router::new().route(
            &path,
            get(move || async { Json(shown) }).patch(
                move |headers: HeaderMap, Json(patch): Json<Value>| async move {
                    assert_eq!(patch, json!({"spec":{"name":"edited"}}));
                    if headers["if-match"] != "\"1\"" {
                        return (
                            StatusCode::PRECONDITION_FAILED,
                            [("etag", "\"2\"")],
                            Json(json!({"code":"version_conflict"})),
                        );
                    }
                    let mut after = fixture;
                    after["spec"]["name"] = patch["spec"]["name"].clone();
                    after["version"] = json!(2);
                    (StatusCode::OK, [("etag", "\"2\"")], Json(after))
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (shutdown, stopping) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            axum::serve(listener, routes)
                .with_graceful_shutdown(async {
                    let _ = stopping.await;
                })
                .await
                .unwrap();
        });
        let directory = tempfile::tempdir().unwrap();
        let api = Api::open(
            format!("http://{address}").parse().unwrap(),
            canaveral_sdk::stored::SessionStore::new(directory.path().join("session")),
            None,
            None,
            None,
        )
        .unwrap();
        let token =
            canaveral_sdk::generate_credential(canaveral_sdk::CredentialKind::Session).unwrap();
        api.store.save(api.client.origin(), token.expose()).unwrap();
        let before = Command::Show { id }
            .run(&api, id, id, Kind::Vm)
            .await
            .unwrap();
        let spec = directory.path().join("edit.json");
        std::fs::write(&spec, r#"{"name":"edited"}"#).unwrap();
        let edit = |version| Command::Edit {
            id,
            version,
            spec: spec.clone(),
        };
        let after = edit(1).run(&api, id, id, Kind::Vm).await.unwrap();
        assert_eq!(after["spec"]["name"], "edited");
        assert_eq!(before["spec"]["workload"], after["spec"]["workload"]);
        let failure = edit(0).run(&api, id, id, Kind::Vm).await.unwrap_err();
        assert_eq!(failure.exit_code(), 5);
        assert_eq!(failure.json()["code"], "version_conflict");
        assert_eq!(failure.json()["etag"], "\"2\"");
        assert!(failure.to_string().ends_with(r#"Current ETag: "2""#));
        shutdown.send(()).unwrap();
        server.await.unwrap();
    }
}

#[cfg(test)]
mod watch_tests {
    use super::*;
    use canaveral_sdk::testing::{FakeApi, FakeResponse};

    #[tokio::test]
    async fn watch_reports_the_refusal_that_ends_it() {
        let fake = FakeApi::new();
        let directory = tempfile::tempdir().unwrap();
        let api = super::super::fake_api(&fake, directory.path());
        let id = Uuid::from_u128(1);

        // The API refuses an expired cursor in a frame after the upgrade.
        let stream = fake.accept("watchResources");
        stream.send(serde_json::json!({
            "type": "problem",
            "problem": {"status": 410, "code": "cursor_expired", "title": "Cursor expired"},
        }));
        let failure = watch(&api, "vm", id, id, Some("7".into()))
            .await
            .unwrap_err();
        assert_eq!(failure.exit_code(), 4);
        assert_eq!(failure.json()["code"], "cursor_expired");

        // And access in a refusal of the upgrade itself.
        fake.reply("watchResources", FakeResponse::problem(403, "forbidden"));
        let failure = watch(&api, "vm", id, id, None).await.unwrap_err();
        assert_eq!(
            (failure.exit_code(), failure.json()["code"].clone()),
            (3, "forbidden".into())
        );

        // A stream that ends without a problem is still a network failure.
        drop(fake.accept("watchResources"));
        let failure = watch(&api, "vm", id, id, None).await.unwrap_err();
        assert_eq!(failure.exit_code(), 7);
    }
}
