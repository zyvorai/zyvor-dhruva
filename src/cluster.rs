// Copyright 2026 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! What the engine needs from a cluster. Products and tests implement it.

use std::future::Future;

use serde_json::Value;

use crate::object::ObjectRef;

/// An error as the cluster reported it, kept verbatim for the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClusterError(pub String);

impl std::fmt::Display for ClusterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ClusterError {}

pub trait Cluster: Send + Sync {
    /// `Ok(None)` when the object does not exist.
    fn get(
        &self,
        object: &ObjectRef,
    ) -> impl Future<Output = Result<Option<Value>, ClusterError>> + Send;

    /// Server-side apply. With `dry_run` nothing is stored.
    fn apply(
        &self,
        object: &Value,
        dry_run: bool,
    ) -> impl Future<Output = Result<Value, ClusterError>> + Send;

    /// Deleting a missing object succeeds.
    fn delete(&self, object: &ObjectRef) -> impl Future<Output = Result<(), ClusterError>> + Send;

    /// Deletes the object only while it still has this UID, so that one created
    /// later under the same name is left alone. Missing objects succeed.
    ///
    /// This default reads and then deletes, which leaves a moment in between.
    /// An adapter should have the server check the UID instead.
    fn delete_uid(
        &self,
        object: &ObjectRef,
        uid: &str,
    ) -> impl Future<Output = Result<(), ClusterError>> + Send {
        async move {
            let Some(live) = self.get(object).await? else {
                return Ok(());
            };
            if live["metadata"]["uid"] != uid {
                return Err(ClusterError(format!("{object} was replaced")));
            }
            self.delete(object).await
        }
    }
}

impl<C: Cluster> Cluster for &C {
    async fn get(&self, object: &ObjectRef) -> Result<Option<Value>, ClusterError> {
        (**self).get(object).await
    }

    async fn apply(&self, object: &Value, dry_run: bool) -> Result<Value, ClusterError> {
        (**self).apply(object, dry_run).await
    }

    async fn delete(&self, object: &ObjectRef) -> Result<(), ClusterError> {
        (**self).delete(object).await
    }

    async fn delete_uid(&self, object: &ObjectRef, uid: &str) -> Result<(), ClusterError> {
        (**self).delete_uid(object, uid).await
    }
}

/// Writes that fail instead of overwriting someone else's. A lock needs them.
pub trait Exclusive: Cluster {
    /// Stores a new object. `Ok(false)` if one of that name already exists.
    fn create(&self, object: &Value) -> impl Future<Output = Result<bool, ClusterError>> + Send;

    /// Replaces the object read earlier. `object` carries the
    /// `resourceVersion` it was read with; `Ok(false)` if it has changed since.
    fn replace(&self, object: &Value) -> impl Future<Output = Result<bool, ClusterError>> + Send;
}

/// What `explain` reads besides the objects themselves. Read only.
pub trait Evidence: Cluster {
    /// The events about this object, only those of `uid` when it is given.
    fn events(
        &self,
        object: &ObjectRef,
        uid: Option<&str>,
    ) -> impl Future<Output = Result<Vec<Value>, ClusterError>> + Send;

    /// The pods of a namespace that carry all of these labels.
    fn pods(
        &self,
        namespace: &str,
        labels: &[(String, String)],
    ) -> impl Future<Output = Result<Vec<Value>, ClusterError>> + Send;
}

/// The objects of one kind in a namespace.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Listing {
    /// Each with its `apiVersion` and `kind`.
    pub items: Vec<Value>,
    /// `false` when there were more than the adapter reads.
    pub complete: bool,
}

/// What a data-loss review reads besides the objects themselves. Read only.
pub trait Inventory: Cluster {
    /// `Ok(None)` when the cluster does not serve the kind.
    fn list(
        &self,
        api_version: &str,
        kind: &str,
        namespace: &str,
    ) -> impl Future<Output = Result<Option<Listing>, ClusterError>> + Send;
}

/// The nodes of the cluster, for whether a virtual machine has somewhere to go.
/// Read only.
pub trait Nodes: Cluster {
    /// The nodes, and whether there may be more than were read.
    fn nodes(&self) -> impl Future<Output = Result<(Vec<Value>, bool), ClusterError>> + Send;
}

impl<C: Exclusive> Exclusive for &C {
    async fn create(&self, object: &Value) -> Result<bool, ClusterError> {
        (**self).create(object).await
    }

    async fn replace(&self, object: &Value) -> Result<bool, ClusterError> {
        (**self).replace(object).await
    }
}
