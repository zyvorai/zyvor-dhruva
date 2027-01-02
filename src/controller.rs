// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! Watches applications' Git refs: plans each new commit, holds it until a
//! named person approves that plan, and then starts one Job to apply it.
//!
//! The controller itself applies nothing. It writes only its own ConfigMaps and
//! Jobs, and the Job runs the ordinary approved apply, which plans again and
//! refuses another digest.
//!
//! [`decide`] and [`settle`] hold the rules and do no I/O; [`step`] reads, calls
//! them and writes.
//!
//! The rules that keep this safe:
//!
//! - Nothing is applied without an approval, except by auto-sync, which is off
//!   unless an application asks for it.
//! - Auto-sync decides once, when it first sees a commit. It applies only a plan
//!   for which [`holds`] finds nothing, of a commit the history has never run.
//! - The intent to start a Job is stored before the Job is created, and a
//!   stored intent is never acted on again.

mod step;
#[cfg(test)]
mod tests;

use serde_json::{json, Value};
use sha2::{Digest as _, Sha256};

use crate::approval::{names_accepted, strings, Consent, Seal, AUTO_SYNC};
use crate::flow::Summary;
use crate::plan::{DigestKey, Plan};

pub use step::{step, JobSpec, Keys, Managed, Repository};

/// A view larger than this is not stored, and then cannot be approved. A
/// ConfigMap holds 1 MiB.
const LARGEST_VIEW: usize = 300 * 1024;
/// Reasons listed; the view has every risk and change.
const LISTED_HOLDS: usize = 100;
/// How much clocks of the controller and a Job may disagree, in seconds.
const CLOCKS: u64 = 300;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Waits for a person.
    Pending,
    /// A Job is to be created. It may or may not exist yet.
    Launching,
    Running,
    Succeeded,
    Failed,
    /// A Job was to run and how it ended cannot be told.
    Lost,
    /// The cluster already matches the commit.
    UpToDate,
    /// An earlier run is marked as running; a person has to look.
    Blocked,
    /// The commit could not be planned. It is tried again.
    Error,
}

const PHASES: [(Phase, &str); 9] = [
    (Phase::Pending, "pending"),
    (Phase::Launching, "launching"),
    (Phase::Running, "running"),
    (Phase::Succeeded, "succeeded"),
    (Phase::Failed, "failed"),
    (Phase::Lost, "unknown"),
    (Phase::UpToDate, "upToDate"),
    (Phase::Blocked, "blocked"),
    (Phase::Error, "error"),
];

impl Phase {
    pub fn as_str(self) -> &'static str {
        PHASES
            .iter()
            .find(|(p, _)| *p == self)
            .map_or("error", |(_, n)| n)
    }

    fn parse(name: &str) -> Option<Self> {
        PHASES.iter().find(|(_, n)| *n == name).map(|(p, _)| *p)
    }

    fn in_flight(self) -> bool {
        matches!(self, Self::Launching | Self::Running)
    }
}

/// The last Job started for the application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attempt {
    pub job: String,
    pub commit: String,
    pub by: String,
    pub at: u64,
    /// `succeeded`, `failed` or `unknown`, once it is over.
    pub outcome: Option<String>,
}

/// What the controller knows about one application. Stored sealed.
#[derive(Debug, Clone, PartialEq)]
pub struct State {
    pub app: String,
    /// The commit at the ref when this was decided.
    pub commit: String,
    pub phase: Phase,
    /// What an approval has to name. Empty when there is no plan.
    pub digest: String,
    pub data_at_risk: Vec<String>,
    /// Why auto-sync would not apply this, and what an approver should read.
    pub holds: Vec<String>,
    /// Why applying this needs the command line. It cannot be approved here.
    pub blockers: Vec<String>,
    /// The plan as the console shows it: names and field paths, no values.
    pub view: Value,
    pub attempt: Option<Attempt>,
    /// Approvals already looked at, so that none counts twice.
    pub used: Vec<(String, u64)>,
    pub note: Option<String>,
}

impl State {
    pub fn seal(&self, seal: &Seal) -> String {
        let attempt = self.attempt.as_ref().map(|a| {
            json!({"job": a.job, "commit": a.commit, "by": a.by, "at": a.at,
                "outcome": a.outcome})
        });
        seal.seal(
            &json!({"type": "state", "app": self.app, "commit": self.commit,
            "phase": self.phase.as_str(), "digest": self.digest,
            "dataAtRisk": self.data_at_risk, "holds": self.holds,
            "blockers": self.blockers, "view": self.view, "attempt": attempt,
            "used": self.used, "note": self.note}),
        )
    }

    /// `None` unless the key sealed it, for this application.
    pub fn open(seal: &Seal, app: &str, sealed: &str) -> Option<Self> {
        let body = seal.open(sealed)?;
        if body["type"] != "state" || body["app"] != app {
            return None;
        }
        let text = |v: &Value| v.as_str().map(str::to_string);
        let attempt = match &body["attempt"] {
            Value::Null => None,
            a => Some(Attempt {
                job: text(&a["job"])?,
                commit: text(&a["commit"])?,
                by: text(&a["by"])?,
                at: a["at"].as_u64()?,
                outcome: text(&a["outcome"]),
            }),
        };
        let used = body["used"]
            .as_array()?
            .iter()
            .map(|u| Some((text(&u[0])?, u[1].as_u64()?)))
            .collect::<Option<Vec<_>>>()?;
        Some(Self {
            app: app.to_string(),
            commit: text(&body["commit"])?,
            phase: Phase::parse(body["phase"].as_str()?)?,
            digest: text(&body["digest"])?,
            data_at_risk: strings(&body["dataAtRisk"])?,
            holds: strings(&body["holds"])?,
            blockers: strings(&body["blockers"])?,
            view: body["view"].clone(),
            attempt,
            used,
            note: text(&body["note"]),
        })
    }
}

/// Every reason a person has to approve this plan. Auto-sync applies a plan
/// only when there is none.
///
/// It is wider than what the command line asks to be confirmed: any risk, any
/// deletion, any change made outside Git and any change to the service account,
/// Secrets or credentials something is given holds the commit.
pub fn holds(plan: &Plan) -> Vec<String> {
    let mut out = Vec::new();
    if plan.removes_everything() {
        out.push("the commit removes every object".to_string());
    }
    for risk in plan.risks() {
        out.push(format!(
            "{}: {}: {}",
            risk.kind.as_str(),
            risk.target,
            risk.reason
        ));
    }
    for delete in plan.deletes() {
        out.push(if delete.left_alone {
            format!("{}: would no longer be tracked", delete.target)
        } else {
            format!("{}: would be deleted", delete.target)
        });
    }
    for apply in plan.applies() {
        if let Some(first) = apply.access.first() {
            let more = match apply.access.len() - 1 {
                0 => String::new(),
                n => format!(" and {n} more"),
            };
            out.push(format!(
                "{}: changes what it can access: {first}{more}",
                apply.target
            ));
        }
        for (held, why) in [
            (apply.drifted, "was changed outside Git"),
            (apply.unmanaged, "exists and was never deployed"),
            (apply.restart_needed, "needs a restart"),
            (apply.owner.is_some(), "belongs to another application"),
        ] {
            if held {
                out.push(format!("{}: {why}", apply.target));
            }
        }
    }
    out
}

/// What an apply would refuse without an option that only the command line has.
pub fn blockers(plan: &Plan) -> Vec<String> {
    let mut out = Vec::new();
    if plan.applies().is_empty() {
        out.push("the commit has no objects; use `dhruva remove`".to_string());
    }
    for apply in plan.applies() {
        if apply.owner.is_some() {
            out.push(format!("{}: belongs to another application", apply.target));
        } else if apply.unmanaged && apply.owners().is_empty() {
            out.push(format!(
                "{}: exists and no application owns it; use the command line with --adopt",
                apply.target
            ));
        }
    }
    out
}

/// A plan as it is put before an approver.
#[derive(Debug, Clone, PartialEq)]
pub struct Proposal {
    pub commit: String,
    pub digest: String,
    pub data_at_risk: Vec<String>,
    pub holds: Vec<String>,
    pub blockers: Vec<String>,
    pub view: Value,
    /// Applying would change nothing.
    pub noop: bool,
}

pub fn proposal(plan: &Plan, key: &DigestKey) -> Proposal {
    let noop = plan.deletes().is_empty()
        && plan.applies().iter().all(|a| {
            a.change == crate::diff::Change::Unchanged && !a.unmanaged && a.owner.is_none()
        });
    let mut view = crate::console::plan_view(&plan.preview(key));
    let mut blockers = blockers(plan);
    if view.to_string().len() > LARGEST_VIEW {
        view = Value::Null;
        blockers.push("the plan is too large to show; use the command line".to_string());
    }
    let mut holds = holds(plan);
    if holds.len() > LISTED_HOLDS {
        let more = holds.len() - LISTED_HOLDS;
        holds.truncate(LISTED_HOLDS);
        holds.push(format!("and {more} more"));
    }
    Proposal {
        commit: plan.revision().as_str().to_string(),
        digest: plan.digest(key),
        data_at_risk: plan.data_at_risk(true),
        holds,
        blockers,
        view,
        noop,
    }
}

/// What [`decide`] needs besides the plan.
pub struct Context<'a> {
    pub app: &'a str,
    pub auto_sync: bool,
    /// The history has a run of this commit, whatever came of it.
    pub ran_before: bool,
    /// The history's latest run is marked as running.
    pub unfinished: bool,
    /// What is in the inbox, if the console sealed it.
    pub approval: Option<Consent>,
    /// A stored state exists that cannot be trusted.
    pub damaged: bool,
    pub now: u64,
}

/// A Job to create.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Start {
    /// Names the Job. The same start always gets the same one.
    pub id: String,
    pub by: String,
    pub commit: String,
    pub digest: String,
    pub accept_data_loss: Vec<String>,
    /// Nobody approved it.
    pub auto: bool,
}

/// What to remember, and which Job to start, for the commit now at the ref.
/// Never call it while a Job is in flight.
pub fn decide(
    previous: Option<&State>,
    proposal: &Proposal,
    context: &Context,
) -> (State, Option<Start>) {
    // The one time auto-sync may act: when a commit is first seen.
    let first_sight = !context.damaged
        && previous.is_none_or(|p| p.commit != proposal.commit || p.phase == Phase::Error);
    let mut used = previous.map(|p| p.used.clone()).unwrap_or_default();
    used.retain(|(_, at)| at.saturating_add(2 * crate::approval::LIFETIME) >= context.now);
    let mut state = State {
        app: context.app.to_string(),
        commit: proposal.commit.clone(),
        phase: Phase::Pending,
        digest: proposal.digest.clone(),
        data_at_risk: proposal.data_at_risk.clone(),
        holds: proposal.holds.clone(),
        blockers: proposal.blockers.clone(),
        view: proposal.view.clone(),
        attempt: previous.and_then(|p| p.attempt.clone()),
        used,
        note: previous
            .filter(|p| p.commit == proposal.commit)
            .and_then(|p| p.note.clone()),
    };
    if context.unfinished {
        state.phase = Phase::Blocked;
        state.note = Some(
            "an earlier run did not finish; check that it is not running, then \
             resume from the command line"
                .to_string(),
        );
        return (state, None);
    }
    if proposal.noop {
        state.phase = Phase::UpToDate;
        state.note = None;
        return (state, None);
    }

    let clean = proposal.holds.is_empty() && proposal.blockers.is_empty();
    if first_sight && context.auto_sync && clean {
        if context.ran_before {
            state.note =
                Some("this commit ran before, so auto-sync leaves it to a person".to_string());
        } else {
            let start = start(context, proposal, AUTO_SYNC, "auto", Vec::new(), true);
            launch(&mut state, &start, context.now);
            return (state, Some(start));
        }
    }

    let Some(consent) = context
        .approval
        .as_ref()
        .filter(|c| c.app == context.app && !state.used.iter().any(|(n, _)| *n == c.nonce))
    else {
        return (state, None);
    };
    state.used.push((consent.nonce.clone(), consent.at));
    let refusal = if consent.expired(context.now) {
        Some("it is too old")
    } else if consent.commit != proposal.commit {
        Some("the ref has moved to another commit")
    } else if consent.digest != proposal.digest {
        Some("the plan has changed since it was shown")
    } else if !proposal.blockers.is_empty() {
        Some("this plan needs the command line")
    } else {
        names_accepted(&proposal.data_at_risk, &consent.accept_data_loss).err()
    };
    if let Some(why) = refusal {
        state.note = Some(format!("the approval by {} was refused: {why}", consent.by));
        return (state, None);
    }
    let start = start(
        context,
        proposal,
        &consent.by,
        &consent.nonce,
        proposal.data_at_risk.clone(),
        false,
    );
    launch(&mut state, &start, context.now);
    (state, Some(start))
}

fn start(
    context: &Context,
    proposal: &Proposal,
    by: &str,
    once: &str,
    accept_data_loss: Vec<String>,
    auto: bool,
) -> Start {
    Start {
        id: job_id(context.app, &proposal.commit, &proposal.digest, once),
        by: by.to_string(),
        commit: proposal.commit.clone(),
        digest: proposal.digest.clone(),
        accept_data_loss,
        auto,
    }
}

fn launch(state: &mut State, start: &Start, now: u64) {
    state.phase = Phase::Launching;
    state.note = None;
    state.attempt = Some(Attempt {
        job: format!("dhruva-{}", start.id),
        commit: start.commit.clone(),
        by: start.by.clone(),
        at: now,
        outcome: None,
    });
}

/// At most 56 characters, as [`crate::job`] requires.
fn job_id(app: &str, commit: &str, digest: &str, once: &str) -> String {
    let hash = Sha256::digest(json!([app, commit, digest, once]).to_string().as_bytes());
    let short: String = hash.iter().take(8).map(|b| format!("{b:02x}")).collect();
    let name: String = app.chars().take(30).collect();
    format!("{}-{short}", name.trim_end_matches('-'))
}

/// What a Job says about itself. `None` while it is not over.
fn finished(job: &Value) -> Option<Phase> {
    let condition = |kind: &str| {
        job.pointer("/status/conditions")
            .and_then(Value::as_array)
            .is_some_and(|all| {
                all.iter()
                    .any(|c| c["type"] == kind && c["status"] == "True")
            })
    };
    let succeeded = job.pointer("/status/succeeded").and_then(Value::as_u64);
    if succeeded.is_some_and(|n| n > 0) || condition("Complete") {
        Some(Phase::Succeeded)
    } else if condition("Failed") {
        Some(Phase::Failed)
    } else {
        None
    }
}

/// Follows a Job that was to be started. `job` is `None` when there is none:
/// it was never created, or it has been removed. Either way it is not created
/// again; only the history can still tell that it succeeded.
pub fn settle(state: &State, job: Option<&Value>, history: &[Summary]) -> State {
    let mut next = state.clone();
    let Some(attempt) = next.attempt.as_mut().filter(|_| state.phase.in_flight()) else {
        return next;
    };
    next.phase = match job {
        Some(job) => finished(job).unwrap_or(Phase::Running),
        None => {
            let succeeded = history.iter().any(|run| {
                run.commit == attempt.commit
                    && run.status == "succeeded"
                    && run
                        .started
                        .is_some_and(|s| s.saturating_add(CLOCKS) >= attempt.at)
            });
            if succeeded {
                Phase::Succeeded
            } else {
                Phase::Lost
            }
        }
    };
    attempt.outcome = match next.phase {
        Phase::Running => None,
        phase => Some(phase.as_str().to_string()),
    };
    next
}
