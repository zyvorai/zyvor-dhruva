// Copyright 2026 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! Which earlier commit to roll back to, and what a rollback will not bring
//! back. Fixed rules over the history, the rollback plan and the cluster; no
//! model is needed.
//!
//! It only reads. It needs no digest key, and gives neither a digest nor a
//! command that approves anything. A report with few findings is not proof that
//! a rollback is safe: what cannot be told is said to be uncertain.
//!
//! A model may be asked for a plain-language note on the findings. It is sent
//! object names, field paths and commit IDs, never values.

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use serde_json::Value;

use crate::advice::Bundle;
use crate::cluster::Cluster;
use crate::diff::{Change, FieldChange, Segment};
use crate::flow::{self, Deployment, FlowError, State, NOT_REVERTED};
use crate::model::{Model, ModelError};
use crate::object::ObjectRef;
use crate::plan::{DigestKey, KeepReason, Plan, RiskKind};
use crate::term;

const CLAIM: &str = "PersistentVolumeClaim";
const VOLUME: &str = "DataVolume";
const CRD: &str = "CustomResourceDefinition";
const VM: &str = "VirtualMachine";
const SET: &str = "StatefulSet";
/// Other commits that are named.
const OTHERS: usize = 5;
const PATHS: usize = 8;
const DATA_STAYS: &str = "data written to it stays, also what a newer version wrote or migrated";

/// What the model is asked.
const INSTRUCTIONS: &str = "Explain in plain words, for the person deciding whether to roll back, \
    what these findings mean and what to check or back up first. Use only the findings. Say where \
    they are uncertain. Do not say that the rollback is safe, and give no commands.";

/// What a finding means for the rollback, most pressing first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// The rollback itself puts this data at risk.
    Destroys,
    /// The cluster or the engine is expected to refuse it.
    Refused,
    /// It does not come back.
    NotReverted,
    /// It cannot be told.
    Uncertain,
}

impl Level {
    fn heading(self) -> &'static str {
        match self {
            Self::Destroys => "The rollback itself would put data at risk:",
            Self::Refused => "Expected to be refused, so the rollback would not complete:",
            Self::NotReverted => "Will NOT be reverted:",
            Self::Uncertain => "Uncertain, check these yourself:",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Destroys => "data at risk",
            Self::Refused => "expected to be refused",
            Self::NotReverted => "not reverted",
            Self::Uncertain => "uncertain",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Finding {
    pub level: Level,
    /// Empty when it is about the rollback as a whole.
    pub object: String,
    /// Worded here from names and field paths. No values.
    pub what: String,
}

#[derive(Debug, Clone)]
pub struct Advice {
    /// The commit last applied successfully.
    pub applied: Option<String>,
    /// The commit advised.
    pub target: String,
    /// About the choice of commit.
    pub notes: Vec<String>,
    /// Other commits the history shows as applied, newest first.
    pub others: Vec<String>,
    /// Most pressing first.
    pub findings: Vec<Finding>,
}

/// Why this commit, and what is odd about the choice.
fn choice(state: &State, target: &str) -> (Vec<String>, Vec<String>) {
    let mut notes = Vec::new();
    let applied = state.applied_commit();
    if let Some(latest) = state.history.last() {
        if latest.status != "succeeded" {
            notes.push(format!(
                "the latest run, of {}, is recorded as {}; part of it may have been applied",
                latest.commit, latest.status
            ));
        }
    }
    if applied == Some(target) {
        notes.push("the target is the commit last applied successfully".into());
    }
    let succeeded: Vec<&str> = state
        .history
        .iter()
        .filter(|s| s.status == "succeeded")
        .map(|s| s.commit.as_str())
        .collect();
    // The applied commit ran before the target's last run too: someone went
    // from the target back to it.
    if let (Some(applied), Some(at)) = (applied, succeeded.iter().rposition(|c| *c == target)) {
        if applied != target && succeeded[..at].contains(&applied) {
            notes.push(
                "uncertain: the applied commit ran before the target as well, so this may \
                 return to something that was rolled back from"
                    .into(),
            );
        }
    }
    let unrecorded = state
        .history
        .iter()
        .rev()
        .find(|s| s.status == "succeeded" && s.commit == target)
        .is_some_and(|s| s.rendered.is_none());
    if unrecorded {
        notes.push(
            "uncertain: the target predates render records, so it cannot be checked that \
             these are the objects applied then"
                .into(),
        );
    }
    let mut seen = BTreeSet::from([target]);
    seen.extend(applied);
    let others = succeeded
        .iter()
        .rev()
        .filter(|c| seen.insert(**c))
        .take(OTHERS)
        .map(|c| c.to_string())
        .collect();
    (notes, others)
}

fn group(api_version: &str) -> &str {
    api_version.rsplit_once('/').map_or("", |(group, _)| group)
}

/// Group, kind, namespace and name: the version does not make another object.
fn identity(r: &ObjectRef) -> (String, String, String, String) {
    (
        group(&r.api_version).to_string(),
        r.kind.clone(),
        r.namespace.clone(),
        r.name.clone(),
    )
}

/// Whether the API is known to refuse a change to this field. `live` tells
/// whether a ConfigMap or Secret was made immutable.
fn immutable(target: &ObjectRef, live: Option<&Value>, change: &FieldChange) -> bool {
    let keys: Vec<&str> = change
        .segments
        .iter()
        .map(|s| match s {
            Segment::Key(k) => k.as_str(),
            _ => "",
        })
        .collect();
    let top = keys.first().copied().unwrap_or("");
    let second = keys.get(1).copied().unwrap_or("");
    let spec = top == "spec";
    match (group(&target.api_version), target.kind.as_str()) {
        ("apps", "Deployment" | "DaemonSet" | "ReplicaSet") => spec && second == "selector",
        ("apps", SET) => {
            spec && !second.is_empty()
                && ![
                    "replicas",
                    "ordinals",
                    "template",
                    "updateStrategy",
                    "revisionHistoryLimit",
                    "persistentVolumeClaimRetentionPolicy",
                    "minReadySeconds",
                ]
                .contains(&second)
        }
        ("batch", "Job") => spec && ["template", "selector", "completionMode"].contains(&second),
        ("", "Service") => {
            spec && ["clusterIP", "clusterIPs", "loadBalancerClass"].contains(&second)
        }
        ("", CLAIM) => spec && !["resources", "volumeAttributesClassName"].contains(&second),
        ("cdi.kubevirt.io", VOLUME) => spec,
        ("storage.k8s.io", "StorageClass") => [
            "provisioner",
            "parameters",
            "reclaimPolicy",
            "volumeBindingMode",
        ]
        .contains(&top),
        ("rbac.authorization.k8s.io", "RoleBinding" | "ClusterRoleBinding") => top == "roleRef",
        ("", "ConfigMap" | "Secret") => {
            (target.kind == "Secret" && top == "type")
                || (live.is_some_and(|l| l["immutable"] == true)
                    && ["data", "binaryData", "stringData", "immutable"].contains(&top))
        }
        _ => false,
    }
}

/// The claims that the pods or the machine of an object use.
fn claims_used(object: &Value) -> impl Iterator<Item = &str> {
    object
        .pointer("/spec/template/spec/volumes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|v| {
            v.pointer("/persistentVolumeClaim/claimName")
                .or_else(|| v.pointer("/dataVolume/name"))
                .and_then(Value::as_str)
        })
}

#[derive(Default)]
struct Findings(BTreeSet<Finding>);

impl Findings {
    fn add(&mut self, level: Level, object: impl ToString, what: impl Into<String>) {
        self.0.insert(Finding {
            level,
            object: object.to_string(),
            what: what.into(),
        });
    }
}

/// What the changes of the plan leave behind or run into.
async fn applies<C: Cluster>(
    cluster: &C,
    plan: &Plan,
    found: &mut Findings,
) -> Result<(), FlowError> {
    // Only the redacted field paths are taken. The digest is thrown away, so the
    // key does not matter, and the user's key is never read.
    let preview = DigestKey::new(&[0; 32]).map(|key| plan.preview(&key));
    for (i, apply) in plan.applies().iter().enumerate() {
        let target = &apply.target;
        let kind = target.kind.as_str();
        if let Some(owner) = &apply.owner {
            let what = format!("it belongs to application {owner}");
            found.add(Level::Refused, target, what);
        } else if apply.unmanaged {
            found.add(
                Level::Uncertain,
                target,
                "it exists and no deployment recorded it; the rollback may need --adopt",
            );
        }
        match &apply.change {
            Change::Create => {
                let (level, what) = match kind {
                    CLAIM | VOLUME | "PersistentVolume" => (
                        Level::NotReverted,
                        "it does not exist now and would be made anew from its manifest; \
                         what it held does not come back",
                    ),
                    "Namespace" => (
                        Level::NotReverted,
                        "it does not exist now; whatever was in it was deleted and only \
                         what is in Git is made again",
                    ),
                    CRD => (
                        Level::NotReverted,
                        "it does not exist now; the objects of its kind were deleted with it \
                         and only those in Git are made again",
                    ),
                    VM | SET => (
                        Level::Uncertain,
                        "it does not exist now; its disks are made anew, or claims left \
                         behind are used again with whatever they hold",
                    ),
                    _ if apply.drifted => (
                        Level::Uncertain,
                        "it was deleted outside Git and would be made again",
                    ),
                    _ => continue,
                };
                found.add(level, target, what);
            }
            Change::Unchanged => {}
            Change::Update(fields) => {
                let live = match kind {
                    "ConfigMap" | "Secret" => cluster
                        .get(target)
                        .await
                        .map_err(|e| FlowError::Cluster(e.0))?,
                    _ => None,
                };
                let shown = preview.as_ref().map(|p| &p["apply"][i]["changes"]);
                let path = |j: usize| {
                    shown
                        .and_then(|s| s[j]["path"].as_str())
                        .unwrap_or("(path withheld)")
                        .to_string()
                };
                let mut drifted = Vec::new();
                for (j, field) in fields.iter().enumerate() {
                    if field.drifted {
                        drifted.push(path(j));
                    }
                    if immutable(target, live.as_ref(), field) {
                        let what = format!(
                            "{} cannot usually be changed; the object would have to be \
                             made again by hand",
                            path(j)
                        );
                        found.add(Level::Refused, target, what);
                    }
                    let resized = kind == CLAIM
                        && matches!(field.segments.get(1), Some(Segment::Key(k)) if k == "resources");
                    if resized {
                        found.add(
                            Level::Uncertain,
                            target,
                            "its size would change; a claim can only grow, so a smaller \
                             size is refused",
                        );
                    }
                }
                if !drifted.is_empty() {
                    let more = drifted.len().saturating_sub(PATHS);
                    drifted.truncate(PATHS);
                    let mut list = drifted.join(", ");
                    if more > 0 {
                        // Writing to a String cannot fail.
                        let _ = write!(list, " and {more} more");
                    }
                    let what = format!(
                        "changed outside Git: {list}; a rollback overwrites these or is \
                         refused by a conflict"
                    );
                    found.add(Level::Uncertain, target, what);
                }
                if kind == CRD {
                    found.add(
                        Level::Uncertain,
                        target,
                        "its schema changes; stored objects keep what the newer version \
                         wrote, fields the older schema lacks can be lost, and a version \
                         in use cannot be removed",
                    );
                }
                if matches!(kind, "ConfigMap" | "Secret") {
                    found.add(
                        Level::Uncertain,
                        target,
                        "pods already running may keep the newer content until restarted",
                    );
                }
                if apply.restart_needed {
                    found.add(
                        Level::NotReverted,
                        target,
                        "the running machine stays as it is until it is restarted",
                    );
                }
            }
        }
    }
    Ok(())
}

/// What holds data, or ran and did something, among the objects of the target
/// and those applied now.
async fn contents<C: Cluster>(
    cluster: &C,
    plan: &Plan,
    state: &State,
    found: &mut Findings,
) -> Result<(), FlowError> {
    let planned = plan.applies().iter().map(|a| (a.target.clone(), &a.object));
    let recorded = state
        .last
        .iter()
        .filter_map(|o| Some((ObjectRef::of(o)?, o)));
    // What may hold data, and why its data stays. Only what exists is reported.
    let mut holders = BTreeMap::new();
    for (target, object) in planned.chain(recorded) {
        let kind = target.kind.as_str();
        if matches!(kind, "Job" | "CronJob") {
            found.add(
                Level::NotReverted,
                &target,
                "whatever its runs already did, such as a migration, is not undone",
            );
        }
        for claim in claims_used(object) {
            let claim = ObjectRef {
                api_version: "v1".into(),
                kind: CLAIM.into(),
                namespace: target.namespace.clone(),
                name: claim.into(),
            };
            let what = format!("{DATA_STAYS} (used by {target})");
            holders.entry((claim, what)).or_insert(());
        }
        let what = match kind {
            CLAIM | VOLUME | "PersistentVolume" => DATA_STAYS,
            VM => "what was written to its disks stays",
            SET => "what its pods wrote to their claims stays",
            _ => continue,
        };
        holders.entry((target, what.to_string())).or_insert(());
    }
    let mut exists = BTreeMap::new();
    for (target, what) in holders.into_keys() {
        let there = match exists.get(&identity(&target)) {
            Some(there) => *there,
            None => {
                let live = cluster
                    .get(&target)
                    .await
                    .map_err(|e| FlowError::Cluster(e.0))?;
                *exists.entry(identity(&target)).or_insert(live.is_some())
            }
        };
        if there {
            found.add(Level::NotReverted, &target, what);
        }
    }
    Ok(())
}

/// Objects that left Git with this rollback and stay all the same.
fn leftovers(plan: &Plan, found: &mut Findings) {
    for kept in plan.kept() {
        let why = match kept.reason {
            KeepReason::Policy => "its prune rule keeps it",
            KeepReason::NamespaceInUse => "other objects are still in it",
            KeepReason::TypeInUse => "objects of its kind stay",
            KeepReason::Container => "it may hold what is not this application's",
        };
        let what = format!("the target does not have it, but {why}; it stays as it is now");
        found.add(Level::NotReverted, &kept.target, what);
    }
    for delete in plan.deletes().iter().filter(|d| d.left_alone) {
        found.add(
            Level::NotReverted,
            &delete.target,
            "it is not marked as this application's, so it stays",
        );
    }
    for risk in plan.risks().iter().filter(|r| r.kind == RiskKind::DataLoss) {
        found.add(Level::Destroys, &risk.target, risk.reason.clone());
    }
}

/// Advises on going back to `deployment`, which holds the render of a commit
/// from [`flow::rollback_target`]. Reads only.
pub async fn advise<C: Cluster>(
    cluster: &C,
    deployment: &Deployment<'_>,
    state: &State,
) -> Result<Advice, FlowError> {
    let plan = flow::rollback_plan(cluster, deployment, state).await?;
    let target = plan.revision().as_str().to_string();
    let (notes, others) = choice(state, &target);
    let mut found = Findings::default();
    applies(cluster, &plan, &mut found).await?;
    contents(cluster, &plan, state, &mut found).await?;
    leftovers(&plan, &mut found);
    found.add(
        Level::Uncertain,
        "",
        "whether the newer version changed data or a database schema, here or elsewhere: \
         this cannot be seen, so check backups",
    );
    found.add(
        Level::Uncertain,
        "",
        "whether every change will be accepted: only well-known immutable fields are checked",
    );
    Ok(Advice {
        applied: state.applied_commit().map(str::to_string),
        target,
        notes,
        others,
        findings: found.0.into_iter().collect(),
    })
}

impl Advice {
    /// For people, one fact on each line.
    pub fn text(&self) -> String {
        let mut out = String::new();
        let mut line = |text: String| {
            out.push_str(&term::line(&text));
            out.push('\n');
        };
        line("ROLLBACK ADVICE: nothing has been changed".into());
        line(format!(
            "applied now: {}",
            self.applied.as_deref().unwrap_or("nothing")
        ));
        line(format!("target:      {}", self.target));
        for note in &self.notes {
            line(format!("note: {note}"));
        }
        if !self.others.is_empty() {
            line(format!(
                "other commits applied before: {}",
                self.others.join(" ")
            ));
        }
        let mut last = None;
        for finding in &self.findings {
            if last.replace(finding.level) != Some(finding.level) {
                line(String::new());
                line(finding.level.heading().into());
            }
            if finding.object.is_empty() {
                line(format!("  {}", finding.what));
            } else {
                line(format!("  {}: {}", finding.object, finding.what));
            }
        }
        line(String::new());
        line("No rollback reverts:".into());
        for item in NOT_REVERTED {
            line(format!("  - {item}"));
        }
        line(String::new());
        line("To see the plan, which changes nothing:".into());
        line(format!(
            "  dhruva rollback <same options> --commit {}",
            self.target
        ));
        out
    }

    /// What a model is sent: the findings, worded from names and field paths.
    pub fn bundle(&self) -> Value {
        let mut bundle = Bundle::default();
        bundle.add_named(
            "history",
            "target",
            &format!(
                "roll back from {} to {}",
                self.applied.as_deref().unwrap_or("nothing"),
                self.target
            ),
        );
        for note in &self.notes {
            bundle.add_named("history", "target", note);
        }
        for finding in &self.findings {
            let text = format!("{}: {}", finding.level.label(), finding.what);
            bundle.add_named("findings", &finding.object, &text);
        }
        bundle.finish()
    }
}

/// The model to ask, if one was asked for. `Err` says what is missing.
pub fn model(ai: bool, command: Option<std::path::PathBuf>) -> Result<Option<Model>, String> {
    if !ai {
        return Ok(None);
    }
    let command = command
        .filter(|c| !c.as_os_str().is_empty())
        .ok_or("--ai needs --model-command or ZYVOR_DHRUVA_MODEL_COMMAND, the program to ask")?;
    Model::new(command).map(Some).map_err(|e| e.to_string())
}

/// Asks for a plain-language note and marks every line of it as the model's, so
/// that it cannot pass for a finding. Blocks.
pub fn note(model: &Model, context: &Value) -> Result<String, ModelError> {
    let answer = model.ask(INSTRUCTIONS, context)?;
    let mut out =
        String::from("\nA note from a model. It may be wrong; the findings above count.\n");
    for line in answer.text.lines() {
        out.push_str("  | ");
        out.push_str(&term::line(line));
        out.push('\n');
    }
    if answer.truncated {
        out.push_str("  | (cut: the answer was too long)\n");
    }
    Ok(out)
}
