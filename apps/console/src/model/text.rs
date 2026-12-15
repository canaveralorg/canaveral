//! What the interface says. Every visible or spoken string is here, in
//! [`Route::title`](super::route::Route::title) or in
//! [`errors`](super::errors), so it can be translated.

use super::{
    account::Role,
    errors::Wording,
    route::Route,
    session::{Session, SignedOut},
};

pub const APP_NAME: &str = "Canaveral Console";
pub const NAVIGATION: &str = "Screens";
pub const BACK: &str = "Back";
pub const FORWARD: &str = "Forward";
pub const GO_MENU: &str = "Go";
pub const QUIT: &str = "Quit Canaveral Console";
pub const TRY_AGAIN: &str = "Try again";

pub const ACCOUNT_SECTION: &str = "Details";
pub const NAME: &str = "Name";
pub const ACCOUNT_ID: &str = "Account ID";
pub const CREATED: &str = "Created";
pub const OPERATOR: &str = "Operator";
pub const YES: &str = "Yes";
pub const NO: &str = "No";
pub const ORGANISATIONS_SECTION: &str = "Organisations";
pub const LOADING_ORGANISATIONS: &str = "Loading organisations…";
pub const NO_ORGANISATIONS: &str = "You are not a member of any organisation.";

/// How a signed-out person signs in, until the Console can do it itself.
const SIGN_IN: &str =
    "Sign in with the command canaveral login, and the Console uses the same session.";

/// The session, in a few words, for the foot of the navigation.
pub fn session_status(session: &Session) -> String {
    match session {
        Session::Connecting => "Connecting…".into(),
        Session::SignedIn(me) => format!("Signed in as {}", me.account.display_name),
        Session::SignedOut(_) => "Not signed in".into(),
        Session::Expired => "Session ended".into(),
        Session::ConnectionLost(_) => "Connection lost".into(),
    }
}

/// What the connection screen says, one paragraph each.
pub fn connection(session: &Session, address: &str) -> Vec<String> {
    match session {
        Session::Connecting => vec![format!("Connecting to {address}…")],
        Session::SignedIn(me) => vec![
            format!(
                "Signed in to {address} as {}.",
                me.account.display_name
            ),
            "The Console shares this session with the canaveral command.".into(),
        ],
        Session::SignedOut(SignedOut::NotSignedIn) => vec![
            format!("You are not signed in to {address}."),
            SIGN_IN.into(),
            "Signing in here is not built yet.".into(),
        ],
        Session::SignedOut(SignedOut::OtherInstallation) => vec![
            "Your saved session is for another installation.".into(),
            format!(
                "The Console uses {address}. Sign in to it with canaveral login, or set CANAVERAL_CORE_API to the installation you signed in to."
            ),
        ],
        Session::SignedOut(SignedOut::Unusable(wording)) => wording_paragraphs(wording),
        Session::Expired => vec![
            format!("Your session with {address} has ended."),
            format!("{SIGN_IN} Then choose Try again."),
        ],
        Session::ConnectionLost(wording) => wording_paragraphs(wording),
    }
}

/// What the account screen says while there is no account to show.
pub fn account_unavailable(session: &Session) -> Vec<String> {
    match session {
        Session::Connecting => vec!["Loading your account…".into()],
        Session::SignedIn(_) => Vec::new(),
        Session::SignedOut(_) => vec![
            "You are not signed in.".into(),
            "The Connection screen says how to sign in.".into(),
        ],
        Session::Expired => vec![
            "Your session has ended.".into(),
            format!("{SIGN_IN} Then choose Try again."),
        ],
        Session::ConnectionLost(wording) => wording_paragraphs(wording),
    }
}

/// A screen that is not built yet.
pub fn not_built(route: Route) -> Vec<String> {
    vec![format!("The {} screen is not built yet.", route.title())]
}

pub fn role(role: Role) -> &'static str {
    match role {
        Role::Owner => "Owner",
        Role::Member => "Member",
        Role::Other => "Other role",
    }
}

pub fn wording_paragraphs(wording: &Wording) -> Vec<String> {
    vec![wording.what.to_string(), wording.then.to_string()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_session_says_where_it_stands() {
        let wording = Wording {
            what: "What.".into(),
            then: "Then.".into(),
        };
        for session in [
            Session::Connecting,
            Session::SignedOut(SignedOut::NotSignedIn),
            Session::SignedOut(SignedOut::OtherInstallation),
            Session::SignedOut(SignedOut::Unusable(wording.clone())),
            Session::Expired,
            Session::ConnectionLost(wording),
        ] {
            assert!(!connection(&session, "http://127.0.0.1:8080").is_empty());
            assert!(!account_unavailable(&session).is_empty());
            assert!(!session_status(&session).is_empty());
        }
    }

    #[test]
    fn a_signed_out_person_learns_how_to_sign_in() {
        let text = connection(
            &Session::SignedOut(SignedOut::NotSignedIn),
            "http://127.0.0.1:8080",
        );
        assert_eq!(text[0], "You are not signed in to http://127.0.0.1:8080.");
        assert!(text[1].contains("canaveral login"));
    }

    #[test]
    fn other_screens_say_they_are_not_built() {
        assert_eq!(
            not_built(Route::Nodes),
            ["The Nodes screen is not built yet."]
        );
    }
}
