// Copyright 2026 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! Why a plan, or the last apply, looks the way it does: what the tool recorded
//! and what the cluster says, quoted. No model and no guessing.
//!
//! Messages from the cluster are redacted with the Secret values the tool knows
//! of, stripped of control characters and shortened. They are still text written
//! by programs in the cluster, to be read and not obeyed.

use std::collections::BTreeSet;

use serde_json::Value;

use super::{cluster_error, plan, Deployment, FlowError, State};
use crate::cluster::{ClusterError, Evidence};
use crate::diff::{Change, FieldOp, Segment};
use crate::engine::redact::{is_secret, Redactor};
use crate::engine::{Action, Status};
use crate::health::{health, Health};
use crate::object::ObjectRef;
use crate::plan::{DigestKey, KeepReason, Plan};

const LONGEST: usize = 500;
const EVENTS: usize = 8;
const PODS: usize = 5;

/// What is known about one object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub object: String,
    /// Each starts with where it comes from, such as `event:`.
    pub facts: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Explanation {
    pub summary: Vec<String>,
    pub findings: Vec<Finding>,
}

fn printable(text: &str) -> String {
    let mut out: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(LONGEST + 1)
        .collect();
    if out.chars().count() > LONGEST {
        out.pop();
        out.push_str("...");
    }
    out
}

fn text<'a>(value: &'a Value, field: &str) -> &'a str {
    value.get(field).and_then(Value::as_str).unwrap_or("")
}

/// `reason: message`, leaving out what is empty. The message is free text that
/// a program in the cluster wrote, and is left out unless `messages`.
fn why(value: &Value, messages: bool) -> String {
    let message = if messages { text(value, "message") } else { "" };
    [text(value, "reason"), message]
        .into_iter()
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join(": ")
}

fn conditions(of: &str, object: &Value, quote: &Quote, facts: &mut Vec<String>) {
    let all = object.pointer("/status/conditions");
    for c in all.and_then(Value::as_array).into_iter().flatten() {
        let line = format!(
            "{of}: {}={} {}",
            text(c, "type"),
            text(c, "status"),
            why(c, quote.messages)
        );
        facts.push(printable(quote.redactor.clean(line.trim_end()).as_str()));
    }
}

/// Why containers of a pod are not running.
fn containers(pod: &Value, quote: &Quote, facts: &mut Vec<String>) {
    let name = pod["metadata"]["name"].as_str().unwrap_or("");
    let statuses = ["initContainerStatuses", "containerStatuses"]
        .iter()
        .filter_map(|f| pod["status"][*f].as_array())
        .flatten();
    let mut found = false;
    for container in statuses {
        let restarts = container["restartCount"].as_u64().unwrap_or(0);
        for (state, detail) in [
            ("waiting", &container["state"]["waiting"]),
            ("terminated", &container["state"]["terminated"]),
            ("last terminated", &container["lastState"]["terminated"]),
        ] {
            if detail.is_null() || text(detail, "reason") == "Completed" {
                continue;
            }
            found = true;
            let line = format!(
                "pod {name}: container {} {state}, {restarts} restarts, {}",
                text(container, "name"),
                why(detail, quote.messages)
            );
            facts.push(printable(&quote.redactor.clean(&line)));
        }
    }
    // A pod that cannot be scheduled has no containers to report.
    if !found && pod["status"]["phase"] == "Pending" {
        let all = pod["status"]["conditions"].as_array();
        for c in all.into_iter().flatten().filter(|c| c["status"] == "False") {
            let line = format!("pod {name}: pending, {}", why(c, quote.messages));
            facts.push(printable(&quote.redactor.clean(&line)));
        }
    }
}

/// How cluster text is quoted.
struct Quote {
    redactor: Redactor,
    messages: bool,
}

/// The names of those, other than this tool, that have set the field at
/// `segments`, from the object's managed fields.
fn managers(live: &Value, segments: &[Segment]) -> BTreeSet<String> {
    let entries = live.pointer("/metadata/managedFields");
    entries
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|entry| text(entry, "manager") != "zyvor-dhruva")
        .filter(|entry| {
            segments
                .iter()
                .try_fold(&entry["fieldsV1"], |at, segment| match segment {
                    Segment::Key(k) => at.get(format!("f:{k}")),
                    Segment::Item(name) => at.as_object()?.iter().find_map(|(key, value)| {
                        let item: Value = serde_json::from_str(key.strip_prefix("k:")?).ok()?;
                        (item["name"] == name.as_str()).then_some(value)
                    }),
                    Segment::Index(_) => None,
                })
                .is_some()
        })
        .map(|entry| printable(text(entry, "manager")))
        .collect()
}

fn value_at<'a>(object: &'a Value, segments: &[Segment]) -> Option<&'a Value> {
    segments
        .iter()
        .try_fold(object, |v, segment| match segment {
            Segment::Key(k) => v.get(k),
            Segment::Index(i) => v.get(i),
            Segment::Item(name) => v.as_array()?.iter().find(|i| i["name"] == name.as_str()),
        })
}

fn same(a: &ObjectRef, b: &ObjectRef) -> bool {
    let group = |r: &ObjectRef| {
        r.api_version
            .rsplit_once('/')
            .map_or(String::new(), |(g, _)| g.to_string())
    };
    group(a) == group(b) && a.kind == b.kind && a.namespace == b.namespace && a.name == b.name
}

/// Explains what `plan` would do to each object it would change, delete or
/// keep. Changes nothing.
pub async fn explain_plan<C: Evidence>(
    cluster: &C,
    deployment: &Deployment<'_>,
    state: &State,
) -> Result<(Plan, Explanation), FlowError> {
    let plan = plan(cluster, deployment, state).await?;
    // Only the redacted paths are taken, so the key protects nothing.
    let key = DigestKey::new(&[0; 32]).ok_or(FlowError::NothingToRemove)?;
    let preview = plan.preview(&key);
    let recorded = |target: &ObjectRef| {
        state
            .last
            .iter()
            .find(|o| ObjectRef::of(o).is_some_and(|r| same(&r, target)))
    };
    let mut findings = Vec::new();
    for (apply, shown) in plan
        .applies()
        .iter()
        .zip(preview["apply"].as_array().into_iter().flatten())
    {
        let before = recorded(&apply.target);
        let mut facts = Vec::new();
        match &apply.change {
            Change::Create if before.is_some() => facts.push(
                "create: it was applied before and is not in the cluster now, \
                 so it was deleted outside Git"
                    .into(),
            ),
            Change::Create => {
                facts.push("create: it is not in the cluster and was not applied before".into())
            }
            Change::Unchanged => {}
            Change::Update(fields) => {
                let live = cluster.get(&apply.target).await.map_err(cluster_error)?;
                if apply.unmanaged {
                    facts.push("history: it exists, and this application never applied it".into());
                }
                let shown = shown["changes"].as_array().into_iter().flatten();
                for (field, shown) in fields.iter().zip(shown) {
                    let old = before.and_then(|o| value_at(o, &field.segments));
                    let new = match &field.op {
                        FieldOp::Set(value) => Some(value),
                        FieldOp::Remove => None,
                    };
                    let cause = match (field.drifted, old) {
                        (true, Some(old)) if Some(old) == new => "changed outside Git",
                        (true, _) => "changed both in Git and outside it",
                        (false, Some(_)) => "changed in Git",
                        (false, None) => "new in Git",
                    };
                    let mut line = format!("{}: {cause}", text(shown, "path"));
                    if field.drifted {
                        let by = live
                            .as_ref()
                            .map(|l| managers(l, &field.segments))
                            .unwrap_or_default();
                        if !by.is_empty() {
                            let by: Vec<_> = by.into_iter().collect();
                            line = format!("{line}; also set by {}", by.join(", "));
                        }
                    }
                    facts.push(printable(&line));
                }
            }
        }
        if let Some(owner) = &apply.owner {
            facts.push(printable(&format!(
                "refused: it belongs to application {owner}"
            )));
        }
        if let Some(impact) = apply.vm_impact {
            facts.push(format!("virtual machine: {}", impact.describe()));
        }
        if !facts.is_empty() {
            findings.push(Finding {
                object: apply.target.to_string(),
                facts,
            });
        }
    }
    for delete in plan.deletes() {
        let fact = if delete.left_alone {
            "release: it left Git, but is not marked as this application's, so it stays"
        } else {
            "delete: it was applied before and is not in this commit"
        };
        findings.push(Finding {
            object: delete.target.to_string(),
            facts: vec![fact.into()],
        });
    }
    for kept in plan.kept() {
        let fact = match kept.reason {
            KeepReason::Policy => {
                "keep: it left Git, but its kind or its prune annotation forbids deleting it"
            }
            KeepReason::NamespaceInUse => "keep: deleting the namespace would delete what stays",
            KeepReason::TypeInUse => "keep: deleting the definition would delete what stays",
            KeepReason::Container => "keep: it may hold objects of others",
        };
        findings.push(Finding {
            object: kept.target.to_string(),
            facts: vec![fact.into()],
        });
    }
    let summary = vec![format!("commit {}", deployment.revision.as_str())];
    Ok((plan, Explanation { summary, findings }))
}

/// Explains the latest deployment: what it recorded for each object that failed
/// or is not healthy now, and what the cluster says about it. Changes nothing.
///
/// A refusal before anything ran, such as a wrong digest, is not recorded.
pub async fn explain_apply<C: Evidence>(
    cluster: &C,
    state: &State,
) -> Result<Explanation, FlowError> {
    explain_latest(cluster, state, true).await
}

/// [`explain_apply`]. Without `messages` only what this tool words itself and
/// the cluster's reason codes are included, for readers who should not get free
/// text that may hold a secret the tool does not know.
pub(crate) async fn explain_latest<C: Evidence>(
    cluster: &C,
    state: &State,
    messages: bool,
) -> Result<Explanation, FlowError> {
    let Some(record) = &state.record else {
        return Ok(Explanation {
            summary: vec!["no deployment of this application is recorded".into()],
            findings: Vec::new(),
        });
    };
    let status = match record.status {
        Status::Running => "did not finish: it is still running, or its process stopped",
        Status::Succeeded => "succeeded",
        Status::Failed => "failed",
        Status::Cancelled => "was cancelled",
    };
    let removed = state.history.last().is_some_and(|s| s.status == "removed");
    let what = if removed { "removal" } else { "run" };
    let mut summary = vec![format!(
        "the latest {what}, of commit {}, {status}",
        record.commit.as_str()
    )];
    if let (true, Some(error)) = (messages, &record.error) {
        summary.push(printable(&format!("first error: {error}")));
    }

    let mut redactor = Redactor::default();
    state.last.iter().for_each(|o| redactor.learn(o));

    // A record saved before the first change has no outcomes to go by.
    let targets: Vec<(ObjectRef, Option<&crate::engine::ObjectResult>)> =
        if record.status == Status::Running {
            record
                .applied
                .iter()
                .map(|a| (a.object.clone(), None))
                .collect()
        } else {
            record
                .results
                .iter()
                .map(|r| (r.object.clone(), Some(r)))
                .collect()
        };
    let mut read = Vec::new();
    for (object, result) in targets {
        let live = cluster.get(&object).await.map_err(cluster_error)?;
        if let Some(live) = &live {
            redactor.learn(live);
        }
        read.push((object, result, live));
    }

    let quote = Quote { redactor, messages };
    let redactor = &quote.redactor;
    let mut not_attempted = 0;
    let mut findings = Vec::new();
    for (object, result, live) in read {
        let action = result.map(|r| r.action);
        if action == Some(Action::NotAttempted) {
            not_attempted += 1;
            continue;
        }
        let gone = matches!(action, Some(Action::Pruned | Action::Released));
        let unwell = match &live {
            Some(live) => health(live) != Health::Healthy,
            None => !gone,
        };
        let failed = action == Some(Action::Failed);
        let note = result.filter(|_| !gone).and_then(|r| r.message.as_ref());
        if !(failed || unwell || note.is_some()) {
            continue;
        }
        let mut facts = Vec::new();
        if failed && !messages {
            facts.push("recorded: it failed".into());
        }
        if let Some(message) = result.and_then(|r| r.message.as_ref()).filter(|_| messages) {
            facts.push(printable(&format!(
                "recorded: {}",
                redactor.about(&object, message)
            )));
        }
        match &live {
            None => facts.push("cluster: the object is not there".into()),
            Some(_) if is_secret(&object) => {}
            Some(live) => {
                match health(live) {
                    Health::Healthy => facts.push("cluster: healthy now".into()),
                    Health::Progressing(why) | Health::Failed(why) if messages => {
                        let why = redactor.clean(&why);
                        facts.push(printable(&format!("cluster: not healthy now, {why}")))
                    }
                    _ => facts.push("cluster: not healthy now".into()),
                }
                conditions("condition", live, &quote, &mut facts);
                related(cluster, &object, live, &quote, &mut facts).await;
            }
        }
        if !is_secret(&object) {
            let uid = live.as_ref().and_then(|l| l["metadata"]["uid"].as_str());
            events(cluster, &object, uid, &quote, &mut facts).await;
        }
        findings.push(Finding {
            object: object.to_string(),
            facts,
        });
    }
    if not_attempted > 0 && record.status != Status::Running {
        summary.push(format!(
            "{not_attempted} objects were not attempted because the run stopped first"
        ));
    }
    Ok(Explanation { summary, findings })
}

fn unread(what: &str, error: &ClusterError, quote: &Quote) -> String {
    if quote.messages {
        printable(&format!("could not read {what}: {error}"))
    } else {
        format!("could not read {what}")
    }
}

/// The pods of a workload, or the running instance of a virtual machine.
async fn related<C: Evidence>(
    cluster: &C,
    object: &ObjectRef,
    live: &Value,
    quote: &Quote,
    facts: &mut Vec<String>,
) {
    if object.kind == "VirtualMachine" && object.api_version.starts_with("kubevirt.io/") {
        let instance = ObjectRef {
            kind: "VirtualMachineInstance".into(),
            ..object.clone()
        };
        match cluster.get(&instance).await {
            Ok(Some(found)) => {
                conditions("instance", &found, quote, facts);
                let uid = found["metadata"]["uid"].as_str();
                events(cluster, &instance, uid, quote, facts).await;
            }
            Ok(None) => facts.push("instance: none is running".into()),
            Err(e) => facts.push(unread("the instance", &e, quote)),
        }
        return;
    }
    let workload = matches!(
        object.kind.as_str(),
        "Deployment" | "StatefulSet" | "DaemonSet" | "Job"
    );
    let selector = live.pointer("/spec/selector/matchLabels");
    let (true, Some(Value::Object(selector))) = (workload, selector) else {
        return;
    };
    let labels: Vec<(String, String)> = selector
        .iter()
        .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
        .collect();
    match cluster.pods(&object.namespace, &labels).await {
        Ok(pods) => {
            let mut lines = Vec::new();
            pods.iter().for_each(|p| containers(p, quote, &mut lines));
            lines.truncate(PODS);
            facts.extend(lines);
        }
        Err(e) => facts.push(unread("the pods", &e, quote)),
    }
}

/// The newest events about the object.
async fn events<C: Evidence>(
    cluster: &C,
    object: &ObjectRef,
    uid: Option<&str>,
    quote: &Quote,
    facts: &mut Vec<String>,
) {
    let mut found = match cluster.events(object, uid).await {
        Ok(found) => found,
        Err(e) => return facts.push(unread("events", &e, quote)),
    };
    let when = |e: &Value| {
        ["lastTimestamp", "eventTime", "firstTimestamp"]
            .iter()
            .find_map(|f| e[*f].as_str())
            .unwrap_or("")
            .to_string()
    };
    found.sort_by_key(when);
    let skipped = found.len().saturating_sub(EVENTS);
    for event in found.into_iter().skip(skipped) {
        let line = format!(
            "event: {} {} {}",
            when(&event),
            text(&event, "type"),
            why(&event, quote.messages)
        );
        facts.push(printable(&quote.redactor.clean(&line)));
    }
}
