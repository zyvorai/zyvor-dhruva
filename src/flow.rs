// Copyright 2026 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! The parts joined: rendered YAML becomes a plan, and only the plan that was
//! approved is applied.

mod lock;
mod state;
#[cfg(test)]
mod tests;

use serde_json::Value;

use crate::cluster::{Cluster, ClusterError, Exclusive};
use crate::engine::{CancelToken, Clock, Engine, Options, Record, Request, Status, SyncError};
use crate::object::ObjectRef;
use crate::plan::{DigestKey, Manifests, Plan, PlanError, PlanOptions};
use crate::render::{Policy, RenderError};
use crate::revision::Revision;

use lock::Lock;
pub use state::{History, State, Summary};

#[derive(Debug)]
pub enum FlowError {
    Plan(PlanError),
    Policy(RenderError),
    /// A live object or the history could not be read or written.
    Cluster(String),
    Sync(SyncError),
    /// What would happen now is not what was approved.
    NotApproved {
        current: String,
    },
    /// An earlier deployment never finished. It may still be running.
    Unfinished,
    /// The plan puts data at risk and these objects were not accepted.
    DataLoss {
        objects: Vec<String>,
    },
    /// Another run holds the application.
    Locked {
        holder: String,
    },
}

impl std::fmt::Display for FlowError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Plan(e) => e.fmt(f),
            Self::Policy(e) => e.fmt(f),
            Self::Cluster(e) => f.write_str(e),
            Self::Sync(e) => e.fmt(f),
            Self::NotApproved { current } => write!(
                f,
                "the plan is not the one approved (it is now {current}); review it again"
            ),
            Self::DataLoss { objects } => write!(
                f,
                "data is at risk; accept each of these by name to go on: {}",
                objects.join(", ")
            ),
            Self::Locked { holder } => write!(
                f,
                "this application is locked by {holder}; wait for it, or if that \
                 run is no longer alive, resume"
            ),
            Self::Unfinished => f.write_str(
                "an earlier deployment of this application did not finish; \
                 check that it is not still running, then resume",
            ),
        }
    }
}

impl std::error::Error for FlowError {}

fn cluster_error(e: ClusterError) -> FlowError {
    FlowError::Cluster(e.0)
}

/// What to deploy: the YAML rendered from one commit.
pub struct Deployment<'a> {
    pub app: &'a str,
    pub revision: Revision,
    pub yaml: &'a str,
    pub plan_options: PlanOptions,
    pub policy: Policy,
}

/// Plans against the live cluster. Nothing is changed.
pub async fn plan<C: Cluster>(
    cluster: &C,
    deployment: &Deployment<'_>,
    state: &State,
) -> Result<Plan, FlowError> {
    let manifests =
        Manifests::parse(&[deployment.yaml], &deployment.plan_options).map_err(FlowError::Plan)?;
    for object in manifests.objects() {
        deployment.policy.check(object).map_err(FlowError::Policy)?;
    }
    let mut live = Vec::new();
    for wanted in Plan::wanted(&manifests, &state.last) {
        if let Some(object) = cluster.get(&wanted).await.map_err(cluster_error)? {
            live.push(object);
        }
    }
    Plan::new(deployment.revision.clone(), &manifests, &state.last, &live)
        .map(|plan| plan.for_app(deployment.app))
        .map_err(FlowError::Plan)
}

/// What an apply was allowed to do.
pub struct Approval<'a> {
    pub digest: &'a str,
    pub key: &'a DigestKey,
    /// Take over the lock, and go on although an earlier deployment is still
    /// marked as running. Only when that run is known to be dead.
    pub resume: bool,
    /// Every object in [`Plan::data_at_risk`], as written there.
    pub accept_data_loss: &'a [String],
}

/// Plans again and applies only if the digest is the approved one. Holds the
/// application's lock while it does.
pub async fn apply<C: Exclusive, T: Clock>(
    cluster: &C,
    clock: &T,
    history: &History<'_, C>,
    deployment: &Deployment<'_>,
    approval: Approval<'_>,
    options: Options,
    cancel: &CancelToken,
) -> Result<Record, FlowError> {
    let lease = history.lease(deployment.app).map_err(cluster_error)?;
    let lock = Lock::acquire(cluster, lease, approval.resume).await?;
    let result = locked(
        cluster, clock, history, deployment, approval, options, cancel,
    )
    .await;
    // What happened matters more than a failure to unlock, and a lock left
    // behind says so itself at the next run.
    let _ = lock.release().await;
    result
}

async fn locked<C: Cluster, T: Clock>(
    cluster: &C,
    clock: &T,
    history: &History<'_, C>,
    deployment: &Deployment<'_>,
    approval: Approval<'_>,
    mut options: Options,
    cancel: &CancelToken,
) -> Result<Record, FlowError> {
    let state = history.load(deployment.app).await.map_err(cluster_error)?;
    let unfinished = state
        .record
        .as_ref()
        .is_some_and(|r| r.status == Status::Running);
    if unfinished && !approval.resume {
        return Err(FlowError::Unfinished);
    }
    let plan = plan(cluster, deployment, &state).await?;
    let current = plan.digest(approval.key);
    if current != approval.digest {
        return Err(FlowError::NotApproved { current });
    }
    let objects: Vec<String> = plan
        .data_at_risk(options.prune)
        .into_iter()
        .filter(|object| !approval.accept_data_loss.contains(object))
        .collect();
    if !objects.is_empty() {
        return Err(FlowError::DataLoss { objects });
    }
    options.previewed = Some(
        plan.deletes()
            .iter()
            .map(|d| (d.target.clone(), d.uid.clone()))
            .collect(),
    );

    // Before the first change, remember the old set and the new one, so that a
    // crash cannot lose track of anything.
    history
        .remember(deployment.app, &state, &plan.record())
        .await
        .map_err(cluster_error)?;

    let waves: Vec<Vec<Value>> = plan
        .waves()
        .map(|wave| wave.iter().map(|a| a.object.clone()).collect())
        .collect();
    let engine = Engine::new(cluster, history.store(), ByRef(clock));
    let request = Request {
        app: deployment.app,
        commit: deployment.revision.clone(),
        waves: &waves,
        options,
    };
    let record = engine
        .sync(request, cancel)
        .await
        .map_err(FlowError::Sync)?;
    if record.status == Status::Succeeded {
        history
            .settle(deployment.app, &plan.record())
            .await
            .map_err(cluster_error)?;
    }
    Ok(record)
}

struct ByRef<'a, T>(&'a T);

impl<T: Clock> Clock for ByRef<'_, T> {
    fn now(&self) -> std::time::Duration {
        self.0.now()
    }

    async fn sleep(&self, duration: std::time::Duration) {
        self.0.sleep(duration).await
    }
}

/// Every object a state still tracks.
pub fn tracked(state: &State) -> Vec<ObjectRef> {
    state.last.iter().filter_map(ObjectRef::of).collect()
}
