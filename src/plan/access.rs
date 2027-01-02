// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! Whether a change alters what a workload can reach: the identity it runs as,
//! and the Secrets and credentials it is given.
//!
//! It is not a list of kinds and fields. Every object is searched for fields
//! that name a Secret, a service account or credentials, so that pod templates
//! of any kind, virtual machines and custom resources are all covered; in
//! doubt a field counts. Only field paths are reported, never what is in them.

use std::collections::BTreeSet;

use serde_json::Value;

/// A field, by its path, and the scalar it holds.
type Fields = BTreeSet<(String, String)>;

/// Whether what is under this key says what may be reached.
fn gives_access(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    ["secret", "serviceaccount", "credential"]
        .iter()
        .any(|word| key.contains(word))
        // Drivers that may fetch credentials under any name.
        || key == "csi"
        || key == "flexvolume"
}

/// What tells one entry of a list from another, so that order does not count.
/// Only names: anything else could be a value.
fn label(item: &Value) -> &str {
    [
        "/name",
        "/secretRef/name",
        "/secret/name",
        "/secret/secretName",
        "/configMapRef/name",
    ]
    .iter()
    .find_map(|p| item.pointer(p).and_then(Value::as_str))
    .unwrap_or("*")
}

fn join(path: &str, part: &str) -> String {
    if path.is_empty() {
        part.to_string()
    } else {
        format!("{path}.{part}")
    }
}

/// Collects the scalars below a field that gives access.
fn walk(value: &Value, path: &str, inside: bool, out: &mut Fields) {
    match value {
        Value::Object(map) => {
            mounts(map, path, out);
            for (key, value) in map {
                walk(value, &join(path, key), inside || gives_access(key), out);
            }
        }
        Value::Array(items) => {
            for item in items {
                walk(item, &join(path, label(item)), inside, out);
            }
        }
        // `null` is a field left out.
        Value::Null => {}
        scalar if inside => {
            out.insert((path.to_string(), scalar.to_string()));
        }
        _ => {}
    }
}

/// In a pod or virtual machine spec, who is given the volumes that hold a
/// Secret or the like: a container may start mounting one that was there.
fn mounts(spec: &serde_json::Map<String, Value>, path: &str, out: &mut Fields) {
    let list = |v: Option<&Value>| v.and_then(Value::as_array).cloned().unwrap_or_default();
    let guarded: BTreeSet<String> = list(spec.get("volumes"))
        .iter()
        .filter(|volume| {
            let mut found = Fields::new();
            walk(volume, "", false, &mut found);
            !found.is_empty()
        })
        .filter_map(|volume| volume["name"].as_str().map(str::to_string))
        .collect();
    if guarded.is_empty() {
        return;
    }
    for field in ["containers", "initContainers", "ephemeralContainers"] {
        for container in list(spec.get(field)) {
            for mount in list(container.get("volumeMounts")) {
                let Some(volume) = mount["name"].as_str().filter(|n| guarded.contains(*n)) else {
                    continue;
                };
                let at = join(
                    path,
                    &format!("{field}.{}.volumeMounts.{volume}", label(&container)),
                );
                for part in ["mountPath", "subPath", "subPathExpr"] {
                    if let Some(text) = mount[part].as_str() {
                        out.insert((join(&at, part), text.to_string()));
                    }
                }
            }
        }
    }
    let devices = spec.get("domain").map(|d| &d["devices"]);
    for field in ["disks", "filesystems"] {
        for device in list(devices.and_then(|d| d.get(field))) {
            if let Some(volume) = device["name"].as_str().filter(|n| guarded.contains(*n)) {
                let at = join(path, &format!("domain.devices.{field}.{volume}"));
                out.insert((at, String::new()));
            }
        }
    }
}

fn fields(object: &Value) -> Fields {
    let mut out = Fields::new();
    walk(object, "", false, &mut out);
    out
}

/// The paths at which applying `new` changes what can be reached. `live` is the
/// object now, and `last` what was applied before; for an object that does not
/// exist, everything `new` asks for is a change.
///
/// A field counts when `new` asks for something the live object does not have,
/// or no longer says something it said before that is still there: leaving out
/// `automountServiceAccountToken: false` mounts the token again. Fields that
/// only the server or others set are not a change.
pub(super) fn changed(new: &Value, live: Option<&Value>, last: Option<&Value>) -> Vec<String> {
    let core = |kind: &str| new["apiVersion"] == "v1" && new["kind"] == kind;
    // Their keys are data, and reach nothing.
    if core("Secret") || core("ConfigMap") {
        return Vec::new();
    }
    // Everything about an account bears on what its workloads can do.
    if core("ServiceAccount") {
        return vec!["the service account".to_string()];
    }
    let wanted = fields(new);
    let have = live.map(fields).unwrap_or_default();
    let said = last.map(fields).unwrap_or_default();
    let added = wanted.difference(&have);
    let dropped = said.difference(&wanted).filter(|f| have.contains(*f));
    let paths: BTreeSet<&str> = added
        .chain(dropped)
        .map(|(path, _)| path.as_str())
        .collect();
    paths.into_iter().map(str::to_string).collect()
}
