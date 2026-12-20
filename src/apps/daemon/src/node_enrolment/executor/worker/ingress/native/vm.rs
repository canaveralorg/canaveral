//! A second, independent path checks the guest's counters. A successful
//! refusal at the public socket alone would also fit a dead guest.
use super::*;
use std::os::unix::fs::MetadataExt;
use std::process::{Child, Stdio};
use std::time::Instant;
use tokio::net::TcpStream;

pub(super) const ADDRESS: Ipv4Addr = Ipv4Addr::new(10, 128, 0, 67);
pub(super) const PORT: u16 = 8010;
const HEALTH: u16 = PORT + 1;
const TAP: &str = "cvl-probe";
const UID: &str = "65534";
const CASE: &str = concat!(
    "node_enrolment::control::renewal_tests::vm_placement_tests::process::",
    "separate_supervisor_hosts_the_routed_ingress_probe"
);

pub(super) struct Probe {
    _link: network::NetNamespace,
    child: Child,
    until: Instant,
    boot: Cell<Option<u64>>,
    last: Cell<u64>,
}

impl Probe {
    pub(super) fn launch(controller: &mut Controller, project: network::Network) -> Self {
        assert_eq!(std::env::var("CVL_ROUTED_PROBE").as_deref(), Ok("1"));
        let (link, _) = attach(controller, project, ADDRESS, 14);
        // Only move the peer of the newly allocated veth inside the private
        // attachment. The host bridge retains all its source/port filters.
        let [(port, alias)] = veths(&link)
            .try_into()
            .unwrap_or_else(|_| panic!("one guest port"));
        assert!(!alias.is_empty());
        let addr: Vec<Value> =
            serde_json::from_slice(&ip(&link, &["-j", "addr", "show", "dev", &port])).unwrap();
        let [peer] = addr.as_slice() else {
            panic!("missing guest port")
        };
        let mac = peer["address"].as_str().unwrap();
        assert_eq!(mac.len(), 17);
        assert!(
            mac.split(':').count() == 6
                && mac
                    .split(':')
                    .all(|s| s.len() == 2 && u8::from_str_radix(s, 16).is_ok())
        );
        ip(
            &link,
            &["-4", "addr", "del", &format!("{ADDRESS}/26"), "dev", &port],
        );
        ip(&link, &["link", "set", "dev", &port, "down"]);
        // Let the VM own the assigned MAC. A bridge port with that same
        // address would consume its unicast replies instead of bridging.
        ip(
            &link,
            &["link", "set", "dev", &port, "address", "02:ce:00:00:00:01"],
        );
        ip(&link, &["link", "add", "cvl-wire", "type", "bridge"]);
        ip(
            &link,
            &["tuntap", "add", "dev", TAP, "mode", "tap", "user", UID],
        );
        for dev in [port.as_str(), TAP] {
            ip(
                &link,
                &["link", "set", "dev", dev, "master", "cvl-wire", "up"],
            );
        }
        ip(&link, &["link", "set", "dev", "cvl-wire", "up"]);
        let launch = format!("console=ttyAMA0 rdinit=/init panic=-1 cvl_mac={mac}");
        let child = enter(&link, move || {
            let group = fs::metadata("/dev/kvm").unwrap().gid();
            assert_ne!(group, 0);
            let mut command = Process::new("/usr/bin/setpriv");
            command
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("CVL_ROUTED_PROBE", "1")
                .env("CNV_QEMU_CMDLINE", launch)
                .args([
                    "--no-new-privs",
                    "--reuid",
                    UID,
                    "--regid",
                    UID,
                    "--groups",
                    &group.to_string(),
                    "--",
                ])
                .arg(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    CASE,
                    "--ignored",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .stdin(Stdio::null());
            for suffix in [
                "SYSTEM",
                "IMG",
                "BASE",
                "BASE_SHA256",
                "HELPER",
                "KERNEL",
                "INITRD",
                "SERIAL_MARKER",
            ] {
                let name = format!("CNV_QEMU_{suffix}");
                command.env(&name, std::env::var_os(&name).unwrap());
            }
            command.spawn().unwrap()
        });
        Self {
            _link: link,
            child,
            until: Instant::now() + Duration::from_secs(200),
            boot: Cell::new(None),
            last: Cell::new(0),
        }
    }

    pub(super) async fn wait_for_boot(&mut self, witness: &network::NetNamespace) {
        let until = Instant::now() + Duration::from_secs(40);
        let mut witness = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                panic!("KVM supervisor exited before the first health check: {status}");
            }
            if let Ok(stream) = direct_health(witness) {
                break stream;
            }
            assert!(
                Instant::now() < until,
                "the VM did not answer on its project network"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        self.check(&mut witness, 0, 0, "boot").await;
    }

    async fn check(&self, stream: &mut TcpStream, tag: u8, count: u64, step: &str) {
        // tools/lab/ingress-vm/echo.c sends five big-endian u64 values.
        let mut frame = [0; 40];
        tokio::time::timeout(WAIT, async {
            stream.write_all(&[tag]).await.unwrap();
            stream.read_exact(&mut frame).await.unwrap();
        })
        .await
        .expect("VM did not reply");
        let word = |n: usize| u64::from_be_bytes(frame[n * 8..][..8].try_into().unwrap());
        let (boot, at, requests, connections) = (word(1), word(2), word(3), word(4));
        assert_eq!(word(0), u64::from(tag));
        assert_ne!(boot, 0);
        assert_eq!(
            self.boot.replace(Some(boot)).unwrap_or(boot),
            boot,
            "guest rebooted"
        );
        assert!(at > self.last.replace(at), "guest clock did not advance");
        assert_eq!(requests, count, "unexpected data reached the VM");
        assert_eq!(
            connections,
            u64::from(count > 0),
            "unexpected connection reached the VM"
        );
        eprintln!(
            "KVM ingress {step} guest boot ns {at} requests {requests} connections {connections}"
        );
    }

    pub(super) async fn admit(
        &self,
        public: SocketAddr,
        clock: &BootClock,
        deadline: u64,
    ) -> TcpStream {
        let mut stream = tokio::time::timeout(WAIT, TcpStream::connect(public))
            .await
            .unwrap()
            .unwrap();
        self.exchange(&mut stream, clock, deadline, 1).await;
        stream
    }

    pub(super) async fn exchange(
        &self,
        stream: &mut TcpStream,
        clock: &BootClock,
        deadline: u64,
        tag: u8,
    ) {
        self.check(stream, tag, tag.into(), "forwarded").await;
        let at = clock.sample_non_decreasing().unwrap().1 .0;
        assert!(at < deadline);
        eprintln!("KVM ingress response {tag} host boot ns {at} deadline {deadline}");
    }

    pub(super) async fn expired(
        &self,
        stream: &mut TcpStream,
        witness: &network::NetNamespace,
        public: SocketAddr,
        clock: &BootClock,
        deadline: u64,
    ) {
        let attempted = clock.sample_non_decreasing().unwrap().1 .0;
        assert!(attempted >= deadline);
        // Even a write accepted by the client TCP stack may not be forwarded.
        match stream.try_write(&[3]) {
            Ok(1) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::BrokenPipe
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::NotConnected
                ) => {}
            result => panic!("inconclusive write after the deadline: {result:?}"),
        }
        closed(stream).await;
        let seen = clock.sample_non_decreasing().unwrap().1 .0;
        eprintln!(
            "KVM ingress tried established stream at {attempted}, closed by {seen} host boot ns"
        );
        self.excluded(witness, public, clock, "expired").await;
    }

    pub(super) async fn excluded(
        &self,
        witness: &network::NetNamespace,
        public: SocketAddr,
        clock: &BootClock,
        step: &str,
    ) {
        let result = tokio::time::timeout(WAIT, TcpStream::connect(public))
            .await
            .unwrap();
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::ConnectionRefused);
        let refused = clock.sample_non_decreasing().unwrap().1 .0;
        let mut stream = direct_health(witness).expect("VM health path also failed");
        self.check(&mut stream, 0, 2, step).await;
        let live = clock.sample_non_decreasing().unwrap().1 .0;
        eprintln!("KVM ingress {step} refused at {refused}, guest live at {live} host boot ns");
    }

    pub(super) async fn finish(mut self) {
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                assert!(status.success(), "KVM renewal or cleanup failed: {status}");
                return;
            }
            assert!(Instant::now() < self.until, "KVM supervisor did not exit");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        // On assertion failure allow the independent supervisor to observe
        // its watchdog and dispose the exact generation before unwinding.
        while Instant::now() < self.until {
            match self.child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) => std::thread::sleep(Duration::from_millis(100)),
                Err(_) => break,
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn direct_health(witness: &network::NetNamespace) -> io::Result<TcpStream> {
    let stream = enter(witness, || {
        std::net::TcpStream::connect_timeout(&(ADDRESS, HEALTH).into(), Duration::from_millis(400))
    })?;
    stream.set_nonblocking(true)?;
    TcpStream::from_std(stream)
}
