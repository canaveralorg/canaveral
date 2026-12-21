//! What the interface says. Every visible or spoken string is here, in
//! [`Route::title`](super::route::Route::title) or in
//! [`errors`](super::errors), so it can be translated. A screen with many
//! words has a module of its own.

#[path = "../../access/model/text/account.rs"]
pub mod account;
#[path = "../../cluster/model/text/cluster.rs"]
pub mod cluster;
#[path = "../../storage/model/text/databases.rs"]
pub mod databases;
pub mod dialogs;
#[path = "../../cluster/model/text/installation.rs"]
pub mod installation;
#[path = "../../access/model/text/members.rs"]
pub mod members;
#[path = "../../cluster/model/text/nodes.rs"]
pub mod nodes;
#[path = "../../access/model/text/organisations.rs"]
pub mod organisations;
#[path = "../../compute/model/text/permanent.rs"]
pub mod permanent;
#[path = "../../access/model/text/projects.rs"]
pub mod projects;
#[path = "../../compute/model/text/queue.rs"]
pub mod queue;
#[path = "../../networking/model/text/routes.rs"]
pub mod routes;
#[path = "../../compute/model/text/vms.rs"]
pub mod vms;

use canaveral_sdk::types::OrganisationRole;

use super::{
    errors::Wording,
    session::{ProfileRow, Session, SignedOut},
};

pub const APP_NAME: &str = "Canaveral Console";
pub const NAVIGATION: &str = "Screens";
pub const BACK: &str = "Back";
pub const FORWARD: &str = "Forward";
pub const GO_MENU: &str = "Go";
pub const QUIT: &str = "Quit Canaveral Console";
pub const TRY_AGAIN: &str = "Try again";
pub const CONNECTING: &str = "Connecting…";
pub const LOADING: &str = "Loading…";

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

pub const SIGN_IN_SECTION: &str = "Sign in";
pub const PASSWORD: &str = "Password";
pub const SIGN_IN: &str = "Sign in";
pub const SIGNING_IN: &str = "Signing in…";
pub const SIGN_OUT: &str = "Sign out";
pub const SIGNING_OUT: &str = "Signing out…";

pub const PROFILES_SECTION: &str = "Profiles";
pub const PROFILE_NAME: &str = "Profile name";
pub const ADDRESS: &str = "Address";
pub const CA_CERTIFICATE_FILE: &str = "Certificate authority file (https only)";
pub const ADD_PROFILE: &str = "Add a profile";
pub const SAVE_PROFILE: &str = "Save profile";
pub const CANCEL: &str = "Cancel";
pub const REMOVE: &str = "Remove";
pub const USE: &str = "Use";
pub const NO_PROFILES: &str = "No profile is saved yet.";

pub const SETUP_SECTION: &str = "Set up an account";
pub const SETUP_INTRO: &str = "Use the setup credential that the operator gave you. It works once.";
pub const SETUP_CREDENTIAL: &str = "Setup credential";
pub const DISPLAY_NAME: &str = "Your name";
pub const NEW_PASSWORD: &str = "New password";
pub const REPEAT_PASSWORD: &str = "New password again";
pub const SET_UP: &str = "Set up account";

/// How to sign in with the command line tool, the second way.
const SIGN_IN_WITH_TOOL: &str =
    "Sign in here, or with the command canaveral login: the Console and the command share the session.";

/// The profile, if it is worth naming: every profile but `default`.
fn named(profile: Option<&str>) -> Option<&str> {
    profile.filter(|profile| *profile != "default")
}

/// How to sign in to the profile in use.
fn sign_in(profile: Option<&str>) -> String {
    match named(profile) {
        None => SIGN_IN_WITH_TOOL.into(),
        Some(profile) => format!(
            "Sign in here, or with the command canaveral login --profile {profile}: the Console and the command share the session."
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
        ],
        Session::SignedOut(SignedOut::OtherInstallation) => vec![
            "Your saved session is for another installation.".into(),
            match (profile, named(profile)) {
                (None, _) => format!(
                    "The Console uses {address}. Sign in to it here or with canaveral login, or set CANAVERAL_CORE_API to the installation you signed in to."
                ),
                (Some(_), None) => format!(
                    "The Console uses {address}. Sign in to it here or with canaveral login, or use the profile you signed in with: choose it below, or set CANAVERAL_CORE_PROFILE."
                ),
                (Some(_), Some(profile)) => format!(
                    "The Console uses {address}. Sign in to it here or with canaveral login --profile {profile}, or use the profile you signed in with: choose it below, or set CANAVERAL_CORE_PROFILE."
                ),
            },
        ],
        Session::SignedOut(SignedOut::Unusable(wording)) => wording_paragraphs(wording),
        Session::Expired => vec![
            format!("Your session with {address} has ended."),
            match profile {
                None => SIGN_IN_WITH_TOOL.into(),
                Some(_) => format!(
                    "{} Or choose another profile below, or set CANAVERAL_CORE_PROFILE to one.",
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
        session => unavailable(session),
    }
}

/// What a screen that reads from the API says while nobody is signed in.
pub fn unavailable(session: &Session) -> Vec<String> {
    match session {
        Session::Connecting => vec![CONNECTING.into()],
        Session::SignedIn(_) => Vec::new(),
        Session::SignedOut(_) => vec![
            "You are not signed in.".into(),
            "Sign in on the Connection screen.".into(),
        ],
        Session::Expired => vec![
            "Your session has ended.".into(),
            "Sign in again on the Connection screen.".into(),
        ],
        Session::ConnectionLost(wording) => wording_paragraphs(wording),
    }
}

pub fn role(role: &OrganisationRole) -> &'static str {
    match role {
        OrganisationRole::Owner => "Owner",
        OrganisationRole::Member => "Member",
        // A role that this version does not know.
        OrganisationRole::Unknown(_) => "Other role",
    }
}

/// The account ID of an account that was just set up, which the person signs
/// in with from now on.
pub fn new_account(account_id: &str) -> Vec<String> {
    vec![
        format!("Your account ID is {account_id}."),
        "Keep it: you sign in with it and your password.".into(),
    ]
}

/// A profile in the list, as it is read out: its name, its address and
/// whether it is signed in or in use.
pub fn profile_row(row: &ProfileRow) -> String {
    let mut text = format!("{}, {}", row.name, row.address);
    if row.signed_in {
        text.push_str(", signed in");
    }
    if row.current {
        text.push_str(", in use");
    }
    text
}

/// What a profile in the list shows below its name.
pub fn profile_detail(row: &ProfileRow) -> String {
    if row.signed_in {
        format!("{} · signed in", row.address)
    } else {
        row.address.clone()
    }
}

/// The name of the button that switches to a profile.
pub fn use_profile(name: &str) -> String {
    format!("Use profile {name}")
}

/// The name of the button that removes a profile.
pub fn remove_profile(name: &str) -> String {
    format!("Remove profile {name}")
}

/// The question before a profile is removed, one paragraph each.
pub fn confirm_removal(row: &ProfileRow) -> Vec<String> {
    let mut text = vec![format!("Remove the profile {}?", row.name)];
    text.push(if row.signed_in {
        "The Console signs its session out first, as canaveral logout does.".into()
    } else {
        "It has no session.".into()
    });
    text
}

pub fn wording_paragraphs(wording: &Wording) -> Vec<String> {
    vec![wording.what.to_string(), wording.then.to_string()]
}

#[cfg(test)]
mod tests {
    use canaveral_sdk::types::{Account, Me};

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
                id: "0b7d6c1e-3f2a-4c5d-8e9f-a0b1c2d3e4f5".parse().unwrap(),
                display_name: "Ada Example".into(),
                created_at: 1_765_756_800,
                operator: false,
                version: 4,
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
}
