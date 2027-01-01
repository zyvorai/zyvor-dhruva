// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! What could go wrong with a plan, and what a change does to a running VM.
//!
//! These are warnings worked out from the objects alone. A plan with none is
//! not proof that a change is safe. Reasons name objects, fields, containers
//! and disks, and never quote a value that may be secret.

use std::collections::BTreeSet;

use serde_json::Value;

use crate::diff::{Change, FieldChange, FieldOp, Segment};
use crate::object::ObjectRef;
use crate::prune::holds_data;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RiskKind {
    DataLoss,
    Downtime,
    Privilege,
    Delete,
}

impl RiskKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DataLoss => "dataLoss",
            Self::Downtime => "downtime",
            Self::Privilege => "privilege",
            Self::Delete => "delete",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Risk {
    pub kind: RiskKind,
    pub target: ObjectRef,
    pub reason: String,
    /// It comes from deleting something that left Git, so it does not happen
    /// when pruning is off.
    pub by_prune: bool,
}

/// What a change does to a running VM, mildest first. KubeVirt stages every
/// change until a restart unless the cluster's `vmRolloutStrategy` is
/// `LiveUpdate`, so all but `Stop` and `Restart` assume that setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum VmImpact {
    /// Takes effect when the VM next migrates.
    NextMigration,
    /// A disk is attached or detached while it runs.
    Hotplug,
    /// The cluster migrates the VM to apply it.
    LiveMigration,
    Restart,
    /// The VM is shut down.
    Stop,
}

impl VmImpact {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NextMigration => "nextMigration",
            Self::Hotplug => "hotplug",
            Self::LiveMigration => "liveMigration",
            Self::Restart => "restart",
            Self::Stop => "stop",
        }
    }

    pub fn describe(self) -> &'static str {
        match self {
            Self::NextMigration => {
                "needs a restart; with LiveUpdate it takes effect at the next migration"
            }
            Self::Hotplug => {
                "needs a restart; with LiveUpdate and declarative hotplug the disk \
                 changes while it runs"
            }
            Self::LiveMigration => {
                "needs a restart; with LiveUpdate and live migration it is migrated instead"
            }
            Self::Restart => "needs a restart",
            Self::Stop => "shuts the VM down",
        }
    }
}

fn is_vm(target: &ObjectRef) -> bool {
    target.kind == "VirtualMachine" && target.api_version.starts_with("kubevirt.io/")
}

fn halted(spec: &Value) -> bool {
    spec["spec"]["runStrategy"] == "Halted" || spec["spec"]["running"] == false
}

/// `None` when nothing happens to a running machine.
pub(super) fn vm_impact(
    target: &ObjectRef,
    change: &Change,
    live: Option<&Value>,
) -> Option<VmImpact> {
    let (true, Change::Update(fields), Some(live)) = (is_vm(target), change, live) else {
        return None;
    };
    if halted(live) {
        return None;
    }
    fields.iter().filter_map(|f| field_impact(f, live)).max()
}

fn field_impact(change: &FieldChange, live: &Value) -> Option<VmImpact> {
    let keys: Vec<&str> = change
        .segments
        .iter()
        .map(|s| match s {
            Segment::Key(k) => k.as_str(),
            Segment::Item(n) => n.as_str(),
            Segment::Index(_) => "",
        })
        .collect();
    let set = match &change.op {
        FieldOp::Set(value) => Some(value),
        FieldOp::Remove => None,
    };
    match keys.as_slice() {
        ["spec", "runStrategy"] => {
            (set.and_then(Value::as_str) == Some("Halted")).then_some(VmImpact::Stop)
        }
        ["spec", "running"] => {
            (set.and_then(Value::as_bool) == Some(false)).then_some(VmImpact::Stop)
        }
        ["spec", "template", "spec", rest @ ..] => Some(template_impact(rest, set, live)),
        // Something holding the template's spec was replaced as a whole.
        ["spec"] | ["spec", "template"] => {
            let inside: &[&str] = if keys.len() == 1 {
                &["template", "spec"]
            } else {
                &["spec"]
            };
            let replaced = set.map(|v| inside.iter().try_fold(v, |v, k| v.get(k)).is_some());
            replaced.unwrap_or(true).then_some(VmImpact::Restart)
        }
        _ => None,
    }
}

/// `path` is below `spec.template.spec`.
fn template_impact(path: &[&str], set: Option<&Value>, live: &Value) -> VmImpact {
    let pod = &live["spec"]["template"]["spec"];
    let grows = |now: &Value, read: fn(&Value) -> Option<u64>| matches!((read(now), set.and_then(read)), (Some(a), Some(b)) if b > a);
    match path {
        ["domain", "cpu", "sockets"] if grows(&pod["domain"]["cpu"]["sockets"], Value::as_u64) => {
            VmImpact::LiveMigration
        }
        ["domain", "memory", "guest"] if grows(&pod["domain"]["memory"]["guest"], bytes) => {
            VmImpact::LiveMigration
        }
        ["nodeSelector", ..] | ["affinity", ..] => VmImpact::NextMigration,
        ["volumes", name] => hotplug(set.or_else(|| named(&pod["volumes"], name))),
        // A disk goes with the volume of the same name.
        ["domain", "devices", "disks", name] => {
            hotplug(named(&pod["volumes"], name).or(set.and(Some(&Value::Null))))
        }
        _ => VmImpact::Restart,
    }
}

/// A new disk has no live volume to judge by: its volume, changed alongside,
/// decides, so the disk itself counts as the mildest it can be.
fn hotplug(volume: Option<&Value>) -> VmImpact {
    let Some(volume) = volume else {
        return VmImpact::Restart;
    };
    let pluggable = volume.is_null()
        || ["dataVolume", "persistentVolumeClaim"]
            .iter()
            .any(|source| volume[*source]["hotpluggable"] == true);
    if pluggable {
        VmImpact::Hotplug
    } else {
        VmImpact::Restart
    }
}

fn named<'a>(list: &'a Value, name: &str) -> Option<&'a Value> {
    list.as_array()?.iter().find(|item| item["name"] == name)
}

/// A memory quantity such as `2Gi`. `None` for a form not understood.
fn bytes(value: &Value) -> Option<u64> {
    let text = value.as_str()?;
    let split = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    let scale: u64 = match unit {
        "" => 1,
        "k" => 1_000,
        "M" => 1_000_000,
        "G" => 1_000_000_000,
        "T" => 1_000_000_000_000,
        "Ki" => 1 << 10,
        "Mi" => 1 << 20,
        "Gi" => 1 << 30,
        "Ti" => 1 << 40,
        _ => return None,
    };
    number.parse::<u64>().ok()?.checked_mul(scale)
}

/// The risks of applying `object` over `live`.
pub(super) fn of_apply(
    target: &ObjectRef,
    change: &Change,
    object: &Value,
    live: Option<&Value>,
    out: &mut Vec<Risk>,
) {
    if *change == Change::Unchanged {
        return;
    }
    let mut add = |kind, reason: String| {
        out.push(Risk {
            kind,
            target: target.clone(),
            reason,
            by_prune: false,
        });
    };

    if target.api_version.starts_with("rbac.authorization.k8s.io/") {
        add(RiskKind::Privilege, "changes who may do what".into());
    }
    let had = live.map(privileges).unwrap_or_default();
    for gained in privileges(object).difference(&had) {
        add(RiskKind::Privilege, gained.clone());
    }

    let Some(live) = live else {
        return;
    };
    if let Some(impact) = vm_impact(target, change, Some(live)) {
        add(RiskKind::Downtime, impact.describe().into());
    }
    if let Change::Update(fields) = change {
        if is_vm(target) {
            for field in fields.iter().filter(|f| f.op == FieldOp::Remove) {
                if let [.., Segment::Key(list), Segment::Item(disk)] = field.segments.as_slice() {
                    if list == "volumes" {
                        add(RiskKind::Downtime, format!("detaches the disk {disk}"));
                    }
                }
            }
        }
    }

    // Fields Git leaves out keep their live value.
    let new = |pointer: &str| object.pointer(pointer).or_else(|| live.pointer(pointer));
    let replicas = |v: Option<&Value>| v.and_then(Value::as_u64);
    let (before, after) = (
        replicas(live.pointer("/spec/replicas")),
        replicas(new("/spec/replicas")),
    );
    let workload = matches!(target.kind.as_str(), "Deployment" | "StatefulSet");
    if workload && after == Some(0) && before != Some(0) {
        add(RiskKind::Downtime, "scales to no replicas".into());
    }
    if target.kind == "Deployment"
        && new("/spec/strategy/type").and_then(Value::as_str) == Some("Recreate")
        && object.pointer("/spec/template") != live.pointer("/spec/template")
        && touches(change, &["spec", "template"])
    {
        add(
            RiskKind::Downtime,
            "stops every pod before starting new ones".into(),
        );
    }
    if target.kind == "StatefulSet" {
        let policy = |v: Option<&Value>| v.and_then(Value::as_str) == Some("Delete");
        const DELETED: &str = "/spec/persistentVolumeClaimRetentionPolicy/whenDeleted";
        const SCALED: &str = "/spec/persistentVolumeClaimRetentionPolicy/whenScaled";
        if policy(new(DELETED)) && !policy(live.pointer(DELETED)) {
            add(
                RiskKind::DataLoss,
                "its volume claims will be deleted with it".into(),
            );
        }
        let shrinks = matches!((before, after), (Some(b), Some(a)) if a < b);
        if shrinks && policy(new(SCALED)) {
            add(
                RiskKind::DataLoss,
                "scaling down deletes the volume claims of the removed replicas".into(),
            );
        }
    }
    if target.kind == "PersistentVolume" {
        const RECLAIM: &str = "/spec/persistentVolumeReclaimPolicy";
        let delete = |v: Option<&Value>| v.and_then(Value::as_str) == Some("Delete");
        if delete(new(RECLAIM)) && !delete(live.pointer(RECLAIM)) {
            add(
                RiskKind::DataLoss,
                "releasing the volume will delete its storage".into(),
            );
        }
    }
}

fn touches(change: &Change, path: &[&str]) -> bool {
    let Change::Update(fields) = change else {
        return false;
    };
    fields.iter().any(|f| {
        f.segments
            .iter()
            .zip(path)
            .all(|(s, want)| matches!(s, Segment::Key(k) if k == want))
    })
}

/// The risks of deleting `live`.
pub(super) fn of_delete(target: &ObjectRef, live: &Value, out: &mut Vec<Risk>) {
    let mut add = |kind, reason: &str| {
        out.push(Risk {
            kind,
            target: target.clone(),
            reason: reason.into(),
            by_prune: true,
        });
    };
    add(RiskKind::Delete, "will be deleted");
    if holds_data(live) {
        let reason = match target.kind.as_str() {
            "VirtualMachine" | "VirtualMachinePool" => {
                "deleting it also deletes the disks made from its templates"
            }
            "Namespace" => "deleting it deletes everything inside, volumes included",
            "CustomResourceDefinition" => "deleting it deletes every object of its kind",
            _ => "deleting it can destroy data",
        };
        add(RiskKind::DataLoss, reason);
    }
    let serves = matches!(
        target.kind.as_str(),
        "Deployment"
            | "StatefulSet"
            | "DaemonSet"
            | "Pod"
            | "Service"
            | "Ingress"
            | "VirtualMachine"
            | "VirtualMachinePool"
    );
    if serves {
        add(RiskKind::Downtime, "what it serves stops");
    }
}

/// What the pods of an object may do to their node.
fn privileges(object: &Value) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let pod = [
        "/spec/template/spec",
        "/spec/jobTemplate/spec/template/spec",
        "/spec",
    ]
    .iter()
    .filter_map(|p| object.pointer(p))
    .find(|p| p["containers"].is_array());
    let Some(pod) = pod else {
        return out;
    };
    for field in ["hostNetwork", "hostPID", "hostIPC"] {
        if pod[field] == true {
            out.insert(format!("uses {field}"));
        }
    }
    for volume in pod["volumes"].as_array().into_iter().flatten() {
        if !volume["hostPath"].is_null() {
            let name = volume["name"].as_str().unwrap_or("");
            out.insert(format!("volume {name} mounts a path of the node"));
        }
    }
    let containers = ["initContainers", "containers"]
        .iter()
        .filter_map(|f| pod[*f].as_array())
        .flatten();
    for container in containers {
        let name = container["name"].as_str().unwrap_or("");
        let own = &container["securityContext"];
        if own["privileged"] == true {
            out.insert(format!("container {name} is privileged"));
        }
        if own["allowPrivilegeEscalation"] == true {
            out.insert(format!("container {name} may escalate privileges"));
        }
        let user = own
            .get("runAsUser")
            .or(pod["securityContext"].get("runAsUser"));
        if user.and_then(Value::as_u64) == Some(0) {
            out.insert(format!("container {name} runs as root"));
        }
        for added in own["capabilities"]["add"].as_array().into_iter().flatten() {
            if let Some(capability) = added.as_str() {
                out.insert(format!("container {name} adds {capability}"));
            }
        }
    }
    out
}
