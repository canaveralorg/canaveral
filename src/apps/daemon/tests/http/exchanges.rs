//! The first-release exchange corpus, recorded from the daemon over HTTP and
//! compared with `src/core/api/fixtures/exchanges/first-release.json`. Rewrite it with
//! `CANAVERAL_UPDATE_FIXTURES=1 cargo test -p canaverald --test http exchanges::`.

use super::*;
use crate::common::exchanges::{self as corpus, Driver, Normaliser, Raw};

/// Check a recorded exchange against the API description.
fn conforms(raw: &Raw) {
    let mut headers = HeaderMap::new();
    for (name, value) in &raw.response_headers {
        headers.insert(
            reqwest::header::HeaderName::from_bytes(name.as_bytes()).unwrap(),
            value.parse().unwrap(),
        );
    }
    let path = match &raw.query {
        Some(query) => format!("{}?{query}", raw.path),
        None => raw.path.clone(),
    };
    Reply {
        status: raw.status,
        headers,
        bytes: raw.response_body.clone(),
    }
    .validate(&raw.method, &path);
}

/// An installation whose node reports a fixed inventory, so that the corpus
/// does not depend on the machine that records it.
async fn installation(store: &MemoryStore) -> String {
    let setup = credential(CredentialKind::Setup);
    let at = time();
    proposal(
        store,
        Actor::Internal,
        Mutation::Initialise {
            control_only: false,
            lab_loss_timing: false,
            protected_host_failover: false,
            installation_id: testing::journal::INSTALLATION_ID,
            node_id: canaverald::NodeIdentity::TRANSIENT_NODE_ID,
            installation_name: "Canaveral".into(),
            node_name: "node-1".into(),
            inventory: NodeInventory {
                platform: HostPlatform::Linux,
                architecture: "x86_64".into(),
                logical_cpus: 4,
                memory_bytes: 8 << 30,
                disk: None,
                gpu_memory_bytes: None,
                os_name: None,
                os_version: None,
                virtualisation: None,
                health: None,
                reported_at: at,
            },
            operator_setup: grant(0xa1_00ff, &setup, at + 3_600),
        },
        None,
        at,
    )
    .await;
    setup
}

async fn record() -> Vec<Raw> {
    let store = Arc::new(MemoryStore::default());
    let setup = installation(&store).await;
    let server = Server::start(Arc::clone(&store)).await;
    let mut driver = Driver::new(&server.base);
    let actors = corpus::accounts_and_tenancy(&mut driver, &setup).await;
    let operator_account = driver.raw[0].json()["id"].as_str().unwrap().to_owned();

    // Watch negotiation.
    let query = corpus::project_query();
    let refused = driver
        .watch_refusal("watchWithoutProtocol", &query, &actors.engineer, None)
        .await;
    assert_eq!(refused.status, 426, "{}", refused.name);
    let refused = driver
        .watch_refusal(
            "watchUnknownProtocol",
            &query,
            &actors.engineer,
            Some("canaveral.watch.v0"),
        )
        .await;
    assert_eq!(refused.status, 426, "{}", refused.name);
    let (mut watch, index) = driver.watch("watchProject", &query, &actors.engineer).await;
    let checkpoint = corpus::next_frame(&mut watch).await;
    assert_eq!(checkpoint["type"], "checkpoint");
    driver.frames(index, &[checkpoint]);

    corpus::permanent_and_housekeeping(&mut driver, &actors).await;
    // The project's changes in cursor order. The engineer may not read keys,
    // so the key's deletion is not among them.
    let frames =
        corpus::frames_until(&mut watch, corpus::change("upsert", corpus::SERVICE, 2)).await;
    let kinds: Vec<_> = frames.iter().map(|frame| frame["type"].clone()).collect();
    assert_eq!(kinds, [json!("upsert"), json!("upsert")]);
    let last = frames.last().unwrap()["cursor"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        last.bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte)),
        "a cursor needs no escaping in a query"
    );
    driver.frames(index, &frames);
    let first = index;
    drop(watch);

    // Reconnecting after the last message resumes without repeating it, and
    // the stream closes when the session ends.
    let (mut watch, index) = driver
        .watch(
            "watchProjectResume",
            &format!("{query}&cursor={last}"),
            &actors.engineer,
        )
        .await;
    let renamed = driver
        .send(
            corpus::step(
                "editProjectAgain",
                "editProject",
                Method::PATCH,
                corpus::project_path(),
            )
            .auth(&actors.operator)
            .if_match(2)
            .body(json!({"name": "Web front end"})),
        )
        .await;
    assert_eq!(renamed.status, 200, "{}", renamed.name);
    let mut resumed =
        corpus::frames_until(&mut watch, corpus::change("upsert", corpus::PROJECT, 3)).await;
    let signed_out = driver
        .send(
            corpus::step(
                "signOutEngineer",
                "signOut",
                Method::DELETE,
                "/auth/sessions/current",
            )
            .auth(&actors.engineer),
        )
        .await;
    assert_eq!(signed_out.status, 204, "{}", signed_out.name);
    resumed.extend(corpus::frames_until(&mut watch, |_| false).await);
    let seen: BTreeSet<_> = driver.raw[first]
        .frames
        .iter()
        .flatten()
        .filter_map(|frame| frame["cursor"].as_str())
        .collect();
    for frame in &resumed {
        assert!(
            frame["cursor"]
                .as_str()
                .is_none_or(|cursor| !seen.contains(cursor)),
            "a resumed watch repeated a message"
        );
    }
    let kinds: Vec<_> = resumed
        .iter()
        .map(|frame| frame.get("type").unwrap_or(&frame["close"]).clone())
        .collect();
    assert_eq!(
        kinds,
        [
            json!("checkpoint"),
            json!("upsert"),
            json!("problem"),
            json!(4403)
        ]
    );
    driver.frames(index, &resumed);
    drop(watch);

    corpus::sign_in_rate_limit(&mut driver, &operator_account).await;
    server.stop().await;
    driver.raw
}

#[tokio::test]
async fn first_release_corpus() {
    let raw = record().await;
    for exchange in raw.iter().filter(|raw| raw.status != 101) {
        conforms(exchange);
    }
    corpus::check(&Normaliser::default().exchanges(&raw));
}
