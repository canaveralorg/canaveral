//! Whether the Console has an installation to talk to.

use super::route::Route;

/// Signing in is not built yet, so there is only one state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Session {
    /// Signed out, with no connection configured.
    #[default]
    NotConfigured,
}

impl Session {
    /// The screen the application opens on.
    pub fn start(self) -> Route {
        match self {
            Session::NotConfigured => Route::Connection,
        }
    }
}
