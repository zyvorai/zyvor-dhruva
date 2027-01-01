// Copyright 2026 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! Checks the KubeVirt machines of one commit and their cloud-init data.
//!
//! Fixed rules on rendered text: no cluster, no model and no network. A finding
//! names an object, a volume or Secret key and a field, never what is in it.
//! What [`crate::audit`] reports, such as that data is inline or that a Secret
//! is in Git, is not repeated here.

#[cfg(all(unix, feature = "cli"))]
pub mod cli;
#[cfg(test)]
mod tests;
mod userdata;

use std::collections::BTreeSet;

use serde_json::Value;

use crate::audit::printable;
use crate::object::ObjectRef;
use crate::plan::{Manifests, PlanError, PlanOptions};

use userdata::{Data, Kind};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Rule {
    Password,
    Credential,
    PrivateKey,
    SshPasswordAuth,
    Ignored,
    Unreadable,
    RunConflict,
    RunStrategy,
    NoMemory,
    NoCpu,
    EphemeralDisk,
}

impl Rule {
    pub fn id(self) -> &'static str {
        match self {
            Self::Password => "cloud-init-password",
            Self::Credential => "cloud-init-credential",
            Self::PrivateKey => "private-key",
            Self::SshPasswordAuth => "ssh-password-auth",
            Self::Ignored => "cloud-init-ignored",
            Self::Unreadable => "cloud-init-unreadable",
            Self::RunConflict => "run-conflict",
            Self::RunStrategy => "run-strategy",
            Self::NoMemory => "no-memory",
            Self::NoCpu => "no-cpu",
            Self::EphemeralDisk => "ephemeral-disk",
        }
    }
}

/// `object` and `detail` name things from the repository, made printable.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Finding {
    pub rule: Rule,
    pub object: String,
    pub detail: String,
}

#[derive(Debug, Clone)]
pub struct Report {
    pub objects: usize,
    /// KubeVirt machines, and the sets and pools that make them.
    pub machines: usize,
    /// Sorted by rule, then object.
    pub findings: Vec<Finding>,
}

fn items(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or("")
}

/// Where a kind keeps its parts.
struct Machine<'a> {
    /// The `VirtualMachine` spec. `None` for a bare instance or a replica set,
    /// which have no run strategy or instance type.
    vm: Option<&'a Value>,
    /// The instance spec.
    instance: &'a Value,
}

fn machine<'a>(target: &ObjectRef, object: &'a Value) -> Option<Machine<'a>> {
    let group = target.api_version.rsplit_once('/').map_or("", |(g, _)| g);
    let (vm, instance) = match (group, target.kind.as_str()) {
        ("kubevirt.io", "VirtualMachine") => (Some("/spec"), "/spec/template/spec"),
        ("kubevirt.io", "VirtualMachineInstance") => (None, "/spec"),
        ("kubevirt.io", "VirtualMachineInstanceReplicaSet") => (None, "/spec/template/spec"),
        ("pool.kubevirt.io", "VirtualMachinePool") => (
            Some("/spec/virtualMachineTemplate/spec"),
            "/spec/virtualMachineTemplate/spec/template/spec",
        ),
        _ => return None,
    };
    Some(Machine {
        vm: vm.and_then(|p| object.pointer(p)),
        instance: object.pointer(instance)?,
    })
}

/// The Secrets, by namespace and name, that machines take data from.
#[derive(Default)]
struct References {
    user: BTreeSet<(String, String)>,
    network: BTreeSet<(String, String)>,
}

/// Lints rendered YAML, as [`crate::render`] returns it.
pub fn lint(yaml: &str, options: &PlanOptions) -> Result<Report, PlanError> {
    let manifests = Manifests::parse(&[yaml], options)?;
    let mut report = Report {
        objects: manifests.objects().len(),
        machines: 0,
        findings: Vec::new(),
    };
    let mut references = References::default();
    let mut secrets = Vec::new();
    for object in manifests.objects() {
        let Some(target) = ObjectRef::of(object) else {
            continue;
        };
        if target.api_version == "v1" && target.kind == "Secret" {
            secrets.push((target, object));
            continue;
        }
        let Some(machine) = machine(&target, object) else {
            continue;
        };
        report.machines += 1;
        let name = printable(&target.to_string());
        let mut add = |rule, detail: String| {
            report.findings.push(Finding {
                rule,
                object: name.clone(),
                detail: printable(&detail),
            });
        };
        if let Some(vm) = machine.vm {
            run_settings(vm, &mut add);
            ephemeral(machine.instance, &mut add);
        }
        resources(&machine, &mut add);
        cloud_init(&target.namespace, &machine, &mut references, &mut add);
    }
    for (target, object) in secrets {
        let name = printable(&target.to_string());
        let mut add = |rule, detail: String| {
            report.findings.push(Finding {
                rule,
                object: name.clone(),
                detail: printable(&detail),
            });
        };
        secret(&target, object, &references, &mut add);
    }
    report.findings.sort();
    report.findings.dedup();
    Ok(report)
}

fn set<'a>(value: &'a Value, pointer: &str) -> Option<&'a Value> {
    value.pointer(pointer).filter(|v| !v.is_null())
}

fn run_settings(vm: &Value, add: &mut impl FnMut(Rule, String)) {
    let strategy = set(vm, "/runStrategy");
    if strategy.is_some() && set(vm, "/running").is_some() {
        add(
            Rule::RunConflict,
            "sets both running and runStrategy; KubeVirt accepts only one".into(),
        );
    }
    let known = [
        "Always",
        "Halted",
        "Manual",
        "RerunOnFailure",
        "Once",
        "WaitAsReceiver",
    ];
    if strategy.is_some_and(|s| !known.contains(&text(s))) {
        add(
            Rule::RunStrategy,
            "runStrategy is not one KubeVirt knows".into(),
        );
    }
}

fn resources(machine: &Machine, add: &mut impl FnMut(Rule, String)) {
    // An instance type gives both.
    if machine
        .vm
        .is_some_and(|vm| set(vm, "/instancetype").is_some())
    {
        return;
    }
    let any = |pointers: &[&str]| pointers.iter().any(|p| set(machine.instance, p).is_some());
    if !any(&[
        "/domain/memory/guest",
        "/domain/resources/requests/memory",
        "/domain/resources/limits/memory",
    ]) {
        add(
            Rule::NoMemory,
            "sets no memory size and names no instance type".into(),
        );
    }
    if !any(&[
        "/domain/cpu/cores",
        "/domain/cpu/sockets",
        "/domain/cpu/threads",
        "/domain/resources/requests/cpu",
        "/domain/resources/limits/cpu",
    ]) {
        add(
            Rule::NoCpu,
            "sets no CPU count and names no instance type".into(),
        );
    }
}

fn ephemeral(instance: &Value, add: &mut impl FnMut(Rule, String)) {
    for volume in items(&instance["volumes"]) {
        if volume["containerDisk"].is_null() {
            continue;
        }
        let name = text(&volume["name"]);
        // A CD-ROM, such as a driver image, is not written to.
        let cdrom = items(&instance["domain"]["devices"]["disks"])
            .any(|d| d["name"] == name && !d["cdrom"].is_null());
        if !cdrom {
            add(
                Rule::EphemeralDisk,
                format!(
                    "volume {name} is a containerDisk: what is written to it is lost when the \
                     machine stops; use a DataVolume or claim for data to keep"
                ),
            );
        }
    }
}

/// Inline data is checked here; referenced Secrets are noted for later.
fn cloud_init(
    namespace: &str,
    machine: &Machine,
    references: &mut References,
    add: &mut impl FnMut(Rule, String),
) {
    for volume in items(&machine.instance["volumes"]) {
        let name = text(&volume["name"]);
        for source in ["cloudInitNoCloud", "cloudInitConfigDrive"] {
            let source = &volume[source];
            for (field, kind) in [("userData", Kind::User), ("networkData", Kind::Network)] {
                let data = match (
                    source[field].as_str(),
                    source[format!("{field}Base64")].as_str(),
                ) {
                    (Some(plain), _) => Data::Plain(plain),
                    (None, Some(encoded)) => Data::Base64(encoded),
                    (None, None) => continue,
                };
                let at = format!("volume {name} {field}");
                userdata::check(kind, data, &mut |rule, what| {
                    add(rule, format!("{at}: {what}"))
                });
            }
            for (field, kind) in [
                ("secretRef", Kind::User),
                ("userDataSecretRef", Kind::User),
                ("networkDataSecretRef", Kind::Network),
            ] {
                if let Some(secret) = source[field]["name"].as_str() {
                    let found = match kind {
                        Kind::User => &mut references.user,
                        Kind::Network => &mut references.network,
                    };
                    found.insert((namespace.to_string(), secret.to_string()));
                }
            }
        }
    }
}

fn secret(
    target: &ObjectRef,
    object: &Value,
    references: &References,
    add: &mut impl FnMut(Rule, String),
) {
    let id = (target.namespace.clone(), target.name.clone());
    for (keys, kind, referenced) in [
        (
            ["userdata", "userData"],
            Kind::User,
            references.user.contains(&id),
        ),
        (
            ["networkdata", "networkData"],
            Kind::Network,
            references.network.contains(&id),
        ),
    ] {
        for key in keys {
            // `stringData` wins over `data`, as on the API server.
            let data = match (
                object["stringData"][key].as_str(),
                object["data"][key].as_str(),
            ) {
                (Some(plain), _) => Data::Plain(plain),
                (None, Some(encoded)) => Data::Base64(encoded),
                (None, None) => continue,
            };
            // A Secret that no machine here names is read only if it says what
            // it is.
            if !referenced && !(kind == Kind::User && data.is_cloud_config()) {
                continue;
            }
            userdata::check(kind, data, &mut |rule, what| {
                add(rule, format!("key {key}: {what}"))
            });
        }
    }
}
