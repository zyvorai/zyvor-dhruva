// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! Why an operation is stuck: deletions held by finalizers, Jobs that will not
//! finish, hooks, and a deployment that failed or never ended.
//!
//! It only reads, through [`Cluster::get`], and it never suggests removing a
//! finalizer: a finalizer is a controller's promise to clean something up.
//! Rules only, so what they do not know is reported as unknown.
//!
//! It sees the objects the application's history names, and any asked for by
//! name. It cannot list, so it reads no Pods or events.
//!
//! Text from the cluster is kept apart in [`Finding::quoted`], with known
//! secret values removed, control characters replaced and its length limited.
//! It is untrusted.

#[cfg(test)]
mod tests;

use std::collections::HashSet;

use serde_json::{json, Value};

use crate::cluster::{Cluster, ClusterError};
use crate::engine::{Action, Redactor, Status, APP_KEY};
use crate::flow::{History, State};
use crate::health::{health, Health};
use crate::object::ObjectRef;

/// Characters of one quoted value.
const MAX_QUOTE: usize = 400;
/// Finalizers of one object that are explained.
const MAX_FINALIZERS: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    /// Will not go on until somebody or something acts.
    Blocked,
    /// Not finished. One look cannot tell whether it still will.
    Waiting,
    /// Worth knowing. Nothing is stuck because of it.
    Note,
}

impl Severity {
    pub fn name(self) -> &'static str {
        match self {
            Self::Blocked => "blocked",
            Self::Waiting => "waiting",
            Self::Note => "note",
        }
    }
}

/// Text as the cluster or the history had it, made safe to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Quote {
    /// Where it was read.
    pub field: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// The object, or the application for the deployment itself.
    pub subject: String,
    pub severity: Severity,
    /// In this module's own words.
    pub cause: &'static str,
    /// The evidence.
    pub quoted: Vec<Quote>,
    /// What a person can check or do.
    pub next: &'static str,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    pub findings: Vec<Finding>,
    /// Objects that could not be read, with why. Their state is unknown.
    pub unchecked: Vec<(String, String)>,
    /// Objects looked at, found or not.
    pub examined: usize,
    /// Whether the application has any history.
    pub known: bool,
}

impl Report {
    /// Nothing is blocked or waiting, and everything could be read.
    pub fn clear(&self) -> bool {
        self.unchecked.is_empty() && self.findings.iter().all(|f| f.severity == Severity::Note)
    }

    pub fn to_json(&self) -> Value {
        let findings: Vec<Value> = self
            .findings
            .iter()
            .map(|f| {
                let quoted: Vec<Value> = f
                    .quoted
                    .iter()
                    .map(|q| json!({"field": q.field, "text": q.text}))
                    .collect();
                json!({"subject": f.subject, "severity": f.severity.name(),
                    "cause": f.cause, "quoted": quoted, "next": f.next})
            })
            .collect();
        let unchecked: Vec<Value> = self
            .unchecked
            .iter()
            .map(|(object, why)| json!({"object": object, "why": why}))
            .collect();
        json!({"known": self.known, "examined": self.examined, "clear": self.clear(),
            "findings": findings, "unchecked": unchecked})
    }
}

/// Reads `apiVersion Kind [namespace/]name`, as in `apps/v1 Deployment shop/web`.
pub fn parse_object(text: &str) -> Option<ObjectRef> {
    let mut words = text.split_whitespace();
    let (api_version, kind, target) = (words.next()?, words.next()?, words.next()?);
    if words.next().is_some() {
        return None;
    }
    let (namespace, name) = target.split_once('/').unwrap_or(("", target));
    (!name.is_empty() && !name.contains('/')).then(|| ObjectRef {
        api_version: api_version.into(),
        kind: kind.into(),
        namespace: namespace.into(),
        name: name.into(),
    })
}

/// Examines an application's deployment, the objects its history names and the
/// `extra` ones. Nothing is changed.
pub async fn examine<C: Cluster>(
    cluster: &C,
    history: &History<'_, C>,
    app: &str,
    extra: &[ObjectRef],
) -> Result<Report, ClusterError> {
    let state = history.load(app).await?;
    let lease = history.lease(app)?;
    let mut report = Report {
        known: state.record.is_some() || !state.last.is_empty(),
        ..Report::default()
    };

    let mut redactor = Redactor::default();
    state.last.iter().for_each(|o| redactor.learn(o));

    // Everything is read before anything is quoted, so that every live Secret
    // is known by then.
    let holder = match cluster.get(&lease).await {
        Ok(found) => found
            .as_ref()
            .and_then(|l| l["spec"]["holderIdentity"].as_str())
            .filter(|h| !h.is_empty())
            .map(str::to_string),
        Err(e) => {
            report.unchecked.push((lease.to_string(), e.0));
            None
        }
    };
    let mut live = Vec::new();
    for target in targets(&state, extra) {
        report.examined += 1;
        match cluster.get(&target).await {
            Ok(Some(object)) => {
                redactor.learn(&object);
                live.push((target, object));
            }
            // Gone, so nothing is stuck on it.
            Ok(None) => {}
            Err(e) => report.unchecked.push((target.to_string(), e.0)),
        }
    }

    deployment(app, &state, holder.as_deref(), &mut report.findings);
    for (target, object) in &live {
        let from = report.findings.len();
        inspect(target, object, &mut report.findings);
        for finding in &mut report.findings[from..] {
            for quote in &mut finding.quoted {
                // Names of finalizers and timestamps say nothing secret, but a
                // message about a Secret may quote it.
                if quote.field.ends_with(".message") {
                    quote.text = redactor.about(target, &quote.text);
                }
            }
        }
    }

    // Redacted before cut short, so that no part of a value survives the cut.
    for finding in &mut report.findings {
        finding.subject = printable(&finding.subject);
        for quote in &mut finding.quoted {
            quote.text = printable(&redactor.clean(&quote.text));
        }
    }
    for (object, why) in &mut report.unchecked {
        *object = printable(object);
        *why = printable(&redactor.clean(why));
    }
    Ok(report)
}

/// The objects to read, each once. Those just pruned are included: a finalizer
/// can hold one long after the deployment reported it deleted.
fn targets(state: &State, extra: &[ObjectRef]) -> Vec<ObjectRef> {
    let mut all: Vec<ObjectRef> = extra.to_vec();
    if let Some(record) = &state.record {
        all.extend(record.applied.iter().map(|a| a.object.clone()));
        let pruned = record.results.iter();
        all.extend(
            pruned
                .filter(|r| matches!(r.action, Action::Pruned | Action::Failed))
                .map(|r| r.object.clone()),
        );
    }
    all.extend(state.last.iter().filter_map(ObjectRef::of));
    let mut seen = HashSet::new();
    all.retain(|r| {
        let group = r.api_version.rsplit_once('/').map_or("", |(g, _)| g);
        seen.insert((
            group.to_string(),
            r.kind.clone(),
            r.namespace.clone(),
            r.name.clone(),
        ))
    });
    all
}

/// No control characters or text direction overrides, and not too long.
fn printable(text: &str) -> String {
    let unsafe_char = |c: char| {
        c.is_control()
            || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    };
    let mut chars = text.chars();
    let mut out: String = chars
        .by_ref()
        .take(MAX_QUOTE)
        .map(|c| if unsafe_char(c) { ' ' } else { c })
        .collect();
    if chars.next().is_some() {
        out.push_str(" [cut short]");
    }
    out
}

fn quote(field: impl Into<String>, text: impl Into<String>) -> Quote {
    Quote {
        field: field.into(),
        text: text.into(),
    }
}

/// The deployment itself: its lock and its last record.
fn deployment(app: &str, state: &State, holder: Option<&str>, out: &mut Vec<Finding>) {
    let subject = format!("application {app}");
    let held = holder.map(|h| quote("lease.spec.holderIdentity", h));
    let running = state
        .record
        .as_ref()
        .is_some_and(|r| r.status == Status::Running);
    let mut add = |severity, cause, quoted: Vec<Quote>, next| {
        out.push(Finding {
            subject: subject.clone(),
            severity,
            cause,
            quoted,
            next,
        })
    };
    match (running, held) {
        (true, Some(held)) => add(
            Severity::Waiting,
            "a deployment is marked as running and holds the lock",
            vec![held],
            "See whether that run is alive. Only if it is dead, apply again with --resume.",
        ),
        (true, None) => add(
            Severity::Blocked,
            "the last deployment never recorded an end, so apply refuses to go on",
            Vec::new(),
            "Check that no run is still working, then plan again and apply with --resume.",
        ),
        (false, Some(held)) => add(
            Severity::Waiting,
            "the application is locked: a run is starting or ending, or one was killed",
            vec![held],
            "See whether that run is alive. Only if it is dead, apply again with --resume.",
        ),
        (false, None) => {}
    }

    let Some(record) = &state.record else { return };
    if !matches!(record.status, Status::Failed | Status::Cancelled) {
        return;
    }
    let Some(error) = &record.error else {
        add(
            Severity::Blocked,
            "the last deployment was stopped before it finished",
            Vec::new(),
            "Plan again, then apply the new plan.",
        );
        return;
    };
    let (cause, next) = explain(error);
    add(
        Severity::Blocked,
        cause,
        vec![quote("history.error.message", error.as_str())],
        next,
    );
}

/// What a deployment's error means, by the words Kubernetes and the engine use.
fn explain(error: &str) -> (&'static str, &'static str) {
    const KNOWN: &[(&str, &str, &str)] = &[
        (
            "failed calling webhook",
            "an admission webhook did not answer, so the API server refused the change",
            "Check the Service and Pods behind the webhook named below, and its certificate.",
        ),
        (
            "denied the request",
            "an admission webhook refused the object",
            "Change what the webhook objects to in Git, or change its policy.",
        ),
        (
            "field is immutable",
            "a field that cannot change was changed; a Job's Pod template is one",
            "Give the object a new name in Git, or have a person replace it.",
        ),
        (
            "conflict with",
            "another tool or person has set fields this deployment also sets",
            "Settle who owns them. To take them back, plan again and apply with --force-conflicts.",
        ),
        (
            "exceeded quota",
            "a resource quota of the namespace is used up",
            "Free some of the quota or raise it.",
        ),
        (
            "is forbidden",
            "the cluster did not permit the request",
            "Compare the message with the deploying account's roles and the namespace's policies.",
        ),
        (
            "belongs to application",
            "another application owns the object",
            "Remove it from one of the two repositories.",
        ),
        (
            "no application owns it",
            "the object already exists and is not managed",
            "Apply with --adopt to take it over, or remove it from Git.",
        ),
        (
            "not healthy in time",
            "an object did not become healthy before the timeout",
            "Look at the object's own findings and events; raise --timeout only if it is just slow.",
        ),
        (
            "timed out waiting for the cluster",
            "the API server did not answer in time",
            "Check the API server, then plan again.",
        ),
    ];
    KNOWN
        .iter()
        .find(|(words, ..)| error.contains(words))
        .map_or(
            (
                "the last deployment failed; the cause is unknown to these rules",
                "Read the message below and the object's events.",
            ),
            |(_, cause, next)| (cause, next),
        )
}

/// One live object.
fn inspect(target: &ObjectRef, live: &Value, out: &mut Vec<Finding>) {
    let group = target.api_version.rsplit_once('/').map_or("", |(g, _)| g);
    let is_job = group == "batch" && target.kind == "Job";
    let from = out.len();
    if live["metadata"]["deletionTimestamp"].is_string() {
        deletion(target, live, out);
    } else if is_job {
        job(target, live, out);
    } else {
        let (severity, why, cause) = match health(live) {
            Health::Healthy => (None, String::new(), ""),
            Health::Failed(why) => (Some(Severity::Blocked), why, "the object reports a failure"),
            Health::Progressing(why) => (
                Some(Severity::Waiting),
                why,
                "the object has not finished processing its last change",
            ),
        };
        if let Some(severity) = severity {
            out.push(Finding {
                subject: target.to_string(),
                severity,
                cause,
                quoted: vec![quote("status.message", why)],
                next: "Read its events with kubectl describe, and check its controller.",
            });
        }
    }
    hook(target, live, out);
    // Says whose it is where that could surprise.
    let owner = live["metadata"]["labels"][APP_KEY].as_str();
    if let (Some(owner), Some(first)) = (owner, out.get_mut(from)) {
        first
            .quoted
            .push(quote(format!("metadata.labels[{APP_KEY}]"), owner));
    }
}

/// The conditions with status `True` or `False` as asked, by their messages.
fn conditions(live: &Value, status: &str, wanted: impl Fn(&str) -> bool) -> Vec<Quote> {
    live["status"]["conditions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["status"] == status)
        .filter_map(|c| {
            let kind = c["type"].as_str()?;
            wanted(kind).then(|| {
                let text = c["message"].as_str().or(c["reason"].as_str());
                quote(
                    format!("status.conditions[{}].message", printable(kind)),
                    text.unwrap_or(kind),
                )
            })
        })
        .collect()
}

/// An object marked for deletion that is still there.
fn deletion(target: &ObjectRef, live: &Value, out: &mut Vec<Finding>) {
    let since = quote(
        "metadata.deletionTimestamp",
        live["metadata"]["deletionTimestamp"]
            .as_str()
            .unwrap_or_default(),
    );
    let mut add = |severity, cause, mut quoted: Vec<Quote>, next| {
        quoted.insert(0, since.clone());
        out.push(Finding {
            subject: target.to_string(),
            severity,
            cause,
            quoted,
            next,
        })
    };

    let names = |pointer: &str| -> Vec<String> {
        live.pointer(pointer)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|f| f.as_str().map(str::to_string))
            .take(MAX_FINALIZERS)
            .collect()
    };
    let namespace = target.api_version == "v1" && target.kind == "Namespace";
    let mut found = false;
    for name in names("/metadata/finalizers") {
        found = true;
        let (cause, next) = finalizer(&name);
        add(
            Severity::Waiting,
            cause,
            vec![quote("metadata.finalizers", name)],
            next,
        );
    }
    if namespace {
        // The namespace controller says what is left in the conditions.
        let left = conditions(live, "True", |kind| kind.starts_with("Namespace"));
        if !left.is_empty() {
            found = true;
            add(
                Severity::Waiting,
                "the namespace cannot go until what is inside it has gone",
                left,
                "Look at the objects and API services named below. A missing API service or \
                 controller is the usual cause.",
            );
        } else if !names("/spec/finalizers").is_empty() {
            found = true;
            add(
                Severity::Waiting,
                "the namespace controller has not finished emptying the namespace",
                Vec::new(),
                "Wait, then look again. Check the controller manager if nothing changes.",
            );
        }
    }
    if !found {
        add(
            Severity::Waiting,
            "it is marked for deletion and no finalizer holds it; a Pod may be in its grace period",
            Vec::new(),
            "Wait, then look again. For a Pod, check that its node is reachable.",
        );
    }
}

/// Who removes a finalizer, and what they wait for.
fn finalizer(name: &str) -> (&'static str, &'static str) {
    match name {
        "kubernetes.io/pvc-protection" => (
            "the claim is protected while a Pod uses it",
            "Find the Pod that mounts the claim; the claim goes once that Pod has gone.",
        ),
        "kubernetes.io/pv-protection" => (
            "the volume is protected while a claim is bound to it",
            "Find the bound claim. Deleting it may destroy data, so decide that first.",
        ),
        "foregroundDeletion" => (
            "it waits for the objects it owns to be deleted first",
            "Find the dependents that are still there and see what holds each of them.",
        ),
        "orphan" => (
            "the garbage collector is still releasing the objects it owns",
            "Check the controller manager if this does not clear.",
        ),
        "customresourcecleanup.apiextensions.k8s.io" => (
            "the definition waits for all of its custom resources to be deleted",
            "List the remaining resources of this kind; their controller must still be running.",
        ),
        "service.kubernetes.io/load-balancer-cleanup" => (
            "the cloud load balancer of the Service is not yet removed",
            "Check the cloud controller manager and its events.",
        ),
        "snapshot.storage.kubernetes.io/volumesnapshot-as-source-protection"
        | "snapshot.storage.kubernetes.io/volumesnapshot-bound-protection" => (
            "the snapshot is protected while it is being used or bound",
            "Look for a claim restoring from it, and check the snapshot controller.",
        ),
        "kubevirt.io/foregroundDeleteVirtualMachine"
        | "kubevirt.io/virtualMachineControllerFinalize" => (
            "KubeVirt has not finished stopping the virtual machine",
            "Look at the VirtualMachineInstance and virt-controller.",
        ),
        "resources-finalizer.argocd.argoproj.io" => (
            "Argo CD is meant to delete the application's resources first",
            "Check that Argo CD is running; nothing else acts on this finalizer.",
        ),
        _ => (
            "a finalizer unknown to these rules holds it; only its controller knows why",
            "Find the controller named by the finalizer, check that it runs and read its log.",
        ),
    }
}

fn job(target: &ObjectRef, live: &Value, out: &mut Vec<Finding>) {
    let count = |field: &str| live["status"][field].as_u64().unwrap_or(0);
    let mut add = |severity, cause, quoted, next| {
        out.push(Finding {
            subject: target.to_string(),
            severity,
            cause,
            quoted,
            next,
        })
    };
    if !conditions(live, "True", |k| k == "Complete").is_empty() {
        return;
    }
    let failed = conditions(live, "True", |k| k == "Failed" || k == "FailureTarget");
    if !failed.is_empty() {
        let conditions = live["status"]["conditions"].as_array();
        let reason = conditions
            .into_iter()
            .flatten()
            .filter(|c| c["status"] == "True")
            .find_map(|c| c["reason"].as_str());
        let cause = match reason {
            Some("BackoffLimitExceeded") => "the Job's Pods failed more often than it allows",
            Some("DeadlineExceeded") => "the Job ran longer than its activeDeadlineSeconds",
            Some("PodFailurePolicy") => "the Job's Pod failure policy ended it",
            _ => "the Job failed",
        };
        add(
            Severity::Blocked,
            cause,
            failed,
            "Read the Pods' logs and events and fix the cause. A failed Job never runs again, \
             and applying it unchanged does nothing: it needs a new name.",
        );
    } else if live["spec"]["suspend"] == true {
        add(
            Severity::Blocked,
            "the Job is suspended, so it starts no Pods",
            conditions(live, "True", |k| k == "Suspended"),
            "Set suspend to false in Git, or find the queueing controller that suspended it.",
        );
    } else if count("active") == 0 {
        add(
            Severity::Waiting,
            "the Job has no Pod running and has not finished",
            Vec::new(),
            "Read the Job's events: a quota, an admission webhook or a missing service account \
             can stop Pods from being created.",
        );
    } else if live["status"]["ready"].as_u64() == Some(0) {
        add(
            Severity::Waiting,
            "the Job has a Pod that is not ready",
            Vec::new(),
            "Describe the Pod: look for scheduling, image pull and volume errors.",
        );
    } else {
        let next = if live["spec"]["activeDeadlineSeconds"].is_u64() {
            "Read the Pod's log to see what it is doing."
        } else {
            "Read the Pod's log. The Job has no activeDeadlineSeconds, so nothing ends a hang."
        };
        add(
            Severity::Waiting,
            "the Job is still running",
            Vec::new(),
            next,
        );
    }
}

/// Hooks of other tools, which this one applies as ordinary objects.
fn hook(target: &ObjectRef, live: &Value, out: &mut Vec<Finding>) {
    for name in ["argocd.argoproj.io/hook", "helm.sh/hook"] {
        if let Some(value) = live["metadata"]["annotations"][name].as_str() {
            out.push(Finding {
                subject: target.to_string(),
                severity: Severity::Note,
                cause: "it is marked as a hook, but Dhruva runs no hooks: it applies this as an \
                        ordinary object and ignores hook order and delete rules",
                quoted: vec![quote(format!("metadata.annotations[{name}]"), value)],
                next: "Use a wave annotation for order. Rename a Job to run it again.",
            });
        }
    }
}
