// Copyright 2026 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! Turns a live `VirtualMachine` into a manifest to commit to Git.
//!
//! The manifest is the live object less what the server and deployment tools
//! wrote on it, so a plan of it against the same machine changes nothing. It is
//! refused rather than written when it would put a secret into Git.

use serde_json::{Map, Value};

use crate::advice::looks_secret;
use crate::engine::APP_KEY;
use crate::term;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportError {
    NotAVirtualMachine,
    /// A controller owns it, and would undo what Git says.
    Owned(String),
    /// Fields holding cloud-init data written inline.
    InlineData(Vec<String>),
    /// Fields that look as if they hold a credential.
    Secret(Vec<String>),
    /// Fields holding characters that cannot be seen.
    Hidden(Vec<String>),
}

impl std::fmt::Display for ImportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotAVirtualMachine => f.write_str("this is not a KubeVirt VirtualMachine"),
            Self::Owned(by) => write!(f, "{by} owns it: manage that object instead"),
            Self::InlineData(at) => write!(
                f,
                "cloud-init data is written inline at {}: move it to a Secret and refer to it \
                 with secretRef, or pass --allow-inline-user-data if it holds nothing private",
                at.join(", ")
            ),
            Self::Secret(at) => write!(
                f,
                "what looks like a credential is at {}: move it to a Secret first",
                at.join(", ")
            ),
            Self::Hidden(at) => {
                write!(f, "characters that cannot be seen are at {}", at.join(", "))
            }
        }
    }
}

impl std::error::Error for ImportError {}

#[derive(Debug, Clone, PartialEq)]
pub struct Imported {
    pub manifest: Value,
    /// What the reader should know before committing it.
    pub notes: Vec<String>,
}

/// Written by the API server, KubeVirt or a deployment tool, not by a person.
fn written_by_machine(key: &str) -> bool {
    key == APP_KEY
        || key == "kubectl.kubernetes.io/last-applied-configuration"
        || key == "kubevirt.io/latest-observed-api-version"
        || key == "kubevirt.io/storage-observed-api-version"
        || key == "argocd.argoproj.io/tracking-id"
        || key.starts_with("pv.kubernetes.io/")
}

fn strip_metadata(object: &mut Value) {
    let Some(metadata) = object.get_mut("metadata").and_then(Value::as_object_mut) else {
        return;
    };
    metadata.retain(|key, _| {
        matches!(
            key.as_str(),
            "name" | "namespace" | "labels" | "annotations"
        )
    });
    for field in ["labels", "annotations"] {
        if let Some(map) = metadata.get_mut(field).and_then(Value::as_object_mut) {
            map.retain(|key, _| !written_by_machine(key));
        }
        if metadata
            .get(field)
            .is_some_and(|m| m.as_object().is_some_and(Map::is_empty))
        {
            metadata.remove(field);
        }
    }
    if metadata.is_empty() {
        if let Some(object) = object.as_object_mut() {
            object.remove("metadata");
        }
    }
}

#[derive(Default)]
struct Found {
    inline: Vec<String>,
    secret: Vec<String>,
    hidden: Vec<String>,
}

fn inline_data(key: &str) -> bool {
    matches!(
        key,
        "userData" | "userDataBase64" | "networkData" | "networkDataBase64"
    )
}

/// `free` is set where a value is free text: labels, annotations and inline
/// data. Names and identifiers elsewhere look random and are not secrets.
fn scan(value: &Value, at: &str, free: bool, found: &mut Found) {
    match value {
        Value::Object(map) => {
            for (key, value) in map {
                let at = if at.is_empty() {
                    key.clone()
                } else {
                    format!("{at}.{key}")
                };
                if term::line(key) != *key {
                    found.hidden.push(term::line(&at));
                }
                let data = inline_data(key);
                if data {
                    found.inline.push(term::line(&at));
                }
                // Base64 hides what it holds from the check.
                if key.ends_with("Base64") && data {
                    found.secret.push(term::line(&at));
                }
                let free = free || data || matches!(key.as_str(), "labels" | "annotations");
                scan(value, &at, free, found);
            }
        }
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                scan(item, &format!("{at}[{i}]"), free, found);
            }
        }
        Value::String(text) => {
            if !term::block(text).replace("\\t", "\t").eq(text) {
                found.hidden.push(term::line(at));
            }
            if free && looks_secret(text) {
                found.secret.push(term::line(at));
            }
        }
        _ => {}
    }
}

/// `allow_inline` accepts inline cloud-init data, never what looks like a
/// credential.
pub fn virtual_machine(live: &Value, allow_inline: bool) -> Result<Imported, ImportError> {
    let text = |field: &str| live[field].as_str().unwrap_or("");
    let named = live["metadata"]["name"].is_string();
    if text("kind") != "VirtualMachine" || !text("apiVersion").starts_with("kubevirt.io/") || !named
    {
        return Err(ImportError::NotAVirtualMachine);
    }
    if let Some(owner) = live["metadata"]["ownerReferences"]
        .as_array()
        .and_then(|owners| owners.first())
    {
        let part = |field: &str| term::line(owner[field].as_str().unwrap_or("?"));
        return Err(ImportError::Owned(format!(
            "{}/{}",
            part("kind"),
            part("name")
        )));
    }

    let mut manifest = live.clone();
    if let Some(object) = manifest.as_object_mut() {
        object.retain(|key, _| matches!(key.as_str(), "apiVersion" | "kind" | "metadata" | "spec"));
    }
    strip_metadata(&mut manifest);
    if let Some(template) = manifest.pointer_mut("/spec/template") {
        strip_metadata(template);
    }
    if let Some(volumes) = manifest
        .pointer_mut("/spec/dataVolumeTemplates")
        .and_then(Value::as_array_mut)
    {
        volumes.iter_mut().for_each(strip_metadata);
    }

    let mut found = Found::default();
    scan(&manifest, "", false, &mut found);
    if !found.hidden.is_empty() {
        return Err(ImportError::Hidden(found.hidden));
    }
    if !found.secret.is_empty() {
        return Err(ImportError::Secret(found.secret));
    }
    if !found.inline.is_empty() && !allow_inline {
        return Err(ImportError::InlineData(found.inline));
    }

    let mut notes = vec![
        "values the server filled in, such as the machine type, are written out and so pinned"
            .to_string(),
    ];
    let domain = &manifest["spec"]["template"]["spec"]["domain"];
    let has_mac = domain["devices"]["interfaces"]
        .as_array()
        .is_some_and(|list| list.iter().any(|i| i["macAddress"].is_string()));
    if has_mac || domain["firmware"]["uuid"].is_string() || domain["firmware"]["serial"].is_string()
    {
        notes.push(
            "it keeps this machine's MAC address or firmware identity: do not reuse it for a second one"
                .to_string(),
        );
    }
    if manifest["spec"]["dataVolumeTemplates"].is_array() {
        notes.push("deleting this machine also deletes the disks made from its templates".into());
    }
    Ok(Imported { manifest, notes })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::diff::{diff, Change};

    fn live() -> Value {
        json!({
            "apiVersion": "kubevirt.io/v1",
            "kind": "VirtualMachine",
            "metadata": {
                "name": "db", "namespace": "shop", "uid": "1-2", "resourceVersion": "9",
                "generation": 3, "creationTimestamp": "2026-01-01T00:00:00Z",
                "managedFields": [{}], "finalizers": ["x"],
                "labels": {"app": "db"},
                "annotations": {
                    "kubectl.kubernetes.io/last-applied-configuration": "{}",
                    "kubevirt.io/latest-observed-api-version": "v1"
                }
            },
            "spec": {
                "runStrategy": "Always",
                "dataVolumeTemplates": [{"metadata": {"name": "root", "creationTimestamp": null}, "spec": {}}],
                "template": {
                    "metadata": {"creationTimestamp": null},
                    "spec": {"domain": {"machine": {"type": "q35"}, "devices": {}}, "volumes": []}
                }
            },
            "status": {"ready": true}
        })
    }

    #[test]
    fn what_the_server_wrote_is_left_out_and_a_plan_changes_nothing() {
        let got = virtual_machine(&live(), false).unwrap();
        assert_eq!(
            got.manifest["metadata"],
            json!({"name": "db", "namespace": "shop", "labels": {"app": "db"}})
        );
        assert!(got.manifest.get("status").is_none());
        assert_eq!(
            got.manifest["spec"]["dataVolumeTemplates"][0]["metadata"],
            json!({"name": "root"})
        );
        assert!(got.manifest["spec"]["template"].get("metadata").is_none());
        assert_eq!(diff(None, &got.manifest, Some(&live())), Change::Unchanged);
    }

    fn with_volume(volume: Value) -> Value {
        let mut vm = live();
        vm["spec"]["template"]["spec"]["volumes"] = json!([volume]);
        vm
    }

    #[test]
    fn inline_data_is_refused_unless_allowed() {
        let vm = with_volume(
            json!({"name": "init", "cloudInitNoCloud": {"userData": "#cloud-config\n"}}),
        );
        assert!(matches!(
            virtual_machine(&vm, false),
            Err(ImportError::InlineData(_))
        ));
        assert!(virtual_machine(&vm, true).is_ok());
    }

    #[test]
    fn a_credential_is_refused_even_when_inline_data_is_allowed() {
        for data in [
            json!({"userData": "#cloud-config\npassword: hunter2-is-not-enough\n"}),
            json!({"userDataBase64": "I2Nsb3VkLWNvbmZpZwo="}),
        ] {
            let vm = with_volume(json!({"name": "init", "cloudInitNoCloud": data}));
            let error = virtual_machine(&vm, true).unwrap_err();
            assert!(matches!(error, ImportError::Secret(_)));
            assert!(!error.to_string().contains("hunter2"));
        }
    }

    #[test]
    fn a_secret_reference_is_kept() {
        let vm = with_volume(
            json!({"name": "init", "cloudInitNoCloud": {"secretRef": {"name": "db-init"}}}),
        );
        assert!(virtual_machine(&vm, false).is_ok());
    }

    #[test]
    fn hidden_characters_and_owned_machines_are_refused() {
        let mut vm = live();
        vm["metadata"]["labels"]["app"] = "d\u{202e}b".into();
        assert!(matches!(
            virtual_machine(&vm, false),
            Err(ImportError::Hidden(_))
        ));
        let mut vm = live();
        vm["metadata"]["ownerReferences"] = json!([{"kind": "VirtualMachinePool", "name": "p"}]);
        assert!(matches!(
            virtual_machine(&vm, false),
            Err(ImportError::Owned(_))
        ));
        assert_eq!(
            virtual_machine(&json!({"kind": "Pod"}), false),
            Err(ImportError::NotAVirtualMachine)
        );
    }
}
