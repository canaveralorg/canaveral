use std::io::ErrorKind;
use std::net::{Ipv4Addr, TcpListener};

use uuid::Uuid;

// Stay below the default ephemeral port ranges on Linux and macOS.
const FIRST_PORT: u16 = 20_000;
const END_PORT: u16 = 30_000;
const MAX_ATTEMPTS: usize = 128;

pub(super) fn reserve() -> [TcpListener; 3] {
    let offset = Uuid::new_v4().as_u128() % u128::from(END_PORT - FIRST_PORT);
    reserve_from(FIRST_PORT + offset as u16)
}

fn reserve_from(start: u16) -> [TcpListener; 3] {
    let mut candidates = (start..END_PORT)
        .chain(FIRST_PORT..start)
        .take(MAX_ATTEMPTS);

    std::array::from_fn(|_| {
        candidates
            .find_map(
                |port| match TcpListener::bind((Ipv4Addr::LOCALHOST, port)) {
                    Ok(listener) => Some(listener),
                    Err(error) if error.kind() == ErrorKind::AddrInUse => None,
                    Err(error) => panic!("could not reserve voter port 127.0.0.1:{port}: {error}"),
                },
            )
            .expect("could not reserve three voter ports within 128 attempts")
    })
}

#[test]
fn reservations_skip_busy_ports() {
    let [busy, ..] = reserve_from(FIRST_PORT);
    let busy_addr = busy.local_addr().unwrap();

    let listeners = reserve_from(busy_addr.port());
    let [first, second, third] = listeners.map(|listener| listener.local_addr().unwrap());

    assert!(![first, second, third].contains(&busy_addr));
    assert_ne!(first, second);
    assert_ne!(first, third);
    assert_ne!(second, third);
}
