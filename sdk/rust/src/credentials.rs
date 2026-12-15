use crate::Secret;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use sha2::{Digest, Sha256};
use std::fmt;
use uuid::Uuid;
use zeroize::Zeroizing;

/// What a credential is for. Each kind has its own prefix.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CredentialKind {
    /// Redeemed once to join an organisation or to set up the installation.
    Setup,
    /// Enrols a node.
    Join,
    /// A signed-in account.
    Session,
    /// A project key.
    ProjectKey,
    /// The key of one ephemeral lease.
    LeaseKey,
}

impl CredentialKind {
    pub(crate) const fn prefix(self) -> &'static str {
        match self {
            Self::Setup => "cnv_setup_",
            Self::Join => "cnv_join_",
            Self::Session => "cnv_session_",
            Self::ProjectKey => "cnv_key_",
            Self::LeaseKey => "cnv_lease_",
        }
    }

    fn decode(self, token: &str) -> Result<[u8; 32], CredentialError> {
        token
            .strip_prefix(self.prefix())
            .filter(|encoded| encoded.len() == 43)
            .and_then(|encoded| URL_SAFE_NO_PAD.decode(encoded).ok())
            .and_then(|bytes| bytes.try_into().ok())
            .ok_or(CredentialError::InvalidFormat)
    }

    /// Check the form that the API accepts, including that the secret is not
    /// obviously predictable.
    pub fn check(self, token: &str) -> Result<(), CredentialError> {
        if plausible_entropy(&self.decode(token)?) {
            Ok(())
        } else {
            Err(CredentialError::InvalidFormat)
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CredentialError {
    InvalidFormat,
    /// The system has no random source.
    RandomUnavailable,
}

impl fmt::Display for CredentialError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(match self {
            Self::InvalidFormat => "invalid credential",
            Self::RandomUnavailable => "could not generate a credential",
        })
    }
}

impl std::error::Error for CredentialError {}

fn plausible_entropy(bytes: &[u8; 32]) -> bool {
    let mut seen = [false; 256];
    for byte in bytes {
        seen[usize::from(*byte)] = true;
    }
    seen.into_iter().filter(|value| *value).count() >= 16
}

/// Generate a setup credential, project key or join token. The API receives it
/// once, in the request that registers it, and never returns it: keep it out
/// of logs and show it to the person only once.
pub fn generate_credential(kind: CredentialKind) -> Result<Secret, CredentialError> {
    loop {
        let mut random = Zeroizing::new([0; 32]);
        getrandom::fill(random.as_mut()).map_err(|_| CredentialError::RandomUnavailable)?;
        if plausible_entropy(&random) {
            let encoded = Zeroizing::new(URL_SAFE_NO_PAD.encode(*random));
            return Ok(Secret::new(format!("{}{}", kind.prefix(), *encoded)));
        }
    }
}

/// The account that redeeming a setup credential creates, also when the reply
/// to the redemption was lost.
pub fn setup_account_id(token: &str) -> Result<Uuid, CredentialError> {
    CredentialKind::Setup.check(token)?;
    let hash = Sha256::new()
        .chain_update(b"canaveral/account/v1\0")
        .chain_update(Sha256::digest(token))
        .finalize();
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&hash[..16]);
    Ok(uuid::Builder::from_custom_bytes(bytes).into_uuid())
}

/// How a client authenticates. Its `Debug` output never shows the token, and
/// its memory is cleared when it is dropped.
#[derive(Clone, Eq, PartialEq)]
pub struct Credentials(Option<(CredentialKind, Secret)>);

impl Credentials {
    /// No credential, for sign-in and setup.
    pub fn anonymous() -> Self {
        Self(None)
    }

    /// The token of a signed-in session.
    pub fn bearer(token: String) -> Result<Self, CredentialError> {
        Self::checked(CredentialKind::Session, token)
    }

    pub fn project_key(token: String) -> Result<Self, CredentialError> {
        Self::checked(CredentialKind::ProjectKey, token)
    }

    pub fn lease_key(token: String) -> Result<Self, CredentialError> {
        Self::checked(CredentialKind::LeaseKey, token)
    }

    fn checked(kind: CredentialKind, token: String) -> Result<Self, CredentialError> {
        let token = Secret::new(token);
        kind.decode(token.expose())?;
        Ok(Self(Some((kind, token))))
    }

    pub(crate) fn authorization(&self) -> Option<Zeroizing<String>> {
        let (kind, token) = self.0.as_ref()?;
        let scheme = match kind {
            CredentialKind::ProjectKey => "ProjectKey",
            CredentialKind::LeaseKey => "LeaseKey",
            _ => "Bearer",
        };
        Some(Zeroizing::new(format!("{scheme} {}", token.expose())))
    }

    /// Whether this is the token `token`.
    #[cfg(feature = "stored-credentials")]
    pub(crate) fn is_token(&self, token: &str) -> bool {
        self.0
            .as_ref()
            .is_some_and(|(_, own)| own.expose().as_bytes() == token.as_bytes())
    }

    /// Whether this is the session of a signed-in account.
    pub(crate) fn is_session(&self) -> bool {
        matches!(self.0, Some((CredentialKind::Session, _)))
    }
}

impl fmt::Debug for Credentials {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            None => out.write_str("Credentials(anonymous)"),
            Some((kind, _)) => write!(out, "Credentials({kind:?}, [redacted])"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use canaveral_domain::CredentialKind as Domain;

    #[test]
    fn generated_credentials_match_the_daemon() {
        for (kind, domain) in [
            (CredentialKind::Setup, Domain::Setup),
            (CredentialKind::Join, Domain::Join),
            (CredentialKind::Session, Domain::Session),
            (CredentialKind::ProjectKey, Domain::ProjectKey),
            (CredentialKind::LeaseKey, Domain::LeaseKey),
        ] {
            let token = generate_credential(kind).unwrap();
            let token = token.expose();
            assert!(domain.verifier(token).is_ok());
            assert!(kind.check(&domain.generate().unwrap()).is_ok());
            for bad in [
                format!("{token}="),
                token[1..].to_owned(),
                format!("{}{}", kind.prefix(), "A".repeat(43)),
            ] {
                assert!(kind.check(&bad).is_err());
                assert!(domain.verifier(&bad).is_err());
            }
        }
        let setup = generate_credential(CredentialKind::Setup).unwrap();
        assert_eq!(
            setup_account_id(setup.expose()).unwrap(),
            Domain::Setup
                .verifier(setup.expose())
                .unwrap()
                .setup_account_id()
        );
    }

    #[test]
    fn credentials_check_their_kind_and_hide_the_token() {
        let token = generate_credential(CredentialKind::Session).unwrap();
        let token = token.expose().to_owned();
        let session = Credentials::bearer(token.clone()).unwrap();
        assert!(!format!("{session:?}").contains(&token));
        assert_eq!(*session.authorization().unwrap(), format!("Bearer {token}"));
        assert!(Credentials::project_key(token).is_err());
        assert!(Credentials::anonymous().authorization().is_none());
    }
}
