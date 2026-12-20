//! The enrolled host's own identity, for the phase 1 proof 10 companion (see
//! [`super::super::lab_proof10`]). It lends the companion what `connect` needs
//! and nothing else. The key is copied out only in memory. Compiled only into
//! the Linux `native-host-fixture` test binary.

use super::*;
use crate::node_enrolment::lab_proof10::Credential;

impl MemberState {
    /// The identity of an active enrolled host, or `None` while it is pending.
    pub(in crate::node_enrolment) fn lab_credential(&self) -> Option<Credential> {
        let Phase::Active { certificate } = &self.phase else {
            return None;
        };
        Some(Credential {
            installation: self.installation_id,
            endpoints: self.endpoints.clone(),
            authorities: self.authorities.clone(),
            checkpoint: self.checkpoint.clone(),
            key: self.private_key.clone(),
            issued: certificate.clone(),
        })
    }
}
