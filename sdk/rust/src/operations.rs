//! One method per API operation. `canaveral-sdk-codegen` writes them from
//! `api/openapi.yaml`: the route table in `generated/routes.rs`, the methods
//! in `generated/operations.rs` and their query options in
//! `generated/options.rs`. This module holds the macros those files invoke,
//! and `tests/contract.rs` compares every request with the contract.

use uuid::Uuid;

use crate::generated::routes;

/// Where the API serves an operation and what the operation takes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Route {
    /// The `operationId` in the API description.
    pub operation_id: &'static str,
    pub method: &'static str,
    /// Path template below `/api/v1`.
    pub path: &'static str,
    pub query: &'static [&'static str],
    /// The operation takes the resource version as `If-Match`.
    pub versioned: bool,
    /// The operation takes a JSON body.
    pub body: bool,
}

/// Every operation that this SDK covers.
pub fn routes() -> impl Iterator<Item = &'static Route> {
    routes::ROUTES.iter()
}

/// The options of [`crate::CanaveralClient::get_service`], under the name
/// they had before the methods were generated.
#[deprecated(note = "use GetServiceOptions")]
pub type ServiceOptions = crate::generated::options::GetServiceOptions;

/// Which host-local output [`crate::CanaveralClient::get_service`] reads,
/// under the name it had before the methods were generated.
#[deprecated(note = "use GetServiceOutput")]
pub type ServiceOutput = crate::generated::options::GetServiceOutput;

/// The options of [`crate::CanaveralClient::explain_placement`], under the
/// name they had before the methods were generated.
#[deprecated(note = "use ExplainPlacementOptions")]
pub type PlacementOptions = crate::generated::options::ExplainPlacementOptions;

/// The options of [`crate::CanaveralClient::list_grant_candidates`], under
/// the name they had before the methods were generated.
#[deprecated(note = "use ListGrantCandidatesOptions")]
pub type GrantCandidateOptions = crate::generated::options::ListGrantCandidatesOptions;

/// Query parameters of an operation.
pub(crate) trait QueryOptions {
    const NAMES: &'static [&'static str];
    fn pairs(self) -> Vec<(&'static str, String)>;
}

/// One options struct per operation with query parameters. Each field names
/// the query parameter it fills.
macro_rules! options {
    ($(
        $(#[$doc:meta])*
        $name:ident { $($(#[$field_doc:meta])* $field:ident: $type:ty => $query:literal,)+ }
    )+) => {$(
        $(#[$doc])*
        #[derive(Clone, Debug, Eq, PartialEq)]
        pub struct $name { $($(#[$field_doc])* pub $field: $type,)+ }

        impl $crate::operations::QueryOptions for $name {
            const NAMES: &'static [&'static str] = &[$($query),+];

            fn pairs(self) -> Vec<(&'static str, String)> {
                let mut pairs = Vec::new();
                $($crate::operations::QueryValue::add_to(self.$field, &mut pairs, $query);)+
                pairs
            }
        }

        #[cfg(feature = "testing")]
        impl $name {
            pub(crate) fn sample() -> Self {
                Self { $($field: $crate::operations::Sample::sample($query),)+ }
            }
        }
    )+};
}
pub(crate) use options;

pub(crate) trait QueryValue {
    fn add_to(self, pairs: &mut Vec<(&'static str, String)>, name: &'static str);
}

macro_rules! plain_values {
    ($($type:ty),+) => {$(
        impl QueryValue for $type {
            fn add_to(self, pairs: &mut Vec<(&'static str, String)>, name: &'static str) {
                pairs.push((name, self.to_string()));
            }
        }
    )+};
}
plain_values!(bool, u16, u64, String, Uuid);

impl<T: QueryValue> QueryValue for Option<T> {
    fn add_to(self, pairs: &mut Vec<(&'static str, String)>, name: &'static str) {
        if let Some(value) = self {
            value.add_to(pairs, name);
        }
    }
}

/// Array parameters use OpenAPI's form style without explode: one
/// comma-separated value.
impl QueryValue for Vec<Uuid> {
    fn add_to(self, pairs: &mut Vec<(&'static str, String)>, name: &'static str) {
        if !self.is_empty() {
            let ids: Vec<_> = self.iter().map(Uuid::to_string).collect();
            pairs.push((name, ids.join(",")));
        }
    }
}

/// The string enums that query parameters take, sent as the API spells them.
macro_rules! query_enums {
    ($($type:ty),+) => {$(
        impl $crate::operations::QueryValue for $type {
            fn add_to(self, pairs: &mut Vec<(&'static str, String)>, name: &'static str) {
                pairs.push((name, self.as_str().to_owned()));
            }
        }

        #[cfg(feature = "testing")]
        impl $crate::operations::Sample for $type {
            fn sample(_: &'static str) -> Self {
                Self::KNOWN[Self::KNOWN.len() - 1].clone()
            }
        }
    )+};
}
pub(crate) use query_enums;

/// A sample value of a path or query parameter, derived from its name in the
/// API description, for the contract test.
#[cfg(feature = "testing")]
#[doc(hidden)]
pub fn sample_id(name: &str) -> Uuid {
    use sha2::{Digest, Sha256};
    let hash = Sha256::digest(name.as_bytes());
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&hash[..16]);
    uuid::Builder::from_random_bytes(bytes).into_uuid()
}

/// `organisation_id` as the API description names it: `organisationId`.
#[cfg(feature = "testing")]
pub(crate) fn camel(snake: &str) -> String {
    let mut parts = snake.split('_');
    let mut name = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        let mut letters = part.chars();
        name.extend(letters.next().map(|first| first.to_ascii_uppercase()));
        name.push_str(letters.as_str());
    }
    name
}

/// A sample value of each type of query parameter.
#[cfg(feature = "testing")]
pub(crate) trait Sample {
    fn sample(name: &'static str) -> Self;
}

#[cfg(feature = "testing")]
mod samples {
    use super::{sample_id, Sample};
    use uuid::Uuid;

    impl Sample for String {
        fn sample(name: &'static str) -> Self {
            format!("{name}-value")
        }
    }
    impl Sample for u16 {
        fn sample(_: &'static str) -> Self {
            7
        }
    }
    impl Sample for u64 {
        fn sample(_: &'static str) -> Self {
            9
        }
    }
    impl Sample for bool {
        fn sample(_: &'static str) -> Self {
            true
        }
    }
    impl Sample for Uuid {
        fn sample(name: &'static str) -> Self {
            sample_id(name)
        }
    }
    impl<T: Sample> Sample for Option<T> {
        fn sample(name: &'static str) -> Self {
            Some(T::sample(name))
        }
    }
    impl Sample for Vec<Uuid> {
        fn sample(name: &'static str) -> Self {
            vec![sample_id(name), sample_id(&format!("{name}+"))]
        }
    }
}

macro_rules! or {
    ($default:expr) => {
        $default
    };
    ($default:expr, $value:expr) => {
        $value
    };
}
pub(crate) use or;

/// Whether two lists of names are equal, at compile time.
pub(crate) const fn same_names(left: &[&str], right: &[&str]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut index = 0;
    while index < left.len() {
        let (a, b) = (left[index].as_bytes(), right[index].as_bytes());
        if a.len() != b.len() {
            return false;
        }
        let mut byte = 0;
        while byte < a.len() {
            if a[byte] != b[byte] {
                return false;
            }
            byte += 1;
        }
        index += 1;
    }
    true
}

/// The number of `{parameter}` segments of a path template.
pub(crate) const fn path_parameters(path: &str) -> usize {
    let bytes = path.as_bytes();
    let (mut count, mut index) = (0, 0);
    while index < bytes.len() {
        if bytes[index] == b'{' {
            count += 1;
        }
        index += 1;
    }
    count
}

/// One method per operation. The route comes from the table generated from
/// the contract; the compiler checks that each signature matches it.
macro_rules! operations {
    ($(
        $(#[$doc:meta])*
        $name:ident: $route:ident ($($param:ident),*)
        $(if_match [$version:ident])?
        $(query [$options:ident: $options_type:ident])?
        $(json [$body:ident])?;
    )+) => {
        $(
            const _: () = assert!(
                $crate::generated::routes::$route.versioned
                    == $crate::operations::or!(false $(, { let _ = stringify!($version); true })?)
                    && $crate::generated::routes::$route.body
                        == $crate::operations::or!(false $(, { let _ = stringify!($body); true })?)
                    && $crate::operations::same_names(
                        $crate::generated::routes::$route.query,
                        $crate::operations::or!(&[] $(, <$options_type as $crate::operations::QueryOptions>::NAMES)?),
                    )
                    && $crate::operations::path_parameters($crate::generated::routes::$route.path)
                        == <[&str]>::len(&[$(stringify!($param)),*]),
                concat!("the signature of ", stringify!($name), " does not match the contract"),
            );
        )+

        impl $crate::CanaveralClient {$(
            $(#[$doc])*
            pub fn $name(
                &self
                $(, $param: $crate::Uuid)*
                $(, $version: u64)?
                $(, $options: $options_type)?
                $(, $body: ::serde_json::Value)?
            ) -> $crate::Call {
                $crate::Call::new(self, &$crate::generated::routes::$route, &[$($param.to_string()),*])
                    $(.version($version))?
                    $(.query($crate::operations::QueryOptions::pairs($options)))?
                    $(.body($body))?
            }
        )+}

        #[cfg(feature = "testing")]
        impl $crate::CanaveralClient {
            /// One call of each operation above with sample arguments, for the
            /// contract test. A path parameter's value is
            /// [`sample_id`](crate::sample_id) of its name in the API
            /// description.
            #[doc(hidden)]
            pub fn sample_calls(&self) -> Vec<$crate::Call> {
                vec![$(
                    self.$name(
                        $($crate::operations::sample_id(&$crate::operations::camel(stringify!($param))),)*
                        $({ let _ = stringify!($version); 3 },)?
                        $(<$options_type>::sample(),)?
                        $({ let _ = stringify!($body); ::serde_json::json!({"sample": $crate::generated::routes::$route.operation_id}) },)?
                    ),
                )+]
            }
        }
    };
}
pub(crate) use operations;
