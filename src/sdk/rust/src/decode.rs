//! Reading a body into a type while noting what the type left out.

use serde::de::DeserializeOwned;
use serde_json::Value;

/// A body read into a type, with the fields that the type does not declare.
///
/// A newer installation can add fields. A program that edits a resource and
/// sends the whole resource back would drop them, so it should refuse to
/// save, or start the edit from the raw JSON, when `unknown_fields` is not
/// empty. Nothing here checks the body against the API schema.
///
/// Fields that a type keeps in a `#[serde(flatten)]` map count as known. An
/// `#[serde(untagged)]` enum buffers its input, so fields it ignores are not
/// seen.
#[derive(Clone, Debug, PartialEq)]
pub struct Decoded<T> {
    pub value: T,
    /// JSON Pointers (RFC 6901) to the fields that the type ignored, in the
    /// order that they were read. `/spec/limits` names the `limits` field of `spec`.
    pub unknown_fields: Vec<String>,
}

impl<T> Decoded<T> {
    /// Whether the type declared every field of the body.
    pub fn is_complete(&self) -> bool {
        self.unknown_fields.is_empty()
    }
}

impl<T: DeserializeOwned> Decoded<T> {
    /// Read any JSON value, such as the resource of a watch message.
    pub fn from_json(data: &Value) -> Result<Self, serde_json::Error> {
        let mut unknown_fields = Vec::new();
        let value = serde_ignored::deserialize(data, |path| {
            let mut pointer = String::new();
            push(&mut pointer, &path);
            unknown_fields.push(pointer);
        })?;
        Ok(Self {
            value,
            unknown_fields,
        })
    }
}

fn push(pointer: &mut String, path: &serde_ignored::Path<'_>) {
    use serde_ignored::Path;
    match path {
        Path::Root => {}
        Path::Seq { parent, index } => {
            push(pointer, parent);
            pointer.push('/');
            pointer.push_str(&index.to_string());
        }
        Path::Map { parent, key } => {
            push(pointer, parent);
            pointer.push('/');
            pointer.push_str(&key.replace('~', "~0").replace('/', "~1"));
        }
        Path::Some { parent }
        | Path::NewtypeStruct { parent }
        | Path::NewtypeVariant { parent } => {
            push(pointer, parent);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;
    use serde_json::json;

    #[derive(Debug, Deserialize, PartialEq)]
    struct Spec {
        image: String,
        ports: Vec<Port>,
        limits: Option<Limits>,
    }

    #[derive(Debug, Deserialize, PartialEq)]
    struct Port {
        number: u16,
    }

    #[derive(Debug, Deserialize, PartialEq)]
    struct Limits {
        memory: u64,
    }

    #[test]
    fn unknown_fields_are_named_by_json_pointer() {
        let body = json!({
            "image": "web", "a/b~c": 1,
            "ports": [{"number": 80}, {"number": 443, "protocol": "tcp"}],
            "limits": {"memory": 1, "cpu": {"shares": 2}},
        });
        let decoded = Decoded::<Spec>::from_json(&body).unwrap();
        assert_eq!(decoded.value.ports[1].number, 443);
        assert_eq!(
            decoded.unknown_fields,
            ["/a~1b~0c", "/limits/cpu", "/ports/1/protocol"]
        );
        assert!(!decoded.is_complete());

        let known = json!({"image": "web", "ports": [], "limits": null});
        assert!(Decoded::<Spec>::from_json(&known).unwrap().is_complete());
        assert!(Decoded::<Spec>::from_json(&json!({"image": 1})).is_err());
    }
}
