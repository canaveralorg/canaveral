use crate::{CredentialError, CredentialKind, Secret};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::{Deserialize, Serialize};
use std::{fmt, net::SocketAddr};
use uuid::Uuid;
use zeroize::Zeroizing;

const MAX_ENDPOINTS: usize = 16;
const MAX_JOIN_STRING_BYTES: usize = 128 * 1024;

/// Public enrolment material, as `get_join_material` returns it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JoinMaterial {
    pub installation_id: Uuid,
    pub endpoints: Vec<SocketAddr>,
    pub authorities: Vec<ControlAuthority>,
}

/// A certificate authority of the control set.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ControlAuthority {
    /// Lowercase hexadecimal SHA-256 digest of the certificate.
    pub fingerprint: String,
    /// The DER certificate in standard base64.
    pub certificate: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JoinStringError {
    InvalidMaterial,
    TooLarge,
}

impl fmt::Display for JoinStringError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(match self {
            Self::InvalidMaterial => "invalid join string",
            Self::TooLarge => "join string exceeds the size limit",
        })
    }
}

impl std::error::Error for JoinStringError {}

impl From<CredentialError> for JoinStringError {
    fn from(_: CredentialError) -> Self {
        Self::InvalidMaterial
    }
}

/// Compose the `cnv1` offer that enrols a node. It holds the join token, so
/// keep it only as long as onboarding needs it.
pub fn compose_join_string(material: JoinMaterial, token: &str) -> Result<Secret, JoinStringError> {
    #[derive(Serialize)]
    struct Offer<'a> {
        #[serde(flatten)]
        material: JoinMaterial,
        token: &'a str,
    }

    CredentialKind::Join.check(token)?;
    let endpoints = &material.endpoints;
    if endpoints.is_empty()
        || endpoints.len() > MAX_ENDPOINTS
        || material.authorities.is_empty()
        || endpoints
            .iter()
            .any(|address| address.port() == 0 || address.ip().is_unspecified())
    {
        return Err(JoinStringError::InvalidMaterial);
    }
    let offer = serde_json::to_vec(&Offer { material, token })
        .map(Zeroizing::new)
        .map_err(|_| JoinStringError::InvalidMaterial)?;
    if offer.len() > MAX_JOIN_STRING_BYTES {
        return Err(JoinStringError::TooLarge);
    }
    let encoded = Zeroizing::new(URL_SAFE_NO_PAD.encode(&*offer));
    Ok(Secret::new(format!("cnv1.{}", *encoded)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    #[test]
    fn join_string_matches_the_shared_wire_fixture() {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../../core/api/fixtures/join-string-v1.json"
        ))
        .unwrap();
        let token = fixture["offer"]["token"].as_str().unwrap();
        let material: JoinMaterial = serde_json::from_value(fixture["offer"].clone()).unwrap();
        assert_eq!(
            compose_join_string(material.clone(), token)
                .unwrap()
                .expose(),
            fixture["encoded"]
        );
        for endpoint in fixture["invalidEndpoints"].as_array().unwrap() {
            let mut offer = fixture["offer"].clone();
            offer["endpoints"] = json!([endpoint]);
            assert!(
                serde_json::from_value(offer)
                    .map_or(true, |offer| compose_join_string(offer, token).is_err()),
                "accepted invalid endpoint {endpoint}"
            );
        }
        let mut large = material;
        large.authorities[0].certificate = "A".repeat(MAX_JOIN_STRING_BYTES);
        assert_eq!(
            compose_join_string(large, token),
            Err(JoinStringError::TooLarge)
        );
    }
}
