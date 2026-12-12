use crate::{local, Failure};
use serde_json::{json, Value};
use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};

const DESTINATION: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::BROADCAST, 9);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct MacAddress([u8; 6]);

impl MacAddress {
    pub(super) fn parse(text: &str) -> Result<Self, &'static str> {
        const INVALID: &str = "expected a nonzero unicast MAC address in aa:bb:cc:dd:ee:ff format";
        let mut octets = text.split(':');
        let mut bytes = [0; 6];
        for byte in &mut bytes {
            let octet = octets.next().ok_or(INVALID)?;
            if octet.len() != 2 || !octet.bytes().all(|digit| digit.is_ascii_hexdigit()) {
                return Err(INVALID);
            }
            *byte = u8::from_str_radix(octet, 16).map_err(|_| INVALID)?;
        }
        if octets.next().is_some() || bytes[0] & 1 != 0 || bytes == [0; 6] {
            return Err(INVALID);
        }
        Ok(Self(bytes))
    }

    fn magic_packet(self) -> [u8; 102] {
        let mut packet = [0xff; 102];
        for octets in packet[6..].as_chunks_mut::<6>().0 {
            octets.copy_from_slice(&self.0);
        }
        packet
    }
}

pub(super) fn send(mac: MacAddress) -> Result<Value, Failure> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
        .map_err(|_| local("could not open wake socket"))?;
    socket
        .set_broadcast(true)
        .and_then(|_| socket.set_ttl(1))
        .map_err(|_| local("could not configure local broadcast for wake"))?;
    socket
        .send_to(&mac.magic_packet(), DESTINATION)
        .map_err(|_| local("could not send the Wake-on-LAN packet"))?;
    Ok(json!({"sent": true}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wake_packet_uses_validated_unicast_mac_and_limited_broadcast() {
        let mac = MacAddress::parse("02:1A:2b:03:04:05").unwrap();
        let packet = mac.magic_packet();
        assert_eq!(packet[..6], [0xff; 6]);
        assert_eq!(packet[6..], [2, 0x1a, 0x2b, 3, 4, 5].repeat(16));
        assert_eq!(DESTINATION, "255.255.255.255:9".parse().unwrap());
        for invalid in [
            "00:00:00:00:00:00",
            "ff:ff:ff:ff:ff:ff",
            "01:00:5e:00:00:01",
            "02:1a:2b:03:04",
            "02:1a:2b:03:04:05:06",
            "02:1a:2b:03:04:+5",
            "02:1a:2b:03:04:0g",
            "192.0.2.1",
        ] {
            assert!(MacAddress::parse(invalid).is_err(), "{invalid}");
        }
    }
}
