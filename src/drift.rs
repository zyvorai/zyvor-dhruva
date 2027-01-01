// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! Drift triage: which fields were changed outside Git, who the cluster says
//! wrote them, whether Git also changed them, and whether to adopt or revert.
//!
//! It only reads. The answer is worked out from the plan, the last applied set
//! and `metadata.managedFields`, so it has limits the report states: a manager
//! name is chosen by the client and is not a verified identity, its time is
//! when that manager last wrote the object rather than the field, and removed
//! fields have no recorded writer. No field is ever ignored for the user, and
//! no live value is shown.

mod owners;
mod report;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use serde_json::Value;

use crate::cluster::{Cluster, ClusterError};
use crate::diff::{diff, Change, FieldChange, FieldOp};
use crate::engine::Status;
use crate::flow::{self, Deployment, FlowError, State};
use crate::object::ObjectRef;
use crate::plan::{comparable, Apply, DigestKey, Plan};
use crate::prune::holds_data;

pub use owners::Writer;
pub use report::{Addition, Field, Git, ObjectDrift, Report, Suggestion};

/// Additions listed for one object; the rest are counted.
const MOST_ADDITIONS: usize = 50;

/// Plans `deployment` and triages the drift. Nothing is changed.
pub async fn triage<C: Cluster>(
    cluster: &C,
    deployment: &Deployment<'_>,
    state: &State,
) -> Result<Report, FlowError> {
    // The objects the plan was made from are the ones examined.
    let reader = Reader {
        inner: cluster,
        seen: Mutex::default(),
    };
    let plan = flow::plan(&reader, deployment, state).await?;
    let live = reader
        .seen
        .into_inner()
        .unwrap_or_else(PoisonError::into_inner);
    Ok(analyze(&plan, &live, state))
}

/// Remembers what was read, and cannot write.
struct Reader<'a, C> {
    inner: &'a C,
    seen: Mutex<HashMap<ObjectRef, Value>>,
}

impl<C: Cluster> Cluster for Reader<'_, C> {
    async fn get(&self, object: &ObjectRef) -> Result<Option<Value>, ClusterError> {
        let found = self.inner.get(object).await?;
        if let Some(value) = &found {
            self.seen
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(object.clone(), value.clone());
        }
        Ok(found)
    }

    async fn apply(&self, _: &Value, _: bool) -> Result<Value, ClusterError> {
        Err(ClusterError("drift triage does not write".into()))
    }

    async fn delete(&self, _: &ObjectRef) -> Result<(), ClusterError> {
        Err(ClusterError("drift triage does not delete".into()))
    }
}

/// Group, kind, namespace and name: the version does not make another object.
fn same_object(a: &ObjectRef, b: &ObjectRef) -> bool {
    fn group(r: &ObjectRef) -> &str {
        r.api_version.rsplit_once('/').map_or("", |(g, _)| g)
    }
    (group(a), &a.kind, &a.namespace, &a.name) == (group(b), &b.kind, &b.namespace, &b.name)
}

fn analyze(plan: &Plan, live: &HashMap<ObjectRef, Value>, state: &State) -> Report {
    // Only the paths of the preview are used, which leave out what is secret.
    // Its digest is thrown away, so the key does not matter.
    let preview = DigestKey::new(&[0; 32]).map(|key| plan.preview(&key));
    let mut objects = Vec::new();
    for (i, apply) in plan.applies().iter().enumerate() {
        let Some(last) = state
            .last
            .iter()
            .find(|o| ObjectRef::of(o).is_some_and(|r| same_object(&r, &apply.target)))
        else {
            continue;
        };
        let now = live
            .iter()
            .find(|(r, _)| same_object(r, &apply.target))
            .map(|(_, v)| v);
        let shown = preview.as_ref().map(|p| &p["apply"][i]["changes"]);
        let mut found = object_drift(apply, &comparable(last), now, shown);
        if !found.deleted && found.fields.is_empty() && found.additions.is_empty() {
            continue;
        }
        found.risks = plan
            .risks()
            .iter()
            .filter(|r| !r.by_prune && r.target == apply.target)
            .map(|r| owners::printable(&format!("{}: {}", r.kind.as_str(), r.reason)))
            .collect();
        objects.push(found);
    }
    let record = state.record.as_ref();
    Report {
        commit: plan.revision().as_str().to_string(),
        last_commit: record.map(|r| r.commit.as_str().to_string()),
        last_succeeded: record.map(|r| r.status == Status::Succeeded),
        compared: !state.last.is_empty(),
        objects,
    }
}

fn object_drift(
    apply: &Apply,
    last: &Value,
    live: Option<&Value>,
    shown: Option<&Value>,
) -> ObjectDrift {
    let desired = comparable(&apply.object);
    let mut out = ObjectDrift {
        object: owners::printable(&apply.target.to_string()),
        deleted: false,
        recreate_loses_data: false,
        managed_fields: false,
        fields: Vec::new(),
        additions: Vec::new(),
        more_additions: 0,
        writers: Vec::new(),
        risks: Vec::new(),
    };
    let Some(live) = live else {
        out.deleted = true;
        out.recreate_loses_data = holds_data(&desired);
        return out;
    };
    let entries = owners::entries(live);
    out.managed_fields = owners::recorded(live);

    // What Git changed since the last deployment.
    let git_changes = match diff(Some(last), &desired, Some(last)) {
        Change::Update(fields) => fields,
        _ => Vec::new(),
    };
    if let Change::Update(fields) = &apply.change {
        for (j, field) in fields.iter().enumerate() {
            let writers = owners::of(&entries, live, &field.segments);
            // Not drift: Git changed it and nobody else holds it.
            if !field.drifted && writers.is_empty() {
                continue;
            }
            let git = if git_changes.iter().any(|g| overlaps(g, field)) {
                Git::Changed
            } else {
                Git::Unchanged
            };
            let (suggestion, why) = suggest(git, field, &writers);
            // Fails closed: without a redacted path, none is shown.
            let path = shown
                .and_then(|s| s[j]["path"].as_str())
                .unwrap_or("(path withheld)");
            out.fields.push(Field {
                path: owners::clean(path),
                git,
                removed_from_git: field.op == FieldOp::Remove,
                writers,
                suggestion,
                why,
            });
        }
    }
    for (path, writer) in owners::additions(&entries, live, &desired, last) {
        if out.additions.len() == MOST_ADDITIONS {
            out.more_additions += 1;
        } else {
            out.additions.push(Addition { path, writer });
        }
    }
    // A removal has no writer of its own; list who has written the object.
    if out.fields.iter().any(|f| f.writers.is_empty()) {
        out.writers = entries.iter().map(|e| e.writer.clone()).collect();
    }
    out
}

/// One path holds the other.
fn overlaps(a: &FieldChange, b: &FieldChange) -> bool {
    a.segments.iter().zip(&b.segments).all(|(a, b)| a == b)
}

/// Fixed rules, in this order. When in doubt it is left to the person.
fn suggest(git: Git, field: &FieldChange, writers: &[Writer]) -> (Suggestion, &'static str) {
    if git == Git::Changed || field.op == FieldOp::Remove {
        return (
            Suggestion::Review,
            "Git changed this too since the last deployment; compare both",
        );
    }
    if writers.is_empty() {
        return (
            Suggestion::Review,
            "no writer is recorded, as happens when a field is removed",
        );
    }
    if writers.iter().all(Writer::is_kubectl) {
        return (
            Suggestion::Revert,
            "changed with kubectl while Git stayed the same; adopt instead if it was meant",
        );
    }
    if writers.iter().all(Writer::is_autoscaling) {
        return (
            Suggestion::Adopt,
            "written by a controller or through scale, so reverting is likely to be undone",
        );
    }
    (
        Suggestion::Review,
        "find out what this writer is before overwriting it",
    )
}
