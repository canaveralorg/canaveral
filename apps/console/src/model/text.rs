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

/// The profile, if it is worth naming: every profile but `default`.
fn named(profile: Option<&str>) -> Option<&str> {
    profile.filter(|profile| *profile != "default")
}

/// How to sign in to the profile in use.
fn sign_in(profile: Option<&str>) -> String {
    match named(profile) {
        None => SIGN_IN.into(),
        Some(profile) => format!(
            "Sign in with the command canaveral login --profile {profile}, and the Console uses the same session."
        ),
    }
}

/// The session, in a few words, for the foot of the navigation. `profile` is
/// the profile in use, `None` for a lone session file.
pub fn session_status(session: &Session, profile: Option<&str>) -> String {
    match session {
        Session::Connecting => "Connecting…".into(),
        Session::SignedIn(me) => match named(profile) {
            None => format!("Signed in as {}", me.account.display_name),
            Some(profile) => format!(
                "Signed in as {}, profile {profile}",
                me.account.display_name
            ),
        },
        Session::SignedOut(_) => "Not signed in".into(),
        Session::Expired => "Session ended".into(),
        Session::ConnectionLost(_) => "Connection lost".into(),
    }
}

/// What the connection screen says, one paragraph each. `profile` is the
/// profile in use, `None` for a lone session file.
pub fn connection(session: &Session, address: &str, profile: Option<&str>) -> Vec<String> {
    match session {
        Session::Connecting => vec![format!("Connecting to {address}…")],
        Session::SignedIn(me) => vec![
            match named(profile) {
                None => format!("Signed in to {address} as {}.", me.account.display_name),
                Some(profile) => format!(
                    "Signed in to {address} as {}, profile {profile}.",
                    me.account.display_name
                ),
            },
            "The Console shares this session with the canaveral command.".into(),
        ],
        Session::SignedOut(SignedOut::NotSignedIn) => vec![
            match named(profile) {
                None => format!("You are not signed in to {address}."),
                Some(profile) => {
                    format!("You are not signed in to {address} with profile {profile}.")
                }
            },
            sign_in(profile),
            "Signing in here is not built yet.".into(),
        ],
        Session::SignedOut(SignedOut::OtherInstallation) => vec![
            "Your saved session is for another installation.".into(),
            match (profile, named(profile)) {
                (None, _) => format!(
                    "The Console uses {address}. Sign in to it with canaveral login, or set CANAVERAL_CORE_API to the installation you signed in to."
                ),
                (Some(_), None) => format!(
                    "The Console uses {address}. Sign in to it with canaveral login, or set CANAVERAL_CORE_PROFILE to the profile you signed in with."
                ),
                (Some(_), Some(profile)) => format!(
                    "The Console uses {address}. Sign in to it with canaveral login --profile {profile}, or set CANAVERAL_CORE_PROFILE to the profile you signed in with."
                ),
            },
        ],
        Session::SignedOut(SignedOut::Unusable(wording)) => wording_paragraphs(wording),
        Session::Expired => vec![
            format!("Your session with {address} has ended."),
            match profile {
                None => format!("{SIGN_IN} Then choose Try again."),
                Some(_) => format!(
                    "{} Or set CANAVERAL_CORE_PROFILE to another profile. Then choose Try again.",
                    sign_in(profile)
                ),
            },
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
    use crate::model::account::{Account, Me};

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
            for profile in [None, Some("default"), Some("work")] {
                assert!(!connection(&session, "http://127.0.0.1:8080", profile).is_empty());
                assert!(!session_status(&session, profile).is_empty());
            }
            assert!(!account_unavailable(&session).is_empty());
        }
    }

    #[test]
    fn a_signed_out_person_learns_how_to_sign_in() {
        let text = connection(
            &Session::SignedOut(SignedOut::NotSignedIn),
            "http://127.0.0.1:8080",
            Some("default"),
        );
        assert_eq!(text[0], "You are not signed in to http://127.0.0.1:8080.");
        assert!(text[1].contains("canaveral login"));
    }

    fn signed_in() -> Session {
        Session::SignedIn(Me {
            account: Account {
                id: "0b7d6c1e-3f2a-4c5d-8e9f-a0b1c2d3e4f5".into(),
                display_name: "Ada Example".into(),
                created_at: 1_765_756_800,
                operator: false,
            },
            memberships: Vec::new(),
        })
    }

    #[test]
    fn a_profile_other_than_default_is_named() {
        let address = "https://canaveral.example";
        for profile in [None, Some("default")] {
            assert_eq!(
                connection(&signed_in(), address, profile)[0],
                "Signed in to https://canaveral.example as Ada Example."
            );
            assert_eq!(
                session_status(&signed_in(), profile),
                "Signed in as Ada Example"
            );
        }
        assert_eq!(
            connection(&signed_in(), address, Some("work"))[0],
            "Signed in to https://canaveral.example as Ada Example, profile work."
        );
        assert_eq!(
            session_status(&signed_in(), Some("work")),
            "Signed in as Ada Example, profile work"
        );
        let signed_out = connection(
            &Session::SignedOut(SignedOut::NotSignedIn),
            address,
            Some("work"),
        );
        assert_eq!(
            signed_out[0],
            "You are not signed in to https://canaveral.example with profile work."
        );
        assert!(signed_out[1].contains("canaveral login --profile work"));
    }

    #[test]
    fn a_profile_says_how_to_sign_in_to_it_again() {
        let address = "https://canaveral.example";
        for session in [
            Session::SignedOut(SignedOut::OtherInstallation),
            Session::Expired,
        ] {
            let work = connection(&session, address, Some("work")).join(" ");
            assert!(work.contains("canaveral login --profile work"), "{work}");
            assert!(work.contains("CANAVERAL_CORE_PROFILE"), "{work}");
            let default = connection(&session, address, Some("default")).join(" ");
            assert!(!default.contains("--profile"), "{default}");
            assert!(default.contains("CANAVERAL_CORE_PROFILE"), "{default}");
            // A lone session file has no profile to name.
            let lone = connection(&session, address, None).join(" ");
            assert!(!lone.contains("PROFILE"), "{lone}");
        }
    }

    #[test]
    fn other_screens_say_they_are_not_built() {
        assert_eq!(
            not_built(Route::Nodes),
            ["The Nodes screen is not built yet."]
        );
    }
}
