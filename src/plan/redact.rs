// Copyright 2026 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! Removes secrets from what is shown.
//!
//! Three things are secret: everything in a Secret but its name, type and keys;
//! inline cloud-init data wherever it appears; and last-applied annotations,
//! which copy a whole object.

use serde_json::{Map, Value};

use crate::diff::{render, Segment};

pub const REDACTED: &str = "(redacted)";

fn hidden() -> Value {
    REDACTED.into()
}

/// The key without case or separators, so `user-data` is `userData`.
fn plain(key: &str) -> String {
    key.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn secret_key(key: &str) -> bool {
    matches!(
        plain(key).as_str(),
        "userdata" | "userdatabase64" | "userdatab64" | "networkdata" | "networkdatabase64"
    ) || key.to_ascii_lowercase().contains("last-applied")
}

/// `cloudInitNoCloud`, `cloudInitConfigDrive` and the like.
fn cloud_init_key(key: &str) -> bool {
    plain(key).starts_with("cloudinit")
}

/// The only parts of a cloud-init source that are shown: names of Secrets.
fn reference_key(key: &str) -> bool {
    matches!(key, "secretRef" | "networkDataSecretRef")
}

/// A Secret, also one embedded in another object.
fn is_secret(value: &Value) -> bool {
    value["kind"]
        .as_str()
        .is_some_and(|k| k.eq_ignore_ascii_case("secret"))
}

fn embedded_secret(value: &Value) -> bool {
    is_secret(value) && (value.get("data").is_some() || value.get("stringData").is_some())
}

/// The keys of a map with every value hidden.
fn keys_only(value: &Value) -> Value {
    match value {
        Value::Object(map) => map
            .keys()
            .map(|k| (k.clone(), hidden()))
            .collect::<Map<_, _>>()
            .into(),
        _ => hidden(),
    }
}

/// A whole object.
pub(super) fn object(value: &Value) -> Value {
    if is_secret(value) {
        secret(value)
    } else {
        any(value)
    }
}

fn any(value: &Value) -> Value {
    match value {
        Value::Object(_) if embedded_secret(value) => secret(value),
        Value::Object(map) => map
            .iter()
            .map(|(k, v)| (k.clone(), entry(k, v)))
            .collect::<Map<_, _>>()
            .into(),
        Value::Array(items) => items.iter().map(any).collect::<Vec<_>>().into(),
        other => other.clone(),
    }
}

fn entry(key: &str, value: &Value) -> Value {
    if secret_key(key) {
        hidden()
    } else if cloud_init_key(key) {
        cloud_init(value)
    } else {
        any(value)
    }
}

fn cloud_init(value: &Value) -> Value {
    let Value::Object(map) = value else {
        return hidden();
    };
    map.iter()
        .map(|(k, v)| {
            let shown = if reference_key(k) {
                reference(v)
            } else {
                hidden()
            };
            (k.clone(), shown)
        })
        .collect::<Map<_, _>>()
        .into()
}

fn reference(value: &Value) -> Value {
    match value.get("name") {
        Some(Value::String(name)) => serde_json::json!({ "name": name }),
        _ => hidden(),
    }
}

fn scalar(value: &Value) -> Value {
    match value {
        Value::Object(_) | Value::Array(_) => hidden(),
        other => other.clone(),
    }
}

/// An allowlist, so a misspelt `stringdata` is not shown either.
fn secret(value: &Value) -> Value {
    let Value::Object(map) = value else {
        return hidden();
    };
    map.iter()
        .map(|(k, v)| {
            let shown = match k.as_str() {
                "apiVersion" | "kind" | "type" | "immutable" => scalar(v),
                "metadata" => secret_metadata(v),
                "data" | "stringData" => keys_only(v),
                _ => hidden(),
            };
            (k.clone(), shown)
        })
        .collect::<Map<_, _>>()
        .into()
}

fn secret_metadata(value: &Value) -> Value {
    let Value::Object(map) = value else {
        return hidden();
    };
    map.iter()
        .map(|(k, v)| {
            let shown = match k.as_str() {
                "name" | "namespace" => scalar(v),
                "labels" => any(v),
                "annotations" => keys_only(v),
                _ => hidden(),
            };
            (k.clone(), shown)
        })
        .collect::<Map<_, _>>()
        .into()
}

fn key_of(segment: Option<&Segment>) -> Option<&str> {
    match segment {
        Some(Segment::Key(key)) => Some(key),
        _ => None,
    }
}

/// One changed field of `root`. The path is cut where a secret subtree starts,
/// so that nothing inside it is named. `value` is `None` for a removal.
pub(super) fn change(
    root: &Value,
    segments: &[Segment],
    value: Option<&Value>,
) -> (String, Option<Value>) {
    let cut = |end: usize| (render(&segments[..end]), value.map(|_| hidden()));
    let mut node = Some(root);
    for (i, segment) in segments.iter().enumerate() {
        if node.is_some_and(|n| {
            if i == 0 {
                is_secret(n)
            } else {
                embedded_secret(n)
            }
        }) {
            return in_secret(segments, i, value);
        }
        if let Some(key) = key_of(Some(segment)) {
            if secret_key(key) {
                return cut(i + 1);
            }
            if cloud_init_key(key) {
                match key_of(segments.get(i + 1)) {
                    None => {
                        return (render(segments), value.map(cloud_init));
                    }
                    Some(next) if !reference_key(next) => return cut(i + 2),
                    Some(_) => {
                        return match key_of(segments.get(i + 2)) {
                            None => (render(segments), value.map(reference)),
                            Some("name") => (render(segments), value.map(scalar)),
                            Some(_) => cut(i + 3),
                        };
                    }
                }
            }
        }
        node = node.and_then(|n| match segment {
            Segment::Key(k) => n.get(k),
            Segment::Index(x) => n.get(x),
            Segment::Item(name) => n.as_array()?.iter().find(|i| i["name"] == name.as_str()),
        });
    }
    (render(segments), value.map(object))
}

/// `segments[start..]` is the path inside a Secret.
fn in_secret(segments: &[Segment], start: usize, value: Option<&Value>) -> (String, Option<Value>) {
    let inside = &segments[start..];
    let shown = |f: fn(&Value) -> Value| (render(segments), value.map(f));
    match (key_of(inside.first()), key_of(inside.get(1)), inside.len()) {
        (Some("data" | "stringData"), _, 1) => shown(keys_only),
        (Some("metadata"), _, 1) => shown(secret_metadata),
        (Some("metadata"), Some("annotations"), 2) => shown(keys_only),
        (Some("metadata"), Some("name" | "namespace"), 2) => shown(scalar),
        (Some("metadata"), Some("labels"), _) => shown(any),
        (Some("apiVersion" | "kind" | "type" | "immutable"), _, 1) => shown(scalar),
        _ => (render(segments), value.map(|_| hidden())),
    }
}
