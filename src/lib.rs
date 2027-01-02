// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! GitOps delivery: fetch one commit, render it, plan the changes, apply them in
//! order and report success only once the cluster has processed them.
//!
//! [`flow`] joins the parts and applies only an approved plan. `source` fetches,
//! `render` renders, `plan` previews, and [`engine`] runs a
//! deployment over a [`Cluster`] you supply. The `kube` feature adds a `Cluster`
//! for a real API server, and `job` builds the Job a deployment runs in.

pub mod advice;
#[cfg(unix)]
pub mod ai_explain;
pub mod ai_review;
pub mod ai_triage;
pub mod approval;
pub mod ask;
pub mod audit;
pub mod cluster;
pub mod compare;
pub mod console;
pub mod controller;
pub mod data_loss;
pub mod depmap;
pub mod diff;
pub mod doctor;
pub mod drift;
pub mod engine;
pub mod flow;
pub mod health;
pub mod import;
pub mod incident;
pub mod job;
#[cfg(feature = "kube")]
pub mod kube;
pub mod lint;
pub mod mcp;
pub mod model;
pub mod noise;
pub mod object;
pub mod plain;
pub mod plan;
pub mod prune;
pub mod render;
pub mod revision;
pub mod rollback_advice;
#[cfg(unix)]
pub mod source;
pub mod term;
pub mod timeline;
pub mod upgrade;
pub mod vm_health;
pub mod vm_migration;

pub use cluster::{Cluster, ClusterError, Evidence, Exclusive, Inventory, Listing, Nodes};
pub use diff::{diff, Change, FieldChange, FieldOp, Segment};
pub use engine::{Engine, Options, Request, SyncError};
pub use health::{health, Health};
pub use object::ObjectRef;
pub use plan::{DigestKey, Manifests, Plan, PlanError, PlanOptions, Risk, RiskKind, VmImpact};
pub use prune::{prune_decision, restart_required, PruneDecision};
pub use render::{render, Limits, Mode, Policy, RenderError};
pub use revision::Revision;

/// Compiles the example in the README.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;
