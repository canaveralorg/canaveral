//! Signing a recovery approval with the offline installation recovery key
//! (D124). This runs on the operator's machine and needs no connection: each
//! survivor verifies the signature against its own copy of the public key.

use super::{local, open_key_text, parse_key, Failure, PRIVATE_KEY_LINE};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use ed25519_dalek::Signer;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::BTreeSet, path::Path};
use uuid::Uuid;

/// Must equal the domain's `RECOVERY_APPROVAL_CONTEXT`; a test compares them.
const APPROVAL_CONTEXT: &[u8] = b"canaveral recovery approval v1\0";
/// Must equal the domain's `MAX_RECOVERY_APPROVAL_LIFETIME_SECS`.
const MAX_LIFETIME_MINUTES: u64 = 60;
/// The survivor accepts at most this many bytes, including the final newline.
const APPROVAL_LIMIT: usize = 64 * 1024;
const MANIFEST_LIMIT: u64 = 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Position {
    pub term: u64,
    pub leader: Uuid,
    pub index: u64,
}

/// What the recovery node shows the operator: the stable roster it froze,
/// the candidate and the machines the operator states are down.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Manifest {
    pub installation_id: Uuid,
    pub epoch: u64,
    pub candidate: Uuid,
    pub activation: Position,
    pub voters: BTreeSet<Uuid>,
    pub lost: BTreeSet<Uuid>,
    #[serde(default)]
    pub lost_hosts: BTreeSet<Uuid>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Approval {
    pub installation_id: Uuid,
    pub epoch: u64,
    pub new_epoch: u64,
    pub candidate: Uuid,
    pub activation: Position,
    pub voters: BTreeSet<Uuid>,
    pub lost: BTreeSet<Uuid>,
    pub lost_hosts: BTreeSet<Uuid>,
    pub created_at: u64,
    pub expires_at: u64,
    pub nonce: Uuid,
}

/// The canonical bytes survivors verify: the context, fixed-width big-endian
/// integers and length-prefixed sorted node lists.
pub(super) fn approval_message(approval: &Approval) -> Vec<u8> {
    let mut message = APPROVAL_CONTEXT.to_vec();
    message.extend_from_slice(approval.installation_id.as_bytes());
    message.extend_from_slice(&approval.epoch.to_be_bytes());
    message.extend_from_slice(&approval.new_epoch.to_be_bytes());
    message.extend_from_slice(approval.candidate.as_bytes());
    message.extend_from_slice(&approval.activation.term.to_be_bytes());
    message.extend_from_slice(approval.activation.leader.as_bytes());
    message.extend_from_slice(&approval.activation.index.to_be_bytes());
    for list in [&approval.voters, &approval.lost, &approval.lost_hosts] {
        message.extend_from_slice(&(list.len() as u64).to_be_bytes());
        for node in list {
            message.extend_from_slice(node.as_bytes());
        }
    }
    message.extend_from_slice(&approval.created_at.to_be_bytes());
    message.extend_from_slice(&approval.expires_at.to_be_bytes());
    message.extend_from_slice(approval.nonce.as_bytes());
    message
}

/// Refuse a manifest no survivor could accept, before anything is signed.
fn check(manifest: &Manifest) -> Result<(), Failure> {
    let nodes = manifest
        .voters
        .iter()
        .chain(&manifest.lost_hosts)
        .chain([&manifest.candidate, &manifest.activation.leader]);
    if manifest.installation_id.is_nil() || nodes.into_iter().any(Uuid::is_nil) {
        return Err(local("the recovery manifest names a nil ID"));
    }
    if !manifest.voters.contains(&manifest.candidate) || manifest.lost.contains(&manifest.candidate)
    {
        return Err(local(
            "the recovery candidate must be a surviving voter of the manifest",
        ));
    }
    if !manifest.lost.is_subset(&manifest.voters)
        || !manifest.lost_hosts.is_disjoint(&manifest.voters)
    {
        return Err(local(
            "lost voters must be voters, and lost hosts must not be voters",
        ));
    }
    match (manifest.voters.len(), manifest.lost.len()) {
        (2, 1) | (4, 2) => Ok(()),
        (3, 2) => Err(local(
            "recovery after losing two of three control nodes is refused: the survivor may lack an acknowledged write",
        )),
        _ => Err(local(
            "recovery by approval needs one survivor of two control nodes or two of four",
        )),
    }
}

/// Signs `manifest` with the private key in `key_file` and returns the
/// signed approval for the operator to hand to each survivor.
pub(super) fn approve(
    key_file: &Path,
    manifest: &Path,
    expires_in_minutes: u64,
) -> Result<Value, Failure> {
    if !(1..=MAX_LIFETIME_MINUTES).contains(&expires_in_minutes) {
        return Err(local("--expires-in-minutes must be from 1 to 60"));
    }
    let manifest = read_manifest(manifest)?;
    check(&manifest)?;
    let text = open_key_text(key_file, false)?;
    let key = parse_key(&text)?;
    if key_installation(&text).is_some_and(|id| id != manifest.installation_id) {
        return Err(local(
            "the recovery key file belongs to another installation",
        ));
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| local("the system clock is before 1970"))?
        .as_secs();
    let approval = Approval {
        installation_id: manifest.installation_id,
        epoch: manifest.epoch,
        new_epoch: manifest
            .epoch
            .checked_add(1)
            .ok_or_else(|| local("the manifest's epoch cannot be followed"))?,
        candidate: manifest.candidate,
        activation: manifest.activation,
        voters: manifest.voters,
        lost: manifest.lost,
        lost_hosts: manifest.lost_hosts,
        created_at: now,
        expires_at: now + expires_in_minutes * 60,
        nonce: Uuid::new_v4(),
    };
    let signature = key.sign(&approval_message(&approval)).to_bytes();
    drop(key);
    let signed = json!({
        "approval": approval,
        "signature": URL_SAFE_NO_PAD.encode(signature),
    });
    // Both output modes must be readable by a survivor. The default pretty
    // form is larger than compact JSON, particularly for long host lists.
    let bytes = serde_json::to_vec_pretty(&signed).expect("JSON value");
    if bytes.len() >= APPROVAL_LIMIT {
        return Err(local(
            "the signed recovery approval exceeds the 64 KiB limit",
        ));
    }
    eprintln!(
        "Signed recovery approval {} for candidate {}. It expires in {expires_in_minutes} minutes.\n\
         Every machine listed as lost must really be powered off or disconnected. If one is still \
         running and only unreachable, it and the recovered cluster may both run the same workload \
         until they reconnect.",
        approval.nonce, approval.candidate,
    );
    Ok(signed)
}

fn read_manifest(path: &Path) -> Result<Manifest, Failure> {
    use std::io::Read;
    let file =
        std::fs::File::open(path).map_err(|_| local("could not read the recovery manifest"))?;
    let mut text = String::new();
    file.take(MANIFEST_LIMIT + 1)
        .read_to_string(&mut text)
        .map_err(|_| local("could not read the recovery manifest"))?;
    if text.len() as u64 > MANIFEST_LIMIT {
        return Err(local("the recovery manifest is too large"));
    }
    serde_json::from_str(&text).map_err(|_| local("the recovery manifest is not valid"))
}

/// The `installation:` label a key file written by `create` carries.
fn key_installation(text: &str) -> Option<Uuid> {
    text.lines()
        .take_while(|line| !line.starts_with(PRIVATE_KEY_LINE))
        .find_map(|line| line.strip_prefix("installation:"))
        .and_then(|id| id.trim().parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;

    fn manifest() -> Value {
        json!({
            "installationId": Uuid::from_u128(10),
            "epoch": 1,
            "candidate": Uuid::from_u128(1),
            "activation": { "term": 2, "leader": Uuid::from_u128(1), "index": 4 },
            "voters": ([1, 2, 3, 4].map(Uuid::from_u128)),
            "lost": ([3, 4].map(Uuid::from_u128)),
            "lostHosts": [Uuid::from_u128(9)],
        })
    }

    struct Files {
        _directory: tempfile::TempDir,
        key: std::path::PathBuf,
        manifest: std::path::PathBuf,
    }

    fn files(key: &SigningKey, installation: Uuid, manifest: &Value) -> Files {
        let directory = tempfile::tempdir().unwrap();
        let key_path = directory.path().join("key.txt");
        std::fs::write(
            &key_path,
            format!(
                "installation: {installation}\nfingerprint: {}\n{PRIVATE_KEY_LINE}{}\n",
                super::super::fingerprint(&key.verifying_key().to_bytes()),
                URL_SAFE_NO_PAD.encode(key.to_bytes())
            ),
        )
        .unwrap();
        let manifest_path = directory.path().join("manifest.json");
        std::fs::write(&manifest_path, manifest.to_string()).unwrap();
        Files {
            _directory: directory,
            key: key_path,
            manifest: manifest_path,
        }
    }

    #[test]
    fn approval_bytes_match_the_survivors() {
        assert_eq!(
            APPROVAL_LIMIT,
            canaveral_domain::MAX_RECOVERY_APPROVAL_BYTES
        );
        assert_eq!(
            APPROVAL_CONTEXT,
            canaveral_domain::RECOVERY_APPROVAL_CONTEXT
        );
        assert_eq!(
            MAX_LIFETIME_MINUTES * 60,
            canaveral_domain::MAX_RECOVERY_APPROVAL_LIFETIME_SECS
        );
        let approval = Approval {
            installation_id: Uuid::from_u128(10),
            epoch: 1,
            new_epoch: 2,
            candidate: Uuid::from_u128(1),
            activation: Position {
                term: 2,
                leader: Uuid::from_u128(1),
                index: 4,
            },
            voters: [1, 2, 3, 4].map(Uuid::from_u128).into(),
            lost: [3, 4].map(Uuid::from_u128).into(),
            lost_hosts: [Uuid::from_u128(9)].into(),
            created_at: 1_000,
            expires_at: 1_900,
            nonce: Uuid::from_u128(42),
        };
        let domain: canaveral_domain::RecoveryApproval =
            serde_json::from_value(serde_json::to_value(&approval).unwrap()).unwrap();
        assert_eq!(
            approval_message(&approval),
            canaveral_domain::approval_message(&domain)
        );
    }

    #[cfg(unix)]
    #[test]
    fn approve_signs_the_manifest_for_every_survivor_to_verify() {
        let key = SigningKey::from_bytes(&[5; 32]);
        let files = files(&key, Uuid::from_u128(10), &manifest());
        let before = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let output = approve(&files.key, &files.manifest, 20).unwrap();
        let signed: canaveral_domain::SignedRecoveryApproval =
            serde_json::from_value(output.clone()).unwrap();
        let public = key.verifying_key().to_bytes();
        assert!(canaveral_domain::verify_approval(&public, &signed));
        let approval = &signed.approval;
        assert_eq!(
            (approval.epoch, approval.new_epoch, approval.candidate),
            (1, 2, Uuid::from_u128(1))
        );
        assert_eq!(approval.lost_hosts, [Uuid::from_u128(9)].into());
        assert!(approval.created_at >= before);
        assert_eq!(approval.expires_at - approval.created_at, 20 * 60);
        assert_eq!(
            approval.window(approval.created_at),
            canaveral_domain::ApprovalWindow::Valid
        );
        assert!(!approval.nonce.is_nil());
        // Each approval is fresh, and no private key material is output.
        let again: canaveral_domain::SignedRecoveryApproval =
            serde_json::from_value(approve(&files.key, &files.manifest, 20).unwrap()).unwrap();
        assert_ne!(again.approval.nonce, approval.nonce);
        let private = URL_SAFE_NO_PAD.encode(key.to_bytes());
        assert!(!output.to_string().contains(&private));
        let other = SigningKey::from_bytes(&[6; 32]).verifying_key().to_bytes();
        assert!(!canaveral_domain::verify_approval(&other, &signed));
    }

    #[cfg(unix)]
    #[test]
    fn approve_bounds_the_printed_document_for_survivors() {
        let key = SigningKey::from_bytes(&[5; 32]);
        let mut input = manifest();
        // The compact manifest fits but its indented approval would not.
        input["lostHosts"] = json!((10..1510).map(Uuid::from_u128).collect::<Vec<_>>());
        assert!(input.to_string().len() < APPROVAL_LIMIT);
        let large = files(&key, Uuid::from_u128(10), &input);
        assert!(matches!(
            approve(&large.key, &large.manifest, 15),
            Err(Failure::Local(message)) if message.contains("64 KiB")
        ));
        input["lostHosts"].as_array_mut().unwrap().truncate(1300);
        let smaller = files(&key, Uuid::from_u128(10), &input);
        let value = approve(&smaller.key, &smaller.manifest, 15).unwrap();
        let printed = format!("{value:#}\n");
        canaveral_domain::SignedRecoveryApproval::from_json(printed.as_bytes()).unwrap();
    }

    #[cfg(not(unix))]
    #[test]
    fn approve_is_refused_off_unix() {
        let key = SigningKey::from_bytes(&[5; 32]);
        let input = files(&key, Uuid::from_u128(10), &manifest());
        assert!(matches!(
            approve(&input.key, &input.manifest, 15),
            Err(Failure::Local(message)) if message.contains("only on Unix")
        ));
    }

    #[cfg(unix)]
    #[test]
    fn approve_refuses_what_no_survivor_would_accept() {
        let key = SigningKey::from_bytes(&[5; 32]);
        let ok = files(&key, Uuid::from_u128(10), &manifest());
        for minutes in [0, 61] {
            assert!(approve(&ok.key, &ok.manifest, minutes).is_err());
        }
        let foreign = files(&key, Uuid::from_u128(11), &manifest());
        assert!(approve(&foreign.key, &foreign.manifest, 15).is_err());
        let edits: [fn(&mut Value); 8] = [
            |m| m["extra"] = json!(1),
            |m| m["candidate"] = json!(Uuid::from_u128(3)),
            |m| m["candidate"] = json!(Uuid::from_u128(7)),
            |m| m["lost"] = json!(([3, 5]).map(Uuid::from_u128)),
            |m| m["lostHosts"] = json!([Uuid::from_u128(2)]),
            |m| m["installationId"] = json!(Uuid::nil()),
            |m| {
                m["voters"] = json!(([1, 2, 3]).map(Uuid::from_u128));
                m["lost"] = json!(([2, 3]).map(Uuid::from_u128));
            },
            |m| m["epoch"] = json!(u64::MAX),
        ];
        for edit in edits {
            let mut changed = manifest();
            edit(&mut changed);
            let refused = files(&key, Uuid::from_u128(10), &changed);
            assert!(
                approve(&refused.key, &refused.manifest, 15).is_err(),
                "{changed}"
            );
        }
        #[cfg(unix)]
        {
            let link = ok.key.with_file_name("link.txt");
            std::os::unix::fs::symlink(&ok.key, &link).unwrap();
            assert!(approve(&link, &ok.manifest, 15).is_err());
        }
        assert!(approve(&ok.key, &ok.manifest, 15).is_ok());
    }
}
