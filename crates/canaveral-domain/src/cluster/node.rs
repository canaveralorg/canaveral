use crate::{ErrorCode, NodeBudgets, NodeTenancy, PlacementHold, Timestamp, Version};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    net::{IpAddr, SocketAddr},
};
use uuid::Uuid;
use x509_parser::parse_x509_certificate;

pub const DEFAULT_JOIN_TTL_SECONDS: u32 = 900;
pub const MIN_JOIN_TTL_SECONDS: u32 = 60;
pub const MAX_JOIN_TTL_SECONDS: u32 = 86_400;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeActor {
    pub node_id: Uuid,
    pub incarnation: u64,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeState {
    Joining,
    #[default]
    Active,
    Removed,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HostRole {
    Vm,
    Container,
    MobileDevice,
    Browser,
    Model,
    Volume,
    Bucket,
    Database,
    Share,
    Ingress,
    Relay,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeRoles {
    pub control: bool,
    pub host: BTreeSet<HostRole>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JoinMaterial {
    pub installation_id: Uuid,
    pub endpoints: Vec<std::net::SocketAddr>,
    pub authorities: Vec<PublicControlCa>,
}

impl JoinMaterial {
    pub fn from_nodes(installation_id: Uuid, nodes: &[crate::Node]) -> Self {
        let mut endpoints = Vec::new();
        let mut authorities = Vec::new();
        for node in nodes
            .iter()
            .filter(|node| node.cluster.roles.control && node.cluster.state == NodeState::Active)
        {
            let Some(ca) = &node.cluster.control_ca else {
                continue;
            };
            authorities.push(ca.clone());
            for value in &node.cluster.identity.endpoints {
                if let Ok(address) = value.parse::<std::net::SocketAddr>() {
                    if endpoints.len() < 16
                        && address.port() != 0
                        && !address.ip().is_unspecified()
                        && !endpoints.contains(&address)
                    {
                        endpoints.push(address);
                    }
                }
            }
        }
        Self {
            installation_id,
            endpoints,
            authorities,
        }
    }
}

/// A public X.509 CA certificate. Its wire form carries standard base64 DER
/// and the lowercase hexadecimal SHA-256 fingerprint of that DER.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", try_from = "ControlCaWire")]
pub struct PublicControlCa {
    fingerprint: String,
    certificate: String,
    #[serde(skip)]
    public_key_hash: [u8; 32],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ControlCaWire {
    fingerprint: String,
    certificate: String,
}

impl TryFrom<ControlCaWire> for PublicControlCa {
    type Error = &'static str;

    fn try_from(wire: ControlCaWire) -> Result<Self, Self::Error> {
        let ca =
            Self::from_base64(&wire.certificate).map_err(|_| "invalid public CA certificate")?;
        if wire.fingerprint != ca.fingerprint {
            return Err("public CA fingerprint mismatch");
        }
        Ok(ca)
    }
}

impl PublicControlCa {
    pub fn from_der(certificate: &[u8]) -> Result<Self, ErrorCode> {
        Self::from_base64(&STANDARD.encode(certificate))
    }

    pub fn from_base64(certificate: &str) -> Result<Self, ErrorCode> {
        const MAX_DER_BYTES: usize = 16_384;
        if certificate.len() > MAX_DER_BYTES.div_ceil(3) * 4 {
            return Err(ErrorCode::InvalidRequest);
        }
        let der = STANDARD
            .decode(certificate)
            .map_err(|_| ErrorCode::InvalidRequest)?;
        if der.len() > MAX_DER_BYTES {
            return Err(ErrorCode::InvalidRequest);
        }
        let (remaining, parsed) =
            parse_x509_certificate(&der).map_err(|_| ErrorCode::InvalidRequest)?;
        let constraints = parsed
            .basic_constraints()
            .map_err(|_| ErrorCode::InvalidRequest)?;
        let usage = parsed.key_usage().map_err(|_| ErrorCode::InvalidRequest)?;
        if !remaining.is_empty()
            || !constraints.is_some_and(|ext| ext.value.ca)
            || usage.is_some_and(|ext| !ext.value.key_cert_sign())
        {
            return Err(ErrorCode::InvalidRequest);
        }
        Ok(Self {
            fingerprint: format!("{:x}", Sha256::digest(&der)),
            certificate: STANDARD.encode(&der),
            public_key_hash: Sha256::digest(&parsed.public_key().subject_public_key.data).into(),
        })
    }

    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    pub fn certificate(&self) -> &str {
        &self.certificate
    }

    pub fn certificate_der(&self) -> Vec<u8> {
        STANDARD
            .decode(&self.certificate)
            .expect("validated public certificate")
    }

    /// Compare issuing keys even if a CA certificate was reissued.
    pub fn shares_key_with(&self, other: &Self) -> bool {
        self.public_key_hash == other.public_key_hash
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ControlCaIssuer {
    pub node_id: Uuid,
    pub ca_fingerprint: String,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublicNodeIdentity {
    pub certificate_fingerprint: Option<String>,
    pub certificate_issuer: Option<ControlCaIssuer>,
    pub mesh_public_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enrolment_public_key: Option<String>,
    pub endpoints: Vec<String>,
    pub revision: Version,
}

pub const MESH_ENDPOINT_PREFIX: &str = "wg://";

pub fn valid_mesh_endpoint(endpoint: SocketAddr) -> bool {
    let ip = endpoint.ip();
    endpoint.port() != 0
        && !ip.is_unspecified()
        && !ip.is_multicast()
        && !ip.is_loopback()
        && !matches!(ip, IpAddr::V4(ip) if ip.is_broadcast() || ip.is_link_local())
        && !matches!(ip, IpAddr::V6(ip) if ip.is_unicast_link_local() || ip.to_ipv4_mapped().is_some())
}

impl PublicNodeIdentity {
    /// Mesh publication uses exactly one tagged endpoint and a WireGuard key.
    pub fn mesh_endpoint(&self) -> Option<SocketAddr> {
        let mut endpoints = self
            .endpoints
            .iter()
            .filter_map(|value| value.strip_prefix(MESH_ENDPOINT_PREFIX));
        let endpoint = endpoints
            .next()?
            .parse()
            .ok()
            .filter(|&address| valid_mesh_endpoint(address))?;
        if endpoints.next().is_some() {
            return None;
        }
        let key: [u8; 32] = STANDARD
            .decode(&self.mesh_public_key)
            .ok()?
            .try_into()
            .ok()?;
        (key != [0; 32]).then_some(endpoint)
    }

    pub(crate) fn unchanged_non_mesh_endpoints(&self, before: &Self) -> bool {
        let is_non_mesh = |endpoint: &&String| !endpoint.starts_with(MESH_ENDPOINT_PREFIX);
        self.endpoints
            .iter()
            .filter(is_non_mesh)
            .eq(before.endpoints.iter().filter(is_non_mesh))
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeCluster {
    pub state: NodeState,
    pub incarnation: u64,
    pub roles: NodeRoles,
    pub budgets: NodeBudgets,
    pub identity: PublicNodeIdentity,
    pub control_ca: Option<PublicControlCa>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control_set_confirmation: Option<ControlSetConfirmation>,
    pub joined_at: Timestamp,
    pub updated_at: Timestamp,
    pub ledger_revision: Version,
    pub over_committed: bool,
    pub placement: PlacementHold,
    pub tenancy: NodeTenancy,
}

impl Default for NodeCluster {
    fn default() -> Self {
        Self {
            state: NodeState::Active,
            incarnation: 1,
            roles: NodeRoles {
                control: true,
                host: [HostRole::Vm].into_iter().collect(),
            },
            budgets: NodeBudgets::default(),
            identity: PublicNodeIdentity::default(),
            control_ca: None,
            control_set_confirmation: None,
            joined_at: 0,
            updated_at: 0,
            ledger_revision: 1,
            over_committed: false,
            placement: PlacementHold::default(),
            tenancy: NodeTenancy::default(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ControlSetConfirmation {
    pub epoch: u64,
    pub term: u64,
    pub index: u64,
    pub leader: Uuid,
    pub voter_sets: Vec<BTreeSet<Uuid>>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeDefaults {
    pub roles: NodeRoles,
    pub budgets: NodeBudgets,
    pub version: Version,
}

impl Default for NodeDefaults {
    fn default() -> Self {
        Self {
            roles: NodeRoles::default(),
            budgets: NodeBudgets::default(),
            version: 1,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JoinTokenState {
    Available,
    Used,
    Expired,
    Revoked,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JoinToken {
    pub id: Uuid,
    pub name: Option<String>,
    pub roles: Option<NodeRoles>,
    pub state: JoinTokenState,
    pub used_by: Option<Uuid>,
    pub created_at: Timestamp,
    pub expires_at: Timestamp,
    pub version: Version,
}
