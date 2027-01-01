// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! Reads `metadata.managedFields`: which manager holds which field.

use serde_json::{Map, Value};

use crate::diff::Segment;

/// `kube::FIELD_MANAGER`, which only exists with the `kube` feature.
pub(super) const OURS: &str = "zyvor-dhruva";

const LONGEST: usize = 120;

/// One `managedFields` entry other than this engine's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Writer {
    /// Chosen by the client: a hint, not an identity.
    pub manager: String,
    /// `Apply` or `Update`.
    pub operation: String,
    pub subresource: String,
    /// When this manager last changed its set of fields on the object.
    pub time: String,
}

impl Writer {
    pub(super) fn is_kubectl(&self) -> bool {
        self.manager == "kubectl" || self.manager.starts_with("kubectl-")
    }

    pub(super) fn is_autoscaling(&self) -> bool {
        !self.is_kubectl()
            && (self.subresource == "scale" || self.manager == "kube-controller-manager")
    }
}

pub(super) struct Entry<'a> {
    pub writer: Writer,
    fields: &'a Map<String, Value>,
}

/// No control or bidirectional characters, which could rewrite a terminal.
pub(super) fn printable(text: &str) -> String {
    let hidden = |c: char| {
        c.is_control()
            || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    };
    text.chars()
        .map(|c| if hidden(c) { '?' } else { c })
        .collect()
}

/// Printable, and not endless.
pub(super) fn clean(text: &str) -> String {
    let mut out = printable(&text.chars().take(LONGEST).collect::<String>());
    if text.chars().count() > LONGEST {
        out.push_str("...");
    }
    out
}

pub(super) fn recorded(live: &Value) -> bool {
    live["metadata"]["managedFields"]
        .as_array()
        .is_some_and(|a| !a.is_empty())
}

/// Every other manager's entry. Status writers are left out: status is not part
/// of what Git describes.
pub(super) fn entries(live: &Value) -> Vec<Entry<'_>> {
    let all = live["metadata"]["managedFields"].as_array();
    all.into_iter()
        .flatten()
        .filter_map(|e| {
            let text = |k: &str| clean(e[k].as_str().unwrap_or_default());
            let writer = Writer {
                manager: text("manager"),
                operation: text("operation"),
                subresource: text("subresource"),
                time: text("time"),
            };
            if e["manager"] == OURS || writer.subresource == "status" {
                return None;
            }
            Some(Entry {
                writer,
                fields: e["fieldsV1"].as_object()?,
            })
        })
        .collect()
}

/// Whether a `k:`, `v:` or `i:` key of a list names this item.
fn selects(key: &str, item: &Value, index: usize) -> bool {
    let json = |text: &str| serde_json::from_str::<Value>(text).ok();
    if let Some(keys) = key.strip_prefix("k:") {
        let Some(Value::Object(keys)) = json(keys) else {
            return false;
        };
        // A key the item leaves to the server's default is not compared.
        let mut present = keys
            .iter()
            .filter(|(k, _)| item.get(k.as_str()).is_some())
            .peekable();
        present.peek().is_some() && present.all(|(k, v)| item.get(k.as_str()) == Some(v))
    } else if let Some(value) = key.strip_prefix("v:") {
        json(value).as_ref() == Some(item)
    } else {
        key.strip_prefix("i:").and_then(|i| i.parse().ok()) == Some(index)
    }
}

/// Whether `fields` holds `path` or something below it, or all of an atomic
/// value above it.
fn holds(fields: &Map<String, Value>, live: Option<&Value>, path: &[Segment]) -> bool {
    let Some((first, rest)) = path.split_first() else {
        return true;
    };
    let (child, value) = match first {
        Segment::Key(key) => (
            fields.get(&format!("f:{key}")),
            live.and_then(|l| l.get(key)),
        ),
        Segment::Item(_) | Segment::Index(_) => {
            let items = live.and_then(Value::as_array);
            let found = items.and_then(|list| {
                list.iter().enumerate().find(|(i, item)| match first {
                    Segment::Item(name) => item["name"] == name.as_str(),
                    Segment::Index(x) => i == x,
                    Segment::Key(_) => false,
                })
            });
            let Some((i, item)) = found else {
                return false;
            };
            let child = fields.iter().find(|(k, _)| selects(k, item, i));
            (child.map(|(_, v)| v), Some(item))
        }
    };
    match child.and_then(Value::as_object) {
        Some(node) if node.is_empty() => true,
        Some(node) => holds(node, value, rest),
        None => false,
    }
}

/// Who holds the field at `path`.
pub(super) fn of(entries: &[Entry<'_>], live: &Value, path: &[Segment]) -> Vec<Writer> {
    entries
        .iter()
        .filter(|e| holds(e.fields, Some(live), path))
        .map(|e| e.writer.clone())
        .collect()
}

/// Fields other managers set that neither the commit nor the last deployment
/// has. Applying leaves them in place.
pub(super) fn additions(
    entries: &[Entry<'_>],
    live: &Value,
    desired: &Value,
    last: &Value,
) -> Vec<(String, Writer)> {
    let mut out = Vec::new();
    for entry in entries {
        let mut paths = Vec::new();
        let git = [Some(desired), Some(last)];
        walk(entry.fields, live, git, "", &mut paths);
        out.extend(paths.into_iter().map(|p| (p, entry.writer.clone())));
    }
    out.sort_by(|a, b| (&a.0, &a.1.manager).cmp(&(&b.0, &b.1.manager)));
    out
}

/// `git` holds the same place in the commit and in the last applied set.
fn walk(
    fields: &Map<String, Value>,
    live: &Value,
    git: [Option<&Value>; 2],
    at: &str,
    out: &mut Vec<String>,
) {
    let empty = Map::new();
    for (key, node) in fields {
        let node = node.as_object().unwrap_or(&empty);
        if let Some(name) = key.strip_prefix("f:") {
            let dot = if at.is_empty() { "" } else { "." };
            let path = format!("{at}{dot}{}", clean(name));
            let Some(value) = live.get(name) else {
                continue;
            };
            let below = git.map(|g| g.and_then(|g| g.get(name)));
            if node.keys().any(|k| k != ".") {
                walk(node, value, below, &path, out);
            } else if below.iter().all(Option::is_none) {
                out.push(path);
            }
        } else if key != "." {
            let mut items = live.as_array().into_iter().flatten().enumerate();
            let Some((i, item)) = items.find(|(i, v)| selects(key, v, *i)) else {
                continue;
            };
            let path = format!("{at}[{}]", label(key, i));
            let below = git.map(|g| {
                let mut list = g.and_then(Value::as_array)?.iter().enumerate();
                list.find(|(i, v)| selects(key, v, *i)).map(|(_, v)| v)
            });
            // A whole item nobody put in Git is one addition.
            if below.iter().all(Option::is_none) {
                out.push(path);
            } else {
                walk(node, item, below, &path, out);
            }
        }
    }
}

/// How a list item is named in a path. A `v:` key is the value itself, so only
/// the position is shown.
fn label(key: &str, index: usize) -> String {
    let keys = key.strip_prefix("k:");
    let Some(Ok(Value::Object(keys))) = keys.map(serde_json::from_str::<Value>) else {
        return index.to_string();
    };
    if let (1, Some(Value::String(name))) = (keys.len(), keys.get("name")) {
        return clean(name);
    }
    let parts: Vec<String> = keys.iter().map(|(k, v)| format!("{k}={v}")).collect();
    clean(&parts.join(","))
}
