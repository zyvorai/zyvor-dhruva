// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! History kept in the cluster, in one Secret per application: the last applied
//! set can hold Secret values, so it needs a Secret's protection.

use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use serde_json::{json, Value};

use crate::cluster::{Cluster, ClusterError};
use crate::engine::{Action, Applied, ObjectResult, Record, Status, Store, StoreError};
use crate::object::ObjectRef;
use crate::revision::Revision;

/// A Secret may hold 1 MiB; base64 takes a third of that.
const MAX_STATE: usize = 700 * 1024;
const KEPT_SUMMARIES: usize = 20;
const KEY: &str = "state.json";

/// One finished or running deployment, without its objects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Summary {
    pub commit: String,
    pub status: String,
    pub error: Option<String>,
    /// Of a successful apply: identifies the objects that commit rendered to.
    pub rendered: Option<String>,
    /// Unix seconds, by the clock of the machine that applied. `None` in
    /// history written before times were kept, and `started` also when the run
    /// ended before its first change.
    pub started: Option<u64>,
    pub finished: Option<u64>,
    /// Who the run says approved it, or [`crate::approval::AUTO_SYNC`]. `None`
    /// for a run from the command line that names nobody. It is what the
    /// process that applied was told, not a proof of identity.
    pub approved_by: Option<String>,
}

/// The status of a successful removal in the history.
pub(super) const REMOVED: &str = "removed";

#[derive(Debug, Clone, Default)]
pub struct State {
    /// The latest engine record.
    pub record: Option<Record>,
    /// The manifests last applied. **Holds secrets.**
    pub last: Vec<Value>,
    /// Newest last.
    pub history: Vec<Summary>,
}

impl State {
    /// The commit of the last successful apply, unless the application has
    /// been removed since.
    pub fn applied_commit(&self) -> Option<&str> {
        self.history
            .iter()
            .rev()
            .find(|s| s.status == "succeeded" || s.status == REMOVED)
            .filter(|s| s.status == "succeeded")
            .map(|s| s.commit.as_str())
    }
}

/// An application name is used as a label value and in a Secret name, so only
/// names that fit both unchanged are accepted: nothing is rewritten, and two
/// names can never share a history.
fn check_name(app: &str) -> Result<(), ClusterError> {
    let plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    let fits = (1..=63).contains(&app.len())
        && app.chars().all(|c| plain(c) || c == '-')
        && app.starts_with(plain)
        && app.ends_with(plain);
    if fits {
        return Ok(());
    }
    Err(ClusterError(format!(
        "invalid application name {app:?}: use up to 63 lowercase letters, \
         digits and hyphens, starting and ending with a letter or digit"
    )))
}

pub struct History<'a, C> {
    cluster: &'a C,
    namespace: String,
    approved_by: Option<String>,
}

impl<'a, C: Cluster> History<'a, C> {
    pub fn new(cluster: &'a C, namespace: impl Into<String>) -> Self {
        Self {
            cluster,
            namespace: namespace.into(),
            approved_by: None,
        }
    }

    /// Records `name` with every run saved through this value.
    pub fn approved_by(mut self, name: Option<String>) -> Self {
        self.approved_by = name;
        self
    }

    fn secret(&self, app: &str) -> ObjectRef {
        ObjectRef {
            api_version: "v1".into(),
            kind: "Secret".into(),
            namespace: self.namespace.clone(),
            name: format!("zyvor-dhruva.{app}"),
        }
    }

    /// The Lease that locks an application.
    pub(crate) fn lease(&self, app: &str) -> Result<ObjectRef, ClusterError> {
        check_name(app)?;
        Ok(ObjectRef {
            api_version: "coordination.k8s.io/v1".into(),
            kind: "Lease".into(),
            ..self.secret(app)
        })
    }

    pub async fn load(&self, app: &str) -> Result<State, ClusterError> {
        check_name(app)?;
        let Some(secret) = self.cluster.get(&self.secret(app)).await? else {
            return Ok(State::default());
        };
        let damaged = || ClusterError("the stored deployment history is damaged".into());
        let text = secret["data"][KEY].as_str().ok_or_else(damaged)?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(text)
            .map_err(|_| damaged())?;
        let value: Value = serde_json::from_slice(&bytes).map_err(|_| damaged())?;
        // Another application must never be mistaken for this one.
        if value["app"] != app {
            return Err(damaged());
        }
        decode(&value).ok_or_else(damaged)
    }

    async fn save(&self, app: &str, state: &State) -> Result<(), ClusterError> {
        let text = encode(app, state).to_string();
        if text.len() > MAX_STATE {
            return Err(ClusterError(
                "the application is too large for its history to be stored".into(),
            ));
        }
        let target = self.secret(app);
        let data = base64::engine::general_purpose::STANDARD.encode(text);
        let secret = json!({"apiVersion": "v1", "kind": "Secret", "type": "Opaque",
            "metadata": {"name": target.name, "namespace": target.namespace},
            "data": {KEY: data}});
        self.cluster.apply(&secret, false).await.map(drop)
    }

    /// Adds `new` to the tracked set without forgetting anything.
    pub(super) async fn remember(
        &self,
        app: &str,
        state: &State,
        new: &[Value],
    ) -> Result<(), ClusterError> {
        let mut next = state.clone();
        let named = |o: &Value| {
            ObjectRef::of(o).map(|r| {
                let group = r.api_version.rsplit_once('/').map_or("", |(g, _)| g);
                (group.to_string(), r.kind, r.namespace, r.name)
            })
        };
        for object in new {
            next.last.retain(|old| named(old) != named(object));
            next.last.push(object.clone());
        }
        self.save(app, &next).await
    }

    /// After success the tracked set is exactly what the plan recorded.
    pub(super) async fn settle(
        &self,
        app: &str,
        last: &[Value],
        rendered: String,
    ) -> Result<(), ClusterError> {
        let mut state = self.load(app).await?;
        state.last = last.to_vec();
        if let Some(entry) = state.history.last_mut() {
            entry.rendered = Some(rendered);
        }
        self.save(app, &state).await
    }

    /// After a removal only what stayed is tracked, and the history says that
    /// this was not an apply.
    pub(super) async fn settle_removal(
        &self,
        app: &str,
        last: Vec<Value>,
    ) -> Result<(), ClusterError> {
        let mut state = self.load(app).await?;
        state.last = last;
        if let Some(entry) = state.history.last_mut() {
            entry.status = REMOVED.to_string();
        }
        self.save(app, &state).await
    }

    pub(super) fn store(&self) -> Records<'_, 'a, C> {
        Records(self)
    }
}

/// The engine's view of the history.
pub(super) struct Records<'h, 'a, C>(&'h History<'a, C>);

impl<C: Cluster> Store for Records<'_, '_, C> {
    async fn latest(&self, app: &str) -> Result<Option<Record>, StoreError> {
        let state = self.0.load(app).await.map_err(|e| StoreError(e.0))?;
        Ok(state.record)
    }

    async fn save(&self, record: &Record) -> Result<(), StoreError> {
        let fail = |e: ClusterError| StoreError(e.0);
        let mut state = self.0.load(&record.app).await.map_err(fail)?;
        let running = state
            .record
            .as_ref()
            .is_some_and(|r| r.status == Status::Running);
        let commit = record.commit.as_str();
        let earlier = running
            .then(|| state.history.pop())
            .flatten()
            .filter(|s| s.commit == commit)
            .and_then(|s| s.started);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .map(|d| d.as_secs());
        let (started, finished) = if record.status == Status::Running {
            (now, None)
        } else {
            (earlier, now)
        };
        state.history.push(Summary {
            commit: commit.to_string(),
            status: status_name(record.status).to_string(),
            error: record.error.clone(),
            rendered: None,
            started,
            finished,
            approved_by: self.0.approved_by.clone(),
        });
        let extra = state.history.len().saturating_sub(KEPT_SUMMARIES);
        state.history.drain(..extra);
        state.record = Some(record.clone());
        self.0.save(&record.app, &state).await.map_err(fail)
    }
}

const STATUSES: [(Status, &str); 4] = [
    (Status::Running, "running"),
    (Status::Succeeded, "succeeded"),
    (Status::Failed, "failed"),
    (Status::Cancelled, "cancelled"),
];

const ACTIONS: [(Action, &str); 8] = [
    (Action::NotAttempted, "notAttempted"),
    (Action::Created, "created"),
    (Action::Configured, "configured"),
    (Action::Unchanged, "unchanged"),
    (Action::Pruned, "pruned"),
    (Action::Kept, "kept"),
    (Action::Released, "released"),
    (Action::Failed, "failed"),
];

fn status_name(status: Status) -> &'static str {
    STATUSES
        .iter()
        .find(|(s, _)| *s == status)
        .map_or("failed", |(_, n)| n)
}

fn object(r: &ObjectRef) -> Value {
    json!([r.api_version, r.kind, r.namespace, r.name])
}

fn object_of(v: &Value) -> Option<ObjectRef> {
    let text = |i: usize| v.get(i)?.as_str().map(str::to_string);
    Some(ObjectRef {
        api_version: text(0)?,
        kind: text(1)?,
        namespace: text(2)?,
        name: text(3)?,
    })
}

fn encode(app: &str, state: &State) -> Value {
    let record = state.record.as_ref().map(|r| {
        let results: Vec<Value> = r
            .results
            .iter()
            .map(|o| {
                let action = ACTIONS
                    .iter()
                    .find(|(a, _)| *a == o.action)
                    .map_or("failed", |(_, n)| n);
                json!({"object": object(&o.object), "action": action, "healthy": o.healthy,
                    "restart": o.restart_required, "message": o.message})
            })
            .collect();
        let applied: Vec<Value> = r
            .applied
            .iter()
            .map(|a| json!([object(&a.object), a.wave, a.orphan]))
            .collect();
        json!({"commit": r.commit.as_str(), "status": status_name(r.status),
            "error": r.error, "results": results, "applied": applied})
    });
    let history: Vec<Value> = state
        .history
        .iter()
        .map(|s| {
            json!([
                s.commit,
                s.status,
                s.error,
                s.rendered,
                s.started,
                s.finished,
                s.approved_by
            ])
        })
        .collect();
    json!({"version": 1, "app": app, "record": record, "last": state.last, "history": history})
}

fn decode(v: &Value) -> Option<State> {
    let text = |v: &Value| v.as_str().map(str::to_string);
    let record = match &v["record"] {
        Value::Null => None,
        r => {
            let results = r["results"]
                .as_array()?
                .iter()
                .map(|o| {
                    Some(ObjectResult {
                        object: object_of(&o["object"])?,
                        action: ACTIONS
                            .iter()
                            .find(|(_, n)| o["action"] == *n)
                            .map(|(a, _)| *a)?,
                        healthy: o["healthy"].as_bool()?,
                        restart_required: o["restart"].as_bool()?,
                        message: text(&o["message"]),
                    })
                })
                .collect::<Option<Vec<_>>>()?;
            let applied = r["applied"]
                .as_array()?
                .iter()
                .map(|a| {
                    Some(Applied {
                        object: object_of(&a[0])?,
                        wave: usize::try_from(a[1].as_u64()?).ok()?,
                        orphan: a[2].as_bool()?,
                    })
                })
                .collect::<Option<Vec<_>>>()?;
            Some(Record {
                app: text(&v["app"])?,
                commit: Revision::parse(r["commit"].as_str()?)?,
                status: STATUSES
                    .iter()
                    .find(|(_, n)| r["status"] == *n)
                    .map(|(s, _)| *s)?,
                error: text(&r["error"]),
                results,
                applied,
            })
        }
    };
    let history = v["history"]
        .as_array()?
        .iter()
        .map(|s| {
            Some(Summary {
                commit: text(&s[0])?,
                status: text(&s[1])?,
                error: text(&s[2]),
                rendered: text(&s[3]),
                started: s[4].as_u64(),
                finished: s[5].as_u64(),
                // Absent in history written before approvers were recorded.
                approved_by: text(&s[6]),
            })
        })
        .collect::<Option<Vec<_>>>()?;
    Some(State {
        record,
        last: v["last"].as_array()?.clone(),
        history,
    })
}
