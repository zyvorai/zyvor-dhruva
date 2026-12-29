// Copyright 2026 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! The decisions of a GitOps deployment, with no I/O: what to deploy, what
//! changes, what may be deleted and when it has worked.

pub mod diff;
pub mod health;
pub mod prune;
pub mod revision;

pub use diff::{diff, Change, FieldChange, FieldOp};
pub use health::{health, Health};
pub use prune::{prune_decision, restart_required, PruneDecision};
pub use revision::Revision;

/// Compiles the example in the README.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;
