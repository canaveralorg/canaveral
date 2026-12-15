//! The checks a form makes before it sends anything.

use canaveral_sdk::types::Id;

use super::errors::{self, Wording};

/// The account ID that a person typed, as `canaveral login` reads it.
pub fn account_id(text: &str) -> Result<Id, Wording> {
    Id::parse_str(text.trim()).map_err(|_| errors::ACCOUNT_ID_INVALID)
}

/// A name for something, such as an account or an organisation, without the
/// spaces around it. The API checks the rest.
pub fn name(text: &str) -> Result<String, Wording> {
    match text.trim() {
        "" => Err(errors::NAME_MISSING),
        name => Ok(name.to_owned()),
    }
}

/// The account ID of the first owner of a new organisation.
pub fn first_owner(text: &str) -> Result<Id, Wording> {
    Id::parse_str(text.trim()).map_err(|_| errors::FIRST_OWNER_INVALID)
}

/// What a new account needs besides its setup credential: a name, and the same
/// password twice.
pub fn new_account(display_name: &str, password: &str, repeated: &str) -> Result<(), Wording> {
    if display_name.trim().is_empty() {
        return Err(errors::DISPLAY_NAME_MISSING);
    }
    if password.is_empty() {
        return Err(errors::PASSWORD_MISSING);
    }
    if password != repeated {
        return Err(errors::PASSWORDS_DIFFER);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_account_id_is_a_uuid() {
        let id = "0b7d6c1e-3f2a-4c5d-8e9f-a0b1c2d3e4f5";
        assert_eq!(account_id(&format!(" {id}\n")).unwrap().to_string(), id);
        for text in ["", "ada", "0b7d6c1e-3f2a"] {
            assert_eq!(account_id(text), Err(errors::ACCOUNT_ID_INVALID));
        }
    }

    #[test]
    fn a_name_is_trimmed_and_not_empty() {
        assert_eq!(name("  Example Lab \n"), Ok("Example Lab".into()));
        assert_eq!(name(" \t"), Err(errors::NAME_MISSING));
        let id = "0b7d6c1e-3f2a-4c5d-8e9f-a0b1c2d3e4f5";
        assert_eq!(first_owner(id).unwrap().to_string(), id);
        assert_eq!(first_owner("ada"), Err(errors::FIRST_OWNER_INVALID));
    }

    #[test]
    fn a_new_account_needs_a_name_and_the_same_password_twice() {
        assert_eq!(new_account("Ada", "secret", "secret"), Ok(()));
        assert_eq!(
            new_account(" ", "secret", "secret"),
            Err(errors::DISPLAY_NAME_MISSING)
        );
        assert_eq!(new_account("Ada", "", ""), Err(errors::PASSWORD_MISSING));
        assert_eq!(
            new_account("Ada", "secret", "secrets"),
            Err(errors::PASSWORDS_DIFFER)
        );
    }
}
