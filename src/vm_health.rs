// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! VM health doctor: is a KubeVirt VM stopped on purpose or broken, and why
//! does it say `RestartRequired`?
//!
//! The answers come from fixed rules over the `VirtualMachine`, its instance
//! and the revision it was started from, checked against the KubeVirt 1.10
//! source. Nothing is changed. Changed fields are named, never their values,
//! as a template can hold cloud-init secrets. Text from the cluster is quoted
//! with control characters removed and its length limited.

use std::collections::BTreeMap;
use std::fmt;

use serde_json::{json, Value};

use crate::cluster::{Cluster, ClusterError};
use crate::object::ObjectRef;

const QUOTE_LIMIT: usize = 300;
const PATH_LIMIT: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Running and ready.
    Healthy,
    /// Stopped because that was asked for, or its one run completed.
    StoppedOnPurpose,
    /// Paused by a user.
    PausedOnPurpose,
    /// Starting, stopping, migrating or waiting for something.
    Transitioning,
    /// Running, but not ready.
    NotReady,
    Broken,
    /// The status does not say enough.
    Unknown,
}

impl Verdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Healthy => "healthy",
            Self::StoppedOnPurpose => "stopped on purpose",
            Self::PausedOnPurpose => "paused on purpose",
            Self::Transitioning => "in transition",
            Self::NotReady => "running but not ready",
            Self::Broken => "broken",
            Self::Unknown => "unknown",
        }
    }

    /// Whether a person probably has to act.
    pub fn needs_attention(self) -> bool {
        matches!(self, Self::Broken | Self::NotReady | Self::Unknown)
    }
}

/// A template field that differs from what the VM was started with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedField {
    pub path: String,
    /// KubeVirt can apply it without a restart on a cluster whose
    /// `vmRolloutStrategy` is `LiveUpdate`, in some or all cases.
    pub may_apply_live: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestartCause {
    /// KubeVirt's own message on the condition.
    pub message: String,
    /// `None` when the start revision could not be compared.
    pub changed: Option<Vec<ChangedField>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnosis {
    pub verdict: Verdict,
    /// The effective run strategy, also when `spec.running` is used.
    pub run_strategy: String,
    /// `status.printableStatus`.
    pub status: String,
    pub summary: String,
    /// What the cluster reported that supports the summary.
    pub evidence: Vec<String>,
    /// Present while the `RestartRequired` condition is true.
    pub restart: Option<RestartCause>,
}

/// Reads a VM, its instance and its start revision, and diagnoses it.
/// `Ok(None)` when there is no such VM.
pub async fn inspect<C: Cluster>(
    cluster: &C,
    namespace: &str,
    name: &str,
) -> Result<Option<Diagnosis>, ClusterError> {
    let target = |api_version: &str, kind: &str, name: &str| ObjectRef {
        api_version: api_version.into(),
        kind: kind.into(),
        namespace: namespace.into(),
        name: name.into(),
    };
    let Some(vm) = cluster
        .get(&target("kubevirt.io/v1", "VirtualMachine", name))
        .await?
    else {
        return Ok(None);
    };
    let vmi = cluster
        .get(&target("kubevirt.io/v1", "VirtualMachineInstance", name))
        .await?;
    let mut revision = None;
    let mut unread = None;
    let wanted = vmi
        .as_ref()
        .and_then(|v| v.pointer("/status/virtualMachineRevisionName"))
        .and_then(Value::as_str);
    if let (true, Some(wanted)) = (restart_condition(&vm).is_some(), wanted) {
        // Only the detail depends on it, so a refusal is not fatal.
        match cluster
            .get(&target("apps/v1", "ControllerRevision", wanted))
            .await
        {
            Ok(found) => revision = found,
            Err(e) => unread = Some(quote(&e.0)),
        }
    }
    let mut found = diagnose(&vm, vmi.as_ref(), revision.as_ref());
    if let Some(why) = unread {
        found
            .evidence
            .push(format!("the start revision could not be read: {why}"));
    }
    Ok(Some(found))
}

/// The diagnosis from objects already read. `revision` is the
/// `ControllerRevision` named by the instance's `virtualMachineRevisionName`.
pub fn diagnose(vm: &Value, vmi: Option<&Value>, revision: Option<&Value>) -> Diagnosis {
    let strategy = run_strategy(vm);
    let status = text(vm, "/status/printableStatus").unwrap_or("");
    let (verdict, summary) = judge(vm, vmi, strategy, status);
    Diagnosis {
        verdict,
        run_strategy: quote(strategy.unwrap_or("invalid")),
        status: quote(status),
        summary,
        evidence: evidence(vm, vmi),
        restart: restart_condition(vm).map(|condition| RestartCause {
            message: quote(text(condition, "/message").unwrap_or("")),
            changed: changed_fields(vm, revision),
        }),
    }
}

/// As KubeVirt's `VirtualMachine.RunStrategy()`: `running` maps to `Always` or
/// `Halted`, neither field means `Halted`, and both at once is invalid.
fn run_strategy(vm: &Value) -> Option<&str> {
    let set = |p: &str| vm.pointer(p).filter(|v| !v.is_null());
    match (set("/spec/running"), set("/spec/runStrategy")) {
        (Some(_), Some(_)) => None,
        (Some(running), None) => running
            .as_bool()
            .map(|on| if on { "Always" } else { "Halted" }),
        (None, Some(strategy)) => strategy.as_str(),
        (None, None) => Some("Halted"),
    }
}

fn judge(
    vm: &Value,
    vmi: Option<&Value>,
    strategy: Option<&str>,
    status: &str,
) -> (Verdict, String) {
    use Verdict::*;
    let say = |verdict, summary: &str| (verdict, summary.to_string());

    if vm.pointer("/metadata/deletionTimestamp").is_some() {
        return say(Transitioning, "the VM is being deleted");
    }
    let Some(strategy) = strategy else {
        return say(
            Broken,
            "spec.running and spec.runStrategy cannot be used together",
        );
    };
    if condition_is(vm, "ManualRecoveryRequired", "True") {
        return say(
            Broken,
            "KubeVirt will not start it until someone recovers it by hand",
        );
    }
    if condition_is(vm, "Failure", "True") {
        return say(Broken, "KubeVirt failed to create or remove the instance");
    }
    let problem = match status {
        "ErrorUnschedulable" => Some("no node can take the instance"),
        "ErrImagePull" | "ImagePullBackOff" => Some("a container disk image cannot be pulled"),
        "ErrorPvcNotFound" => Some("a volume claim it needs does not exist"),
        "DataVolumeError" => Some("a DataVolume it needs reports an error"),
        "ErrorVMStateInUse" => Some("its state volume is in use by another VM"),
        "CrashLoopBackOff" => Some("it keeps failing to start and KubeVirt is backing off"),
        _ => None,
    };
    if let Some(problem) = problem {
        return say(Broken, problem);
    }
    if status == "Unknown" {
        return say(
            Unknown,
            "KubeVirt cannot tell its state, often because the node is not reporting",
        );
    }

    let phase = vmi.and_then(|v| text(v, "/status/phase"));
    let running = matches!(status, "Running" | "Paused" | "Migrating");

    let paused = vmi
        .and_then(|v| condition(v, "Paused", "True"))
        .or_else(|| condition(vm, "Paused", "True"));
    if paused.is_some() || status == "Paused" {
        return match paused.and_then(|c| text(c, "/reason")) {
            Some("PausedByUser") => say(PausedOnPurpose, "a user paused it"),
            Some("PausedIOError") => say(Broken, "it was paused after a disk I/O error"),
            Some("PausedByMigrationMonitor") => {
                say(Transitioning, "a live migration has paused it")
            }
            _ => say(Unknown, "it is paused and the reason is not reported"),
        };
    }

    match status {
        "Terminating" => return say(Transitioning, "the VM is being deleted"),
        "Stopping" => return say(Transitioning, "it is stopping"),
        "Migrating" => return say(Transitioning, "it is being live migrated"),
        _ => {}
    }
    if running {
        if strategy == "Halted" {
            return say(
                Transitioning,
                "runStrategy Halted asks it to stop, but it still runs",
            );
        }
        if condition_is(vm, "Ready", "False") {
            return say(
                NotReady,
                "the guest runs but is not ready, for example a failing readiness probe",
            );
        }
        return say(Healthy, "running and ready");
    }

    // From here it is not running. Halted explains that whatever went before.
    if strategy == "Halted" && status == "Stopped" {
        return say(StoppedOnPurpose, "runStrategy is Halted");
    }
    if strategy == "WaitAsReceiver" {
        return say(Transitioning, "it waits to receive a migration");
    }
    let failures = vm
        .pointer("/status/startFailure/consecutiveFailCount")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if failures > 0 {
        return (
            Broken,
            format!("the last {failures} start(s) failed before the guest ran"),
        );
    }
    let restarts = matches!(strategy, "Always" | "RerunOnFailure");
    if phase == Some("Failed") && strategy != "Halted" {
        return say(
            Broken,
            if restarts {
                "the last run failed; KubeVirt should start it again"
            } else {
                "the last run failed and this runStrategy does not restart it"
            },
        );
    }
    match status {
        "Starting" => return say(Transitioning, "it is starting"),
        "Provisioning" => return say(Transitioning, "its disks are being prepared"),
        "WaitingForVolumeBinding" => {
            return say(Transitioning, "it waits for a volume claim to be bound")
        }
        "WaitingForReceiver" => return say(Transitioning, "it waits to receive a migration"),
        "Stopped" => {}
        "" => return say(Unknown, "KubeVirt has not reported a status yet"),
        _ => return say(Unknown, "this status is not one the doctor knows"),
    }

    let start_requested = text(vm, "/status/stateChangeRequests/0/action") == Some("Start");
    if start_requested {
        return say(Transitioning, "a start has been requested");
    }
    let succeeded = phase == Some("Succeeded");
    match strategy {
        "Manual" if vmi.is_none() || succeeded => say(
            StoppedOnPurpose,
            "runStrategy is Manual and nothing has asked it to start",
        ),
        "Once" if succeeded => say(StoppedOnPurpose, "its one run completed"),
        "Once" if vmi.is_none() => say(Transitioning, "it has not had its one run yet"),
        "RerunOnFailure" if succeeded => say(
            StoppedOnPurpose,
            "the guest shut down cleanly, which RerunOnFailure does not restart",
        ),
        // KubeVirt starts it when the recorded strategy differs.
        "RerunOnFailure"
            if vmi.is_none() && text(vm, "/status/runStrategy") != Some("RerunOnFailure") =>
        {
            say(Transitioning, "it has not been started yet")
        }
        "RerunOnFailure" if vmi.is_none() => say(
            StoppedOnPurpose,
            "it was stopped or shut down cleanly; a failure would have been restarted",
        ),
        "Always" if succeeded => say(
            Transitioning,
            "the guest shut down; runStrategy Always starts it again",
        ),
        "Always" => say(
            Broken,
            "runStrategy Always asks it to run, but it is stopped",
        ),
        _ => say(Unknown, "this run strategy and instance do not explain it"),
    }
}

fn evidence(vm: &Value, vmi: Option<&Value>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut add = |source: &str, object: &Value| {
        for c in conditions(object) {
            let kind = text(c, "/type").unwrap_or("");
            let status = text(c, "/status").unwrap_or("");
            let bad = match kind {
                "Failure" | "Paused" | "ManualRecoveryRequired" => status == "True",
                "Ready" | "Synchronized" | "PodScheduled" | "DataVolumesReady" => status == "False",
                _ => false,
            };
            let reason = text(c, "/reason").unwrap_or("");
            // Says only that a stopped VM has no instance.
            if !bad || reason == "VMINotExists" {
                continue;
            }
            let line = quote(&format!(
                "{source} {kind}={status} {reason}: {}",
                text(c, "/message").unwrap_or("")
            ));
            // KubeVirt copies instance conditions to the VM.
            if !out.iter().any(|seen| tail(seen) == tail(&line)) {
                out.push(line);
            }
        }
    };
    add("VM", vm);
    if let Some(vmi) = vmi {
        add("instance", vmi);
        let phase = text(vmi, "/status/phase").unwrap_or("");
        let reason = text(vmi, "/status/reason").unwrap_or("");
        if phase == "Failed" || !reason.is_empty() {
            out.push(quote(&format!("instance phase={phase} {reason}")));
        }
    }
    if let Some(at) = text(vm, "/status/startFailure/retryAfterTimestamp") {
        out.push(quote(&format!("next start not before {at}")));
    }
    out
}

/// An evidence line without the object it came from.
fn tail(line: &str) -> Option<&str> {
    line.split_once(' ').map(|(_, rest)| rest)
}

fn restart_condition(vm: &Value) -> Option<&Value> {
    condition(vm, "RestartRequired", "True")
}

/// Compares the VM with the revision the running instance was made from, which
/// is what KubeVirt itself compares.
fn changed_fields(vm: &Value, revision: Option<&Value>) -> Option<Vec<ChangedField>> {
    let before = revision?.pointer("/data/spec")?;
    let after = vm.pointer("/spec")?;
    let mut paths = Vec::new();
    differences(
        before.pointer("/template/spec").unwrap_or(&Value::Null),
        after.pointer("/template/spec").unwrap_or(&Value::Null),
        "spec.template.spec",
        &mut paths,
    );
    // The revision also records a `revisionName`, which is not a user change.
    for matcher in ["instancetype", "preference"] {
        for field in ["name", "kind"] {
            let p = format!("/{matcher}/{field}");
            if before.pointer(&p) != after.pointer(&p) {
                paths.push(format!("spec.{matcher}.{field}"));
            }
        }
    }
    paths.sort();
    paths.dedup();
    Some(
        paths
            .into_iter()
            .take(PATH_LIMIT)
            .map(|path| ChangedField {
                may_apply_live: may_apply_live(&path),
                path: quote(&path),
            })
            .collect(),
    )
}

/// The fields `syncRestartRequired` can leave out of its comparison.
fn may_apply_live(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("spec.template.spec.") else {
        return false;
    };
    [
        "domain.cpu.sockets",
        "domain.memory.guest",
        "nodeSelector",
        "affinity",
        "tolerations",
        "volumes",
        "domain.devices.disks",
        "domain.devices.interfaces",
        "networks",
    ]
    .iter()
    .any(|field| {
        rest.strip_prefix(field)
            .is_some_and(|after| after.is_empty() || after.starts_with(['.', '[']))
    })
}

/// Paths that differ. Lists whose items all have names are matched by name.
fn differences(before: &Value, after: &Value, path: &str, out: &mut Vec<String>) {
    if before == after {
        return;
    }
    match (before, after) {
        (Value::Object(a), Value::Object(b)) => {
            for key in a.keys().chain(b.keys().filter(|k| !a.contains_key(*k))) {
                differences(
                    a.get(key).unwrap_or(&Value::Null),
                    b.get(key).unwrap_or(&Value::Null),
                    &format!("{path}.{key}"),
                    out,
                );
            }
        }
        (Value::Array(a), Value::Array(b)) => match (by_name(a), by_name(b)) {
            (Some(a), Some(b)) if a != b => {
                for name in a.keys().chain(b.keys().filter(|k| !a.contains_key(*k))) {
                    differences(
                        a.get(name).copied().unwrap_or(&Value::Null),
                        b.get(name).copied().unwrap_or(&Value::Null),
                        &format!("{path}[{name}]"),
                        out,
                    );
                }
            }
            _ => out.push(path.to_string()),
        },
        _ => out.push(path.to_string()),
    }
}

fn by_name(list: &[Value]) -> Option<BTreeMap<&str, &Value>> {
    let map: BTreeMap<_, _> = list
        .iter()
        .map(|item| Some((item.get("name")?.as_str()?, item)))
        .collect::<Option<_>>()?;
    (map.len() == list.len()).then_some(map)
}

pub(crate) fn text<'a>(value: &'a Value, pointer: &str) -> Option<&'a str> {
    value.pointer(pointer).and_then(Value::as_str)
}

pub(crate) fn conditions(object: &Value) -> impl Iterator<Item = &Value> {
    object
        .pointer("/status/conditions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

pub(crate) fn condition<'a>(object: &'a Value, kind: &str, status: &str) -> Option<&'a Value> {
    conditions(object).find(|c| c["type"] == kind && c["status"] == status)
}

fn condition_is(object: &Value, kind: &str, status: &str) -> bool {
    condition(object, kind, status).is_some()
}

/// Cluster text made safe to print: one line of limited length.
pub(crate) fn quote(text: &str) -> String {
    // Also the invisible characters that reorder what a terminal shows.
    let hidden = |c: char| matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    let mut chars = text
        .chars()
        .map(|c| if c.is_control() || hidden(c) { ' ' } else { c });
    let mut out: String = chars.by_ref().take(QUOTE_LIMIT).collect();
    if chars.next().is_some() {
        out.push_str("...");
    }
    out
}

impl Diagnosis {
    pub fn to_json(&self) -> Value {
        json!({
            "verdict": self.verdict.as_str(),
            "runStrategy": self.run_strategy,
            "status": self.status,
            "summary": self.summary,
            "evidence": self.evidence,
            "restartRequired": self.restart.as_ref().map(|r| json!({
                "message": r.message,
                "changed": r.changed.as_ref().map(|fields| fields
                    .iter()
                    .map(|f| json!({"path": f.path, "mayApplyLive": f.may_apply_live}))
                    .collect::<Vec<_>>()),
            })),
        })
    }
}

impl fmt::Display for Diagnosis {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "{}: {}", self.verdict.as_str(), self.summary)?;
        write!(
            f,
            "  runStrategy {}, status {}",
            self.run_strategy,
            if self.status.is_empty() {
                "(none)"
            } else {
                &self.status
            }
        )?;
        for line in &self.evidence {
            write!(f, "\n  {line}")?;
        }
        let Some(restart) = &self.restart else {
            return Ok(());
        };
        write!(f, "\n  restart required: {}", restart.message)?;
        match &restart.changed {
            None => write!(
                f,
                "\n    changed fields unknown: no start revision to compare"
            ),
            Some(fields) if fields.is_empty() => write!(
                f,
                "\n    no template difference from the start revision was found"
            ),
            Some(fields) => {
                for field in fields {
                    let note = if field.may_apply_live {
                        "  (may apply live with LiveUpdate)"
                    } else {
                        ""
                    };
                    write!(f, "\n    changed since start: {}{note}", field.path)?;
                }
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests;
