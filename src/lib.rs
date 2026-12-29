// Copyright 2026 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! The decisions of a GitOps deployment: what to deploy, what changes, what may
//! be deleted and when it has worked. Only `source` does I/O.
//! The decisions of a GitOps deployment, with no I/O: what to deploy, what
//! changes, what may be deleted and when it has worked. [`engine`] runs one
//! over a [`Cluster`] you supply.

pub mod cluster;
pub mod diff;
pub mod engine;
pub mod health;
pub mod object;
pub mod plan;
pub mod prune;
pub mod render;
pub mod revision;
#[cfg(unix)]
pub mod source;

pub use cluster::{Cluster, ClusterError};
pub use diff::{diff, Change, FieldChange, FieldOp, Segment};
pub use diff::{diff, Change, FieldChange, FieldOp};
pub use engine::{Engine, Options, Request, SyncError};
pub use health::{health, Health};
pub use object::ObjectRef;
pub use plan::{DigestKey, Manifests, Plan, PlanError, PlanOptions};
pub use prune::{prune_decision, restart_required, PruneDecision};
pub use render::{render, Limits, Mode, Policy, RenderError};
pub use revision::Revision;

/// Compiles the example in the README.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;
