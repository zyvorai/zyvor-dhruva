// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! Rendered YAML to objects.

use std::collections::HashSet;

use serde::Deserialize;
use serde_json::{Map, Value};

use super::{group_of, Identity, PlanError};
use crate::object::ObjectRef;

/// Larger than any sensible render, small enough to parse safely.
pub const MAX_SOURCE_BYTES: usize = 8 * 1024 * 1024;

/// A `List` inside a `List` is legal; a deep tower of them is not sensible.
const MAX_LIST_DEPTH: usize = 4;

/// Built-in and common kinds that live outside any namespace, by API group.
const CLUSTER_SCOPED: &[(&str, &[&str])] = &[
    ("", &["Namespace", "Node", "PersistentVolume"]),
    (
        "admissionregistration.k8s.io",
        &[
            "MutatingWebhookConfiguration",
            "ValidatingWebhookConfiguration",
            "ValidatingAdmissionPolicy",
            "ValidatingAdmissionPolicyBinding",
        ],
    ),
    ("apiextensions.k8s.io", &["CustomResourceDefinition"]),
    ("apiregistration.k8s.io", &["APIService"]),
    ("cdi.kubevirt.io", &["CDI", "CDIConfig", "StorageProfile"]),
    ("cert-manager.io", &["ClusterIssuer"]),
    (
        "flowcontrol.apiserver.k8s.io",
        &["FlowSchema", "PriorityLevelConfiguration"],
    ),
    (
        "instancetype.kubevirt.io",
        &[
            "VirtualMachineClusterInstancetype",
            "VirtualMachineClusterPreference",
        ],
    ),
    ("networking.k8s.io", &["IngressClass"]),
    ("node.k8s.io", &["RuntimeClass"]),
    (
        "rbac.authorization.k8s.io",
        &["ClusterRole", "ClusterRoleBinding"],
    ),
    ("scheduling.k8s.io", &["PriorityClass"]),
    (
        "snapshot.storage.k8s.io",
        &["VolumeSnapshotClass", "VolumeSnapshotContent"],
    ),
    (
        "storage.k8s.io",
        &[
            "StorageClass",
            "CSIDriver",
            "CSINode",
            "VolumeAttachment",
            "VolumeAttributesClass",
        ],
    ),
];

#[derive(Debug, Clone)]
pub struct PlanOptions {
    /// For namespaced objects that name none.
    pub default_namespace: String,
    /// `(group, kind)` of further cluster-scoped kinds, as the cluster reports
    /// them. Definitions in the same set are recognised without this.
    pub cluster_scoped: Vec<(String, String)>,
}

impl Default for PlanOptions {
    fn default() -> Self {
        Self {
            default_namespace: "default".into(),
            cluster_scoped: Vec::new(),
        }
    }
}

/// The objects of one commit: identified, unique and namespaced. May hold
/// secrets, so `Debug` shows only their names.
#[derive(Clone)]
pub struct Manifests(Vec<Value>);

impl std::fmt::Debug for Manifests {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list()
            .entries(self.0.iter().filter_map(ObjectRef::of))
            .finish()
    }
}

struct Found {
    source: usize,
    document: usize,
    object: Value,
}

impl Manifests {
    /// Objects taken from a recorded set, which was checked when it was made.
    pub(crate) fn recorded(objects: Vec<Value>) -> Self {
        Self(objects)
    }

    /// Each source is one multi-document YAML file. Sources and documents are
    /// counted from 1 in errors.
    pub fn parse(sources: &[&str], options: &PlanOptions) -> Result<Self, PlanError> {
        if !usable(&options.default_namespace) {
            return Err(PlanError::BadDefaultNamespace);
        }
        let mut found = Vec::new();
        for (source, text) in sources.iter().enumerate() {
            read(source + 1, text, &mut found)?;
        }

        let scoped: HashSet<(String, String)> = found
            .iter()
            .filter_map(|f| defines_cluster_scoped(&f.object))
            .chain(options.cluster_scoped.iter().cloned())
            .collect();

        let mut seen = HashSet::new();
        let mut objects = Vec::with_capacity(found.len());
        for Found {
            source,
            document,
            mut object,
        } in found
        {
            let target = place(&mut object, options, &scoped)
                .ok_or(PlanError::NoIdentity { source, document })?;
            if !seen.insert(Identity::from(&target)) {
                return Err(PlanError::Duplicate(target));
            }
            objects.push(object);
        }
        Ok(Self(objects))
    }

    pub fn objects(&self) -> &[Value] {
        &self.0
    }
}

fn read(source: usize, text: &str, found: &mut Vec<Found>) -> Result<(), PlanError> {
    if text.len() > MAX_SOURCE_BYTES {
        return Err(PlanError::TooLarge { source });
    }
    for (i, part) in serde_norway::Deserializer::from_str(text).enumerate() {
        let document = i + 1;
        // The parser's own message can quote the text, so only the line is kept.
        let invalid = |e: Option<serde_norway::Error>| PlanError::Yaml {
            source,
            document,
            line: e.and_then(|e| e.location()).map_or(0, |l| l.line()),
        };
        // Through the YAML value, which refuses a repeated key.
        let mut yaml = serde_norway::Value::deserialize(part).map_err(|e| invalid(Some(e)))?;
        yaml.apply_merge().map_err(|e| invalid(Some(e)))?;
        if yaml.is_null() {
            continue;
        }
        let object = json_of(yaml).ok_or_else(|| invalid(None))?;
        flatten(source, document, object, 0, found)?;
    }
    Ok(())
}

/// `None` for what JSON cannot hold: tags, non-text keys and infinite numbers.
fn json_of(yaml: serde_norway::Value) -> Option<Value> {
    use serde_norway::Value as Yaml;
    Some(match yaml {
        Yaml::Null => Value::Null,
        Yaml::Bool(b) => b.into(),
        Yaml::String(s) => s.into(),
        Yaml::Number(n) => {
            if let Some(i) = n.as_i64() {
                i.into()
            } else if let Some(u) = n.as_u64() {
                u.into()
            } else {
                Value::Number(serde_json::Number::from_f64(n.as_f64()?)?)
            }
        }
        Yaml::Sequence(items) => items
            .into_iter()
            .map(json_of)
            .collect::<Option<Vec<_>>>()?
            .into(),
        Yaml::Mapping(map) => {
            let mut out = Map::new();
            for (key, value) in map {
                let Yaml::String(key) = key else { return None };
                out.insert(key, json_of(value)?);
            }
            out.into()
        }
        Yaml::Tagged(_) => return None,
    })
}

fn flatten(
    source: usize,
    document: usize,
    mut object: Value,
    depth: usize,
    found: &mut Vec<Found>,
) -> Result<(), PlanError> {
    let not_object = PlanError::NotAnObject { source, document };
    if !object.is_object() {
        return Err(not_object);
    }
    if object["apiVersion"] == "v1" && object["kind"] == "List" {
        if depth == MAX_LIST_DEPTH {
            return Err(not_object);
        }
        return match object.get_mut("items").map(Value::take) {
            Some(Value::Array(items)) => items
                .into_iter()
                .try_for_each(|item| flatten(source, document, item, depth + 1, found)),
            Some(Value::Null) => Ok(()),
            _ => Err(not_object),
        };
    }
    octal_modes(&mut object);
    found.push(Found {
        source,
        document,
        object,
    });
    Ok(())
}

/// Kubernetes reads `defaultMode: 0644` as octal, as YAML 1.1 did; this parser
/// leaves it as text, which the server would refuse.
fn octal_modes(object: &mut Value) {
    fn visit(value: &mut Value) {
        match value {
            Value::Object(map) => {
                let is_item = map.contains_key("path")
                    && ["key", "fieldRef", "resourceFieldRef"]
                        .iter()
                        .any(|k| map.contains_key(*k));
                for (key, value) in map.iter_mut() {
                    if key == "defaultMode" || (key == "mode" && is_item) {
                        if let Some(mode) = value.as_str().and_then(octal) {
                            *value = mode.into();
                        }
                    }
                    visit(value);
                }
            }
            Value::Array(items) => items.iter_mut().for_each(visit),
            _ => {}
        }
    }
    // Only under `spec`: a ConfigMap key of the same name must stay text.
    if let Some(spec) = object.get_mut("spec") {
        visit(spec);
    }
}

fn octal(text: &str) -> Option<u32> {
    let digits = text.strip_prefix('0')?;
    u32::from_str_radix(digits, 8).ok().filter(|m| *m <= 0o7777)
}

/// Names go into request paths, so separators are refused.
fn usable(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains(['/', '%'])
        && !name.chars().any(char::is_control)
}

/// Checks the identity and settles the namespace.
fn place(
    object: &mut Value,
    options: &PlanOptions,
    scoped: &HashSet<(String, String)>,
) -> Option<ObjectRef> {
    let target = ObjectRef::of(object)?;
    let version_ok =
        target.api_version.split('/').count() <= 2 && target.api_version.split('/').all(usable);
    if !version_ok || !usable(&target.kind) || !usable(&target.name) {
        return None;
    }
    let group = group_of(&target.api_version);
    let outside = CLUSTER_SCOPED
        .iter()
        .any(|(g, kinds)| *g == group && kinds.contains(&target.kind.as_str()))
        || scoped.contains(&(group.to_string(), target.kind.clone()));

    let metadata = object.get_mut("metadata")?.as_object_mut()?;
    let namespace = match metadata.get("namespace") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.is_empty() => None,
        Some(Value::String(s)) if usable(s) => Some(s.clone()),
        Some(_) => return None,
    };
    if outside {
        metadata.remove("namespace");
    } else {
        let namespace = namespace.unwrap_or_else(|| options.default_namespace.clone());
        metadata.insert("namespace".into(), namespace.into());
    }
    ObjectRef::of(object)
}

fn defines_cluster_scoped(object: &Value) -> Option<(String, String)> {
    let text = |p: &str| object.pointer(p).and_then(Value::as_str);
    (object["kind"] == "CustomResourceDefinition" && text("/spec/scope") == Some("Cluster")).then(
        || {
            Some((
                text("/spec/group")?.to_string(),
                text("/spec/names/kind")?.to_string(),
            ))
        },
    )?
}
