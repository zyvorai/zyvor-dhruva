// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! What a deployment did, and where that is kept. Nothing here holds a
//! manifest, so no Secret value can be stored.

use std::collections::HashMap;
use std::future::Future;
use std::sync::Mutex;

use super::runtime::locked;
use crate::object::ObjectRef;
use crate::revision::Revision;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Saved before the first change. Still being the latest afterwards means
    /// the process stopped part way.
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    NotAttempted,
    Created,
    Configured,
    Unchanged,
    Pruned,
    /// Left Git but stays in the cluster and stays tracked.
    Kept,
    /// Left Git and is no longer tracked: gone already, or no longer ours.
    Released,
    /// `message` says why.
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectResult {
    pub object: ObjectRef,
    pub action: Action,
    /// Applied and seen healthy.
    pub healthy: bool,
    /// A running VM has to be restarted to pick the change up.
    pub restart_required: bool,
    pub message: Option<String>,
}

/// An object this application may have in the cluster.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Applied {
    pub object: ObjectRef,
    pub wave: usize,
    /// No longer in Git, but not deleted.
    pub orphan: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub app: String,
    pub commit: Revision,
    pub status: Status,
    /// The first thing that went wrong, naming the object.
    pub error: Option<String>,
    pub results: Vec<ObjectResult>,
    pub applied: Vec<Applied>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreError(pub String);

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for StoreError {}

/// Deployment history.
pub trait Store: Send + Sync {
    /// The record saved last for this application.
    fn latest(&self, app: &str) -> impl Future<Output = Result<Option<Record>, StoreError>> + Send;

    /// Appends. A sync saves a `Running` record and then its outcome.
    fn save(&self, record: &Record) -> impl Future<Output = Result<(), StoreError>> + Send;
}

/// History that lasts as long as the process. For tests and trials.
#[derive(Debug, Default)]
pub struct MemoryStore(Mutex<HashMap<String, Vec<Record>>>);

impl MemoryStore {
    /// Oldest first. A `Running` record is replaced by the next one saved.
    pub fn history(&self, app: &str) -> Vec<Record> {
        locked(&self.0).get(app).cloned().unwrap_or_default()
    }
}

impl Store for MemoryStore {
    async fn latest(&self, app: &str) -> Result<Option<Record>, StoreError> {
        Ok(locked(&self.0).get(app).and_then(|r| r.last().cloned()))
    }

    async fn save(&self, record: &Record) -> Result<(), StoreError> {
        let mut all = locked(&self.0);
        let records = all.entry(record.app.clone()).or_default();
        if records.last().is_some_and(|r| r.status == Status::Running) {
            records.pop();
        }
        records.push(record.clone());
        Ok(())
    }
}
