// Copyright 2026 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! The order of applying. Pruning runs it backwards.

use serde_json::Value;

use super::group_of;
use crate::object::ObjectRef;

/// A whole number, default 0. Lower waves are applied first. Namespaces and
/// definitions still come before everything else, whatever its wave.
pub const WAVE_ANNOTATION: &str = "dhruva.zyvor.dev/wave";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stage {
    Namespace,
    Definition,
    Config,
    Storage,
    Workload,
    /// Webhooks and API services, which break other requests until the
    /// workload that serves them runs.
    Hook,
}

impl Stage {
    pub fn of(object: &ObjectRef) -> Self {
        match (group_of(&object.api_version), object.kind.as_str()) {
            ("", "Namespace") => Self::Namespace,
            ("apiextensions.k8s.io", "CustomResourceDefinition") => Self::Definition,
            (
                "",
                "ConfigMap" | "Secret" | "ServiceAccount" | "Service" | "ResourceQuota"
                | "LimitRange",
            )
            | ("rbac.authorization.k8s.io", _)
            | ("networking.k8s.io", "NetworkPolicy" | "IngressClass")
            | ("scheduling.k8s.io", "PriorityClass") => Self::Config,
            ("", "PersistentVolume" | "PersistentVolumeClaim")
            | ("storage.k8s.io" | "snapshot.storage.k8s.io", _)
            | ("cdi.kubevirt.io", "DataVolume" | "DataSource") => Self::Storage,
            ("admissionregistration.k8s.io" | "apiregistration.k8s.io", _) => Self::Hook,
            _ => Self::Workload,
        }
    }
}

/// Compares as: namespaces, definitions, then by wave and within it by stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Order {
    foundation: Stage,
    pub wave: i32,
    pub stage: Stage,
}

impl Order {
    pub(super) fn unannotated(object: &ObjectRef) -> Self {
        Self::new(Stage::of(object), 0)
    }

    fn new(stage: Stage, wave: i32) -> Self {
        Self {
            foundation: stage.min(Stage::Config),
            wave,
            stage,
        }
    }

    pub(super) fn of(object: &Value) -> Result<Self, ()> {
        let target = ObjectRef::of(object).ok_or(())?;
        let annotation = object
            .pointer("/metadata/annotations")
            .and_then(|a| a.get(WAVE_ANNOTATION));
        let wave = match annotation {
            None => 0,
            Some(v) => v.as_str().and_then(|s| s.parse().ok()).ok_or(())?,
        };
        Ok(Self::new(Stage::of(&target), wave))
    }
}
