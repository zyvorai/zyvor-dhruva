// Copyright 2026 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! What may be deleted when it leaves Git, and what a change will disrupt.

use serde_json::Value;

use crate::diff::FieldChange;

/// Set to `allow` or `never` on an object to override the default for its kind.
pub const PRUNE_ANNOTATION: &str = "gitops.zyvor.dev/prune";

/// Deleting one of these can destroy data. A VirtualMachine takes the disks
/// made from its `dataVolumeTemplates` with it.
const HOLDS_DATA: &[&str] = &[
    "VirtualMachine",
    "DataVolume",
    "PersistentVolumeClaim",
    "Namespace",
    "CustomResourceDefinition",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PruneDecision {
    Delete,
    Keep,
}

/// `live` is the object as it is in the cluster.
pub fn prune_decision(live: &Value) -> PruneDecision {
    let annotation = live
        .get("metadata")
        .and_then(|m| m.get("annotations"))
        .and_then(|a| a.get(PRUNE_ANNOTATION))
        .and_then(Value::as_str);
    let kind = live.get("kind").and_then(Value::as_str);
    match (annotation, kind) {
        (Some("allow"), _) => PruneDecision::Delete,
        (Some(_), _) | (None, None) => PruneDecision::Keep,
        (None, Some(kind)) if HOLDS_DATA.contains(&kind) => PruneDecision::Keep,
        _ => PruneDecision::Delete,
    }
}

/// A running VM only picks up template changes after a restart.
pub fn restart_required(kind: &str, changes: &[FieldChange]) -> bool {
    kind == "VirtualMachine"
        && changes
            .iter()
            .any(|c| c.path.starts_with("spec.template.spec"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn disks_are_kept_unless_the_object_says_otherwise() {
        for kind in HOLDS_DATA {
            assert_eq!(
                prune_decision(&json!({ "kind": kind })),
                PruneDecision::Keep
            );
        }
        let allowed = json!({"kind": "DataVolume",
            "metadata": {"annotations": {PRUNE_ANNOTATION: "allow"}}});
        assert_eq!(prune_decision(&allowed), PruneDecision::Delete);
        assert_eq!(
            prune_decision(&json!({"kind": "ConfigMap"})),
            PruneDecision::Delete
        );
        assert_eq!(prune_decision(&json!({})), PruneDecision::Keep);
    }
}
