//! Whether the Console is signed in to an installation, and as whom.

use super::{account::Me, errors::Wording};

/// What the Console knows about its session. Only the SDK changes it: the
/// session file that the command line tool writes, and the API's answers.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Session {
    /// Reading the session and asking the API who it belongs to.
    #[default]
    Connecting,
    SignedIn(Me),
    SignedOut(SignedOut),
    /// The API no longer accepts the session.
    Expired,
    /// The API could not be reached, or refused for another reason.
    ConnectionLost(Wording),
}

/// Why there is no session.
#[derive(Clone, Debug, PartialEq)]
pub enum SignedOut {
    /// Nobody has signed in on this computer.
    NotSignedIn,
    /// The saved session is for another installation.
    OtherInstallation,
    /// The address or the session file cannot be used.
    Unusable(Wording),
}

impl Session {
    pub fn me(&self) -> Option<&Me> {
        match self {
            Self::SignedIn(me) => Some(me),
            _ => None,
        }
    }

    /// Whether trying again could change the state.
    pub fn can_retry(&self) -> bool {
        !matches!(self, Self::Connecting | Self::SignedIn(_))
    }
}
