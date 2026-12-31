// Copyright 2026 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! The parts joined: rendered YAML becomes a plan, and only the plan that was
//! approved is applied.

mod explain;
mod lock;
mod remove;
mod rollback;
mod state;
mod status;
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

pub(crate) use explain::explain_latest;
pub use explain::{explain_apply, explain_plan, Explanation, Finding};
pub use remove::{removal, remove, Removal};
pub use rollback::{rollback, rollback_plan, rollback_target, NOT_REVERTED};
pub use state::{History, State, Summary};
pub use status::{status, AppStatus, ObjectState, ObjectStatus};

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
    /// The history holds no earlier successful deployment to go back to.
    NoEarlier,
    /// The history does not show a successful apply of this commit.
    NotApplied {
        commit: String,
    },
    /// The commit does not render to what was applied then.
    RendersDifferently {
        commit: String,
    },
    /// The history tracks no object of this application.
    NothingToRemove,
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
            Self::NoEarlier => f.write_str(
                "there is no earlier successful deployment in the history to go back to",
            ),
            Self::NotApplied { commit } => write!(
                f,
                "the history shows no successful apply of commit {commit}; \
                 use plan and apply for a commit that was never applied"
            ),
            Self::RendersDifferently { commit } => write!(
                f,
                "commit {commit} no longer renders to what was applied; check --path, \
                 --namespace and the kustomize version, or use plan and apply"
            ),
            Self::NothingToRemove => {
                f.write_str("the history tracks no object of this application")
            }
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
    let resume = approval.resume;
    let work = locked(
        cluster, clock, history, deployment, approval, options, cancel, false,
    );
    holding(cluster, history, deployment.app, resume, work).await
}

/// Runs `work` while holding the application's lock.
async fn holding<C: Exclusive, T>(
    cluster: &C,
    history: &History<'_, C>,
    app: &str,
    resume: bool,
    work: impl std::future::Future<Output = Result<T, FlowError>>,
) -> Result<T, FlowError> {
    let lease = history.lease(app).map_err(cluster_error)?;
    let lock = Lock::acquire(cluster, lease, resume).await?;
    let result = work.await;
    // What happened matters more than a failure to unlock, and a lock left
    // behind says so itself at the next run.
    let _ = lock.release().await;
    result
}

/// The history, unless an earlier run is still marked as running.
async fn finished<C: Cluster>(
    history: &History<'_, C>,
    app: &str,
    resume: bool,
) -> Result<State, FlowError> {
    let state = history.load(app).await.map_err(cluster_error)?;
    let unfinished = state
        .record
        .as_ref()
        .is_some_and(|r| r.status == Status::Running);
    if unfinished && !resume {
        return Err(FlowError::Unfinished);
    }
    Ok(state)
}

#[allow(clippy::too_many_arguments)]
async fn locked<C: Cluster, T: Clock>(
    cluster: &C,
    clock: &T,
    history: &History<'_, C>,
    deployment: &Deployment<'_>,
    approval: Approval<'_>,
    mut options: Options,
    cancel: &CancelToken,
    rolling_back: bool,
) -> Result<Record, FlowError> {
    let state = finished(history, deployment.app, approval.resume).await?;
    let plan = plan(cluster, deployment, &state).await?;
    if rolling_back {
        rollback::check(&state, &plan)?;
    }
    let current = plan.digest(approval.key);
    if current != approval.digest {
        return Err(FlowError::NotApproved { current });
    }
    accepted(&plan, &approval, options.prune)?;
    options.previewed = Some(previewed(&plan));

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
            .settle(deployment.app, &plan.record(), plan.fingerprint())
            .await
            .map_err(cluster_error)?;
    }
    Ok(record)
}

/// Every object whose data is at risk was accepted by name.
fn accepted(plan: &Plan, approval: &Approval<'_>, prune: bool) -> Result<(), FlowError> {
    let objects: Vec<String> = plan
        .data_at_risk(prune)
        .into_iter()
        .filter(|object| !approval.accept_data_loss.contains(object))
        .collect();
    if objects.is_empty() {
        Ok(())
    } else {
        Err(FlowError::DataLoss { objects })
    }
}

fn previewed(plan: &Plan) -> Vec<(ObjectRef, Option<String>)> {
    plan.deletes()
        .iter()
        .map(|d| (d.target.clone(), d.uid.clone()))
        .collect()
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
