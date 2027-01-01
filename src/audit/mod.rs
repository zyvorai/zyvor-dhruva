// Copyright 2026 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! Audits the manifests of one commit and drafts policies from them.
//!
//! Everything here works on rendered text alone: no cluster, no model and no
//! network. Findings name objects, containers, volumes and keys, never a value.
//! Drafted policies only audit: none of them can refuse a request.

#[cfg(all(unix, feature = "cli"))]
pub mod cli;
mod policy;
#[cfg(test)]
mod tests;

use serde_json::Value;

use crate::object::ObjectRef;
use crate::plan::{Manifests, PlanError, PlanOptions};
use crate::prune::{holds_data, PRUNE_ANNOTATION};

pub use policy::{draft, Draft};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Rule {
    ImageTag,
    Privileged,
    HostNamespaces,
    HostPath,
    RunAsRoot,
    PrivilegeEscalation,
    AddedCapabilities,
    ResourceRequests,
    MemoryLimit,
    ReadinessProbe,
    SecretInGit,
    LiteralCredential,
    InlineCloudInit,
    WildcardRbac,
    ClusterAdmin,
    DataPrune,
}

impl Rule {
    pub fn id(self) -> &'static str {
        match self {
            Self::ImageTag => "image-tag",
            Self::Privileged => "privileged",
            Self::HostNamespaces => "host-namespaces",
            Self::HostPath => "host-path",
            Self::RunAsRoot => "run-as-root",
            Self::PrivilegeEscalation => "privilege-escalation",
            Self::AddedCapabilities => "added-capabilities",
            Self::ResourceRequests => "resource-requests",
            Self::MemoryLimit => "memory-limit",
            Self::ReadinessProbe => "readiness-probe",
            Self::SecretInGit => "secret-in-git",
            Self::LiteralCredential => "literal-credential",
            Self::InlineCloudInit => "inline-cloud-init",
            Self::WildcardRbac => "wildcard-rbac",
            Self::ClusterAdmin => "cluster-admin",
            Self::DataPrune => "data-prune",
        }
    }
}

/// `object` and `detail` come from the repository; [`printable`] has been
/// applied to them.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Finding {
    pub rule: Rule,
    pub object: String,
    pub detail: String,
}

#[derive(Debug, Clone)]
pub struct Report {
    pub objects: usize,
    /// Pods and the objects that create them.
    pub workloads: usize,
    /// Sorted by rule, then object.
    pub findings: Vec<Finding>,
    /// Namespaces that hold workloads; drafted policies are limited to them.
    pub namespaces: Vec<String>,
}

/// Names from a repository go to terminals and into YAML comments, so anything
/// but printable ASCII is replaced.
pub(crate) fn printable(text: &str) -> String {
    text.chars()
        .take(200)
        .map(|c| if matches!(c, ' '..='~') { c } else { '?' })
        .collect()
}

/// Audits rendered YAML, as [`crate::render`] returns it.
pub fn audit(yaml: &str, options: &PlanOptions) -> Result<Report, PlanError> {
    let manifests = Manifests::parse(&[yaml], options)?;
    let mut report = Report {
        objects: manifests.objects().len(),
        workloads: 0,
        findings: Vec::new(),
        namespaces: Vec::new(),
    };
    for object in manifests.objects() {
        let Some(target) = ObjectRef::of(object) else {
            continue;
        };
        let name = printable(&target.to_string());
        let mut add = |rule, detail: String| {
            report.findings.push(Finding {
                rule,
                object: name.clone(),
                detail: printable(&detail),
            });
        };
        if let Some((pod, long_running)) = pod_of(&target, object) {
            report.workloads += 1;
            report.namespaces.push(target.namespace.clone());
            workload(pod, long_running, &mut add);
        }
        other(&target, object, &mut add);
    }
    report.findings.sort();
    report.findings.dedup();
    report.namespaces.sort();
    report.namespaces.dedup();
    Ok(report)
}

/// The pod spec of a workload, and whether its pods are meant to keep serving.
fn pod_of<'a>(target: &ObjectRef, object: &'a Value) -> Option<(&'a Value, bool)> {
    let group = target.api_version.rsplit_once('/').map_or("", |(g, _)| g);
    let (path, long_running) = match (group, target.kind.as_str()) {
        ("", "Pod") => ("/spec", false),
        ("apps", "Deployment" | "StatefulSet" | "DaemonSet") => ("/spec/template/spec", true),
        ("batch", "Job") => ("/spec/template/spec", false),
        ("batch", "CronJob") => ("/spec/jobTemplate/spec/template/spec", false),
        _ => return None,
    };
    object.pointer(path).map(|pod| (pod, long_running))
}

fn items(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or("")
}

/// A tag other than `latest`, or a digest.
fn pinned(image: &str) -> bool {
    if image.contains('@') {
        return true;
    }
    // A colon before the last `/` is the port of a registry.
    let last = image.rsplit('/').next().unwrap_or(image);
    last.rsplit_once(':')
        .is_some_and(|(_, tag)| !tag.is_empty() && tag != "latest")
}

// Each check here has a CEL twin in `policy`; change them together.
fn workload(pod: &Value, long_running: bool, add: &mut impl FnMut(Rule, String)) {
    for field in ["hostNetwork", "hostPID", "hostIPC"] {
        if pod[field] == true {
            add(Rule::HostNamespaces, format!("uses {field}"));
        }
    }
    for volume in items(&pod["volumes"]) {
        if !volume["hostPath"].is_null() {
            let name = text(&volume["name"]);
            add(
                Rule::HostPath,
                format!("volume {name} mounts a path of the node"),
            );
        }
    }
    let regular = items(&pod["containers"]).map(|c| (c, true));
    let init = items(&pod["initContainers"]).map(|c| (c, false));
    for (container, serves) in regular.chain(init) {
        let name = text(&container["name"]);
        let own = &container["securityContext"];
        let mut flag = |rule, what: &str| add(rule, format!("container {name} {what}"));
        if !pinned(text(&container["image"])) {
            flag(Rule::ImageTag, "uses an image with no fixed tag or digest");
        }
        if own["privileged"] == true {
            flag(Rule::Privileged, "is privileged");
        }
        let effective = |field: &str| match &own[field] {
            Value::Null => &pod["securityContext"][field],
            set => set,
        };
        match effective("runAsUser").as_u64() {
            Some(0) => flag(Rule::RunAsRoot, "runs as user 0"),
            Some(_) => {}
            None if *effective("runAsNonRoot") == true => {}
            None => flag(Rule::RunAsRoot, "may run as root: runAsNonRoot is not set"),
        }
        if own["allowPrivilegeEscalation"] != false {
            flag(
                Rule::PrivilegeEscalation,
                "does not set allowPrivilegeEscalation to false",
            );
        }
        if items(&own["capabilities"]["add"]).any(|c| c != "NET_BIND_SERVICE") {
            flag(Rule::AddedCapabilities, "adds capabilities");
        }
        let resources = &container["resources"];
        // A limit stands in for a missing request.
        let requested =
            |r: &str| !resources["requests"][r].is_null() || !resources["limits"][r].is_null();
        if !(requested("cpu") && requested("memory")) {
            flag(Rule::ResourceRequests, "has no CPU or memory request");
        }
        if resources["limits"]["memory"].is_null() {
            flag(Rule::MemoryLimit, "has no memory limit");
        }
        if long_running && serves && container["readinessProbe"].is_null() {
            flag(Rule::ReadinessProbe, "has no readiness probe");
        }
    }
}

/// A name that suggests its value is a credential.
pub(crate) fn credential_name(name: &str) -> bool {
    let plain: String = name
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    // These name where a credential is, not the credential.
    if ["file", "path", "name", "url", "endpoint"]
        .iter()
        .any(|end| plain.ends_with(end))
    {
        return false;
    }
    [
        "password",
        "passwd",
        "token",
        "secret",
        "apikey",
        "accesskey",
        "privatekey",
    ]
    .iter()
    .any(|word| plain.contains(word))
}

fn literal(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|v| !v.is_empty() && !v.starts_with("$("))
}

/// Checks that are not about how a pod runs.
fn other(target: &ObjectRef, object: &Value, add: &mut impl FnMut(Rule, String)) {
    let kind = target.kind.as_str();
    let keys = |field: &str| object[field].as_object().into_iter().flatten();

    if kind == "Secret" && target.api_version == "v1" {
        let count = keys("data").count() + keys("stringData").count();
        if count > 0 {
            add(
                Rule::SecretInGit,
                format!("holds {count} values that everyone with the repository can read"),
            );
        }
    }
    if kind == "ConfigMap" && target.api_version == "v1" {
        for (key, value) in keys("data") {
            if credential_name(key) && literal(value) {
                add(
                    Rule::LiteralCredential,
                    format!("key {key} is written in Git"),
                );
            }
        }
    }
    if let Some((pod, _)) = pod_of(target, object) {
        let containers = items(&pod["containers"]).chain(items(&pod["initContainers"]));
        for container in containers {
            for variable in items(&container["env"]) {
                let name = text(&variable["name"]);
                if credential_name(name) && literal(&variable["value"]) {
                    let container = text(&container["name"]);
                    add(
                        Rule::LiteralCredential,
                        format!("container {container}: {name} is written in Git"),
                    );
                }
            }
        }
    }
    if target.api_version.starts_with("kubevirt.io/") {
        for path in ["/spec/template/spec/volumes", "/spec/volumes"] {
            for volume in object.pointer(path).into_iter().flat_map(items) {
                let inline = volume.as_object().into_iter().flatten().any(|(k, v)| {
                    k.starts_with("cloudInit")
                        && [
                            "userData",
                            "userDataBase64",
                            "networkData",
                            "networkDataBase64",
                        ]
                        .iter()
                        .any(|field| !v[*field].is_null())
                });
                if inline {
                    let name = text(&volume["name"]);
                    add(
                        Rule::InlineCloudInit,
                        format!("volume {name} has cloud-init data in Git; use a Secret"),
                    );
                }
            }
        }
    }
    if target.api_version.starts_with("rbac.authorization.k8s.io/") {
        let wild = items(&object["rules"]).any(|rule| {
            ["apiGroups", "resources", "verbs"]
                .iter()
                .any(|f| items(&rule[*f]).any(|v| v == "*"))
        });
        if wild {
            add(Rule::WildcardRbac, "grants with a wildcard".into());
        }
        if object["roleRef"]["kind"] == "ClusterRole"
            && object["roleRef"]["name"] == "cluster-admin"
        {
            add(Rule::ClusterAdmin, "binds cluster-admin".into());
        }
    }
    if holds_data(object) && object["metadata"]["annotations"][PRUNE_ANNOTATION] == "allow" {
        add(
            Rule::DataPrune,
            "may be deleted, data included, once it leaves Git".into(),
        );
    }
}
