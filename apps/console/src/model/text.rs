//! What the interface says. Every visible or spoken string is here or in
//! [`Route::title`](super::route::Route::title), so it can be translated.

use super::{route::Route, session::Session};

pub const APP_NAME: &str = "Canaveral Console";
pub const NAVIGATION: &str = "Screens";
pub const BACK: &str = "Back";
pub const FORWARD: &str = "Forward";
pub const GO_MENU: &str = "Go";
pub const QUIT: &str = "Quit Canaveral Console";

/// The connection, in a few words, for the foot of the navigation.
pub fn session_status(session: Session) -> &'static str {
    match session {
        Session::NotConfigured => "Not connected",
    }
}

/// What a screen says, one paragraph each.
pub fn paragraphs(route: Route, session: Session) -> Vec<String> {
    match (route, session) {
        (Route::Connection, Session::NotConfigured) => vec![
            "No connection is configured.".into(),
            "You are signed out. Adding a connection is not built yet.".into(),
        ],
        _ => vec![format!("The {} screen is not built yet.", route.title())],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_signed_out_screen_says_there_is_no_connection() {
        let session = Session::default();
        let text = paragraphs(session.start(), session);
        assert_eq!(text[0], "No connection is configured.");
    }

    #[test]
    fn every_other_screen_says_it_is_not_built() {
        for route in Route::all().filter(|route| *route != Route::Connection) {
            assert_eq!(
                paragraphs(route, Session::default()),
                [format!("The {} screen is not built yet.", route.title())]
            );
        }
    }
}
