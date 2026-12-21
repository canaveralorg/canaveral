//! The controller's private acceptor for the phase 1 proof 10 lab rehearsal
//! (see [`super::super::lab_proof10`]). It is the voter's own server
//! credential with the cluster's real client verifier, on one private lab
//! port that no shipping listener shares, so only an active enrolled host
//! incarnation whose certificate chains to the cluster's CA gets through. The
//! host is named from the certificate the verifier admitted, never from a
//! message field. Compiled only into the Linux `native-host-fixture` test
//! binary.

use super::*;
use tokio::time::timeout;

/// Why the acceptor named no host.
#[derive(Debug, Eq, PartialEq)]
pub(in crate::node_enrolment) enum Refused {
    /// The client presented no certificate.
    Unauthenticated,
    /// The certificate is not an active enrolled host incarnation, or the
    /// handshake failed.
    Unknown,
    /// The voter's trust or credential could not be read.
    Unavailable,
}

pub(in crate::node_enrolment) struct HostListener {
    listener: TcpListener,
}

impl HostListener {
    pub(in crate::node_enrolment) async fn bind(address: SocketAddr) -> Self {
        Self {
            listener: TcpListener::bind(address)
                .await
                .expect("the lab relay port is not free"),
        }
    }

    /// Take the next connection and name the host from the certificate the
    /// cluster's verifier admitted. The trust is read fresh for each one.
    pub(in crate::node_enrolment) async fn accept(
        &self,
        store: &SqliteStore,
        state: &Path,
    ) -> Result<(tokio_rustls::server::TlsStream<TcpStream>, SubjectId), Refused> {
        let (tcp, _) = self
            .listener
            .accept()
            .await
            .map_err(|_| Refused::Unavailable)?;
        let authority: Authority = load(&state.join(CA_FILE))
            .map_err(|_| Refused::Unavailable)?
            .ok_or(Refused::Unavailable)?;
        let cluster = Arc::new(
            cluster_for(store, true)
                .await
                .map_err(|_| Refused::Unavailable)?,
        );
        let acceptor = Authority::listener(
            cluster.clone(),
            authority.server_key().map_err(|_| Refused::Unavailable)?,
        )
        .map_err(|_| Refused::Unavailable)?;
        let stream = timeout(DEADLINE, acceptor.accept(tcp))
            .await
            .map_err(|_| Refused::Unknown)?
            .map_err(|_| Refused::Unknown)?;
        let leaf = stream
            .get_ref()
            .1
            .peer_certificates()
            .and_then(<[_]>::first)
            .ok_or(Refused::Unauthenticated)?;
        let (subject, _) = cluster.authenticate(leaf).map_err(|_| Refused::Unknown)?;
        Ok((stream, subject))
    }
}
