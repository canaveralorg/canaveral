use serde_json::Value;
use std::fmt;
use zeroize::{Zeroize, Zeroizing};

/// A secret text. Its `Debug` output does not show it, and its memory is
/// cleared when it is dropped.
#[derive(Clone, Eq, PartialEq)]
pub struct Secret(Zeroizing<String>);

impl Secret {
    pub fn new(text: String) -> Self {
        Self(Zeroizing::new(text))
    }

    /// Read the secret. A copy of it is not cleared.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("Secret([redacted])")
    }
}

/// A request body, which can hold a password or a new credential.
pub(crate) struct Body(pub Value);

impl Drop for Body {
    fn drop(&mut self) {
        clear(&mut self.0);
    }
}

fn clear(value: &mut Value) {
    match value {
        Value::String(text) => text.zeroize(),
        Value::Array(items) => items.iter_mut().for_each(clear),
        Value::Object(fields) => fields.values_mut().for_each(clear),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn secrets_stay_out_of_debug_output_and_bodies_are_cleared() {
        let secret = Secret::new("hunter2".into());
        assert_eq!(secret.expose(), "hunter2");
        assert!(!format!("{secret:?}").contains("hunter2"));

        let mut body = json!({"password": "hunter2", "keys": [{"key": "hunter2"}], "count": 2});
        clear(&mut body);
        assert_eq!(
            body,
            json!({"password": "", "keys": [{"key": ""}], "count": 2})
        );
    }
}
