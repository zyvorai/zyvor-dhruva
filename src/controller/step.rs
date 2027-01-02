// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! One pass over one application: read, decide, write.

use serde_json::Value;

use super::{decide, proposal, settle, Context, Phase, Start, State};
use crate::approval::{self, Consent, Seal};
use crate::cluster::{Cluster, ClusterError, Exclusive};
use crate::flow::{self, Deployment, History};
use crate::job::{job_manifest, DeployJob, Secrets};
use crate::mcp::{ReadOnly, Rendered};
use crate::object::ObjectRef;
use crate::plan::DigestKey;
use crate::revision::Revision;

/// The repository of one application. Both calls may block.
pub trait Repository: Send + Sync {
    /// The commit the configured ref names now.
    fn head(&self) -> Result<Revision, String>;
    fn render(&self, commit: &Revision) -> Result<Rendered, String>;
}

/// How the Job of an application is made.
#[derive(Debug, Clone)]
pub struct JobSpec {
    pub image: String,
    pub service_account: String,
    /// `apply` and the options that say what is deployed, without `--commit`
    /// and `--approve`. They must render and plan as the controller does, or
    /// the Job refuses.
    pub args: Vec<String>,
    pub digest_key_secret: String,
    pub git_https_secret: Option<String>,
    pub git_ssh_secret: Option<String>,
    pub deadline_seconds: u32,
}

#[derive(Debug, Clone)]
pub struct Managed {
    pub app: String,
    pub state_namespace: String,
    /// Apply safe new commits without asking anyone.
    pub auto_sync: bool,
    pub job: JobSpec,
}

pub struct Keys {
    pub digest: DigestKey,
    pub approval: Seal,
}

/// The state object as read, and what it holds.
struct Stored {
    object: Option<Value>,
    state: Option<State>,
    damaged: bool,
}

async fn read<C: Cluster>(
    cluster: &C,
    target: &ObjectRef,
    seal: &Seal,
    app: &str,
) -> Result<Stored, ClusterError> {
    let object = cluster.get(target).await?;
    let text = object.as_ref().and_then(approval::content);
    let state = text.and_then(|t| State::open(seal, app, t));
    let damaged = text.is_some() && state.is_none();
    Ok(Stored {
        object,
        state,
        damaged,
    })
}

/// Writes the state, failing if someone else wrote since `stored` was read.
async fn write<C: Exclusive>(
    cluster: &C,
    target: &ObjectRef,
    seal: &Seal,
    stored: &Stored,
    state: &State,
) -> Result<(), String> {
    if stored.state.as_ref() == Some(state) {
        return Ok(());
    }
    let mut next = approval::manifest(target, Some(&state.seal(seal)));
    let written = match &stored.object {
        None => cluster.create(&next).await,
        Some(old) => {
            next["metadata"]["resourceVersion"] = old["metadata"]["resourceVersion"].clone();
            cluster.replace(&next).await
        }
    };
    match written {
        Ok(true) => Ok(()),
        Ok(false) => Err("the state was changed by someone else".to_string()),
        Err(e) => Err(e.0),
    }
}

/// Looks at one application once. `namespace` is the controller's own, where
/// its ConfigMaps and Jobs are.
///
/// An error leaves things for the next pass. It may quote the cluster or the
/// repository, so it belongs in the controller's log only.
pub async fn step<C: Exclusive, R: Repository>(
    cluster: &C,
    repository: &R,
    namespace: &str,
    managed: &Managed,
    keys: &Keys,
    now: u64,
) -> Result<State, String> {
    let app = managed.app.as_str();
    let cluster_text = |e: ClusterError| e.0;
    let history = History::new(cluster, &managed.state_namespace)
        .load(app)
        .await
        .map_err(cluster_text)?;
    let inbox = approval::inbox_ref(namespace, app);
    let received = cluster.get(&inbox).await.map_err(cluster_text)?;
    if received.is_none() {
        cluster
            .create(&approval::manifest(&inbox, None))
            .await
            .map_err(cluster_text)?;
    }
    let target = approval::state_ref(namespace, app);
    let stored = read(cluster, &target, &keys.approval, app)
        .await
        .map_err(cluster_text)?;

    // A Job is in flight: follow it and do nothing else.
    if let Some(state) = stored.state.as_ref().filter(|s| s.phase.in_flight()) {
        let job = match &state.attempt {
            Some(attempt) => cluster
                .get(&job_ref(namespace, &attempt.job))
                .await
                .map_err(cluster_text)?,
            None => None,
        };
        let next = settle(state, job.as_ref(), &history.history);
        write(cluster, &target, &keys.approval, &stored, &next).await?;
        return Ok(next);
    }

    let head = repository.head()?;
    if let Some(state) = stored.state.as_ref().filter(|s| {
        s.commit == head.as_str() && matches!(s.phase, Phase::Succeeded | Phase::UpToDate)
    }) {
        return Ok(state.clone());
    }

    // The plan only reads.
    let planned = async {
        let rendered = repository.render(&head)?;
        let deployment = Deployment {
            app,
            revision: head.clone(),
            yaml: &rendered.yaml,
            plan_options: rendered.plan_options,
            policy: rendered.policy,
        };
        flow::plan(&ReadOnly::new(cluster), &deployment, &history)
            .await
            .map_err(|e| e.to_string())
    }
    .await;
    let plan = match planned {
        Ok(plan) => plan,
        Err(e) => {
            // Said in the state, so that an older plan is not approved while
            // the ref has moved on.
            let state = failed(&stored, app, head.as_str());
            write(cluster, &target, &keys.approval, &stored, &state).await?;
            return Err(e);
        }
    };

    let context = Context {
        app,
        auto_sync: managed.auto_sync,
        ran_before: history.history.iter().any(|r| r.commit == head.as_str()),
        unfinished: history
            .record
            .as_ref()
            .is_some_and(|r| r.status == crate::engine::Status::Running),
        approval: received
            .as_ref()
            .and_then(approval::content)
            .and_then(|t| Consent::open(&keys.approval, t)),
        damaged: stored.damaged,
        now,
    };
    let (mut state, start) = decide(
        stored.state.as_ref(),
        &proposal(&plan, &keys.digest),
        &context,
    );
    // Stored before the Job exists: after a crash it is not created again.
    write(cluster, &target, &keys.approval, &stored, &state).await?;
    let Some(start) = start else {
        return Ok(state);
    };

    let job = job(namespace, managed, &start)?;
    // `false` means this very Job exists already, which is as good.
    cluster.create(&job).await.map_err(cluster_text)?;
    let stored = read(cluster, &target, &keys.approval, app)
        .await
        .map_err(cluster_text)?;
    if stored.state.as_ref() == Some(&state) {
        state.phase = Phase::Running;
        write(cluster, &target, &keys.approval, &stored, &state).await?;
    }
    Ok(state)
}

fn failed(stored: &Stored, app: &str, commit: &str) -> State {
    let previous = stored.state.as_ref();
    // Whether auto-sync may still look at this commit once it can be planned.
    let decided =
        stored.damaged || previous.is_some_and(|p| p.commit == commit && p.phase != Phase::Error);
    State {
        app: app.to_string(),
        commit: commit.to_string(),
        phase: if decided {
            Phase::Blocked
        } else {
            Phase::Error
        },
        digest: String::new(),
        data_at_risk: Vec::new(),
        holds: Vec::new(),
        blockers: Vec::new(),
        view: Value::Null,
        attempt: previous.and_then(|p| p.attempt.clone()),
        used: previous.map(|p| p.used.clone()).unwrap_or_default(),
        note: Some("the commit could not be planned; see the controller's log".to_string()),
    }
}

fn job_ref(namespace: &str, name: &str) -> ObjectRef {
    ObjectRef {
        api_version: "batch/v1".into(),
        kind: "Job".into(),
        namespace: namespace.into(),
        name: name.into(),
    }
}

fn job(namespace: &str, managed: &Managed, start: &Start) -> Result<Value, String> {
    let spec = &managed.job;
    let mut args = spec.args.clone();
    for (option, value) in [
        ("--commit", &start.commit),
        ("--approve", &start.digest),
        ("--approved-by", &start.by),
    ] {
        args.push(option.to_string());
        args.push(value.clone());
    }
    for object in &start.accept_data_loss {
        args.push("--accept-data-loss".to_string());
        args.push(object.clone());
    }
    if start.auto {
        // There is nothing to delete in such a plan. This says it twice.
        args.push("--no-prune".to_string());
    }
    let revision = Revision::parse(&start.commit).ok_or("not a commit")?;
    job_manifest(&DeployJob {
        deployment_id: &start.id,
        namespace,
        image: &spec.image,
        service_account: &spec.service_account,
        revision: &revision,
        args: &args,
        secrets: Secrets {
            digest_key: Some(&spec.digest_key_secret),
            git_https: spec.git_https_secret.as_deref(),
            git_ssh: spec.git_ssh_secret.as_deref(),
        },
        deadline_seconds: spec.deadline_seconds,
    })
    .map_err(|e| e.to_string())
}
