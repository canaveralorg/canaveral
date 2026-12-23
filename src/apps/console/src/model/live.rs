//! What a screen knows about data it reads from the API. The entity that
//! reads it is `crate::api::live`; this is its plain state, without GPUI.

use super::errors::Wording;

/// The last answer to a screen's read, or the state before an answer.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum LiveState<T> {
    /// Nobody is signed in, so there is nothing to read.
    #[default]
    SignedOut,
    /// A read is on its way.
    Loading,
    Loaded(T),
    /// The API answered, with nothing to show.
    Empty,
    /// The read failed. Try again reads once more.
    Failed(Wording),
}

impl<T> LiveState<T> {
    /// The state after a read answered. `is_empty` is the screen's own rule
    /// for an answer with nothing to show.
    pub fn answered(answer: Result<T, Wording>, is_empty: impl Fn(&T) -> bool) -> Self {
        match answer {
            Ok(value) if is_empty(&value) => Self::Empty,
            Ok(value) => Self::Loaded(value),
            Err(wording) => Self::Failed(wording),
        }
    }

    pub fn loaded(&self) -> Option<&T> {
        match self {
            Self::Loaded(value) => Some(value),
            _ => None,
        }
    }

    pub fn is_loading(&self) -> bool {
        matches!(self, Self::Loading)
    }

    /// Whether the API answered, with data or without.
    pub fn has_answered(&self) -> bool {
        matches!(self, Self::Loaded(_) | Self::Empty)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wording() -> Wording {
        Wording {
            what: "What.".into(),
            then: "Then.".into(),
        }
    }

    #[test]
    fn an_answer_is_loaded_or_empty_by_the_screens_rule() {
        let empty = |items: &Vec<u8>| items.is_empty();
        assert_eq!(
            LiveState::answered(Ok(vec![1]), empty),
            LiveState::Loaded(vec![1])
        );
        assert_eq!(LiveState::answered(Ok(vec![]), empty), LiveState::Empty);
        // Another screen counts an empty list as data.
        assert_eq!(
            LiveState::answered(Ok(Vec::<u8>::new()), |_| false),
            LiveState::Loaded(vec![])
        );
    }

    #[test]
    fn a_failed_read_keeps_its_wording() {
        let state = LiveState::<u8>::answered(Err(wording()), |_| false);
        assert_eq!(state, LiveState::Failed(wording()));
        assert!(!state.has_answered());
        assert_eq!(state.loaded(), None);
    }

    #[test]
    fn only_an_answer_has_answered() {
        assert_eq!(LiveState::<u8>::default(), LiveState::SignedOut);
        for state in [LiveState::<u8>::SignedOut, LiveState::Loading] {
            assert!(!state.has_answered());
            assert_eq!(state.loaded(), None);
        }
        assert!(LiveState::<u8>::Loading.is_loading());
        assert!(LiveState::<u8>::Empty.has_answered());
        assert_eq!(LiveState::Loaded(3).loaded(), Some(&3));
    }
}
