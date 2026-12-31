// Copyright 2026 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! Runs one deployment over a [`Cluster`], when asked to.
//!
//! There is no background loop: nothing is corrected until [`Engine::sync`] is
//! called again. A sync dry-runs every object, refuses objects that belong to
//! another application, applies wave by wave, waits for health and only then,
//! if everything worked, prunes.

mod record;
pub(crate) mod redact;
mod run;
mod runtime;
#[cfg(test)]
mod tests;

pub use record::{Action, Applied, MemoryStore, ObjectResult, Record, Status, Store, StoreError};
pub use runtime::{CancelToken, Clock};

use std::collections::{BTreeSet, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;

use crate::cluster::Cluster;
use crate::object::ObjectRef;
use crate::revision::Revision;
pub(crate) use redact::Redactor;
use run::Run;

/// The label and annotation that name the application owning an object.
pub const APP_KEY: &str = "dhruva.zyvor.dev/app";

#[derive(Debug, Clone)]
pub struct Options {
    /// Time for one wave to be applied and healthy. Also limits every single
    /// cluster call made before the first wave and while pruning.
    pub timeout: Duration,
    pub poll_interval: Duration,
    /// Delete what left Git, after a fully successful apply.
    pub prune: bool,
    /// Take over existing objects that no application owns. Objects owned by
    /// another application are refused regardless.
    pub adopt_unowned: bool,
    /// Accept a deployment with no objects, which prunes everything.
    pub allow_empty: bool,
    /// The deletions a preview showed, each with the UID it was decided on.
    /// When set, pruning deletes nothing else.
    pub previewed: Option<Vec<(ObjectRef, Option<String>)>>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(300),
            poll_interval: Duration::from_secs(2),
            prune: true,
            adopt_unowned: false,
            allow_empty: false,
            previewed: None,
        }
    }
}

/// One deployment: the objects rendered from `commit`, in apply order.
pub struct Request<'a> {
    pub app: &'a str,
    pub commit: Revision,
    pub waves: &'a [Vec<Value>],
    pub options: Options,
}

/// Why no record of a deployment could be returned. A deployment that ran and
/// failed is not one of these: it returns a [`Record`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncError {
    /// Another sync of this application is running.
    Busy,
    Invalid(String),
    /// History could not be read or written. `record` is set when the cluster
    /// had already been worked on.
    Store {
        error: StoreError,
        record: Option<Box<Record>>,
    },
}

impl std::fmt::Display for SyncError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Busy => f.write_str("another deployment of this application is running"),
            Self::Invalid(why) => write!(f, "invalid deployment: {why}"),
            Self::Store { error, .. } => write!(f, "deployment history: {error}"),
        }
    }
}

impl std::error::Error for SyncError {}

/// Deploys applications to one cluster. The lock per application is held in
/// this value, so share one `Engine`. It does not stop other processes.
pub struct Engine<C, S, T> {
    cluster: C,
    store: S,
    clock: T,
    running: Arc<Mutex<HashSet<String>>>,
}

struct Lock {
    running: Arc<Mutex<HashSet<String>>>,
    app: String,
}

impl Drop for Lock {
    fn drop(&mut self) {
        runtime::locked(&self.running).remove(&self.app);
    }
}

impl<C: Cluster, S: Store, T: Clock> Engine<C, S, T> {
    pub fn new(cluster: C, store: S, clock: T) -> Self {
        Self {
            cluster,
            store,
            clock,
            running: Arc::default(),
        }
    }

    pub fn cluster(&self) -> &C {
        &self.cluster
    }

    pub fn store(&self) -> &S {
        &self.store
    }

    fn lock(&self, app: &str) -> Result<Lock, SyncError> {
        if !runtime::locked(&self.running).insert(app.to_string()) {
            return Err(SyncError::Busy);
        }
        Ok(Lock {
            running: self.running.clone(),
            app: app.to_string(),
        })
    }

    /// Deploys once. The last applied record is read from the store under the
    /// lock, so an out of date record is never used to prune.
    pub async fn sync(
        &self,
        request: Request<'_>,
        cancel: &CancelToken,
    ) -> Result<Record, SyncError> {
        check_app(request.app)?;
        let _lock = self.lock(request.app)?;
        self.sync_locked(request, cancel).await
    }

    /// Deploys the objects of an earlier successful deployment again. Records
    /// hold no manifests, so the caller renders `target.commit` and passes the
    /// result, which must name the same objects the target applied.
    pub async fn rollback(
        &self,
        target: &Record,
        waves: &[Vec<Value>],
        options: Options,
        cancel: &CancelToken,
    ) -> Result<Record, SyncError> {
        check_app(&target.app)?;
        if target.status != Status::Succeeded {
            return Err(SyncError::Invalid(
                "only a successful deployment can be rolled back to".into(),
            ));
        }
        let then: BTreeSet<_> = target
            .applied
            .iter()
            .filter(|a| !a.orphan)
            .map(|a| run::key(&a.object))
            .collect();
        let now: BTreeSet<_> = run::refs(waves)?.iter().map(run::key).collect();
        if then != now {
            return Err(SyncError::Invalid(
                "the objects are not those of the deployment being restored".into(),
            ));
        }
        let _lock = self.lock(&target.app)?;
        let request = Request {
            app: &target.app,
            commit: target.commit.clone(),
            waves,
            options,
        };
        self.sync_locked(request, cancel).await
    }

    /// Deletes the objects in `tracked` that a preview showed, and applies
    /// nothing. `commit` is the one last applied, for the record.
    ///
    /// Only `Options::previewed` is deleted, so it must be set. Each object is
    /// read again first, and the same rules as pruning apply.
    pub(crate) async fn remove(
        &self,
        app: &str,
        commit: Revision,
        tracked: Vec<Applied>,
        mut options: Options,
        cancel: &CancelToken,
    ) -> Result<Record, SyncError> {
        check_app(app)?;
        if options.previewed.is_none() {
            return Err(SyncError::Invalid("nothing was previewed".into()));
        }
        options.prune = true;
        let _lock = self.lock(app)?;
        let request = Request {
            app,
            commit: commit.clone(),
            waves: &[],
            options,
        };
        let last = Record {
            app: app.to_string(),
            commit,
            status: Status::Succeeded,
            error: None,
            results: Vec::new(),
            applied: tracked,
        };
        self.run(&request, Redactor::default(), Some(last), cancel)
            .await
    }

    async fn sync_locked(
        &self,
        request: Request<'_>,
        cancel: &CancelToken,
    ) -> Result<Record, SyncError> {
        let refs = run::refs(request.waves)?;
        if refs.is_empty() && !request.options.allow_empty {
            return Err(SyncError::Invalid("there are no objects".into()));
        }
        let mut redactor = Redactor::default();
        request
            .waves
            .iter()
            .flatten()
            .for_each(|o| redactor.learn(o));

        let last = match self.store.latest(request.app).await {
            Ok(last) => last,
            Err(e) => {
                return Err(SyncError::Store {
                    error: StoreError(redactor.clean(&e.0)),
                    record: None,
                })
            }
        };
        if last.as_ref().is_some_and(|l| l.app != request.app) {
            return Err(SyncError::Invalid(
                "the store returned another application's record".into(),
            ));
        }

        self.run(&request, redactor, last, cancel).await
    }

    async fn run(
        &self,
        request: &Request<'_>,
        redactor: Redactor,
        last: Option<Record>,
        cancel: &CancelToken,
    ) -> Result<Record, SyncError> {
        let mut run = Run::new(&self.cluster, &self.clock, cancel, request, redactor, last);
        run.preflight().await;
        if run.ok() {
            // Written before the first change, so that a crash cannot lose
            // track of what may now exist.
            let ahead = run.record_ahead();
            if let Err(e) = self.store.save(&ahead).await {
                return Err(SyncError::Store {
                    error: StoreError(run.redactor.clean(&e.0)),
                    record: None,
                });
            }
            run.apply().await;
        }
        if run.ok() {
            run.prune().await;
        }
        let (record, redactor) = run.finish();
        match self.store.save(&record).await {
            Ok(()) => Ok(record),
            Err(e) => Err(SyncError::Store {
                error: StoreError(redactor.clean(&e.0)),
                record: Some(Box::new(record)),
            }),
        }
    }
}

/// The name is used as a label value, which limits what it may be.
fn check_app(app: &str) -> Result<(), SyncError> {
    let edge = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric());
    let ok = app.len() <= 63
        && edge(app.chars().next())
        && edge(app.chars().last())
        && app
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
    ok.then_some(())
        .ok_or_else(|| SyncError::Invalid("the application name is not a label value".into()))
}
