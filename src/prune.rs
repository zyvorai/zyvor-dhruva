// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! What may be deleted when it leaves Git, and what a change will disrupt.

use serde_json::Value;

use crate::diff::{FieldChange, FieldOp, Segment};

/// Set to `allow` or `never` on an object to override the default for its kind.
pub const PRUNE_ANNOTATION: &str = "dhruva.zyvor.dev/prune";

/// Deleting one of these can destroy data. A VirtualMachine takes the disks
/// made from its `dataVolumeTemplates` with it, and a pool takes its VMs.
const HOLDS_DATA: &[&str] = &[
    "VirtualMachine",
    "VirtualMachinePool",
    "DataVolume",
    "PersistentVolume",
    "VolumeSnapshot",
    "VolumeSnapshotContent",
    "PersistentVolumeClaim",
    "Namespace",
    "CustomResourceDefinition",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PruneDecision {
    Delete,
    Keep,
}

/// Whether deleting this object can destroy data.
pub fn holds_data(live: &Value) -> bool {
    match live.get("kind").and_then(Value::as_str) {
        Some("StatefulSet") => deletes_claims(live),
        Some(kind) => HOLDS_DATA.contains(&kind),
        None => true,
    }
}

/// `live` is the object as it is in the cluster.
pub fn prune_decision(live: &Value) -> PruneDecision {
    let annotation = live
        .get("metadata")
        .and_then(|m| m.get("annotations"))
        .and_then(|a| a.get(PRUNE_ANNOTATION))
        // A value that is not a string is still a wish we do not understand.
        .map(|v| v.as_str().unwrap_or_default());
    let kind = live.get("kind").and_then(Value::as_str);
    match (annotation, kind) {
        (Some("allow"), _) => PruneDecision::Delete,
        (Some(_), _) => PruneDecision::Keep,
        _ if holds_data(live) => PruneDecision::Keep,
        _ => PruneDecision::Delete,
    }
}

fn deletes_claims(live: &Value) -> bool {
    live.pointer("/spec/persistentVolumeClaimRetentionPolicy/whenDeleted")
        .and_then(Value::as_str)
        == Some("Delete")
}

/// A running VM only picks up template changes after a restart.
pub fn restart_required(kind: &str, changes: &[FieldChange]) -> bool {
    kind == "VirtualMachine" && changes.iter().any(touches_template)
}

/// The change is inside `spec.template.spec`, or replaces something holding it.
fn touches_template(change: &FieldChange) -> bool {
    const TEMPLATE: [&str; 3] = ["spec", "template", "spec"];
    let shared = change.segments.iter().zip(TEMPLATE);
    if !shared
        .clone()
        .all(|(s, want)| matches!(s, Segment::Key(k) if k == want))
    {
        return false;
    }
    match &change.op {
        FieldOp::Set(value) => TEMPLATE
            .iter()
            .skip(shared.count())
            .try_fold(value, |v, key| v.get(key))
            .is_some(),
        FieldOp::Remove => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::{diff, Change};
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

    #[test]
    fn other_data_holders_are_kept() {
        let set = json!({"kind": "StatefulSet", "spec":
            {"persistentVolumeClaimRetentionPolicy": {"whenDeleted": "Delete"}}});
        assert_eq!(prune_decision(&set), PruneDecision::Keep);
        let odd = json!({"kind": "ConfigMap",
            "metadata": {"annotations": {PRUNE_ANNOTATION: false}}});
        assert_eq!(prune_decision(&odd), PruneDecision::Keep);
    }

    #[test]
    fn replacing_the_whole_template_needs_a_restart() {
        let want = json!({"spec": {"template": {"spec": {"domain": {}}}}});
        let live = json!({"spec": {}});
        let Change::Update(fields) = diff(None, &want, Some(&live)) else {
            panic!()
        };
        assert!(restart_required("VirtualMachine", &fields));
        let want = json!({"spec": {"templates": 1}});
        let Change::Update(fields) = diff(None, &want, Some(&live)) else {
            panic!()
        };
        assert!(!restart_required("VirtualMachine", &fields));
    }
}
