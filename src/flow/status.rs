// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! What is applied for an application and whether the cluster still matches,
//! from the history and the live objects alone. Git is not read.

use std::collections::HashSet;

use serde_json::Value;

use super::{cluster_error, FlowError, History, State, Summary};
use crate::cluster::Cluster;
use crate::engine::{Status, APP_KEY};
use crate::health::{health, Health};
use crate::object::ObjectRef;
use crate::plan::{DigestKey, Manifests, Plan};
use crate::revision::Revision;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ObjectState {
    InSync,
    /// Fields that were applied and now differ. Paths only, never values.
    Differs(Vec<String>),
    Missing,
    /// It no longer names this application, or names another.
    NotOwned,
    /// It left Git, or was to be removed, but was not deleted. Still tracked.
    NotDeleted,
}

#[derive(Debug, Clone)]
pub struct ObjectStatus {
    pub object: ObjectRef,
    pub state: ObjectState,
    /// `None` for a missing object.
    pub health: Option<Health>,
}

#[derive(Debug, Clone)]
pub struct AppStatus {
    /// The commit of the last successful apply; `None` if there was none, or
    /// the application has been removed since.
    pub applied: Option<String>,
    pub latest: Option<Summary>,
    /// The latest deployment is marked as running: it is, or it was killed.
    pub unfinished: bool,
    /// Who holds the lock.
    pub locked_by: Option<String>,
    /// Compared with what was last sent to the cluster, which after a failed
    /// apply includes what that run tried to apply.
    pub objects: Vec<ObjectStatus>,
}

impl AppStatus {
    pub fn differs(&self) -> bool {
        self.objects
            .iter()
            .any(|o| !matches!(o.state, ObjectState::InSync | ObjectState::NotDeleted))
    }
}

fn owned_by(live: &Value, app: &str) -> bool {
    let owners: Vec<&str> = ["annotations", "labels"]
        .iter()
        .filter_map(|f| live["metadata"][*f][APP_KEY].as_str())
        .collect();
    !owners.is_empty() && owners.iter().all(|o| *o == app)
}

/// Reads the history, the lock and every tracked object. Changes nothing.
pub async fn status<C: Cluster>(
    cluster: &C,
    history: &History<'_, C>,
    app: &str,
) -> Result<AppStatus, FlowError> {
    let state: State = history.load(app).await.map_err(cluster_error)?;
    let lease = history.lease(app).map_err(cluster_error)?;
    let locked_by = cluster
        .get(&lease)
        .await
        .map_err(cluster_error)?
        .and_then(|l| {
            l.pointer("/spec/holderIdentity")
                .and_then(Value::as_str)
                .filter(|h| !h.is_empty())
                .map(str::to_string)
        });

    let orphans: HashSet<ObjectRef> = state
        .record
        .iter()
        .flat_map(|r| &r.applied)
        .filter(|a| a.orphan)
        .map(|a| a.object.clone())
        .collect();
    let recorded: Vec<Value> = state
        .last
        .iter()
        .filter(|o| ObjectRef::of(o).is_some_and(|r| !orphans.contains(&r)))
        .cloned()
        .collect();
    let mut live = Vec::new();
    for object in recorded.iter().filter_map(ObjectRef::of) {
        if let Some(found) = cluster.get(&object).await.map_err(cluster_error)? {
            live.push(found);
        }
    }

    // The recorded set planned against the cluster: every difference is one.
    let manifests = Manifests::recorded(recorded.clone());
    let commit = state
        .record
        .as_ref()
        .map(|r| r.commit.clone())
        .or_else(|| Revision::parse(&"0".repeat(40)))
        .ok_or(FlowError::NothingToRemove)?;
    let plan = Plan::new(commit, &manifests, &recorded, &live).map_err(FlowError::Plan)?;
    // Only the paths are taken, so the key protects nothing.
    let preview = plan.preview(&DigestKey::new(&[0; 32]).ok_or(FlowError::NothingToRemove)?);

    let mut objects = Vec::new();
    for (apply, shown) in plan
        .applies()
        .iter()
        .zip(preview["apply"].as_array().into_iter().flatten())
    {
        let found = live.iter().find(|o| {
            ObjectRef::of(o).is_some_and(|r| {
                r.kind == apply.target.kind
                    && r.namespace == apply.target.namespace
                    && r.name == apply.target.name
            })
        });
        let state = match found {
            None => ObjectState::Missing,
            Some(found) if !owned_by(found, app) => ObjectState::NotOwned,
            Some(_) => {
                let paths: Vec<String> = shown["changes"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|c| c["path"].as_str().map(str::to_string))
                    .collect();
                if paths.is_empty() {
                    ObjectState::InSync
                } else {
                    ObjectState::Differs(paths)
                }
            }
        };
        objects.push(ObjectStatus {
            object: apply.target.clone(),
            state,
            health: found.map(health),
        });
    }
    let mut left: Vec<ObjectRef> = orphans.into_iter().collect();
    left.sort();
    for object in left {
        if let Some(found) = cluster.get(&object).await.map_err(cluster_error)? {
            objects.push(ObjectStatus {
                object,
                state: ObjectState::NotDeleted,
                health: Some(health(&found)),
            });
        }
    }

    Ok(AppStatus {
        applied: state.applied_commit().map(str::to_string),
        latest: state.history.last().cloned(),
        unfinished: state
            .record
            .as_ref()
            .is_some_and(|r| r.status == Status::Running),
        locked_by,
        objects,
    })
}
