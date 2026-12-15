//! The requests on the wire and the limits of the HTTP transport, against a
//! local server.

use axum::{
    body::{Body, Bytes},
    extract::ws::{Message, WebSocket, WebSocketUpgrade},
    http::{HeaderMap, Method, StatusCode, Uri},
    response::IntoResponse,
    routing::{any, get},
    Router,
};
use canaveral_sdk::{
    generate_credential, ApiOrigin, CanaveralClient, CapabilitySession, ClientOptions,
    CredentialKind, Credentials, Error, ErrorCode, ListOptions, NetworkStream, UncertainReason,
    Uuid, WatchScope, MAX_FRAME_BYTES,
};
use futures_util::{future::BoxFuture, StreamExt};
use serde_json::{json, Value};
use std::{
    convert::Infallible,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::mpsc,
};
use tokio_rustls::{
    rustls::{pki_types::PrivateKeyDer, ServerConfig},
    TlsAcceptor,
};

/// A client with a session token, and that token.
async fn serve(api: Router, change: fn(&mut ClientOptions)) -> (CanaveralClient, String) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let api = Router::new().nest("/api/v1", api);
    tokio::spawn(async move { axum::serve(listener, api).await.unwrap() });
    let token = generate_credential(CredentialKind::Session).unwrap();
    let token = token.expose().to_owned();
    let origin = ApiOrigin::new(format!("http://{address}").parse().unwrap()).unwrap();
    let credentials = Credentials::bearer(token.clone()).unwrap();
    let mut options = ClientOptions::new(origin, credentials);
    options.mutation_retries = 0;
    change(&mut options);
    (CanaveralClient::new(options).unwrap(), token)
}

#[tokio::test]
async fn a_request_carries_its_headers_query_and_body() {
    let echo = async |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| {
        let header = |name| Some(headers.get(name)?.to_str().unwrap().to_owned());
        let seen = json!({
            "method": method.as_str(),
            "uri": uri.to_string(),
            "authorization": header("authorization"),
            "ifMatch": header("if-match"),
            "operationId": header("operation-id"),
            "contentType": header("content-type"),
        });
        let body: Value = serde_json::from_slice(&body).unwrap_or_default();
        axum::Json(json!({"seen": seen, "body": body}))
    };
    let (client, token) = serve(Router::new().fallback(echo), |_| {}).await;
    let (node, operation) = (Uuid::new_v4(), Uuid::new_v4());
    let call = client.edit_node(node, 4, canaveral_sdk::Body::raw(json!({"name": "mac-1"})));
    let response = call.operation_id(operation).await.unwrap();
    assert_eq!(
        response.data,
        json!({
            "seen": {
                "method": "PATCH",
                "uri": format!("/nodes/{node}"),
                "authorization": format!("Bearer {token}"),
                "ifMatch": "\"4\"",
                "operationId": operation,
                "contentType": "application/json",
            },
            "body": {"name": "mac-1"},
        })
    );

    let cursor = Some("a b&c=d/é".to_owned());
    let call = client.list_nodes(ListOptions {
        cursor,
        limit: Some(2),
    });
    let anonymous = call.credentials(Credentials::anonymous()).await.unwrap();
    let seen = &anonymous.data["seen"];
    assert_eq!(seen["uri"], "/nodes?cursor=a+b%26c%3Dd%2F%C3%A9&limit=2");
    for absent in ["authorization", "ifMatch", "operationId", "contentType"] {
        assert_eq!(seen[absent], Value::Null, "{absent}");
    }
}

/// `Body::raw` reaches the wire as `serde_json` writes the value, and
/// `untyped` keeps a call's own credentials, operation ID and version.
#[tokio::test]
async fn a_raw_body_and_an_untyped_call_reach_the_wire_unchanged() {
    let echo = async |headers: HeaderMap, body: Bytes| {
        let header = |name| Some(headers.get(name)?.to_str().unwrap().to_owned());
        axum::Json(json!({
            "authorization": header("authorization"),
            "ifMatch": header("if-match"),
            "operationId": header("operation-id"),
            "bytes": String::from_utf8(body.to_vec()).unwrap(),
        }))
    };
    let (client, _) = serve(Router::new().fallback(echo), |_| {}).await;
    let other = generate_credential(CredentialKind::Session).unwrap();
    let raw = json!({"displayName": "Ada", "pronouns": "she/her", "n": [1, 2.5, -3]});
    let operation = Uuid::new_v4();
    let call = client
        .edit_me(7, canaveral_sdk::Body::raw(raw.clone()))
        .operation_id(operation)
        .credentials(Credentials::bearer(other.expose().to_owned()).unwrap());
    let seen = call.untyped().await.unwrap().data;
    assert_eq!(seen["bytes"], raw.to_string());
    assert_eq!(seen["authorization"], format!("Bearer {}", other.expose()));
    assert_eq!(seen["operationId"], operation.to_string());
    assert_eq!(seen["ifMatch"], "\"7\"");
}

#[tokio::test]
async fn a_response_is_limited_in_size_and_time() {
    let api = Router::new()
        .route("/me", get(async || vec![b' '; 2048]))
        .route("/installation", get(async || "x".repeat(100)))
        .route(
            "/nodes",
            get(async || std::future::pending::<StatusCode>().await),
        );
    let (client, _) = serve(api, |options| {
        options.max_response_bytes = Some(1024);
        options.timeout = Duration::from_millis(300);
    })
    .await;
    let error = client.get_me().await.unwrap_err();
    assert!(matches!(error, Error::ResponseTooLarge { limit: 1024 }));
    let error = client.get_installation().await.unwrap_err();
    assert!(matches!(error, Error::InvalidResponse(error) if error.status == 200));
    let error = client.list_nodes(ListOptions::default()).await.unwrap_err();
    assert!(matches!(error, Error::Transport(_)));
}

#[tokio::test]
async fn an_unreadable_answer_to_a_mutation_leaves_its_outcome_unknown() {
    let path = "/organisations/{id}";
    let broken = async || {
        let chunks: [Result<Bytes, std::io::Error>; 2] =
            [Ok("{".into()), Err(std::io::Error::other("lost"))];
        Body::from_stream(futures_util::stream::iter(chunks))
    };
    let (client, _) = serve(Router::new().route(path, any(broken)), |_| {}).await;
    let call = client.create_organisation(Uuid::new_v4(), canaveral_sdk::Body::raw(json!({})));
    let Err(Error::UncertainMutation(error)) = call.send().await else {
        panic!("expected an unknown outcome");
    };
    assert_eq!(error.reason, UncertainReason::Transport);

    // Nobody listens here, so the address stays out of the error.
    let origin = ApiOrigin::new("http://127.0.0.1:9".parse().unwrap()).unwrap();
    let client =
        CanaveralClient::new(ClientOptions::new(origin, Credentials::anonymous())).unwrap();
    let cursor = Some("private".to_owned());
    let error = client
        .list_nodes(ListOptions {
            cursor,
            limit: None,
        })
        .await;
    assert!(!format!("{:?}", error.unwrap_err()).contains("private"));
}

#[tokio::test]
async fn localhost_reaches_the_loopback_listener() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let me = async || axum::Json(json!({"account": {"id": "a"}}));
    let api = Router::new().nest("/api/v1", Router::new().route("/me", get(me)));
    tokio::spawn(async move { axum::serve(listener, api).await.unwrap() });
    let origin = ApiOrigin::new(format!("http://localhost:{port}").parse().unwrap()).unwrap();
    let client =
        CanaveralClient::new(ClientOptions::new(origin, Credentials::anonymous())).unwrap();
    assert_eq!(client.get_me().await.unwrap().data["account"]["id"], "a");
}

#[tokio::test]
async fn a_redirect_is_not_followed() {
    let moved = async || (StatusCode::FOUND, [("location", "/api/v1/installation")]);
    let reached = async || -> StatusCode { panic!("followed the redirect") };
    let api = Router::new()
        .route("/me", get(moved))
        .route("/installation", get(reached));
    let (client, _) = serve(api, |_| {}).await;
    let error = client.get_me().await.unwrap_err();
    assert!(matches!(error, Error::InvalidResponse(error) if error.status == 302));
}

#[tokio::test]
async fn a_watch_uses_its_protocol_and_closes_when_it_is_dropped() {
    let (closed, mut on_close) = mpsc::unbounded_channel();
    let watch = async move |headers: HeaderMap, uri: Uri, upgrade: WebSocketUpgrade| {
        assert!(headers.contains_key("authorization"));
        assert_eq!(uri.query(), Some("scope=installation&cursor=c1"));
        upgrade
            .protocols(["canaveral.watch.v1"])
            .on_upgrade(async move |mut socket| {
                socket
                    .send(Message::Ping("still there".into()))
                    .await
                    .unwrap();
                let checkpoint = json!({"version": 1, "type": "checkpoint", "cursor": "c2"});
                let checkpoint = Message::Text(checkpoint.to_string().into());
                socket.send(checkpoint).await.unwrap();
                let mut answered = false;
                while let Some(Ok(message)) = socket.recv().await {
                    if let Message::Pong(pong) = message {
                        assert_eq!(pong, "still there");
                        answered = true;
                    }
                }
                closed.send(answered).unwrap();
            })
    };
    let (client, _) = serve(Router::new().route("/watch", get(watch)), |_| {}).await;
    let cursor = Some("c1".to_owned());
    let mut watch = client
        .watch_once(WatchScope::Installation, cursor)
        .await
        .unwrap();
    assert_eq!(watch.next().await.unwrap().unwrap().cursor, "c2");
    drop(watch);
    let answered = tokio::time::timeout(Duration::from_secs(5), on_close.recv())
        .await
        .expect("the connection closes")
        .unwrap();
    assert!(answered, "the client answers the ping");
}

#[tokio::test]
async fn a_watch_message_over_the_limit_is_final() {
    let watch = async |upgrade: WebSocketUpgrade| {
        upgrade
            .protocols(["canaveral.watch.v1"])
            .on_upgrade(async |mut socket| {
                let cursor = "c".repeat(128 * 1024);
                let large = json!({"version": 1, "type": "checkpoint", "cursor": cursor});
                let _ = socket.send(Message::Text(large.to_string().into())).await;
                while let Some(Ok(_)) = socket.recv().await {}
            })
    };
    let (client, _) = serve(Router::new().route("/watch", get(watch)), |_| {}).await;
    let mut watch = client
        .watch_once(WatchScope::Installation, None)
        .await
        .unwrap();
    let error = watch.next().await.unwrap().unwrap_err();
    assert!(
        matches!(error, Error::ResponseTooLarge { limit: 131072 }),
        "{error:?}"
    );
    assert!(!error.is_transient());
}

#[tokio::test]
async fn an_upgrade_is_refused_in_http_or_with_the_wrong_protocol() {
    let connect = async |api: Router| {
        let (client, _) = serve(api, |_| {}).await;
        let watch = client.watch_once(WatchScope::Installation, None).await;
        watch.unwrap_err()
    };
    let refusal = async || {
        let problem = json!({"status": 401, "code": "unauthenticated", "title": "Sign in"});
        (StatusCode::UNAUTHORIZED, problem.to_string()).into_response()
    };
    let error = connect(Router::new().route("/watch", get(refusal))).await;
    assert_eq!(error.status(), Some(401));
    let other =
        async |upgrade: WebSocketUpgrade| upgrade.protocols(["other"]).on_upgrade(async |_| {});
    let error = connect(Router::new().route("/watch", get(other))).await;
    assert!(matches!(error, Error::InvalidResponse(error) if error.status == 101));
    let plain = async || Ok::<_, Infallible>("{}");
    let error = connect(Router::new().route("/watch", get(plain))).await;
    assert!(matches!(error, Error::InvalidResponse(error) if error.status == 200));
}

#[tokio::test]
async fn https_trusts_the_given_authority_and_no_other() {
    let authority = |name: &str| {
        let key = rcgen::KeyPair::generate().unwrap();
        let mut parameters = rcgen::CertificateParams::default();
        parameters.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let name_type = rcgen::DnType::CommonName;
        parameters.distinguished_name.push(name_type, name);
        let certificate = parameters.self_signed(&key).unwrap();
        (certificate.pem(), rcgen::Issuer::new(parameters, key))
    };
    let (trusted, issuer) = authority("installation");
    let (other, _) = authority("someone else");
    let key = rcgen::KeyPair::generate().unwrap();
    let names = vec!["localhost".to_owned()];
    let certificate = rcgen::CertificateParams::new(names)
        .unwrap()
        .signed_by(&key, &issuer)
        .unwrap();
    let key = PrivateKeyDer::try_from(key.serialize_der()).unwrap();
    let config = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![certificate.der().clone()], key)
        .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let (connection, _) = listener.accept().await.unwrap();
            let Ok(mut connection) = acceptor.accept(connection).await else {
                continue;
            };
            let _ = connection.read(&mut [0; 4096]).await;
            let reply = b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}";
            let _ = connection.write_all(reply).await;
            let _ = connection.shutdown().await;
        }
    });
    let client = |authority: String| {
        let origin = ApiOrigin::new(format!("https://localhost:{port}").parse().unwrap());
        let mut options = ClientOptions::new(origin.unwrap(), Credentials::anonymous());
        options.ca_certificate = Some(authority.into_bytes());
        CanaveralClient::new(options).unwrap()
    };
    assert_eq!(client(trusted).get_me().await.unwrap().data, json!({}));
    let error = client(other).get_me().await.unwrap_err();
    assert!(matches!(error, Error::Transport(_)));
}

const CAPABILITY_STREAM: &str =
    "/organisations/{o}/projects/{p}/ephemeral-requests/{r}/leases/{l}/capability-stream";

/// What a stub does with each network socket: its position among the sockets
/// of the lease, counted from zero, and the socket.
type Script = Arc<dyn Fn(WebSocket, usize) -> BoxFuture<'static, ()> + Send + Sync>;

fn script(
    run: impl Fn(WebSocket, usize) -> BoxFuture<'static, ()> + Send + Sync + 'static,
) -> Script {
    Arc::new(run)
}

/// A session on a lease whose stub speaks `canaveral.network.v1`. It refuses
/// a fifth socket as the API does, with `capability_busy`.
async fn lease(script: Script) -> (CapabilitySession, Uuid) {
    let sockets = Arc::new(AtomicUsize::new(0));
    let route = async move |upgrade: WebSocketUpgrade| {
        let index = sockets.fetch_add(1, Ordering::SeqCst);
        if index >= 4 {
            let problem = json!({"status": 429, "code": "capability_busy", "title": "Busy"});
            return (StatusCode::TOO_MANY_REQUESTS, problem.to_string()).into_response();
        }
        upgrade
            .protocols(["canaveral.network.v1"])
            .on_upgrade(move |socket| script(socket, index))
    };
    let api = Router::new().route(CAPABILITY_STREAM, get(route));
    let (client, _) = serve(api, |_| {}).await;
    let ids = [Uuid::new_v4(); 4];
    let key = generate_credential(CredentialKind::LeaseKey).unwrap();
    let key = Credentials::lease_key(key.expose().to_owned()).unwrap();
    let session = client.capability_session(ids[0], ids[1], ids[2], ids[3], key);
    (session, Uuid::new_v4())
}

async fn text(socket: &mut WebSocket) -> Value {
    loop {
        match socket.recv().await.unwrap().unwrap() {
            Message::Text(text) => return serde_json::from_str(text.as_str()).unwrap(),
            Message::Ping(_) | Message::Pong(_) => {}
            other => panic!("expected text, got {other:?}"),
        }
    }
}

async fn binary(socket: &mut WebSocket) -> Vec<u8> {
    match socket.recv().await.unwrap().unwrap() {
        Message::Binary(bytes) => bytes.to_vec(),
        other => panic!("expected binary, got {other:?}"),
    }
}

async fn event(socket: &mut WebSocket, event: Value) {
    socket
        .send(Message::Text(event.to_string().into()))
        .await
        .unwrap();
}

/// Reads until the client closes the socket, so that the stub outlives its
/// test.
async fn linger(mut socket: WebSocket) {
    while let Some(Ok(_)) = socket.recv().await {}
}

#[tokio::test]
async fn a_tunnel_sends_only_within_its_credit() {
    let channel = Arc::new(std::sync::Mutex::new(None));
    let seen = channel.clone();
    let stub = script(move |mut socket, _| {
        let seen = seen.clone();
        Box::pin(async move {
            let open = text(&mut socket).await;
            *seen.lock().unwrap() = Some(open.clone());
            event(&mut socket, json!({"type": "open"})).await;
            event(&mut socket, json!({"type": "credit", "bytes": 4})).await;
            assert_eq!(binary(&mut socket).await, b"0123");
            // Nothing more may arrive until there is credit again.
            let early = tokio::time::timeout(Duration::from_millis(200), socket.recv()).await;
            assert!(early.is_err(), "the client sent without credit");
            event(&mut socket, json!({"type": "credit", "bytes": 3})).await;
            assert_eq!(binary(&mut socket).await, b"456");
            event(&mut socket, json!({"type": "credit", "bytes": 32768})).await;
            let big = binary(&mut socket).await;
            assert_eq!(big.len(), 32768);
            event(&mut socket, json!({"type": "credit", "bytes": 10})).await;
            let rest = binary(&mut socket).await;
            assert_eq!(rest.len(), 5);
            linger(socket).await;
        })
    });
    let (session, channel_id) = lease(stub).await;
    let mut stream = session.network_tunnel(channel_id, 8080).await.unwrap();
    let data: Vec<u8> = (b'0'..=b'6').collect();
    stream.write(&data).await.unwrap();
    assert_eq!(stream.credit(), 0);
    let more = vec![7u8; MAX_FRAME_BYTES + 5];
    stream.write(&more).await.unwrap();
    assert_eq!(stream.credit(), 5);
    assert_eq!(
        channel.lock().unwrap().clone().unwrap(),
        json!({"channel": channel_id, "request": {"operation": "network.tunnel", "port": 8080}})
    );
    assert!(session.network_tunnel(channel_id, 0).await.is_err());
}

#[tokio::test]
async fn each_side_can_half_close_and_the_other_goes_on() {
    let stub = script(|mut socket, _| {
        Box::pin(async move {
            text(&mut socket).await;
            event(&mut socket, json!({"type": "open"})).await;
            event(&mut socket, json!({"type": "credit", "bytes": 100})).await;
            socket
                .send(Message::Binary(b"hello".to_vec().into()))
                .await
                .unwrap();
            event(&mut socket, json!({"type": "half_close"})).await;
            // The peer's half close ends only its own direction.
            assert_eq!(binary(&mut socket).await, b"reply");
            assert_eq!(text(&mut socket).await, json!({"type": "half_close"}));
            event(&mut socket, json!({"type": "close"})).await;
            socket.send(Message::Close(None)).await.unwrap();
            linger(socket).await;
        })
    });
    let (session, channel) = lease(stub).await;
    let mut stream = session.network_tunnel(channel, 22).await.unwrap();
    assert_eq!(stream.read().await.unwrap().unwrap(), b"hello");
    assert_eq!(stream.read().await.unwrap(), None);
    stream.write(b"reply").await.unwrap();
    stream.half_close().await.unwrap();
    let error = stream.write(b"more").await.unwrap_err();
    assert!(matches!(error, Error::InvalidRequest { .. }), "{error:?}");
    assert_eq!(stream.read().await.unwrap(), None);
}

#[tokio::test]
async fn a_clean_close_ends_the_stream_after_the_last_data() {
    let stub = script(|mut socket, _| {
        Box::pin(async move {
            text(&mut socket).await;
            event(&mut socket, json!({"type": "open"})).await;
            socket
                .send(Message::Binary(b"tail".to_vec().into()))
                .await
                .unwrap();
            event(&mut socket, json!({"type": "close"})).await;
            socket.send(Message::Close(None)).await.unwrap();
            linger(socket).await;
        })
    });
    let (session, channel) = lease(stub).await;
    let mut stream = session.network_tunnel(channel, 80).await.unwrap();
    assert_eq!(stream.read().await.unwrap().unwrap(), b"tail");
    assert_eq!(stream.read().await.unwrap(), None);
    let error = stream.write(b"late").await.unwrap_err();
    assert!(matches!(error, Error::Closed { .. }), "{error:?}");
}

#[tokio::test]
async fn a_close_without_a_close_event_is_an_error() {
    let stub = script(|mut socket, _| {
        Box::pin(async move {
            text(&mut socket).await;
            event(&mut socket, json!({"type": "open"})).await;
            socket
                .send(Message::Binary(b"x".to_vec().into()))
                .await
                .unwrap();
            socket.send(Message::Close(None)).await.unwrap();
            linger(socket).await;
        })
    });
    let (session, channel) = lease(stub).await;
    let mut stream = session.network_tunnel(channel, 80).await.unwrap();
    assert_eq!(stream.read().await.unwrap().unwrap(), b"x");
    let error = stream.read().await.unwrap_err();
    assert!(matches!(error, Error::Closed { code: None }), "{error:?}");
}

#[tokio::test]
async fn a_problem_frame_is_an_api_error_and_the_close_after_it_is_final() {
    let stub = script(|mut socket, _| {
        Box::pin(async move {
            text(&mut socket).await;
            event(&mut socket, json!({"type": "open"})).await;
            let problem = json!({
                "type": "about:blank", "title": "Lost", "status": 409,
                "code": "capability_channel_lost",
            });
            event(&mut socket, json!({"type": "problem", "problem": problem})).await;
            socket.send(Message::Close(None)).await.unwrap();
            linger(socket).await;
        })
    });
    let (session, channel) = lease(stub).await;
    let mut stream: NetworkStream = session.network_tunnel(channel, 80).await.unwrap();
    let Err(Error::Api(error)) = stream.read().await else {
        panic!("expected a problem");
    };
    assert_eq!(error.problem.code, ErrorCode::CapabilityChannelLost);
    let error = stream.read().await.unwrap_err();
    assert!(matches!(error, Error::Closed { .. }), "{error:?}");
}

#[tokio::test]
async fn a_forwarded_ticket_is_accepted_on_a_new_socket_or_rejected() {
    let stub = script(|mut socket, index| {
        Box::pin(async move {
            let open = text(&mut socket).await;
            if index == 0 {
                assert_eq!(
                    open["request"],
                    json!({"operation": "network.forward", "port": 9000})
                );
                event(&mut socket, json!({"type": "open"})).await;
                for ticket in [
                    "00000000-0000-4000-8000-000000000001",
                    "00000000-0000-4000-8000-000000000002",
                ] {
                    event(&mut socket, json!({"type": "incoming", "ticket": ticket})).await;
                }
                assert_eq!(
                    text(&mut socket).await,
                    json!({"type": "reject", "ticket": "00000000-0000-4000-8000-000000000002"})
                );
                assert_eq!(text(&mut socket).await, json!({"type": "close"}));
                event(&mut socket, json!({"type": "close"})).await;
                socket.send(Message::Close(None)).await.unwrap();
            } else {
                assert_eq!(
                    open["request"],
                    json!({"operation": "accept", "ticket": "00000000-0000-4000-8000-000000000001"})
                );
                event(&mut socket, json!({"type": "open"})).await;
                socket
                    .send(Message::Binary(b"from the guest".to_vec().into()))
                    .await
                    .unwrap();
                event(&mut socket, json!({"type": "close"})).await;
            }
            linger(socket).await;
        })
    });
    let (session, channel) = lease(stub).await;
    let mut listener = session.network_forward(channel, 9000).await.unwrap();
    let first = listener.next().await.unwrap().unwrap();
    let second = listener.next().await.unwrap().unwrap();
    assert_eq!(first.to_string(), "00000000-0000-4000-8000-000000000001");
    let mut stream = listener.accept(first).await.unwrap();
    assert_eq!(stream.read().await.unwrap().unwrap(), b"from the guest");
    assert_eq!(stream.read().await.unwrap(), None);
    listener.reject(second).await.unwrap();
    let ended = listener.close().await;
    assert!(ended.is_ok());
}

#[tokio::test]
async fn the_fifth_socket_of_a_lease_is_refused() {
    let stub = script(|mut socket, _| {
        Box::pin(async move {
            text(&mut socket).await;
            event(&mut socket, json!({"type": "open"})).await;
            linger(socket).await;
        })
    });
    let (session, channel) = lease(stub).await;
    let mut held = Vec::new();
    for _ in 0..4 {
        held.push(session.network_tunnel(channel, 80).await.unwrap());
    }
    let Err(Error::Api(error)) = session.network_tunnel(channel, 80).await else {
        panic!("expected a refusal");
    };
    assert_eq!(error.problem.code, ErrorCode::CapabilityBusy);
    assert_eq!(error.status, 429);
}

#[tokio::test]
async fn the_fake_api_scripts_a_network_stream() {
    let api = canaveral_sdk::testing::FakeApi::new();
    let ids = [Uuid::new_v4(); 4];
    let key = generate_credential(CredentialKind::LeaseKey).unwrap();
    let key = Credentials::lease_key(key.expose().to_owned()).unwrap();
    let session = api
        .client()
        .capability_session(ids[0], ids[1], ids[2], ids[3], key);
    let mut fake = api.accept_network();
    fake.open();
    fake.credit(8);
    fake.send_binary(b"hi".to_vec());
    fake.finished();
    let mut stream = session.network_tunnel(ids[0], 443).await.unwrap();
    assert_eq!(fake.receive().await.unwrap()["request"]["port"], 443);
    stream.write(b"abc").await.unwrap();
    assert_eq!(fake.receive_binary().await.unwrap(), b"abc");
    assert_eq!(stream.read().await.unwrap().unwrap(), b"hi");
    assert_eq!(stream.read().await.unwrap(), None);
}
