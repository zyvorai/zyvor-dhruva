// Copyright 2026 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! Three-way diff: last applied, newly rendered and live.
//!
//! Only fields Git has managed are considered, so values filled in by the
//! server are left alone. A managed field that someone changed by hand is
//! flagged as drift instead of being silently overwritten.

use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
pub enum FieldOp {
    Set(Value),
    Remove,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FieldChange {
    pub path: String,
    pub op: FieldOp,
    /// The live value is not what was last applied: someone else changed it.
    pub drifted: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    Create,
    Unchanged,
    Update(Vec<FieldChange>),
}

pub fn diff(last: Option<&Value>, desired: &Value, live: Option<&Value>) -> Change {
    let Some(live) = live else {
        return Change::Create;
    };
    let mut out = Vec::new();
    walk("", last, desired, Some(live), &mut out);
    if out.is_empty() {
        Change::Unchanged
    } else {
        Change::Update(out)
    }
}

fn walk(
    path: &str,
    last: Option<&Value>,
    desired: &Value,
    live: Option<&Value>,
    out: &mut Vec<FieldChange>,
) {
    match (desired, live) {
        (Value::Object(want), Some(Value::Object(have))) => {
            for (key, value) in want {
                let last = last.and_then(|l| l.get(key));
                walk(&join(path, key), last, value, have.get(key), out);
            }
            let Some(Value::Object(before)) = last else {
                return;
            };
            for (key, old) in before {
                if let (false, Some(now)) = (want.contains_key(key), have.get(key)) {
                    out.push(removal(join(path, key), old, now));
                }
            }
        }
        (Value::Array(want), Some(Value::Array(have))) if named(want) && named(have) => {
            let before = last.and_then(Value::as_array);
            for item in want {
                let name = name_of(item);
                let child = format!("{path}[{}]", name.unwrap_or_default());
                walk(
                    &child,
                    find(before, name),
                    item,
                    find(Some(have), name),
                    out,
                );
            }
            for old in before.into_iter().flatten() {
                let name = name_of(old);
                if let (None, Some(now)) = (find(Some(want), name), find(Some(have), name)) {
                    let child = format!("{path}[{}]", name.unwrap_or_default());
                    out.push(removal(child, old, now));
                }
            }
        }
        (Value::Array(want), Some(Value::Array(have))) if want.len() == have.len() => {
            for (i, (value, now)) in want.iter().zip(have).enumerate() {
                let last = last.and_then(|l| l.get(i));
                walk(&format!("{path}[{i}]"), last, value, Some(now), out);
            }
        }
        _ if live == Some(desired) => {}
        _ => out.push(FieldChange {
            path: path.to_string(),
            op: FieldOp::Set(desired.clone()),
            drifted: last.is_some() && live != last,
        }),
    }
}

fn removal(path: String, last: &Value, live: &Value) -> FieldChange {
    FieldChange {
        path,
        op: FieldOp::Remove,
        drifted: last != live,
    }
}

fn join(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_string()
    } else {
        format!("{path}.{key}")
    }
}

fn name_of(item: &Value) -> Option<&str> {
    item.get("name").and_then(Value::as_str)
}

/// Lists such as containers and volumes are matched by name, not position.
fn named(items: &[Value]) -> bool {
    items.iter().all(|i| name_of(i).is_some())
}

fn find<'a>(items: Option<&'a Vec<Value>>, name: Option<&str>) -> Option<&'a Value> {
    items?.iter().find(|i| name_of(i) == name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn updates(change: Change) -> Vec<FieldChange> {
        match change {
            Change::Update(fields) => fields,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn server_defaults_are_not_changes() {
        let want = json!({"spec": {"containers": [{"name": "web", "image": "a:1"}]}});
        let live = json!({"spec": {"containers": [
            {"name": "web", "image": "a:1", "imagePullPolicy": "Always"}], "dnsPolicy": "x"}});
        assert_eq!(diff(Some(&want), &want, Some(&live)), Change::Unchanged);
    }

    #[test]
    fn a_container_dropped_from_git_is_removed() {
        let last = json!({"c": [{"name": "web"}, {"name": "sidecar"}]});
        let want = json!({"c": [{"name": "web"}]});
        let fields = updates(diff(Some(&last), &want, Some(&last)));
        assert_eq!(fields.len(), 1);
        assert_eq!(fields[0].path, "c[sidecar]");
        assert_eq!(fields[0].op, FieldOp::Remove);
        assert!(!fields[0].drifted);
    }

    #[test]
    fn hand_edits_are_flagged() {
        let last = json!({"replicas": 2});
        let live = json!({"replicas": 5});
        assert!(updates(diff(Some(&last), &last, Some(&live)))[0].drifted);
        let want = json!({"replicas": 3});
        assert!(!updates(diff(Some(&last), &want, Some(&last)))[0].drifted);
    }

    #[test]
    fn missing_objects_are_created() {
        assert_eq!(diff(None, &json!({}), None), Change::Create);
    }
}
