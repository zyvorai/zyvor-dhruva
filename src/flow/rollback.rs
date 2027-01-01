// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! Going back to a commit that was applied before. It is a new plan against the
//! cluster as it is now, approved by digest like any other.
//!
//! The history keeps no manifests of earlier deployments, so the caller renders
//! the commit again. It must render to the same objects it did then.

use super::{holding, locked, plan, Approval, Deployment, FlowError, History, State};
use crate::cluster::{Cluster, Exclusive};
use crate::engine::{CancelToken, Clock, Options, Record};
use crate::plan::Plan;
use crate::revision::Revision;

/// What a rollback does not undo, to be shown before it is approved.
pub const NOT_REVERTED: &[&str] = &[
    "data in volumes, disks and databases, including what a newer version wrote or migrated",
    "anything outside the manifests: objects made by hand, by controllers or by Jobs, \
     and whatever they did elsewhere",
    "objects kept by their prune rule, which stay as they are",
    "fields that Git does not set, which keep their value in the cluster",
];

/// The commit to go back to. `wanted` must have been applied successfully.
/// Without it, the newest one that was: when the latest deployment succeeded,
/// the newest of another commit.
pub fn rollback_target(state: &State, wanted: Option<&str>) -> Result<Revision, FlowError> {
    let succeeded = state
        .history
        .iter()
        .rev()
        .filter(|s| s.status == "succeeded");
    let found = match wanted {
        Some(wanted) => {
            let wanted = wanted.to_ascii_lowercase();
            succeeded
                .map(|s| &s.commit)
                .find(|c| **c == wanted)
                .ok_or(FlowError::NotApplied { commit: wanted })?
        }
        None => {
            let current = state
                .history
                .last()
                .filter(|s| s.status == "succeeded")
                .map(|s| &s.commit);
            succeeded
                .map(|s| &s.commit)
                .find(|c| Some(*c) != current)
                .ok_or(FlowError::NoEarlier)?
        }
    };
    Revision::parse(found).ok_or_else(|| FlowError::Cluster("the history is damaged".into()))
}

/// Refuses a plan that is not a return to something applied before. A history
/// written before renders were recorded cannot be compared, and passes.
pub(super) fn check(state: &State, plan: &Plan) -> Result<(), FlowError> {
    let commit = plan.revision().as_str();
    let applied = state
        .history
        .iter()
        .rev()
        .find(|s| s.status == "succeeded" && s.commit == commit)
        .ok_or_else(|| FlowError::NotApplied {
            commit: commit.to_string(),
        })?;
    match &applied.rendered {
        Some(rendered) if *rendered != plan.fingerprint() => Err(FlowError::RendersDifferently {
            commit: commit.to_string(),
        }),
        _ => Ok(()),
    }
}

/// Plans the way back. Nothing is changed. `deployment` holds the render of a
/// commit from [`rollback_target`].
pub async fn rollback_plan<C: Cluster>(
    cluster: &C,
    deployment: &Deployment<'_>,
    state: &State,
) -> Result<Plan, FlowError> {
    let plan = plan(cluster, deployment, state).await?;
    check(state, &plan)?;
    Ok(plan)
}

/// [`apply`](super::apply), for an approved rollback: the same lock, digest and
/// data-loss confirmation, and the commit is checked against the history again
/// under the lock.
pub async fn rollback<C: Exclusive, T: Clock>(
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
        cluster, clock, history, deployment, approval, options, cancel, true,
    );
    holding(cluster, history, deployment.app, resume, work).await
}
