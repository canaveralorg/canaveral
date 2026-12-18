//! The installation recovery key lifecycle through a real store (D124).

use super::*;
use canaveral_domain::{recovery_key_fingerprint, rotation_message, RecoveryKeyStatus};
use ed25519_dalek::{Signer, SigningKey};

/// A deterministic test key pair. Real keys come from the operator's CLI.
pub(crate) fn key_pair(seed: u8) -> SigningKey {
    SigningKey::from_bytes(&[seed; 32])
}

pub(crate) fn register(seq: u64, key: &SigningKey) -> Command {
    command(
        operator(),
        seq,
        None,
        Mutation::RegisterRecoveryKey {
            public_key: key.verifying_key().to_bytes(),
        },
    )
}

pub(crate) fn rotate(
    seq: u64,
    revision: u64,
    signer: &SigningKey,
    installation: Uuid,
    nonce: Uuid,
    next: &SigningKey,
) -> Command {
    let public_key = next.verifying_key().to_bytes();
    let signature = signer
        .sign(&rotation_message(installation, nonce, &public_key))
        .to_bytes();
    command(
        operator(),
        seq,
        Some(revision),
        Mutation::RotateRecoveryKey {
            public_key,
            nonce,
            signature,
        },
    )
}

fn rejected(code: ErrorCode) -> Outcome {
    Applied::Rejected(code).into()
}

/// Accepted. The test checks the revision through the local copy.
fn recorded(revision: u64) -> Outcome {
    assert!(revision > 0);
    Applied::Empty.into()
}

async fn status(store: &SqliteStore) -> Result<RecoveryKeyStatus, ErrorCode> {
    match store
        .read(Query {
            actor: operator(),
            at: AT,
            kind: QueryKind::RecoveryKey,
        })
        .await
        .unwrap()
    {
        Ok(Versioned {
            value: View::RecoveryKey(status),
            ..
        }) => Ok(status),
        Ok(other) => panic!("unexpected recovery key view {other:?}"),
        Err(code) => Err(code),
    }
}

async fn mirrored(store: &SqliteStore) -> Option<([u8; 32], u64)> {
    store
        .database
        .run(|handle| crate::recovery::local_public_key(&handle.connection))
        .await
        .unwrap()
        .map(|key| (key.public_key, key.revision))
}

/// Every encoding of the private key bytes the CLI could have sent: raw,
/// hex and base64 in both alphabets.
pub(crate) fn private_encodings(key: &SigningKey) -> Vec<Vec<u8>> {
    use base64::Engine as _;
    let secret = key.to_bytes();
    let hex: String = secret.iter().map(|byte| format!("{byte:02x}")).collect();
    vec![
        secret.to_vec(),
        hex.into_bytes(),
        base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(secret)
            .into_bytes(),
        base64::engine::general_purpose::STANDARD
            .encode(secret)
            .into_bytes(),
        // serde_json writes byte arrays as decimal lists.
        serde_json::to_vec(&secret).unwrap(),
    ]
}

/// Fails if any file under `directory` contains any private encoding.
pub(crate) fn assert_no_private_material(directory: &Path, keys: &[&SigningKey]) {
    let needles: Vec<_> = keys.iter().flat_map(|key| private_encodings(key)).collect();
    let mut scanned = 0;
    let mut stack = vec![directory.to_owned()];
    while let Some(path) = stack.pop() {
        if path.is_dir() {
            stack.extend(
                std::fs::read_dir(&path)
                    .unwrap()
                    .map(|entry| entry.unwrap().path()),
            );
            continue;
        }
        let bytes = std::fs::read(&path).unwrap();
        scanned += 1;
        for needle in &needles {
            assert!(
                !bytes
                    .windows(needle.len())
                    .any(|window| window == needle.as_slice()),
                "{} holds private recovery key material",
                path.display()
            );
        }
    }
    assert!(scanned > 0, "nothing to scan in {}", directory.display());
}

#[tokio::test]
async fn recovery_key_registers_once_and_rotates_only_with_a_fresh_signed_nonce() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("store.db");
    let store = create(&path).await;
    bootstrap(&store).await;
    let View::Resource(Resource::Installation(installation)) =
        read_installation(&store).await.value
    else {
        panic!("no installation");
    };
    let (first, second, third) = (key_pair(1), key_pair(2), key_pair(3));

    // Until a key is registered there is nothing to show, rotate or recover with.
    assert_eq!(status(&store).await, Err(ErrorCode::NotFound));
    assert_eq!(mirrored(&store).await, None);
    assert_eq!(
        store
            .propose(rotate(
                10,
                1,
                &first,
                installation.id,
                Uuid::from_u128(1),
                &second
            ))
            .await
            .unwrap(),
        rejected(ErrorCode::NotFound)
    );

    // An invalid point is refused, then the first key registers once.
    let weak = command(
        operator(),
        11,
        None,
        Mutation::RegisterRecoveryKey {
            public_key: [0; 32],
        },
    );
    assert_eq!(
        store.propose(weak).await.unwrap(),
        rejected(ErrorCode::InvalidRequest)
    );
    assert_eq!(
        store.propose(register(12, &first)).await.unwrap(),
        recorded(1)
    );
    let first_public = first.verifying_key().to_bytes();
    assert_eq!(mirrored(&store).await, Some((first_public, 1)));
    assert_eq!(
        status(&store).await.unwrap().fingerprint,
        recovery_key_fingerprint(&first_public)
    );
    assert_eq!(
        store.propose(register(13, &second)).await.unwrap(),
        rejected(ErrorCode::AlreadyExists)
    );
    assert_eq!(mirrored(&store).await, Some((first_public, 1)));

    // The current key signs the new key, this installation and a nonce.
    let nonce = Uuid::from_u128(77);
    let rotation = rotate(14, 1, &first, installation.id, nonce, &second);
    assert_eq!(store.propose(rotation.clone()).await.unwrap(), recorded(2));
    let second_public = second.verifying_key().to_bytes();
    assert_eq!(mirrored(&store).await, Some((second_public, 2)));
    let shown = status(&store).await.unwrap();
    assert_eq!(
        (shown.fingerprint.as_str(), shown.revision),
        (recovery_key_fingerprint(&second_public).as_str(), 2)
    );

    // Spent nonces are durable: reopen the store before replaying one.
    store.shutdown().await.unwrap();
    let store = open(&path).await;
    assert_eq!(mirrored(&store).await, Some((second_public, 2)));

    // A replay under a new operation ID names a spent nonce, even when the
    // current key signs it.
    let mut replay = rotation;
    let Command::V2(inner) = &mut replay;
    inner.operation.as_mut().unwrap().id = Uuid::from_u128(15);
    assert_eq!(
        store.propose(replay).await.unwrap(),
        rejected(ErrorCode::RecoveryKeyNonceUsed)
    );
    assert_eq!(
        store
            .propose(rotate(16, 2, &second, installation.id, nonce, &third))
            .await
            .unwrap(),
        rejected(ErrorCode::RecoveryKeyNonceUsed)
    );
    // The retired key, another installation and a forged signature all fail.
    let fresh = Uuid::from_u128(78);
    assert_eq!(
        store
            .propose(rotate(17, 2, &first, installation.id, fresh, &third))
            .await
            .unwrap(),
        rejected(ErrorCode::RecoveryKeySignatureInvalid)
    );
    assert_eq!(
        store
            .propose(rotate(18, 2, &second, Uuid::from_u128(999), fresh, &third))
            .await
            .unwrap(),
        rejected(ErrorCode::RecoveryKeySignatureInvalid)
    );
    let mut forged = rotate(19, 2, &second, installation.id, fresh, &third);
    let Command::V2(inner) = &mut forged;
    let Mutation::RotateRecoveryKey { signature, .. } = &mut inner.mutation else {
        unreachable!()
    };
    signature[5] ^= 0x10;
    assert_eq!(
        store.propose(forged).await.unwrap(),
        rejected(ErrorCode::RecoveryKeySignatureInvalid)
    );
    assert_eq!(mirrored(&store).await, Some((second_public, 2)));
    // A rotation names the revision it read; a stale or missing one fails.
    let stale = rotate(21, 1, &second, installation.id, fresh, &third);
    assert_eq!(
        store.propose(stale).await.unwrap(),
        rejected(ErrorCode::VersionConflict)
    );
    let mut unversioned = rotate(22, 2, &second, installation.id, fresh, &third);
    let Command::V2(inner) = &mut unversioned;
    inner.if_match = None;
    assert_eq!(
        store.propose(unversioned).await.unwrap(),
        rejected(ErrorCode::PreconditionRequired)
    );
    // The refused nonce is still unused, so the correct signature succeeds.
    assert_eq!(
        store
            .propose(rotate(20, 2, &second, installation.id, fresh, &third))
            .await
            .unwrap(),
        recorded(3)
    );

    store.shutdown().await.unwrap();

    // The stopped store keeps the local copy. Replicated stores read it
    // through `recovery::local_recovery_key`, as the follower test shows.
    let local = crate::recovery::local_public_key(&Connection::open(&path).unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(
        (local.public_key, local.revision),
        (third.verifying_key().to_bytes(), 3)
    );
    assert_no_private_material(directory.path(), &[&first, &second, &third]);
}

#[tokio::test]
async fn operators_alone_manage_the_recovery_key() {
    let directory = tempdir().unwrap();
    let store = create(&directory.path().join("store.db")).await;
    bootstrap(&store).await;
    let mut anonymous = register(30, &key_pair(4));
    let Command::V2(inner) = &mut anonymous;
    inner.actor = Actor::Anonymous;
    assert!(matches!(
        store.propose(anonymous).await.unwrap(),
        Outcome::V1(Applied::Rejected(
            ErrorCode::Unauthenticated | ErrorCode::Forbidden
        ))
    ));
    assert_eq!(
        store
            .database
            .run(|handle| crate::recovery::local_public_key(&handle.connection))
            .await
            .unwrap(),
        None
    );
}
