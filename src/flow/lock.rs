// Copyright 2026 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! One deployment of an application at a time, across machines: a Lease that
//! names its holder.
//!
//! It never expires, so no clock can hand it to a second run while the first is
//! still working. A run that was killed leaves it held, and only a person who
//! asks to resume takes it over.

use std::hash::{BuildHasher, RandomState};

use serde_json::{json, Value};

use super::{cluster_error, FlowError};
use crate::cluster::{ClusterError, Exclusive};
use crate::object::ObjectRef;

const HOLDER: &str = "/spec/holderIdentity";

pub(super) struct Lock<'a, C> {
    cluster: &'a C,
    lease: ObjectRef,
    holder: String,
}

/// Unique to this run, and readable enough to say where it is.
fn identity() -> String {
    let random = RandomState::new().hash_one(std::process::id());
    let host = std::env::var("HOSTNAME").unwrap_or_else(|_| "unknown-host".into());
    format!("{host} pid {} {random:016x}", std::process::id())
}

fn held_by(lease: &Value) -> &str {
    lease.pointer(HOLDER).and_then(Value::as_str).unwrap_or("")
}

impl<'a, C: Exclusive> Lock<'a, C> {
    pub(super) async fn acquire(
        cluster: &'a C,
        lease: ObjectRef,
        take_over: bool,
    ) -> Result<Self, FlowError> {
        let holder = identity();
        let new = json!({"apiVersion": lease.api_version, "kind": lease.kind,
            "metadata": {"name": lease.name, "namespace": lease.namespace},
            "spec": {"holderIdentity": holder}});
        if !cluster.create(&new).await.map_err(cluster_error)? {
            let lost = || FlowError::Locked {
                holder: "another run that started just now".into(),
            };
            let mut current = cluster
                .get(&lease)
                .await
                .map_err(cluster_error)?
                .ok_or_else(lost)?;
            let other = held_by(&current);
            if !other.is_empty() && !take_over {
                return Err(FlowError::Locked {
                    holder: other.to_string(),
                });
            }
            current["spec"] = json!({"holderIdentity": holder});
            if !cluster.replace(&current).await.map_err(cluster_error)? {
                return Err(lost());
            }
        }
        Ok(Self {
            cluster,
            lease,
            holder,
        })
    }

    /// Frees the lock, unless someone has taken it over in the meantime.
    pub(super) async fn release(self) -> Result<(), ClusterError> {
        let Some(mut current) = self.cluster.get(&self.lease).await? else {
            return Ok(());
        };
        if held_by(&current) == self.holder {
            current["spec"] = json!({"holderIdentity": ""});
            self.cluster.replace(&current).await?;
        }
        Ok(())
    }
}
