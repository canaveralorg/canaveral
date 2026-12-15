//! What the generated wire types in `generated/types.rs` share: the string
//! enums with a fallback, the unions and the check that a decoded value fits
//! the contract. See src/sdk/rust/guide.md.

use serde::{de::DeserializeOwned, Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::ErrorCode;

/// Whether a decoded value fits the contract: the values the contract fixes
/// match, and no enum holds a value this version of the SDK does not know.
/// A union picks its variant by it.
pub(crate) trait Fits {
    fn fits(&self) -> bool;
}

macro_rules! fits_always {
    ($($type:ty),+) => {$(
        impl Fits for $type {
            fn fits(&self) -> bool {
                true
            }
        }
    )+};
}
fits_always!(String, bool, u64, i64, f64, (), Value, uuid::Uuid);

impl<T: Fits> Fits for Option<T> {
    fn fits(&self) -> bool {
        self.as_ref().is_none_or(Fits::fits)
    }
}

impl<T: Fits> Fits for Vec<T> {
    fn fits(&self) -> bool {
        self.iter().all(Fits::fits)
    }
}

impl<T: Fits> Fits for std::collections::BTreeMap<String, T> {
    fn fits(&self) -> bool {
        self.values().all(Fits::fits)
    }
}

impl Fits for ErrorCode {
    fn fits(&self) -> bool {
        !matches!(self, Self::Unknown(_))
    }
}

impl Serialize for ErrorCode {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for ErrorCode {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(|code| Self::from(code.as_str()))
    }
}

/// Whether `value` encodes as the JSON text `expected`.
pub(crate) fn is_const<T: Serialize>(value: &T, expected: &str) -> bool {
    let expected: Option<Value> = serde_json::from_str(expected).ok();
    expected.is_some() && serde_json::to_value(value).ok() == expected
}

/// Decodes an optional, nullable field: present, even as `null`, is `Some`.
pub(crate) fn present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

/// The variant a union decodes to. A variant that fits and encodes back to the
/// same JSON wins; then one that fits; then any that decodes. Earlier
/// variants win ties.
pub(crate) struct Choice<'a, T> {
    value: &'a Value,
    best: Option<(u8, T)>,
}

impl<'a, T> Choice<'a, T> {
    pub(crate) fn new(value: &'a Value) -> Self {
        Self { value, best: None }
    }

    pub(crate) fn variant<V>(&mut self, wrap: fn(V) -> T)
    where
        V: DeserializeOwned + Serialize + Fits,
    {
        if matches!(self.best, Some((2, _))) {
            return;
        }
        let Ok(decoded) = V::deserialize(self.value) else {
            return;
        };
        let rank = if !decoded.fits() {
            0
        } else if serde_json::to_value(&decoded).ok().as_ref() == Some(self.value) {
            2
        } else {
            1
        };
        if self.best.as_ref().is_none_or(|(best, _)| rank > *best) {
            self.best = Some((rank, wrap(decoded)));
        }
    }

    pub(crate) fn finish<E: serde::de::Error>(self, name: &str) -> Result<T, E> {
        self.best
            .map(|(_, value)| value)
            .ok_or_else(|| E::custom(format!("the value matches no variant of {name}")))
    }
}

/// A string enum with an `Unknown(String)` fallback for values this version
/// of the SDK does not know.
macro_rules! string_enum {
    ($name:ident { $($variant:ident => $value:literal,)* }) => {
        #[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
        pub enum $name {
            $(
                #[doc = concat!("`", $value, "`")]
                $variant,
            )*
            /// A value that this version of the SDK does not know.
            Unknown(String),
        }

        impl $name {
            /// Every value this version of the SDK knows.
            pub const KNOWN: &'static [Self] = &[$(Self::$variant,)*];

            /// The value as the API spells it.
            pub fn as_str(&self) -> &str {
                match self {
                    $(Self::$variant => $value,)*
                    Self::Unknown(value) => value,
                }
            }
        }

        impl From<&str> for $name {
            fn from(value: &str) -> Self {
                match value {
                    $($value => Self::$variant,)*
                    _ => Self::Unknown(value.to_owned()),
                }
            }
        }

        impl Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(self.as_str())
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                String::deserialize(deserializer).map(|value| Self::from(value.as_str()))
            }
        }

        impl Fits for $name {
            fn fits(&self) -> bool {
                !matches!(self, Self::Unknown(_))
            }
        }
    };
}
pub(crate) use string_enum;

/// A `oneOf` or `anyOf`: one variant per alternative, encoded as the
/// alternative itself.
macro_rules! union {
    ($name:ident { $($variant:ident($type:ty),)+ }) => {
        #[derive(Clone, Debug, PartialEq)]
        pub enum $name {
            $($variant($type),)+
        }

        impl Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                match self {
                    $(Self::$variant(value) => value.serialize(serializer),)+
                }
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let value = serde_json::Value::deserialize(deserializer)?;
                let mut choice = crate::generated_support::Choice::new(&value);
                $(choice.variant::<$type>(Self::$variant);)+
                choice.finish(stringify!($name))
            }
        }

        impl Fits for $name {
            fn fits(&self) -> bool {
                match self {
                    $(Self::$variant(value) => value.fits(),)+
                }
            }
        }
    };
}
pub(crate) use union;
