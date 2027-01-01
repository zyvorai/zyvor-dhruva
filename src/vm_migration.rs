// Copyright 2026 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! Live migration: can a KubeVirt VM be migrated, and why did a migration fail?
//!
//! Fixed rules over the instance's `LiveMigratable` condition, the access modes
//! of its volume claims, its host devices and the nodes, checked against the
//! KubeVirt 1.10 source. It only reads and never starts a migration. What the
//! objects do not settle is answered as uncertain.
//!
//! Free text from the cluster is limited in length and has control characters
//! removed. It is untrusted.

#[cfg(test)]
mod tests;

use serde_json::{json, Value};

use crate::cluster::{ClusterError, Evidence, Nodes};
use crate::object::ObjectRef;
use crate::vm_health::{self, condition, conditions, quote, text};

/// Nodes named in one line.
const NAMED: usize = 5;
/// Events quoted for one migration.
const EVENTS: usize = 10;
/// The label KubeVirt puts on the pods of one migration.
const JOB_LABEL: &str = "kubevirt.io/migrationJobUID";

/// What no check here covers, said with every answer that is not "no".
const NOT_CHECKED: &str = "not checked: free capacity on the target, CPU compatibility, \
                           networks, quotas and whether the memory copy will converge";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// KubeVirt says so and nothing read here contradicts it.
    Yes,
    No,
    Uncertain,
}

impl Answer {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Yes => "can live migrate",
            Self::No => "cannot live migrate",
            Self::Uncertain => "uncertain",
        }
    }
}

/// A volume claim the instance uses. `modes` is `None` when they are not known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claim {
    pub name: String,
    pub modes: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Readiness {
    pub answer: Answer,
    /// Why it cannot.
    pub blockers: Vec<String>,
    /// Why it cannot be told.
    pub unknowns: Vec<String>,
    /// What else was seen.
    pub notes: Vec<String>,
}

impl Readiness {
    pub fn lines(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        out.extend(self.blockers.iter().map(|l| format!("blocks: {l}")));
        out.extend(self.unknowns.iter().map(|l| format!("unknown: {l}")));
        out.extend(self.notes.iter().cloned());
        if self.answer != Answer::No {
            out.push(NOT_CHECKED.into());
        }
        out
    }

    pub fn to_json(&self) -> Value {
        json!({"answer": self.answer.as_str(), "blockers": self.blockers,
            "unknowns": self.unknowns, "notes": self.notes})
    }
}

fn target(api_version: &str, kind: &str, namespace: &str, name: &str) -> ObjectRef {
    ObjectRef {
        api_version: api_version.into(),
        kind: kind.into(),
        namespace: namespace.into(),
        name: name.into(),
    }
}

/// The spec of the instance, or of the template the VM would start one from.
fn instance_spec<'a>(vm: Option<&'a Value>, vmi: Option<&'a Value>) -> Option<&'a Value> {
    match vmi {
        Some(vmi) => vmi.pointer("/spec"),
        None => vm?.pointer("/spec/template/spec"),
    }
}

fn list<'a>(value: Option<&'a Value>, pointer: &str) -> impl Iterator<Item = &'a Value> {
    value
        .and_then(|v| v.pointer(pointer))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

/// Names of the claims behind `persistentVolumeClaim` and `dataVolume` volumes,
/// with the name of the volume.
fn claim_volumes(spec: Option<&Value>) -> Vec<(&str, &str)> {
    list(spec, "/volumes")
        .filter_map(|volume| {
            let claim = text(volume, "/persistentVolumeClaim/claimName")
                .or_else(|| text(volume, "/dataVolume/name"))?;
            Some((text(volume, "/name").unwrap_or(""), claim))
        })
        .collect()
}

fn strings(value: Option<&Value>) -> Option<Vec<String>> {
    let found: Vec<String> = value?
        .as_array()?
        .iter()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect();
    (!found.is_empty()).then_some(found)
}

/// Reads a VM, its instance, its claims and the nodes, and judges them.
/// `Ok(None)` when there is neither a VM nor an instance of that name.
pub async fn inspect<C: Nodes>(
    cluster: &C,
    namespace: &str,
    name: &str,
) -> Result<Option<Readiness>, ClusterError> {
    let vmi = cluster
        .get(&target(
            "kubevirt.io/v1",
            "VirtualMachineInstance",
            namespace,
            name,
        ))
        .await?;
    let vm = cluster
        .get(&target("kubevirt.io/v1", "VirtualMachine", namespace, name))
        .await;
    // An instance without a VM is a thing of its own, and may be all that the
    // caller is allowed to read.
    let vm = match vm {
        Ok(vm) => vm,
        Err(_) if vmi.is_some() => None,
        Err(e) => return Err(e),
    };
    if vm.is_none() && vmi.is_none() {
        return Ok(None);
    }

    let mut claims = Vec::new();
    let mut unread = Vec::new();
    for (volume, claim) in claim_volumes(instance_spec(vm.as_ref(), vmi.as_ref())) {
        let read = cluster
            .get(&target("v1", "PersistentVolumeClaim", namespace, claim))
            .await;
        let modes = match &read {
            Ok(found) => found.as_ref().and_then(|c| {
                strings(c.pointer("/status/accessModes"))
                    .or_else(|| strings(c.pointer("/spec/accessModes")))
            }),
            Err(e) => {
                unread.push(quote(&format!("claim {claim} could not be read: {e}")));
                None
            }
        };
        // What KubeVirt itself recorded about the claim.
        let modes = modes.or_else(|| {
            let status = list(vmi.as_ref(), "/status/volumeStatus")
                .find(|s| text(s, "/name") == Some(volume))?;
            strings(status.pointer("/persistentVolumeClaimInfo/accessModes"))
        });
        claims.push(Claim {
            name: claim.to_string(),
            modes,
        });
    }

    let nodes = cluster.nodes().await;
    let nodes = match &nodes {
        Ok((nodes, more)) => Ok((nodes.as_slice(), *more)),
        Err(e) => Err(e.0.as_str()),
    };
    let mut found = assess(vm.as_ref(), vmi.as_ref(), &claims, nodes);
    found.notes.extend(unread);
    Ok(Some(found))
}

/// The judgement from objects already read. `nodes` is the list and whether
/// there may be more, or why it could not be read.
pub fn assess(
    vm: Option<&Value>,
    vmi: Option<&Value>,
    claims: &[Claim],
    nodes: Result<(&[Value], bool), &str>,
) -> Readiness {
    let mut blockers = Vec::new();
    let mut unknowns = Vec::new();
    let mut notes = Vec::new();
    let spec = instance_spec(vm, vmi);

    let said = vmi.and_then(|v| {
        conditions(v).find(|c| c["type"] == "LiveMigratable" && c["status"] != "Unknown")
    });
    let migratable = said.map(|c| c["status"] == "True");
    // A blocker worked out here is doubtful when KubeVirt says otherwise.
    let derived = |line: String, blockers: &mut Vec<String>, unknowns: &mut Vec<String>| {
        if migratable == Some(true) {
            unknowns.push(format!("KubeVirt reports LiveMigratable=True, but {line}"));
        } else {
            blockers.push(line);
        }
    };

    match vmi {
        None => {
            blockers.push("there is no running instance to migrate".into());
            if let Some(vm) = vm {
                let health = vm_health::diagnose(vm, None, None);
                notes.push(format!(
                    "VM health: {}: {}",
                    health.verdict.as_str(),
                    health.summary
                ));
            }
        }
        Some(vmi) => {
            let phase = text(vmi, "/status/phase").unwrap_or("");
            if phase != "Running" {
                blockers.push(quote(&format!(
                    "the instance is not running (phase {phase:?})"
                )));
            }
            match said {
                Some(c) if c["status"] == "False" => blockers.push(quote(&format!(
                    "KubeVirt reports LiveMigratable=False {}: {}",
                    text(c, "/reason").unwrap_or(""),
                    text(c, "/message").unwrap_or("")
                ))),
                Some(c) if c["status"] == "True" => {
                    notes.push("KubeVirt reports LiveMigratable=True".into())
                }
                _ => unknowns.push("KubeVirt has not said whether it is migratable".into()),
            }
            last_migration(vmi, &mut blockers, &mut notes);
        }
    }

    for claim in claims {
        let name = &claim.name;
        match &claim.modes {
            Some(modes) if modes.iter().any(|m| m == "ReadWriteMany") => {}
            Some(modes) => derived(
                quote(&format!(
                    "claim {name} is {}, and live migration needs ReadWriteMany",
                    modes.join(",")
                )),
                &mut blockers,
                &mut unknowns,
            ),
            None if migratable.is_none() => unknowns.push(quote(&format!(
                "the access modes of claim {name} are not known"
            ))),
            None => {}
        }
    }
    if list(spec, "/volumes").any(|v| v.get("hostDisk").is_some_and(|d| d["shared"] != true)) {
        derived(
            "a hostDisk volume that is not shared stays on its node".into(),
            &mut blockers,
            &mut unknowns,
        );
    }
    let devices = list(spec, "/domain/devices/hostDevices").count();
    let gpus = list(spec, "/domain/devices/gpus").count();
    if devices > 0 {
        derived(
            format!("it has {devices} host device(s), which cannot move to another node"),
            &mut blockers,
            &mut unknowns,
        );
    }
    if gpus > 1 {
        derived(
            format!("it has {gpus} GPUs, and KubeVirt migrates at most one"),
            &mut blockers,
            &mut unknowns,
        );
    } else if gpus == 1 && migratable != Some(true) {
        unknowns.push(
            "it has a GPU, which migrates only as a mediated device with the feature enabled"
                .into(),
        );
    }

    if let Some(vmi) = vmi {
        placement(vmi, nodes, &mut blockers, &mut unknowns, &mut notes);
    }

    let answer = if !blockers.is_empty() {
        Answer::No
    } else if unknowns.is_empty() && migratable == Some(true) {
        Answer::Yes
    } else {
        Answer::Uncertain
    };
    Readiness {
        answer,
        blockers,
        unknowns,
        notes,
    }
}

/// The migration the instance remembers.
fn last_migration(vmi: &Value, blockers: &mut Vec<String>, notes: &mut Vec<String>) {
    let Some(state) = vmi.pointer("/status/migrationState") else {
        return;
    };
    if state["completed"] != true && state["failed"] != true {
        if state.get("migrationUid").is_some() {
            blockers.push("a migration of it is already under way".into());
        }
    } else if state["failed"] == true {
        notes.push(quote(&format!(
            "its last migration failed: {}",
            text(state, "/failureReason").unwrap_or("no reason recorded")
        )));
    }
}

/// Whether some other node could take the instance.
fn placement(
    vmi: &Value,
    nodes: Result<(&[Value], bool), &str>,
    blockers: &mut Vec<String>,
    unknowns: &mut Vec<String>,
    notes: &mut Vec<String>,
) {
    let spec = vmi.pointer("/spec");
    if spec.and_then(|s| s.get("affinity")).is_some()
        || list(spec, "/topologySpreadConstraints").next().is_some()
    {
        unknowns.push("its affinity or spread rules are not evaluated".into());
    }
    if spec.and_then(|s| s.pointer("/domain/cpu/model")) == Some(&json!("host-passthrough")) {
        unknowns
            .push("it uses host-passthrough, so the target needs a CPU like the source's".into());
    }
    let (nodes, more) = match nodes {
        Ok(found) => found,
        Err(why) => {
            unknowns.push(quote(&format!("the nodes could not be read: {why}")));
            return;
        }
    };
    let Some(source) = text(vmi, "/status/nodeName") else {
        unknowns.push("the instance does not say which node it is on".into());
        return;
    };
    let mut able = Vec::new();
    let mut unable = Vec::new();
    for node in nodes {
        let name = text(node, "/metadata/name").unwrap_or("");
        if name == source {
            continue;
        }
        match refusal(node, spec) {
            None => able.push(name),
            Some(why) => unable.push(format!("{name} {why}")),
        }
    }
    if !able.is_empty() {
        notes.push(quote(&format!(
            "{} other node(s) could receive it: {}",
            able.len(),
            named(&able)
        )));
    } else if more {
        unknowns.push("no suitable node among those read, and there are more".into());
    } else if unable.is_empty() {
        blockers.push("there is no other node to migrate to".into());
    } else {
        blockers.push(quote(&format!(
            "no other node can receive it: {}",
            named(&unable)
        )));
    }
}

fn named<S: AsRef<str>>(names: &[S]) -> String {
    let mut out: Vec<&str> = names.iter().take(NAMED).map(AsRef::as_ref).collect();
    if names.len() > NAMED {
        out.push("...");
    }
    out.join(", ")
}

/// Why this node cannot take the instance, as far as its object says.
fn refusal(node: &Value, spec: Option<&Value>) -> Option<String> {
    if condition(node, "Ready", "True").is_none() {
        return Some("is not ready".into());
    }
    if node.pointer("/spec/unschedulable") == Some(&json!(true)) {
        return Some("is cordoned".into());
    }
    let label = |key: &str| {
        node.pointer("/metadata/labels")
            .and_then(|l| l.get(key))
            .and_then(Value::as_str)
    };
    if label("kubevirt.io/schedulable") != Some("true") {
        return Some("is not schedulable for KubeVirt".into());
    }
    let selector = spec
        .and_then(|s| s.get("nodeSelector"))
        .and_then(Value::as_object);
    for (key, value) in selector.into_iter().flatten() {
        if label(key) != value.as_str() {
            return Some(format!("does not match nodeSelector {key}"));
        }
    }
    list(Some(node), "/spec/taints")
        .filter(|taint| taint["effect"] != "PreferNoSchedule")
        .find(|taint| !list(spec, "/tolerations").any(|t| tolerates(t, taint)))
        .map(|taint| {
            format!(
                "has the taint {}",
                text(taint, "/key").unwrap_or("(no key)")
            )
        })
}

/// As Kubernetes matches a toleration with a taint.
fn tolerates(toleration: &Value, taint: &Value) -> bool {
    let of = |v: &Value, key: &str| v[key].as_str().unwrap_or("").to_string();
    let effect = of(toleration, "effect");
    if !effect.is_empty() && effect != of(taint, "effect") {
        return false;
    }
    let key = of(toleration, "key");
    if of(toleration, "operator") == "Exists" {
        key.is_empty() || key == of(taint, "key")
    } else {
        key == of(taint, "key") && of(toleration, "value") == of(taint, "value")
    }
}

/// What became of one `VirtualMachineInstanceMigration`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationReport {
    /// `status.phase`.
    pub phase: String,
    pub vmi: String,
    pub summary: String,
    /// `false` when the objects do not settle the cause.
    pub certain: bool,
    pub evidence: Vec<String>,
    /// What could not be read.
    pub unread: Vec<String>,
}

impl MigrationReport {
    pub fn failed(&self) -> bool {
        self.phase == "Failed"
    }

    pub fn lines(&self) -> Vec<String> {
        let mut out = vec![format!("instance {}, phase {}", self.vmi, self.phase)];
        if !self.certain {
            out.push("the cause is uncertain".into());
        }
        out.extend(self.evidence.iter().cloned());
        out.extend(self.unread.iter().map(|l| format!("not read: {l}")));
        out
    }

    pub fn to_json(&self) -> Value {
        json!({"phase": self.phase, "instance": self.vmi, "summary": self.summary,
            "certain": self.certain, "evidence": self.evidence, "unread": self.unread})
    }
}

/// Reads a migration, its instance, its events and its target pod.
/// `Ok(None)` when there is no such migration.
pub async fn explain<C: Evidence>(
    cluster: &C,
    namespace: &str,
    name: &str,
) -> Result<Option<MigrationReport>, ClusterError> {
    let object = target(
        "kubevirt.io/v1",
        "VirtualMachineInstanceMigration",
        namespace,
        name,
    );
    let Some(migration) = cluster.get(&object).await? else {
        return Ok(None);
    };
    let mut unread = Vec::new();
    let mut note = |what: &str, e: ClusterError| unread.push(quote(&format!("{what}: {e}")));
    let mut vmi = None;
    if let Some(of) = text(&migration, "/spec/vmiName") {
        let of = target("kubevirt.io/v1", "VirtualMachineInstance", namespace, of);
        match cluster.get(&of).await {
            Ok(found) => vmi = found,
            Err(e) => note("the instance", e),
        }
    }
    let uid = text(&migration, "/metadata/uid");
    let events = cluster.events(&object, uid).await.unwrap_or_else(|e| {
        note("events", e);
        Vec::new()
    });
    let mut pods = Vec::new();
    if let Some(uid) = uid {
        match cluster
            .pods(namespace, &[(JOB_LABEL.into(), uid.into())])
            .await
        {
            Ok(found) => pods = found,
            Err(e) => note("the target pod", e),
        }
    }
    let mut report = diagnose(&migration, vmi.as_ref(), &events, &pods);
    report.unread = unread;
    Ok(Some(report))
}

/// The explanation from objects already read. `pods` are those labelled with
/// the migration's UID.
pub fn diagnose(
    migration: &Value,
    vmi: Option<&Value>,
    events: &[Value],
    pods: &[Value],
) -> MigrationReport {
    let phase = text(migration, "/status/phase").unwrap_or("");
    let uid = text(migration, "/metadata/uid");
    // The instance keeps only its latest migration, which may be another one.
    let state = migration.pointer("/status/migrationState").or_else(|| {
        vmi?.pointer("/status/migrationState")
            .filter(|s| uid.is_some() && text(s, "/migrationUid") == uid)
    });

    let mut evidence = Vec::new();
    for c in conditions(migration).filter(|c| c["status"] == "True") {
        evidence.push(quote(&format!(
            "condition {} {}: {}",
            text(c, "/type").unwrap_or(""),
            text(c, "/reason").unwrap_or(""),
            text(c, "/message").unwrap_or("")
        )));
    }
    let reason = state.and_then(|s| text(s, "/failureReason"));
    if let Some(state) = state {
        let node = |p: &str| text(state, p).unwrap_or("(unknown)");
        evidence.push(quote(&format!(
            "from node {} to node {}",
            node("/sourceNode"),
            node("/targetNode")
        )));
        if let Some(reason) = reason {
            evidence.push(quote(&format!("recorded failure reason: {reason}")));
        }
        if let Some(abort) = text(state, "/abortStatus") {
            evidence.push(quote(&format!("abort: {abort}")));
        }
    }
    let mut unschedulable = None;
    let mut stuck = None;
    for pod in pods {
        let name = text(pod, "/metadata/name").unwrap_or("");
        if let Some(c) = condition(pod, "PodScheduled", "False") {
            let line = quote(&format!(
                "target pod {name} is not scheduled: {}",
                text(c, "/message").unwrap_or("")
            ));
            unschedulable = Some(line.clone());
            evidence.push(line);
        }
        for container in list(Some(pod), "/status/containerStatuses") {
            let Some(why) = text(container, "/state/waiting/reason")
                .or_else(|| text(container, "/state/terminated/reason"))
                .filter(|r| *r != "Completed" && *r != "ContainerCreating")
            else {
                continue;
            };
            let line = quote(&format!(
                "target pod {name}, container {}: {why}",
                text(container, "/name").unwrap_or("")
            ));
            stuck = Some(line.clone());
            evidence.push(line);
        }
    }
    let mut warned = None;
    let warnings = events.iter().filter(|e| e["type"] == "Warning");
    for event in warnings.take(EVENTS) {
        let line = quote(&format!(
            "event {}: {}",
            text(event, "/reason").unwrap_or(""),
            text(event, "/message").unwrap_or("")
        ));
        warned = Some(line.clone());
        evidence.push(line);
    }

    let has = |kind: &str| condition(migration, kind, "True").is_some();
    let abort = state.and_then(|s| text(s, "/abortStatus"));
    let (summary, certain) = match phase {
        "Succeeded" => ("it succeeded".to_string(), true),
        "Failed" => {
            if has("migrationAbortRequested") || abort == Some("Succeeded") {
                ("failed: it was cancelled".into(), true)
            } else if let Some(line) = unschedulable.or(stuck) {
                (format!("failed: {line}"), true)
            } else if let Some(reason) = reason {
                (quote(&format!("failed: {reason}")), true)
            } else if has("migrationRejectedByResourceQuota") {
                (
                    "failed: a resource quota refused the target pod".into(),
                    true,
                )
            } else if let Some(line) = warned {
                // The latest warning may be a symptom and not the cause.
                (format!("failed; KubeVirt warned: {line}"), false)
            } else {
                (
                    "failed, and nothing that is left says why".to_string(),
                    false,
                )
            }
        }
        "" => ("KubeVirt has not reported a phase yet".into(), false),
        _ => {
            let blocked = if has("migrationRejectedByResourceQuota") {
                ": a resource quota refuses the target pod"
            } else if unschedulable.is_some() {
                ": the target pod cannot be scheduled"
            } else if conditions(migration).any(|c| {
                c["status"] == "True" && text(c, "/type").is_some_and(|t| t.contains("Blocked"))
            }) {
                ": something blocks it"
            } else {
                ""
            };
            (format!("not finished{blocked}"), true)
        }
    };
    if phase == "Failed" {
        if let Some(c) = vmi.and_then(|v| condition(v, "LiveMigratable", "False")) {
            evidence.push(quote(&format!(
                "the instance is not migratable now {}: {}",
                text(c, "/reason").unwrap_or(""),
                text(c, "/message").unwrap_or("")
            )));
        }
    }

    MigrationReport {
        phase: quote(phase),
        vmi: quote(text(migration, "/spec/vmiName").unwrap_or("")),
        summary,
        certain,
        evidence,
        unread: Vec::new(),
    }
}
