// Copyright 2026 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! Removing an application: its own objects are previewed, approved by digest
//! and deleted by UID.
//!
//! The rules are those of pruning, and one more: a namespace or definition is
//! never deleted, as that would delete objects the application does not own.

use std::collections::HashMap;

use serde_json::{json, Value};

use super::{
    accepted, cluster_error, finished, holding, previewed, Approval, ByRef, FlowError, History,
    State,
};
use crate::cluster::{Cluster, Exclusive};
use crate::engine::{Applied, CancelToken, Clock, Engine, Options, Record, Status};
use crate::object::ObjectRef;
use crate::plan::{DigestKey, Manifests, Plan};
use crate::revision::Revision;

/// Identity without the API version.
type Name = (String, String, String, String);

fn name(r: &ObjectRef) -> Name {
    let group = r.api_version.rsplit_once('/').map_or("", |(g, _)| g);
    (
        group.to_string(),
        r.kind.clone(),
        r.namespace.clone(),
        r.name.clone(),
    )
}

/// What removing an application would do.
pub struct Removal {
    app: String,
    commit: Revision,
    plan: Plan,
    /// Every tracked object, as recorded. **Holds secrets.**
    tracked: Vec<Value>,
}

impl Removal {
    /// The deletions, the objects that stay and the risks. It applies nothing.
    pub fn plan(&self) -> &Plan {
        &self.plan
    }

    pub fn digest(&self, key: &DigestKey) -> String {
        self.plan.removal_digest(&self.app, key)
    }
}

/// Every object the history tracks: what was recorded, and what an earlier run
/// left in the cluster.
fn tracked(state: &State) -> Vec<Value> {
    let mut found: HashMap<Name, Value> = HashMap::new();
    for object in &state.last {
        if let Some(r) = ObjectRef::of(object) {
            found.insert(name(&r), object.clone());
        }
    }
    for applied in state.record.iter().flat_map(|r| &r.applied) {
        let r = &applied.object;
        found.entry(name(r)).or_insert_with(|| {
            let mut object = json!({"apiVersion": r.api_version, "kind": r.kind,
                "metadata": {"name": r.name}});
            if !r.namespace.is_empty() {
                object["metadata"]["namespace"] = r.namespace.clone().into();
            }
            object
        });
    }
    let mut found: Vec<_> = found.into_iter().collect();
    found.sort_by(|a, b| a.0.cmp(&b.0));
    found.into_iter().map(|(_, object)| object).collect()
}

/// Previews the removal of an application. Nothing is changed.
pub async fn removal<C: Cluster>(
    cluster: &C,
    app: &str,
    state: &State,
) -> Result<Removal, FlowError> {
    let tracked = tracked(state);
    if tracked.is_empty() {
        return Err(FlowError::NothingToRemove);
    }
    let none = Manifests::recorded(Vec::new());
    let mut live = Vec::new();
    for wanted in Plan::wanted(&none, &tracked) {
        if let Some(object) = cluster.get(&wanted).await.map_err(cluster_error)? {
            live.push(object);
        }
    }
    // Only a crash before the first record leaves objects without a commit.
    let commit = state
        .record
        .as_ref()
        .map(|r| r.commit.clone())
        .or_else(|| Revision::parse(&"0".repeat(40)))
        .ok_or(FlowError::NothingToRemove)?;
    let plan = Plan::new(commit.clone(), &none, &tracked, &live)
        .map_err(FlowError::Plan)?
        .for_app(app)
        .keep_containers();
    Ok(Removal {
        app: app.to_string(),
        commit,
        plan,
        tracked,
    })
}

/// Previews again and deletes only if the digest is the approved one. Holds the
/// application's lock while it does.
pub async fn remove<C: Exclusive, T: Clock>(
    cluster: &C,
    clock: &T,
    history: &History<'_, C>,
    app: &str,
    approval: Approval<'_>,
    options: Options,
    cancel: &CancelToken,
) -> Result<Record, FlowError> {
    let resume = approval.resume;
    let work = locked(cluster, clock, history, app, approval, options, cancel);
    holding(cluster, history, app, resume, work).await
}

async fn locked<C: Cluster, T: Clock>(
    cluster: &C,
    clock: &T,
    history: &History<'_, C>,
    app: &str,
    approval: Approval<'_>,
    mut options: Options,
    cancel: &CancelToken,
) -> Result<Record, FlowError> {
    let state = finished(history, app, approval.resume).await?;
    let removal = removal(cluster, app, &state).await?;
    let current = removal.digest(approval.key);
    if current != approval.digest {
        return Err(FlowError::NotApproved { current });
    }
    accepted(&removal.plan, &approval, true)?;

    // Without a UID an object cannot be told from a later one of its name, so
    // it is left out of what may be deleted.
    let mut approved = previewed(&removal.plan);
    approved.retain(|(_, uid)| uid.is_some());
    // The engine deletes higher waves first: follow the preview's order.
    let order: HashMap<Name, usize> = removal
        .plan
        .deletes()
        .iter()
        .rev()
        .enumerate()
        .map(|(at, d)| (name(&d.target), at + 1))
        .collect();
    let applied = removal
        .tracked
        .iter()
        .filter_map(ObjectRef::of)
        .map(|object| Applied {
            wave: order.get(&name(&object)).copied().unwrap_or(0),
            object,
            orphan: true,
        })
        .collect();
    options.previewed = Some(approved);

    let engine = Engine::new(cluster, history.store(), ByRef(clock));
    let record = engine
        .remove(app, removal.commit.clone(), applied, options, cancel)
        .await
        .map_err(FlowError::Sync)?;
    if record.status == Status::Succeeded {
        let staying: Vec<Name> = record.applied.iter().map(|a| name(&a.object)).collect();
        let last = removal
            .tracked
            .into_iter()
            .filter(|o| ObjectRef::of(o).is_some_and(|r| staying.contains(&name(&r))))
            .collect();
        history
            .settle_removal(app, last)
            .await
            .map_err(cluster_error)?;
    }
    Ok(record)
}
