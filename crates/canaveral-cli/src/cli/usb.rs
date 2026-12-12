use super::{secret, Failure, Output};
use crate::local;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use clap::Args;
use reqwest::{redirect::Policy, tls::TlsInfo, Certificate, Client, ClientBuilder, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{fmt::Write, net::SocketAddrV4, path::PathBuf, time::Duration};

const HOST: &str = "usb.canaveral.invalid";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const POLL_INTERVAL: Duration = Duration::from_secs(2);
const POLL_LIMIT: Duration = Duration::from_secs(30 * 60);
const LOCAL_CONFIRM: &str =
    "Confirm the disk erase and installation on the target machine's local console.";

#[derive(Args)]
pub(super) struct Options {
    #[arg(value_name = "IPv4:port")]
    address: SocketAddrV4,
    /// Read the pairing code from a user-only file.
    #[arg(long, value_name = "PATH")]
    pairing_file: Option<PathBuf>,
    /// Request installation to this exact disk ID and wait for the result.
    #[arg(long, value_name = "ID")]
    disk: Option<String>,
}

struct Pairing {
    pin: [u8; 12],
    bearer: String,
}

impl Pairing {
    fn parse(code: &str) -> Result<Self, Failure> {
        let invalid = || local("expected a 32-character USB pairing code from the local console");
        if code.len() != 32 {
            return Err(invalid());
        }
        let mut bytes = [0; 24];
        URL_SAFE_NO_PAD
            .decode_slice(code, &mut bytes)
            .map_err(|_| invalid())?;
        let (pin, bearer) = bytes.split_at(12);
        Ok(Self {
            pin: pin.try_into().expect("12-byte certificate pin"),
            bearer: URL_SAFE_NO_PAD.encode(bearer),
        })
    }

    fn verify_leaf(&self, leaf: &[u8]) -> Result<(), Failure> {
        let fingerprint = Sha256::digest(leaf);
        if fingerprint[..self.pin.len()] != self.pin {
            return Err(local(
                "USB installer certificate does not match the pairing code",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum State {
    Ready,
    Confirm,
    Writing,
    Complete,
    Failed,
    Cancelled,
}

impl State {
    fn label(self) -> &'static str {
        match self {
            Self::Ready => "Ready",
            Self::Confirm => "Waiting for local confirmation",
            Self::Writing => "Writing to disk",
            Self::Complete => {
                "Disk verified. Power off, remove the USB drive and boot the installed disk."
            }
            Self::Failed => "Installation failed",
            Self::Cancelled => "Installation cancelled",
        }
    }

    fn report_progress(self) {
        eprintln!("{}", self.label());
        if self == Self::Confirm {
            eprintln!("{LOCAL_CONFIRM}");
        }
    }
}

#[derive(Deserialize, Serialize)]
struct Disk {
    id: String,
    model: String,
    serial: String,
    bytes: u64,
}

#[derive(Deserialize, Serialize)]
struct Status {
    state: State,
    disks: Vec<Disk>,
    disk: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
enum Action {
    Start,
    Wait,
    Done,
}

impl Status {
    fn action_for(&self, disk: &str) -> Result<Action, Failure> {
        if self.state == State::Ready {
            return if self.disks.iter().any(|entry| entry.id == disk) {
                Ok(Action::Start)
            } else {
                Err(local(
                    "disk ID is absent from the current USB installer status",
                ))
            };
        }
        if self.disk.as_deref() != Some(disk) {
            return Err(local("USB installer status refers to a different disk"));
        }
        match self.state {
            State::Confirm | State::Writing => Ok(Action::Wait),
            State::Complete => Ok(Action::Done),
            State::Failed | State::Cancelled => Err(local(self.state.label())),
            State::Ready => unreachable!(),
        }
    }

    fn redact(&mut self, bearer: &str) {
        for field in self
            .disks
            .iter_mut()
            .flat_map(|disk| [&mut disk.id, &mut disk.model, &mut disk.serial])
            .chain(self.disk.iter_mut())
        {
            if field.contains(bearer) {
                *field = field.replace(bearer, "[redacted]");
            }
        }
    }

    fn print(&self, output: Output) {
        if matches!(output, Output::Json) {
            let json = serde_json::to_string(self).expect("USB installer status is serializable");
            println!("{}", escape_json(&json));
            return;
        }
        println!("{}", self.state.label());
        if let Some(disk) = &self.disk {
            println!("Selected disk {disk:?}");
        }
        for disk in &self.disks {
            println!(
                "  {:?}  model {:?}  serial {:?}  {} bytes",
                disk.id, disk.model, disk.serial, disk.bytes
            );
        }
        match self.state {
            State::Ready if self.disks.is_empty() => println!("No installation disks available."),
            State::Ready => {
                println!("Run this command again with --disk ID to request installation.")
            }
            State::Confirm => println!("{LOCAL_CONFIRM}"),
            State::Writing => {
                println!("Run this command again with the same --disk ID to follow progress.")
            }
            State::Complete | State::Failed | State::Cancelled => {}
        }
    }
}

// Keep JSON safe to print on a terminal while preserving the original values for parsers.
fn escape_json(json: &str) -> String {
    let mut escaped = String::new();
    for ch in json.chars() {
        if ch.is_ascii() && !ch.is_ascii_control() {
            escaped.push(ch);
        } else {
            for unit in ch.encode_utf16(&mut [0; 2]) {
                write!(escaped, "\\u{unit:04x}").expect("writing to a String");
            }
        }
    }
    escaped
}

struct Installer {
    client: Client,
    base: String,
    bearer: String,
}

fn client_builder(address: SocketAddrV4) -> ClientBuilder {
    Client::builder()
        .use_rustls_tls()
        .https_only(true)
        .tls_built_in_root_certs(false)
        .resolve(HOST, address.into())
        .no_proxy()
        .redirect(Policy::none())
        .retry(reqwest::retry::never())
        .http1_only()
        .pool_max_idle_per_host(0)
        .timeout(REQUEST_TIMEOUT)
}

async fn probe_leaf(address: SocketAddrV4, base: &str) -> Result<Vec<u8>, Failure> {
    // This client exists only for the credential-free certificate probe.
    let response = client_builder(address)
        .danger_accept_invalid_certs(true)
        .tls_info(true)
        .build()
        .map_err(|_| local("could not initialize USB installer identity probe"))?
        .get(format!("{base}/identity"))
        .send()
        .await
        .map_err(|_| local("could not reach the USB installer identity endpoint"))?;
    if !response.status().is_success() {
        return Err(local("USB installer identity probe was refused"));
    }
    response
        .extensions()
        .get::<TlsInfo>()
        .and_then(TlsInfo::peer_certificate)
        .map(|der| der.to_vec())
        .ok_or_else(|| local("USB installer did not present a TLS certificate"))
}

impl Installer {
    async fn pair(address: SocketAddrV4, pairing: Pairing) -> Result<Self, Failure> {
        let base = format!("https://{HOST}:{}/usb/v1", address.port());
        let leaf = probe_leaf(address, &base).await?;
        pairing.verify_leaf(&leaf)?;
        let root = Certificate::from_der(&leaf)
            .map_err(|_| local("USB installer presented an invalid TLS certificate"))?;
        let client = client_builder(address)
            .add_root_certificate(root)
            .build()
            .map_err(|_| local("could not trust the paired USB installer certificate"))?;
        Ok(Self {
            client,
            base,
            bearer: pairing.bearer,
        })
    }

    async fn status(&self) -> Result<Status, Failure> {
        let response = self
            .client
            .get(format!("{}/status", self.base))
            .bearer_auth(&self.bearer)
            .send()
            .await
            .map_err(|_| Failure::Network)?;
        match response.status() {
            StatusCode::OK => {
                let body = response.bytes().await.map_err(|_| Failure::Network)?;
                serde_json::from_slice(&body)
                    .map_err(|_| local("USB installer returned invalid status data"))
            }
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                Err(local("USB installer rejected the pairing credential"))
            }
            code if code.is_server_error() => Err(Failure::Network),
            _ => Err(local("USB installer refused the status request")),
        }
    }

    async fn request_install(&self, disk: &str) -> Result<(), Failure> {
        let response = self
            .client
            .post(format!("{}/install", self.base))
            .bearer_auth(&self.bearer)
            .json(&json!({"disk": disk}))
            .send()
            .await
            .map_err(|_| {
                local("USB install request outcome is unknown. Reconnect with the same --disk ID to check progress.")
            })?;
        if response.status() != StatusCode::ACCEPTED {
            return Err(local("USB installer did not acknowledge the install request. Reconnect with the same --disk ID to check progress."));
        }
        Ok(())
    }

    async fn poll(&self, disk: &str, mut previous: State) -> Result<Status, Failure> {
        let mut unavailable = false;
        loop {
            tokio::time::sleep(POLL_INTERVAL).await;
            let status = match self.status().await {
                Ok(status) => status,
                Err(Failure::Network) => {
                    if !unavailable {
                        eprintln!("USB installer status is temporarily unavailable. Waiting to reconnect.");
                    }
                    unavailable = true;
                    continue;
                }
                Err(error) => return Err(error),
            };
            if status.state == State::Ready {
                return Err(local("USB installer returned to ready while an install was pending. Check the target machine's local console."));
            }
            match status.action_for(disk)? {
                Action::Wait => {
                    if unavailable || status.state != previous {
                        status.state.report_progress();
                    }
                    previous = status.state;
                    unavailable = false;
                }
                Action::Done => return Ok(status),
                Action::Start => unreachable!(),
            }
        }
    }
}

impl Options {
    pub(super) async fn run(self, output: Output) -> Result<(), Failure> {
        if self.address.port() == 0 || self.address.ip().is_unspecified() {
            return Err(local(
                "specify the target machine's IPv4 address and a nonzero port",
            ));
        }
        let pairing = Pairing::parse(&secret(self.pairing_file.as_deref(), "USB pairing code: ")?)?;
        let installer = Installer::pair(self.address, pairing).await?;
        let mut status = installer.status().await.map_err(|error| match error {
            Failure::Network => {
                local("could not get status from the paired USB installer over HTTPS")
            }
            error => error,
        })?;
        if let Some(disk) = self.disk.as_deref() {
            let previous = match status.action_for(disk)? {
                Action::Start => {
                    installer.request_install(disk).await?;
                    State::Confirm
                }
                Action::Wait | Action::Done => status.state,
            };
            if previous != State::Complete {
                previous.report_progress();
                status = tokio::time::timeout(POLL_LIMIT, installer.poll(disk, previous))
                    .await
                    .map_err(|_| local("Timed out waiting for the USB installation to finish. Reconnect with the same --disk ID to check progress."))??;
            }
        }
        status.redact(&installer.bearer);
        status.print(output);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[tokio::test]
    async fn usb_dispatch_does_not_open_core_api_or_session() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing");
        let args = super::super::Args::try_parse_from([
            "canaveral",
            "usb",
            "192.0.2.1:8443",
            "--pairing-file",
            missing.to_str().unwrap(),
            "--disk",
            "disk-1",
            "--api",
            "invalid-url",
            "--session-file",
            missing.to_str().unwrap(),
            "--ca-cert",
            missing.to_str().unwrap(),
        ])
        .unwrap();
        let result = super::super::run(args).await;
        assert!(matches!(
            result,
            Err(Failure::Local("could not read user-only credential file"))
        ));
        assert!(super::super::Args::try_parse_from(["canaveral", "usb", "[::1]:8443"]).is_err());
        assert!(
            super::super::Args::try_parse_from(["canaveral", "usb", "boot.local:8443"]).is_err()
        );
    }

    #[test]
    fn pairing_code_splits_leaf_pin_from_bearer() {
        // The first half encodes the first 12 bytes of SHA-256("abc").
        let pairing = Pairing::parse("ungWv48Bz-pBQUDeAAECAwQFBgcICQoL").unwrap();
        assert!(pairing.verify_leaf(b"abc").is_ok());
        assert!(pairing.verify_leaf(b"other leaf").is_err());
        assert_eq!(pairing.bearer, "AAECAwQFBgcICQoL");
        assert!(Pairing::parse("ungWv48Bz-pBQUDeAAECAwQFBgcICQo=").is_err());
        assert!(Pairing::parse("ungWv48Bz+pBQUDeAAECAwQFBgcICQoL").is_err());
        assert!(Pairing::parse("ungWv48Bz-pBQUDe").is_err());
    }

    #[test]
    fn installation_action_requires_exact_disk_and_resumes_existing_work() {
        let mut status: Status = serde_json::from_value(json!({
            "state": "ready",
            "disks": [{"id": "disk-1", "model": "Test", "serial": "0123", "bytes": 9000_u64}],
            "disk": null,
        }))
        .unwrap();
        assert_eq!(status.action_for("disk-1").unwrap(), Action::Start);
        assert!(status.action_for("disk").is_err());
        assert!(status.action_for("DISK-1").is_err());

        status.disks.clear();
        status.disk = Some("disk-1".to_owned());
        for state in [State::Confirm, State::Writing] {
            status.state = state;
            assert_eq!(status.action_for("disk-1").unwrap(), Action::Wait);
            assert!(status.action_for("disk-2").is_err());
        }
        status.state = State::Complete;
        assert_eq!(status.action_for("disk-1").unwrap(), Action::Done);
        for state in [State::Failed, State::Cancelled] {
            status.state = state;
            assert!(status.action_for("disk-1").is_err());
        }
    }

    #[test]
    fn status_output_escapes_controls_and_redacts_bearer() {
        let mut status = Status {
            state: State::Ready,
            disks: vec![Disk {
                id: "disk\u{1b}\n\u{9b}\u{202e}".to_owned(),
                model: "Test 🔧 AAECAwQFBgcICQoL".to_owned(),
                serial: "0123".to_owned(),
                bytes: 42,
            }],
            disk: None,
        };
        status.redact("AAECAwQFBgcICQoL");
        let text = format!("{:?}", status.disks[0].id);
        assert!(!text.contains(['\u{1b}', '\n', '\u{9b}', '\u{202e}']));
        let json = escape_json(&serde_json::to_string(&status).unwrap());
        assert!(json
            .bytes()
            .all(|byte| byte.is_ascii_graphic() || byte == b' '));
        assert!(!json.contains("AAECAwQFBgcICQoL"));
        let roundtrip: Status = serde_json::from_str(&json).unwrap();
        assert_eq!(roundtrip.disks[0].id, status.disks[0].id);
        assert_eq!(roundtrip.disks[0].model, "Test 🔧 [redacted]");
    }
}
