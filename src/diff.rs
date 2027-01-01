// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! Three-way diff: last applied, newly rendered and live.
//!
//! Only fields Git has managed are considered, so values filled in by the
//! server are left alone. A managed field that someone changed by hand is
//! flagged as drift instead of being silently overwritten.

use std::collections::HashSet;

use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
pub enum FieldOp {
    Set(Value),
    Remove,
}

/// One step of a field path. Unlike `path`, segments are unambiguous when a key
/// contains dots, such as an annotation or a Secret data key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Segment {
    Key(String),
    /// An item of a list matched by `name`.
    Item(String),
    Index(usize),
}

#[derive(Debug, Clone, PartialEq)]
pub struct FieldChange {
    /// For people. Use `segments` to walk an object.
    pub path: String,
    pub segments: Vec<Segment>,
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
    walk(&mut Vec::new(), last, desired, Some(live), &mut out);
    if out.is_empty() {
        Change::Unchanged
    } else {
        Change::Update(out)
    }
}

fn walk(
    at: &mut Vec<Segment>,
    last: Option<&Value>,
    desired: &Value,
    live: Option<&Value>,
    out: &mut Vec<FieldChange>,
) {
    match (desired, live) {
        (Value::Object(want), Some(Value::Object(have))) => {
            for (key, value) in want {
                let last = last.and_then(|l| l.get(key));
                at.push(Segment::Key(key.clone()));
                walk(at, last, value, have.get(key), out);
                at.pop();
            }
            let Some(Value::Object(before)) = last else {
                return;
            };
            for (key, old) in before {
                if let (false, Some(now)) = (want.contains_key(key), have.get(key)) {
                    at.push(Segment::Key(key.clone()));
                    out.push(removal(at, old, now));
                    at.pop();
                }
            }
        }
        (Value::Array(want), Some(Value::Array(have))) if named(want) && named(have) => {
            let before = last.and_then(Value::as_array);
            for item in want {
                let name = name_of(item);
                at.push(Segment::Item(name.unwrap_or_default().to_string()));
                walk(at, find(before, name), item, find(Some(have), name), out);
                at.pop();
            }
            for old in before.into_iter().flatten() {
                let name = name_of(old);
                if let (None, Some(now)) = (find(Some(want), name), find(Some(have), name)) {
                    at.push(Segment::Item(name.unwrap_or_default().to_string()));
                    out.push(removal(at, old, now));
                    at.pop();
                }
            }
        }
        (Value::Array(want), Some(Value::Array(have))) if want.len() == have.len() => {
            for (i, (value, now)) in want.iter().zip(have).enumerate() {
                let last = last.and_then(|l| l.get(i));
                at.push(Segment::Index(i));
                walk(at, last, value, Some(now), out);
                at.pop();
            }
        }
        _ if live == Some(desired) => {}
        // The server drops nulls, such as `creationTimestamp: null`.
        (Value::Null, None) => {}
        _ => out.push(FieldChange {
            path: render(at),
            segments: at.clone(),
            op: FieldOp::Set(desired.clone()),
            drifted: last.is_some_and(|l| !covers(live, l)),
        }),
    }
}

/// Whether everything that was applied is still there. Fields the server added
/// inside it are not someone's edit.
fn covers(live: Option<&Value>, last: &Value) -> bool {
    let Some(live) = live else {
        return last.is_null();
    };
    match (last, live) {
        (Value::Object(last), Value::Object(live)) => {
            last.iter().all(|(k, v)| covers(live.get(k), v))
        }
        (Value::Array(last), Value::Array(live)) if named(last) && named(live) => last
            .iter()
            .all(|i| find(Some(live), name_of(i)).is_some_and(|now| covers(Some(now), i))),
        (Value::Array(last), Value::Array(live)) => {
            last.len() == live.len() && live.iter().zip(last).all(|(n, l)| covers(Some(n), l))
        }
        _ => last == live,
    }
}

fn removal(at: &[Segment], last: &Value, live: &Value) -> FieldChange {
    FieldChange {
        path: render(at),
        segments: at.to_vec(),
        op: FieldOp::Remove,
        drifted: !covers(Some(live), last),
    }
}

pub(crate) fn render(segments: &[Segment]) -> String {
    let mut path = String::new();
    for segment in segments {
        match segment {
            Segment::Key(key) => {
                if !path.is_empty() {
                    path.push('.');
                }
                path.push_str(key);
            }
            Segment::Item(name) => path.push_str(&format!("[{name}]")),
            Segment::Index(i) => path.push_str(&format!("[{i}]")),
        }
    }
    path
}

fn name_of(item: &Value) -> Option<&str> {
    item.get("name").and_then(Value::as_str)
}

/// Lists such as containers and volumes are matched by name, not position.
/// A repeated name, as in two mounts of one volume, does not identify an item.
fn named(items: &[Value]) -> bool {
    let mut seen = HashSet::new();
    items
        .iter()
        .all(|i| name_of(i).is_some_and(|name| seen.insert(name)))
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
    fn two_mounts_of_one_volume_are_not_confused() {
        let want =
            json!({"m": [{"name": "d", "mountPath": "/a"}, {"name": "d", "mountPath": "/b"}]});
        assert_eq!(diff(Some(&want), &want, Some(&want)), Change::Unchanged);
    }

    #[test]
    fn server_defaults_in_a_grown_list_are_not_drift() {
        let last = json!({"p": [{"port": 80}]});
        let want = json!({"p": [{"port": 80}, {"port": 81}]});
        let live = json!({"p": [{"port": 80, "protocol": "TCP"}]});
        assert!(!updates(diff(Some(&last), &want, Some(&live)))[0].drifted);
    }

    #[test]
    fn a_null_the_server_dropped_is_not_a_change() {
        let want = json!({"metadata": {"creationTimestamp": null}});
        assert_eq!(
            diff(None, &want, Some(&json!({"metadata": {}}))),
            Change::Unchanged
        );
    }

    #[test]
    fn missing_objects_are_created() {
        assert_eq!(diff(None, &json!({}), None), Change::Create);
    }
}
