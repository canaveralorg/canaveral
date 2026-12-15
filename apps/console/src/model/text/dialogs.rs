//! What the dialogs say that change something or show a secret once.

pub const SENDING: &str = "Sending…";

/// The one-time credential dialog.
pub const SHOWN_ONCE: &str =
    "This is shown once. Copy it and keep it somewhere safe: the Console cannot show it again.";
pub const COPY: &str = "Copy";
pub const COPIED: &str = "Copied to the clipboard.";
pub const SAVED_IT: &str = "I have saved it";
/// The title of the one-time dialog for a credential that has no title of
/// its own.
pub const CREDENTIAL: &str = "Credential";

/// When a credential that was just issued expires, as the API said, for the
/// dialog that shows it once.
pub fn expiry(expires_at: Option<u64>) -> Vec<String> {
    match expires_at {
        Some(at) => vec![format!(
            "It expires on {}.",
            crate::model::format::moment(at)
        )],
        None => Vec::new(),
    }
}
