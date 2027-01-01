// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! The state of one deployment: preflight, apply and prune.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::time::Duration;

use serde_json::{json, Value};

use super::record::{Action, Applied, ObjectResult, Record, Status};
use super::redact::Redactor;
use super::runtime::{bounded, CancelToken, Clock, Interrupt};
use super::{Request, SyncError, APP_KEY};
use crate::cluster::{Cluster, ClusterError};
use crate::diff::{diff, Change};
use crate::health::{health, Health};
use crate::object::ObjectRef;
use crate::prune::{prune_decision, restart_required, PruneDecision};

const CRD: &str = "CustomResourceDefinition";
const CRD_API: &str = "apiextensions.k8s.io/v1";

/// Identity without the version: moving an object to a new API version must not
/// look like removing it.
pub(super) type Key = (String, String, String, String);

fn group(api_version: &str) -> &str {
    api_version.rsplit_once('/').map_or("", |(group, _)| group)
}

pub(super) fn key(o: &ObjectRef) -> Key {
    (
        group(&o.api_version).to_string(),
        o.kind.clone(),
        o.namespace.clone(),
        o.name.clone(),
    )
}

/// Every object in apply order, refusing unnamed and repeated ones.
pub(super) fn refs(waves: &[Vec<Value>]) -> Result<Vec<ObjectRef>, SyncError> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for object in waves.iter().flatten() {
        let r = ObjectRef::of(object).ok_or_else(|| {
            SyncError::Invalid("an object has no apiVersion, kind or metadata.name".into())
        })?;
        if !seen.insert(key(&r)) {
            return Err(SyncError::Invalid(format!("{r} appears twice")));
        }
        // Stamping the owner needs these to be maps.
        let metadata = &object["metadata"];
        if ["labels", "annotations"]
            .iter()
            .any(|f| !(metadata[*f].is_null() || metadata[*f].is_object()))
        {
            return Err(SyncError::Invalid(format!("{r} has malformed metadata")));
        }
        out.push(r);
    }
    Ok(out)
}

/// The object with its owner recorded on it.
fn stamp(object: &Value, app: &str) -> Value {
    let mut object = object.clone();
    for field in ["labels", "annotations"] {
        let map = &mut object["metadata"][field];
        if map.is_null() {
            *map = json!({});
        }
        map[APP_KEY] = app.into();
    }
    object
}

/// Why something went wrong. What the cluster said may quote an object; what
/// the engine says never does.
pub(super) enum Problem {
    Cluster(String),
    Engine(String),
}

fn may_manage(live: &Value, app: &str, adopt: bool) -> Result<(), Problem> {
    let owners: Vec<&str> = ["annotations", "labels"]
        .iter()
        .filter_map(|f| live["metadata"][*f][APP_KEY].as_str())
        .collect();
    if let Some(other) = owners.iter().find(|o| **o != app) {
        return Err(Problem::Engine(format!("belongs to application {other}")));
    }
    if owners.is_empty() && !adopt {
        return Err(Problem::Engine(
            "already exists and no application owns it".into(),
        ));
    }
    Ok(())
}

struct Item {
    object: Value,
    r: ObjectRef,
    wave: usize,
}

pub(super) struct Run<'a, C, T> {
    cluster: &'a C,
    clock: &'a T,
    cancel: &'a CancelToken,
    request: &'a Request<'a>,
    pub redactor: Redactor,
    /// The desired objects, stamped, in apply order. `results` starts in step.
    items: Vec<Item>,
    previous: Vec<Applied>,
    results: Vec<ObjectResult>,
    /// Items whose apply was sent, whatever came of it.
    sent: Vec<bool>,
    /// What is still tracked after a prune.
    pruned_to: Option<Vec<Applied>>,
    status: Status,
    error: Option<String>,
}

impl<'a, C: Cluster, T: Clock> Run<'a, C, T> {
    pub fn new(
        cluster: &'a C,
        clock: &'a T,
        cancel: &'a CancelToken,
        request: &'a Request<'a>,
        redactor: Redactor,
        last: Option<Record>,
    ) -> Self {
        let app = request.app;
        let items: Vec<Item> = request
            .waves
            .iter()
            .enumerate()
            .flat_map(|(wave, objects)| objects.iter().map(move |o| (wave, o)))
            .filter_map(|(wave, o)| {
                Some(Item {
                    r: ObjectRef::of(o)?,
                    object: stamp(o, app),
                    wave,
                })
            })
            .collect();
        let results = items.iter().map(|i| untouched(&i.r)).collect();
        Self {
            cluster,
            clock,
            cancel,
            request,
            redactor,
            sent: vec![false; items.len()],
            items,
            previous: last.map(|l| l.applied).unwrap_or_default(),
            results,
            pruned_to: None,
            status: Status::Succeeded,
            error: None,
        }
    }

    pub fn ok(&self) -> bool {
        self.status == Status::Succeeded
    }

    fn deadline(&self) -> Duration {
        self.clock
            .now()
            .saturating_add(self.request.options.timeout)
    }

    fn redact(&self, object: &ObjectRef, problem: &Problem) -> String {
        match problem {
            Problem::Cluster(text) => self.redactor.about(object, text),
            Problem::Engine(text) => text.clone(),
        }
    }

    /// One cluster call, limited in time and cancellable. The problem is not
    /// yet redacted.
    async fn call<O>(
        &self,
        deadline: Duration,
        work: impl Future<Output = Result<O, ClusterError>>,
    ) -> Result<O, Problem> {
        match bounded(self.clock, self.cancel, deadline, work).await {
            Ok(Ok(out)) => Ok(out),
            Ok(Err(e)) => Err(Problem::Cluster(e.0)),
            Err(Interrupt::Cancelled) => Err(Problem::Engine("cancelled".into())),
            Err(Interrupt::TimedOut) => {
                Err(Problem::Engine("timed out waiting for the cluster".into()))
            }
        }
    }

    /// Marks result `at` as failed. The first failure names the deployment's.
    /// `message` must already be redacted.
    fn fail(&mut self, at: usize, message: String) {
        let result = &mut self.results[at];
        if self.error.is_none() {
            self.error = Some(format!("{}: {message}", result.object));
        }
        result.action = Action::Failed;
        result.message = Some(message);
        self.status = Status::Failed;
    }

    /// Notices a cancellation between calls.
    fn stopped(&mut self) -> bool {
        if self.cancel.is_cancelled() {
            self.status = Status::Cancelled;
        }
        !self.ok()
    }

    /// Reads and dry-runs everything before anything changes.
    pub async fn preflight(&mut self) {
        let mut failures = Vec::new();
        for at in 0..self.items.len() {
            if self.cancel.is_cancelled() {
                break;
            }
            if let Err(message) = self.check(at).await {
                failures.push((at, message));
            }
        }
        // Redacted last, when every live Secret has been seen.
        if !self.cancel.is_cancelled() {
            for (at, problem) in failures {
                let message = self.redact(&self.items[at].r, &problem);
                self.fail(at, message);
            }
        }
        self.stopped();
    }

    async fn check(&mut self, at: usize) -> Result<(), Problem> {
        let item = &self.items[at];
        let live = self.call(self.deadline(), self.cluster.get(&item.r)).await;
        let outcome = match live {
            Ok(live) => {
                if let Some(live) = &live {
                    self.redactor.learn(live);
                    may_manage(live, self.request.app, self.request.options.adopt_unowned)?;
                }
                let item = &self.items[at];
                self.call(self.deadline(), self.cluster.apply(&item.object, true))
                    .await
                    .map(drop)
            }
            Err(e) => Err(e),
        };
        match outcome {
            Err(_) if self.waits_for_prerequisite(at).await => Ok(()),
            other => other,
        }
    }

    /// Whether an earlier wave creates the namespace or kind this object needs,
    /// and the cluster does not have it yet.
    async fn waits_for_prerequisite(&self, at: usize) -> bool {
        let item = &self.items[at];
        for other in self.items.iter().filter(|o| o.wave < item.wave) {
            let namespace = other.r.api_version == "v1"
                && other.r.kind == "Namespace"
                && other.r.name == item.r.namespace;
            let definition = other.r.api_version == CRD_API
                && other.r.kind == CRD
                && other.object["spec"]["group"] == group(&item.r.api_version)
                && other.object["spec"]["names"]["kind"] == item.r.kind.as_str();
            if (namespace || definition)
                && matches!(
                    self.call(self.deadline(), self.cluster.get(&other.r)).await,
                    Ok(None)
                )
            {
                return true;
            }
        }
        false
    }

    pub async fn apply(&mut self) {
        let mut start = 0;
        while start < self.items.len() && !self.stopped() {
            let wave = self.items[start].wave;
            let end = start + self.items[start..].partition_point(|i| i.wave == wave);
            let deadline = self.deadline();
            for at in start..end {
                if self.stopped() {
                    return;
                }
                self.apply_one(at, deadline).await;
            }
            if self.ok() {
                self.wait(start, end, deadline).await;
            }
            start = end;
        }
        self.stopped();
    }

    async fn apply_one(&mut self, at: usize, deadline: Duration) {
        let item = &self.items[at];
        // Looked at again: ownership may have changed since the preflight.
        let live = self.call(deadline, self.cluster.get(&item.r)).await;
        let checked = live.and_then(|live| {
            if let Some(live) = &live {
                may_manage(live, self.request.app, self.request.options.adopt_unowned)?;
            }
            Ok(live)
        });
        let live = match checked {
            Ok(live) => live,
            Err(e) => return self.stop_at(at, e),
        };
        if let Some(live) = &live {
            self.redactor.learn(live);
        }
        if self.cancel.is_cancelled() {
            return;
        }

        let item = &self.items[at];
        let change = diff(None, &item.object, live.as_ref());
        self.sent[at] = true;
        match self
            .call(deadline, self.cluster.apply(&item.object, false))
            .await
        {
            Err(e) => self.stop_at(at, e),
            Ok(_) => {
                let result = &mut self.results[at];
                result.action = match change {
                    Change::Create => Action::Created,
                    Change::Unchanged => Action::Unchanged,
                    Change::Update(fields) => {
                        result.restart_required = restart_required(&result.object.kind, &fields);
                        Action::Configured
                    }
                };
            }
        }
    }

    /// Fails item `at`, or records that it was interrupted by cancellation.
    fn stop_at(&mut self, at: usize, problem: Problem) {
        if self.cancel.is_cancelled() {
            if self.sent[at] {
                self.results[at].message =
                    Some("cancelled; the cluster may still have applied it".into());
            }
            self.status = Status::Cancelled;
        } else {
            let message = self.redact(&self.items[at].r, &problem);
            self.fail(at, message);
        }
    }

    /// Waits for every object of a wave. Errors while reading are retried until
    /// the deadline.
    async fn wait(&mut self, start: usize, end: usize, deadline: Duration) {
        let mut pending: Vec<usize> = (start..end).collect();
        let mut waiting: HashMap<usize, Problem> = HashMap::new();
        loop {
            let mut still = Vec::new();
            for at in pending {
                if self.stopped() {
                    return;
                }
                let r = &self.items[at].r;
                match self.call(deadline, self.cluster.get(r)).await {
                    Ok(Some(live)) => match ready(&live) {
                        Health::Healthy => {
                            self.results[at].healthy = true;
                            continue;
                        }
                        Health::Failed(why) => return self.stop_at(at, Problem::Cluster(why)),
                        Health::Progressing(why) => {
                            waiting.insert(at, Problem::Cluster(why));
                        }
                    },
                    Ok(None) => {
                        waiting.insert(at, Problem::Engine("the object is not there".into()));
                    }
                    // Keep the last real reason over our own timeout.
                    Err(e) => {
                        if self.clock.now() < deadline || !waiting.contains_key(&at) {
                            waiting.insert(at, e);
                        }
                    }
                }
                still.push(at);
            }
            pending = still;
            if pending.is_empty() || self.stopped() {
                return;
            }
            let now = self.clock.now();
            if now >= deadline {
                break;
            }
            let pause = self.request.options.poll_interval.min(deadline - now);
            // Cancellation is noticed at the top of the loop.
            let _ = bounded(self.clock, self.cancel, deadline, self.clock.sleep(pause)).await;
        }
        for at in pending {
            let why = match waiting.remove(&at) {
                Some(problem) => self.redact(&self.items[at].r, &problem),
                None => "it was not checked".into(),
            };
            self.stop_at(at, Problem::Engine(format!("not healthy in time: {why}")));
        }
    }

    /// Deletes what left Git. Only called after every wave is healthy.
    pub async fn prune(&mut self) {
        let desired: HashSet<Key> = self.items.iter().map(|i| key(&i.r)).collect();
        let mut stale: Vec<Applied> = self
            .previous
            .iter()
            .filter(|a| !desired.contains(&key(&a.object)))
            .cloned()
            .collect();
        // Reverse apply order, with namespaces and definitions at the very end
        // so that what is left inside them is known by then.
        stale.reverse();
        stale.sort_by_key(|a| {
            let container = matches!(a.object.kind.as_str(), "Namespace" | CRD);
            (container, std::cmp::Reverse(a.wave))
        });

        let mut kept: Vec<ObjectRef> = Vec::new();
        let mut tracked: Vec<Applied> = self
            .items
            .iter()
            .map(|i| Applied {
                object: i.r.clone(),
                wave: i.wave,
                orphan: false,
            })
            .collect();
        for mut entry in stale {
            entry.orphan = true;
            if self.stopped() {
                tracked.push(entry);
                continue;
            }
            let at = self.results.len();
            self.results.push(untouched(&entry.object));
            let (action, note) = if self.request.options.prune {
                match self.prune_one(&entry.object, &kept).await {
                    Ok(done) => done,
                    Err(e) => {
                        if self.cancel.is_cancelled() {
                            self.status = Status::Cancelled;
                        } else {
                            let message = self.redact(&entry.object, &e);
                            self.fail(at, message);
                        }
                        tracked.push(entry);
                        continue;
                    }
                }
            } else {
                (Action::Kept, Some("pruning is off"))
            };
            self.results[at].action = action;
            self.results[at].message = note.map(String::from);
            if action == Action::Kept {
                kept.push(entry.object.clone());
                tracked.push(entry);
            }
        }
        tracked.sort_by_key(|a| a.wave);
        self.pruned_to = Some(tracked);
    }

    async fn prune_one(
        &mut self,
        object: &ObjectRef,
        kept: &[ObjectRef],
    ) -> Result<(Action, Option<&'static str>), Problem> {
        let Some(live) = self.call(self.deadline(), self.cluster.get(object)).await? else {
            return Ok((Action::Released, Some("already gone")));
        };
        self.redactor.learn(&live);
        if may_manage(&live, self.request.app, false).is_err() {
            return Ok((
                Action::Released,
                Some("left alone: not marked as this application's"),
            ));
        }
        if prune_decision(&live) == PruneDecision::Keep {
            return Ok((
                Action::Kept,
                Some("deleting it is not allowed by its prune rule"),
            ));
        }
        if self.still_holds(object, &live, kept) {
            return Ok((
                Action::Kept,
                Some("other objects of this application depend on it"),
            ));
        }
        let uid = live["metadata"]["uid"].as_str();
        if let Some(previewed) = &self.request.options.previewed {
            let wanted = key(object);
            match previewed.iter().find(|(r, _)| key(r) == wanted) {
                None => return Ok((Action::Kept, Some("its deletion was not in the preview"))),
                Some((_, then)) if then.as_deref() != uid => {
                    return Ok((Action::Kept, Some("it was replaced after the preview")));
                }
                Some(_) => {}
            }
        }
        match uid {
            Some(uid) => {
                self.call(self.deadline(), self.cluster.delete_uid(object, uid))
                    .await?
            }
            None => {
                self.call(self.deadline(), self.cluster.delete(object))
                    .await?
            }
        }
        Ok((Action::Pruned, None))
    }

    /// Whether deleting this namespace or definition would take with it an
    /// object the application still has.
    fn still_holds(&self, object: &ObjectRef, live: &Value, kept: &[ObjectRef]) -> bool {
        let mut remaining = self.items.iter().map(|i| &i.r).chain(kept);
        match object.kind.as_str() {
            "Namespace" => remaining.any(|r| r.namespace == object.name),
            CRD => remaining.any(|r| {
                live["spec"]["group"] == group(&r.api_version)
                    && live["spec"]["names"]["kind"] == r.kind.as_str()
            }),
            _ => false,
        }
    }

    /// The previous objects plus, of the desired ones, those `include` picks.
    fn tracked_with(&self, include: impl Fn(usize) -> bool) -> Vec<Applied> {
        let mut out = self.previous.clone();
        for (at, item) in self.items.iter().enumerate() {
            if !include(at) {
                continue;
            }
            let k = key(&item.r);
            out.retain(|a| key(&a.object) != k);
            out.push(Applied {
                object: item.r.clone(),
                wave: item.wave,
                orphan: false,
            });
        }
        out.sort_by_key(|a| a.wave);
        out
    }

    fn record(&self, status: Status, applied: Vec<Applied>) -> Record {
        Record {
            app: self.request.app.to_string(),
            commit: self.request.commit.clone(),
            status,
            error: self.error.clone(),
            results: self.results.clone(),
            applied,
        }
    }

    pub fn record_ahead(&self) -> Record {
        self.record(Status::Running, self.tracked_with(|_| true))
    }

    pub fn finish(mut self) -> (Record, Redactor) {
        let applied = match self.pruned_to.take() {
            Some(applied) => applied,
            None => self.tracked_with(|at| self.sent[at]),
        };
        let record = self.record(self.status, applied);
        (record, self.redactor)
    }
}

fn untouched(object: &ObjectRef) -> ObjectResult {
    ObjectResult {
        object: object.clone(),
        action: Action::NotAttempted,
        healthy: false,
        restart_required: false,
        message: None,
    }
}

/// [`health`], plus: a new kind cannot be used until it is established.
fn ready(live: &Value) -> Health {
    let found = health(live);
    if found != Health::Healthy || live["kind"] != CRD {
        return found;
    }
    let established = live["status"]["conditions"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|c| c["type"] == "Established" && c["status"] == "True");
    if established {
        Health::Healthy
    } else {
        Health::Progressing("the definition is not established".into())
    }
}
