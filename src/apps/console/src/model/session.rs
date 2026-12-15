//! Whether the Console is signed in to an installation, and as whom.

use canaveral_sdk::types::Me;

use super::errors::Wording;

/// What the Console knows about its session. The SDK changes it: the session
/// file, which the Console and the command line tool share, and the API's
/// answers.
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

    /// Whether the person can sign in here: the address works, and there is
    /// no session it accepts.
    pub fn can_sign_in(&self) -> bool {
        matches!(
            self,
            Self::SignedOut(SignedOut::NotSignedIn | SignedOut::OtherInstallation) | Self::Expired
        )
    }
}

/// Something the person started on the Connection screen: signing in or out,
/// setting up an account, or a change to the profiles. One runs at a time.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Attempt {
    #[default]
    Idle,
    Sending,
    Failed(Wording),
}

impl Attempt {
    pub fn is_sending(&self) -> bool {
        matches!(self, Self::Sending)
    }
}

/// A profile, as the Connection screen lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileRow {
    pub name: String,
    /// The installation's address.
    pub address: String,
    /// Whether the profile holds a session for its address.
    pub signed_in: bool,
    /// Whether the Console uses it now.
    pub current: bool,
}
