//! The constraints of the contract, checked on decoded values.
//!
//! The generated types carry their constraints as [`Check`] lists. A check
//! runs on the JSON form of a value, so one implementation serves every type,
//! and a null (an absent optional value) passes every check.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Mutex, OnceLock};

use regex::Regex;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Number, Value};

/// A numeric bound, exact for every 64-bit integer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Num {
    Int(i128),
    Float(f64),
}

/// One constraint of the contract.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Check {
    MinLength(u64),
    MaxLength(u64),
    Pattern(&'static str),
    Uuid,
    Minimum(Num),
    Maximum(Num),
    ExclusiveMinimum(Num),
    ExclusiveMaximum(Num),
    MultipleOf(Num),
    MinItems(u64),
    MaxItems(u64),
    UniqueItems,
    MinProperties(u64),
    MaxProperties(u64),
    /// The JSON text of the only allowed value.
    Const(&'static str),
    /// The JSON texts of the allowed values.
    Enum(&'static [&'static str]),
    /// Every check of at least one list holds.
    Any(&'static [&'static [Check]]),
    /// Every check holds for each array item.
    Items(&'static [Check]),
}

/// A value that breaks the contract, with the JSON Pointer of the value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invalid {
    pub pointer: String,
    pub reason: String,
}

impl Invalid {
    pub fn new(reason: impl Into<String>) -> Self {
        Self {
            pointer: String::new(),
            reason: reason.into(),
        }
    }

    /// The same failure one level down, under `token`.
    pub fn within(mut self, token: impl fmt::Display) -> Self {
        let token = token.to_string().replace('~', "~0").replace('/', "~1");
        self.pointer = format!("/{token}{}", self.pointer);
        self
    }
}

impl fmt::Display for Invalid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.pointer.is_empty() {
            write!(f, "{}", self.reason)
        } else {
            write!(f, "{}: {}", self.pointer, self.reason)
        }
    }
}

impl std::error::Error for Invalid {}

/// A decoded value that meets every constraint of the contract.
pub trait Validate {
    fn validate(&self) -> Result<(), Invalid>;
}

macro_rules! always_valid {
    ($($ty:ty),*) => {$(
        impl Validate for $ty {
            fn validate(&self) -> Result<(), Invalid> {
                Ok(())
            }
        }
    )*};
}

always_valid!((), String, u64, i64, f64, bool, Value);

impl<T: Validate> Validate for Option<T> {
    fn validate(&self) -> Result<(), Invalid> {
        self.as_ref().map_or(Ok(()), Validate::validate)
    }
}

impl<T: Validate> Validate for Box<T> {
    fn validate(&self) -> Result<(), Invalid> {
        (**self).validate()
    }
}

impl<T: Validate> Validate for Vec<T> {
    fn validate(&self) -> Result<(), Invalid> {
        for (index, item) in self.iter().enumerate() {
            item.validate().map_err(|e| e.within(index))?;
        }
        Ok(())
    }
}

impl<T: Validate> Validate for BTreeMap<String, T> {
    fn validate(&self) -> Result<(), Invalid> {
        for (key, item) in self {
            item.validate().map_err(|e| e.within(key))?;
        }
        Ok(())
    }
}

/// Runs `checks` on a value's JSON form.
pub fn value<T: Serialize>(value: &T, checks: &[Check]) -> Result<(), Invalid> {
    let json = serde_json::to_value(value).map_err(|error| Invalid::new(error.to_string()))?;
    json_value(&json, checks)
}

/// Runs `checks` on the field `name`.
pub fn field<T: Serialize>(field: &T, name: &str, checks: &[Check]) -> Result<(), Invalid> {
    value(field, checks).map_err(|e| e.within(name))
}

/// Decodes `value` as `T`, and says whether it also validates. `None` when
/// it does not have the shape of `T`.
pub fn variant<T: DeserializeOwned + Validate>(value: &Value) -> Option<(T, bool)> {
    let decoded: T = serde_json::from_value(value.clone()).ok()?;
    let valid = decoded.validate().is_ok();
    Some((decoded, valid))
}

/// Deserializes an optional nullable field: absent is `None`, null is
/// `Some(None)`, so both round-trip.
pub fn absent_or_null<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// Deserializes a required nullable field. Serde would read an absent
/// `Option` as `None`; with this, absence is an error and only null is
/// `None`.
pub fn present<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer)
}

/// Patterns the `regex` crate cannot compile, implemented by hand. Keep
/// equal to `HAND_WRITTEN_PATTERNS` in `canaveral-api-gen`.
pub const KNOWN_PATTERNS: [&str; 2] = [
    r"^(?!\.\.?(?:/|$)|\.canaveral-)[^/\x00]{1,255}(?:/(?!\.\.?(?:/|$)|\.canaveral-)[^/\x00]{1,255})*$",
    r"^(?:(?!\.\.?(?:/|$)|\.canaveral-)[^/\x00]{1,255}(?:/(?!\.\.?(?:/|$)|\.canaveral-)[^/\x00]{1,255})*)?$",
];

/// A relative path of one or more segments of 1 to 255 characters without
/// `/` or NUL, none of them `.` or `..` or starting with `.canaveral-`.
fn relative_path(text: &str, allow_empty: bool) -> bool {
    if text.is_empty() {
        return allow_empty;
    }
    text.split('/').all(|segment| {
        let length = segment.chars().count();
        (1..=255).contains(&length)
            && !segment.contains('\0')
            && segment != "."
            && segment != ".."
            && !segment.starts_with(".canaveral-")
    })
}

fn matches(pattern: &'static str, text: &str) -> bool {
    if pattern == KNOWN_PATTERNS[0] {
        return relative_path(text, false);
    }
    if pattern == KNOWN_PATTERNS[1] {
        return relative_path(text, true);
    }
    static CACHE: OnceLock<Mutex<BTreeMap<&'static str, Regex>>> = OnceLock::new();
    let mut cache = CACHE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    cache
        .entry(pattern)
        .or_insert_with(|| Regex::new(pattern).expect("the generator compiles every pattern"))
        .is_match(text)
}

fn int(number: &Number) -> Option<i128> {
    number
        .as_u64()
        .map(i128::from)
        .or_else(|| number.as_i64().map(i128::from))
}

/// `number` compared with `bound`.
fn compare(number: &Number, bound: Num) -> std::cmp::Ordering {
    match (int(number), bound) {
        (Some(value), Num::Int(bound)) => value.cmp(&bound),
        _ => {
            let value = number.as_f64().unwrap_or(f64::NAN);
            let bound = match bound {
                Num::Int(bound) => bound as f64,
                Num::Float(bound) => bound,
            };
            value
                .partial_cmp(&bound)
                .unwrap_or(std::cmp::Ordering::Less)
        }
    }
}

fn constant(text: &str) -> Value {
    serde_json::from_str(text).expect("the generator writes JSON constants")
}

fn json_value(json: &Value, checks: &[Check]) -> Result<(), Invalid> {
    if json.is_null() {
        return Ok(());
    }
    for check in checks {
        check_one(json, *check)?;
    }
    Ok(())
}

fn check_one(json: &Value, check: Check) -> Result<(), Invalid> {
    use std::cmp::Ordering::{Greater, Less};
    let fail = |reason: String| Err(Invalid::new(reason));
    match (check, json) {
        (Check::MinLength(min), Value::String(text)) if (text.chars().count() as u64) < min => {
            fail(format!("is shorter than {min} characters"))
        }
        (Check::MaxLength(max), Value::String(text)) if text.chars().count() as u64 > max => {
            fail(format!("is longer than {max} characters"))
        }
        (Check::Pattern(pattern), Value::String(text)) if !matches(pattern, text) => {
            fail(format!("does not match {pattern}"))
        }
        (Check::Uuid, Value::String(text)) if uuid::Uuid::parse_str(text).is_err() => {
            fail("is not a UUID".into())
        }
        (Check::Minimum(bound), Value::Number(n)) if compare(n, bound) == Less => {
            fail(format!("is below the minimum {bound:?}"))
        }
        (Check::Maximum(bound), Value::Number(n)) if compare(n, bound) == Greater => {
            fail(format!("is above the maximum {bound:?}"))
        }
        (Check::ExclusiveMinimum(bound), Value::Number(n)) if compare(n, bound) != Greater => {
            fail(format!("is not above {bound:?}"))
        }
        (Check::ExclusiveMaximum(bound), Value::Number(n)) if compare(n, bound) != Less => {
            fail(format!("is not below {bound:?}"))
        }
        (Check::MultipleOf(Num::Int(step)), Value::Number(n))
            if int(n).is_none_or(|value| step == 0 || value % step != 0) =>
        {
            fail(format!("is not a multiple of {step}"))
        }
        (Check::MinItems(min), Value::Array(items)) if (items.len() as u64) < min => {
            fail(format!("has fewer than {min} items"))
        }
        (Check::MaxItems(max), Value::Array(items)) if items.len() as u64 > max => {
            fail(format!("has more than {max} items"))
        }
        (Check::UniqueItems, Value::Array(items))
            if items
                .iter()
                .enumerate()
                .any(|(index, item)| items[..index].contains(item)) =>
        {
            fail("has duplicate items".into())
        }
        (Check::MinProperties(min), Value::Object(map)) if (map.len() as u64) < min => {
            fail(format!("has fewer than {min} properties"))
        }
        (Check::MaxProperties(max), Value::Object(map)) if map.len() as u64 > max => {
            fail(format!("has more than {max} properties"))
        }
        (Check::Const(text), value) if *value != constant(text) => fail(format!("is not {text}")),
        (Check::Enum(texts), value) if !texts.iter().any(|text| *value == constant(text)) => {
            fail(format!("is not one of {}", texts.join(", ")))
        }
        (Check::Any(alternatives), value)
            if !alternatives
                .iter()
                .any(|checks| json_value(value, checks).is_ok()) =>
        {
            fail("meets none of the alternatives".into())
        }
        (Check::Items(checks), Value::Array(items)) => {
            for (index, item) in items.iter().enumerate() {
                json_value(item, checks).map_err(|e| e.within(index))?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hand_written_patterns_follow_the_contract() {
        for path in ["a", "a/b", ".hidden", "a/.b", "x".repeat(255).as_str()] {
            assert!(matches(KNOWN_PATTERNS[0], path), "{path}");
        }
        for path in [
            "",
            "/a",
            "a/",
            "a//b",
            ".",
            "..",
            "a/../b",
            ".canaveral-x",
            "a/.canaveral-y",
            "a\0b",
            "x".repeat(256).as_str(),
        ] {
            assert!(!matches(KNOWN_PATTERNS[0], path), "{path:?}");
        }
        assert!(matches(KNOWN_PATTERNS[1], ""));
        assert!(!matches(KNOWN_PATTERNS[1], ".."));
    }

    #[test]
    fn bounds_are_exact_for_64_bit_integers() {
        let max = Value::from(u64::MAX);
        assert!(json_value(&max, &[Check::Maximum(Num::Int(u64::MAX as i128))]).is_ok());
        assert!(json_value(&max, &[Check::Maximum(Num::Int(u64::MAX as i128 - 1))]).is_err());
        assert!(json_value(&Value::from(-1), &[Check::Minimum(Num::Int(0))]).is_err());
        assert!(json_value(&Value::Null, &[Check::Minimum(Num::Int(0))]).is_ok());
    }
}
