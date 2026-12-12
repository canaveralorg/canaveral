use crate::disk::{self, Disk};
use axum::{
    extract::{DefaultBodyLimit, State},
    http::{header, HeaderMap, StatusCode},
    routing::{get, post},
    Json, Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use hyper_util::{rt::TokioIo, service::TowerToHyperService};
use ring::digest::{digest, SHA256};
use serde::{Deserialize, Serialize};
use std::{
    io::{self, BufRead, IsTerminal, Write},
    net::Ipv4Addr,
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{net::TcpListener, sync::Semaphore, time::timeout};
use tokio_rustls::TlsAcceptor;

const PAIR_WINDOW: Duration = Duration::from_secs(900);
const CONFIRM_WINDOW: Duration = Duration::from_secs(120);
const PORT: u16 = 9443;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "lowercase")]
enum Phase {
    Ready,
    Confirm,
    Writing,
    Complete,
    Cancelled,
    Failed,
}

#[derive(Clone, Serialize)]
struct Status {
    state: Phase,
    disk: Option<String>,
    disks: Vec<Disk>,
}

struct Session {
    authorization: String,
    started: Instant,
    status: Mutex<Status>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    disk: String,
}

impl Session {
    fn authorize(&self, headers: &HeaderMap) -> Result<(), StatusCode> {
        let age = self.started.elapsed();
        if age >= PAIR_WINDOW + Duration::from_secs(3600)
            || (age >= PAIR_WINDOW && self.status.lock().unwrap().state == Phase::Ready)
            || headers.get_all(header::AUTHORIZATION).iter().count() != 1
            || headers[header::AUTHORIZATION].as_bytes() != self.authorization.as_bytes()
        {
            return Err(StatusCode::UNAUTHORIZED);
        }
        Ok(())
    }

    fn reserve(&self, id: &str) -> Result<Disk, StatusCode> {
        let mut status = self.status.lock().unwrap();
        if status.state != Phase::Ready || self.started.elapsed() >= PAIR_WINDOW {
            return Err(StatusCode::CONFLICT);
        }
        let disk = status
            .disks
            .iter()
            .find(|d| d.id == id)
            .ok_or(StatusCode::NOT_FOUND)?
            .clone();
        status.disk = Some(disk.id.clone());
        status.state = Phase::Confirm;
        Ok(disk)
    }

    fn set(&self, phase: Phase) {
        self.status.lock().unwrap().state = phase;
    }
}

async fn status(
    State(session): State<Arc<Session>>,
    headers: HeaderMap,
) -> Result<Json<Status>, StatusCode> {
    session.authorize(&headers)?;
    Ok(Json(session.status.lock().unwrap().clone()))
}

async fn install(
    State(session): State<Arc<Session>>,
    headers: HeaderMap,
    Json(request): Json<Request>,
) -> StatusCode {
    if let Err(code) = session.authorize(&headers) {
        return code;
    }
    let disk = match session.reserve(&request.disk) {
        Ok(disk) => disk,
        Err(code) => return code,
    };
    // Finish independently of the requesting connection. No route accepts
    // confirmation, and no new request is allowed after this transition.
    tokio::spawn(async move {
        if !confirm(&disk).await {
            session.set(Phase::Cancelled);
            println!("Installation cancelled. Boot the USB again to retry.");
            return;
        }
        session.set(Phase::Writing);
        println!(
            "Checking the image and disk, then writing and verifying. Do not disconnect power."
        );
        match tokio::task::spawn_blocking(move || disk::install(&disk)).await {
            Ok(Ok(())) => {
                session.set(Phase::Complete);
                println!(
                    "Disk verified. Power off, remove the USB drive and boot the installed disk."
                );
            }
            result => {
                session.set(Phase::Failed);
                eprintln!("Installer stopped: {result:?}");
                println!(
                    "Installation failed. The disk may be incomplete. Inspect it before retrying."
                );
            }
        }
    });
    StatusCode::ACCEPTED
}

async fn confirm(disk: &Disk) -> bool {
    let Ok(nonce) = getrandom::u32() else {
        return false;
    };
    let expected = format!("ERASE {} {:04}", disk.id, nonce % 10000);
    println!(
        "\nInstall Canaveral OS on {}?\nModel: {:?}  Serial: {:?}  Bytes: {}",
        disk.id, disk.model, disk.serial, disk.bytes
    );
    println!("All data on this disk will be lost. Type {expected} within 120 seconds or press Enter to cancel.");
    let (send, receive) = tokio::sync::oneshot::channel();
    // A timed-out terminal read must not hold up the async runtime on exit.
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = send
            .send(io::stdin().lock().read_line(&mut line).is_ok() && line.trim_end() == expected);
    });
    matches!(timeout(CONFIRM_WINDOW, receive).await, Ok(Ok(true)))
}

fn show_pairing(address: Ipv4Addr, code: &str) {
    // Use stdin for QR encoding so that the code never appears in argv.
    if let Ok(mut qr) = Command::new("/usr/bin/qrencode")
        .args(["-t", "ANSIUTF8", "-m", "2"])
        .stdin(Stdio::piped())
        .spawn()
    {
        if let Some(mut input) = qr.stdin.take() {
            let _ = write!(input, "canaveral://usb/{address}:{PORT}#{code}");
        }
        let _ = qr.wait();
    }
    println!("Canaveral OS USB · new installation\nConnect with: canaveral usb {address}:{PORT}\nPairing code: {code}");
    println!("Pair within 15 minutes. Keep this screen private. Reboot for a new code.");
}

fn address() -> io::Result<Ipv4Addr> {
    let output = Command::new("/usr/sbin/ip")
        .args(["-4", "-o", "addr", "show", "scope", "global"])
        .output()?;
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            line.split_whitespace()
                .nth(3)?
                .split('/')
                .next()?
                .parse()
                .ok()
        })
        .find(|ip: &Ipv4Addr| ip.is_private() || ip.is_link_local())
        .ok_or_else(|| io::Error::other("Connect Ethernet to a private IPv4 network and reboot"))
}

pub async fn serve() -> Result<(), Box<dyn std::error::Error>> {
    if !io::stdin().is_terminal()
        || !io::stdout().is_terminal()
        || !std::fs::read_to_string("/proc/cmdline")?
            .split_whitespace()
            .any(|arg| arg == "root=PARTLABEL=canaveral-usb_1")
    {
        return Err("Boot the Canaveral USB installer on its local console".into());
    }
    let address = address()?;
    let disks = disk::inventory()?;
    let rcgen::CertifiedKey { cert, signing_key } =
        rcgen::generate_simple_self_signed(vec!["usb.canaveral.invalid".to_owned()])?;
    let mut code = [0; 24];
    code[..12].copy_from_slice(&digest(&SHA256, cert.der()).as_ref()[..12]);
    getrandom::fill(&mut code[12..]).map_err(|_| "pairing entropy unavailable")?;
    let tls = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_no_client_auth()
    .with_single_cert(
        vec![cert.der().clone()],
        rustls::pki_types::PrivatePkcs8KeyDer::from(signing_key.serialize_der()).into(),
    )?;
    let acceptor = TlsAcceptor::from(Arc::new(tls));
    let listener = TcpListener::bind((address, PORT)).await?;
    let session = Arc::new(Session {
        authorization: format!("Bearer {}", URL_SAFE_NO_PAD.encode(&code[12..])),
        started: Instant::now(),
        status: Mutex::new(Status {
            state: Phase::Ready,
            disk: None,
            disks,
        }),
    });
    let app = Router::new()
        .route("/usb/v1/identity", get(|| async { StatusCode::NO_CONTENT }))
        .route("/usb/v1/status", get(status))
        .route("/usb/v1/install", post(install))
        .layer(DefaultBodyLimit::max(256))
        .with_state(session);
    show_pairing(address, &URL_SAFE_NO_PAD.encode(code));
    let slots = Arc::new(Semaphore::new(12));
    loop {
        let (stream, peer) = listener.accept().await?;
        if !matches!(peer.ip(),std::net::IpAddr::V4(ip) if ip.is_private() || ip.is_link_local()) {
            continue;
        }
        let Ok(permit) = slots.clone().try_acquire_owned() else {
            continue;
        };
        let service = TowerToHyperService::new(app.clone());
        let tls = acceptor.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let _ = timeout(Duration::from_secs(10), async {
                if let Ok(stream) = tls.accept(stream).await {
                    let _ = hyper::server::conn::http1::Builder::new()
                        .keep_alive(false)
                        .max_headers(24)
                        .max_buf_size(16384)
                        .serve_connection(TokioIo::new(stream), service)
                        .await;
                }
            })
            .await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn session(age: Duration, state: Phase) -> Session {
        Session {
            authorization: "Bearer test".into(),
            started: Instant::now() - age,
            status: Mutex::new(Status {
                state,
                disk: None,
                disks: vec![],
            }),
        }
    }

    #[test]
    fn only_a_single_live_pairing_can_inspect_disks() {
        let session = session(Duration::ZERO, Phase::Ready);
        let mut headers = HeaderMap::new();
        assert_eq!(session.authorize(&headers), Err(StatusCode::UNAUTHORIZED));
        headers.insert(header::AUTHORIZATION, "Bearer wrong".parse().unwrap());
        assert!(session.authorize(&headers).is_err());
        headers.insert(header::AUTHORIZATION, "Bearer test".parse().unwrap());
        assert!(session.authorize(&headers).is_ok());
        headers.append(header::AUTHORIZATION, "Bearer test".parse().unwrap());
        assert!(session.authorize(&headers).is_err());
    }

    #[test]
    fn expired_unknown_and_repeated_install_requests_cannot_start_writes() {
        let headers =
            HeaderMap::from_iter([(header::AUTHORIZATION, "Bearer test".parse().unwrap())]);
        let expired = session(PAIR_WINDOW, Phase::Ready);
        assert!(expired.authorize(&headers).is_err());
        assert_eq!(expired.reserve("vda-1"), Err(StatusCode::CONFLICT));
        let ready = session(Duration::ZERO, Phase::Ready);
        assert_eq!(ready.reserve("/dev/sda"), Err(StatusCode::NOT_FOUND));
        for phase in [
            Phase::Confirm,
            Phase::Writing,
            Phase::Complete,
            Phase::Cancelled,
            Phase::Failed,
        ] {
            let busy = session(PAIR_WINDOW, phase);
            assert!(busy.authorize(&headers).is_ok());
            assert_eq!(busy.reserve("vda-1"), Err(StatusCode::CONFLICT));
        }
        assert!(session(Duration::from_secs(4600), Phase::Writing)
            .authorize(&headers)
            .is_err());
        assert!(serde_json::from_str::<Request>(r#"{"disk":"vda-1","confirm":true}"#).is_err());
    }
}
