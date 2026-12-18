//! The installation recovery key routes (D124).

use super::*;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use ed25519_dalek::{Signer, SigningKey};

const PATH: &str = "/installation/recovery-key";

fn public(key: &SigningKey) -> String {
    URL_SAFE_NO_PAD.encode(key.verifying_key().to_bytes())
}

fn rotation(signer: &SigningKey, installation: Uuid, nonce: Uuid, next: &SigningKey) -> Value {
    let message =
        canaveral_domain::rotation_message(installation, nonce, &next.verifying_key().to_bytes());
    json!({
        "publicKey": public(next),
        "nonce": nonce,
        "signature": URL_SAFE_NO_PAD.encode(signer.sign(&message).to_bytes()),
    })
}

#[tokio::test]
async fn recovery_key_routes_register_show_and_rotate_for_operators_only() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let operator = f.auth("operator");
    let installation: Uuid = server
        .send(Method::GET, "/installation", operator, None, None)
        .await
        .json()["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let (first, second, third) = (
        SigningKey::from_bytes(&[21; 32]),
        SigningKey::from_bytes(&[22; 32]),
        SigningKey::from_bytes(&[23; 32]),
    );

    server
        .send(Method::GET, PATH, operator, None, None)
        .await
        .code(ErrorCode::NotFound);
    for actor in ["unauthenticated", "organisation_owner", "member"] {
        let reply = server
            .send(
                Method::PUT,
                PATH,
                f.auth(actor),
                Some(json!({"publicKey": public(&first)})),
                None,
            )
            .await;
        assert!(reply.status >= 400, "{actor} registered a recovery key");
    }
    // Malformed keys, unknown fields and private-looking extras are refused.
    for body in [
        json!({"publicKey": "short"}),
        json!({"publicKey": public(&first), "privateKey": public(&first)}),
        json!({"publicKey": URL_SAFE_NO_PAD.encode([0u8; 32])}),
    ] {
        let reply = server
            .send(Method::PUT, PATH, operator, Some(body), None)
            .await;
        assert_eq!(reply.status, 400);
    }
    server
        .send(
            Method::PUT,
            PATH,
            operator,
            Some(json!({"publicKey": public(&first)})),
            None,
        )
        .await
        .assert_status(204);
    server
        .send(
            Method::PUT,
            PATH,
            operator,
            Some(json!({"publicKey": public(&second)})),
            None,
        )
        .await
        .code(ErrorCode::AlreadyExists);
    let shown = server.send(Method::GET, PATH, operator, None, None).await;
    shown.assert_status(200);
    assert_eq!(
        shown.json(),
        json!({
            "fingerprint": canaveral_domain::recovery_key_fingerprint(&first.verifying_key().to_bytes()),
            "revision": 1,
            "registeredAt": shown.json()["registeredAt"],
        })
    );
    server
        .send(Method::GET, PATH, f.auth("organisation_owner"), None, None)
        .await
        .code(ErrorCode::Forbidden);

    let nonce = Uuid::new_v4();
    let body = rotation(&first, installation, nonce, &second);
    server
        .send(Method::PATCH, PATH, operator, Some(body.clone()), None)
        .await
        .code(ErrorCode::PreconditionRequired);
    server
        .send(Method::PATCH, PATH, operator, Some(body.clone()), Some(2))
        .await
        .code(ErrorCode::VersionConflict);
    server
        .send(Method::PATCH, PATH, operator, Some(body.clone()), Some(1))
        .await
        .assert_status(204);
    // The same body under a new Operation-Id is a replay.
    server
        .send(Method::PATCH, PATH, operator, Some(body), Some(1))
        .await
        .code(ErrorCode::RecoveryKeyNonceUsed);
    for refused in [
        rotation(&first, installation, Uuid::new_v4(), &third),
        rotation(&second, Uuid::new_v4(), Uuid::new_v4(), &third),
    ] {
        server
            .send(Method::PATCH, PATH, operator, Some(refused), Some(2))
            .await
            .code(ErrorCode::RecoveryKeySignatureInvalid);
    }
    let shown = server
        .send(Method::GET, PATH, operator, None, None)
        .await
        .json();
    assert_eq!(shown["revision"], 2);
    assert_eq!(
        shown["fingerprint"],
        canaveral_domain::recovery_key_fingerprint(&second.verifying_key().to_bytes())
    );
    server.stop().await;
}
