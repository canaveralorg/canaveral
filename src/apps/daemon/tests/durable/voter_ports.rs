use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::net::{Ipv4Addr, TcpListener};
use std::sync::Mutex;

use uuid::Uuid;

// Stay below the default ephemeral port ranges on Linux and macOS.
const FIRST_PORT: u16 = 20_000;
const END_PORT: u16 = 30_000;
const MAX_ATTEMPTS: usize = 128;

// The daemon must bind its own socket and reuse the endpoint on restart.
// Keep sibling fixtures off that port even while no listener is open.
static ISSUED: Mutex<BTreeSet<u16>> = Mutex::new(BTreeSet::new());

pub(super) fn reserve<const N: usize>() -> [TcpListener; N] {
    let offset = Uuid::new_v4().as_u128() % u128::from(END_PORT - FIRST_PORT);
    reserve_from(FIRST_PORT + offset as u16)
}

fn reserve_from<const N: usize>(start: u16) -> [TcpListener; N] {
    let mut issued = ISSUED.lock().unwrap();
    let mut candidates = (start..END_PORT)
        .chain(FIRST_PORT..start)
        .take(MAX_ATTEMPTS);

    std::array::from_fn(|_| {
        candidates
            .find_map(|port| {
                if issued.contains(&port) {
                    return None;
                }
                match TcpListener::bind((Ipv4Addr::LOCALHOST, port)) {
                    Ok(listener) => {
                        issued.insert(port);
                        Some(listener)
                    }
                    Err(error) if error.kind() == ErrorKind::AddrInUse => None,
                    Err(error) => panic!("could not reserve voter port 127.0.0.1:{port}: {error}"),
                }
            })
            .expect("could not reserve voter ports within 128 attempts")
    })
}

#[test]
fn replication_bindings_stay_reserved_across_daemon_restarts() {
    let address = super::replication_address();
    assert!(address.ip().is_loopback());
    assert!((FIRST_PORT..END_PORT).contains(&address.port()));

    // Both the probe and the first daemon have released the socket. The
    // restarted daemon still needs the exact endpoint it persisted.
    drop(TcpListener::bind(address).unwrap());
    let others = reserve_from::<3>(address.port());
    assert!(others
        .iter()
        .all(|other| other.local_addr().unwrap() != address));
    TcpListener::bind(address).unwrap();
}

#[test]
fn reservations_skip_busy_ports() {
    let [busy] = reserve_from(FIRST_PORT);
    let busy_addr = busy.local_addr().unwrap();
    // Simulate an unrelated listener. Only bind can report that it is busy.
    assert!(ISSUED.lock().unwrap().remove(&busy_addr.port()));

    let listeners = reserve_from(busy_addr.port());
    let [first, second, third] = listeners.map(|listener| listener.local_addr().unwrap());

    assert!(![first, second, third].contains(&busy_addr));
    assert_ne!(first, second);
    assert_ne!(first, third);
    assert_ne!(second, third);
}
