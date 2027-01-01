// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! Success means the cluster has processed this generation and it is healthy.

use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Health {
    Healthy,
    Progressing(String),
    /// Carries the resource's own error message.
    Failed(String),
}

pub fn health(object: &Value) -> Health {
    let kind = object.get("kind").and_then(Value::as_str).unwrap_or("");
    let rolls_out = matches!(
        kind,
        "Deployment" | "StatefulSet" | "DaemonSet" | "VirtualMachine"
    );
    let generation = object
        .pointer("/metadata/generation")
        .and_then(Value::as_u64);
    let observed = object
        .pointer("/status/observedGeneration")
        .and_then(Value::as_u64);

    // Status from an older generation says nothing about this change.
    if rolls_out && (observed.is_none() || observed < generation) {
        return Health::Progressing("waiting for the change to be observed".into());
    }

    if let Some(failed) =
        condition(object, "Progressing", "False").or_else(|| condition(object, "Failure", "True"))
    {
        return Health::Failed(failed);
    }

    match kind {
        "Deployment" => {
            let want = object
                .pointer("/spec/replicas")
                .and_then(Value::as_u64)
                .unwrap_or(1);
            let count = |f: &str| {
                object
                    .pointer(&format!("/status/{f}"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
            };
            // Old pods keep a deployment "available" during a rollout.
            if count("updatedReplicas") < want
                || count("availableReplicas") < want
                || count("replicas") > want
            {
                Health::Progressing(format!(
                    "{}/{want} updated and available",
                    count("updatedReplicas").min(count("availableReplicas"))
                ))
            } else {
                Health::Healthy
            }
        }
        "StatefulSet" => {
            let want = number(object, "/spec/replicas").unwrap_or(1);
            let ready = number(object, "/status/readyReplicas").unwrap_or(0);
            let updated = number(object, "/status/updatedReplicas").unwrap_or(0);
            // With a partition, or OnDelete, old pods are meant to remain.
            let held = number(object, "/spec/updateStrategy/rollingUpdate/partition").unwrap_or(0);
            let manual = object
                .pointer("/spec/updateStrategy/type")
                .is_some_and(|s| s == "OnDelete");
            let new_pods = if manual { 0 } else { want.saturating_sub(held) };
            progress(ready >= want && updated >= new_pods, ready, want)
        }
        "DaemonSet" => {
            let want = number(object, "/status/desiredNumberScheduled").unwrap_or(0);
            let available = number(object, "/status/numberAvailable").unwrap_or(0);
            let manual = object
                .pointer("/spec/updateStrategy/type")
                .is_some_and(|s| s == "OnDelete");
            let updated = number(object, "/status/updatedNumberScheduled").unwrap_or(0);
            progress(
                available >= want && (manual || updated >= want),
                available,
                want,
            )
        }
        "Job" => {
            if let Some(why) = condition(object, "Failed", "True") {
                Health::Failed(why)
            } else if condition(object, "Complete", "True").is_some() {
                Health::Healthy
            } else {
                Health::Progressing("job has not finished".into())
            }
        }
        // Stopped because the manifest says so is what was asked for.
        "VirtualMachine" if stopped_on_purpose(object) => Health::Healthy,
        "VirtualMachine" => match condition(object, "Ready", "False") {
            Some(why) => Health::Progressing(why),
            None => Health::Healthy,
        },
        _ => Health::Healthy,
    }
}

fn number(object: &Value, pointer: &str) -> Option<u64> {
    object.pointer(pointer).and_then(Value::as_u64)
}

fn progress(done: bool, ready: u64, want: u64) -> Health {
    if done {
        Health::Healthy
    } else {
        Health::Progressing(format!("{ready}/{want} updated and ready"))
    }
}

fn stopped_on_purpose(vm: &Value) -> bool {
    let halted = vm.pointer("/spec/running") == Some(&Value::Bool(false))
        || vm
            .pointer("/spec/runStrategy")
            .is_some_and(|s| s == "Halted");
    halted
        && vm
            .pointer("/status/printableStatus")
            .is_some_and(|s| s == "Stopped")
}

/// The message of the condition of this type, if it has this status.
fn condition(object: &Value, kind: &str, status: &str) -> Option<String> {
    let found = object
        .pointer("/status/conditions")?
        .as_array()?
        .iter()
        .find(|c| c["type"] == kind && c["status"] == status)?;
    let text = |f: &str| found.get(f).and_then(Value::as_str);
    Some(
        text("message")
            .or(text("reason"))
            .unwrap_or(kind)
            .to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn deployment(observed: u64, updated: u64) -> Value {
        json!({"kind": "Deployment", "metadata": {"generation": 2}, "spec": {"replicas": 1},
            "status": {"observedGeneration": observed, "replicas": 1,
                "updatedReplicas": updated, "availableReplicas": 1}})
    }

    #[test]
    fn stale_status_and_old_pods_are_not_success() {
        assert!(matches!(health(&deployment(1, 1)), Health::Progressing(_)));
        assert!(matches!(health(&deployment(2, 0)), Health::Progressing(_)));
        assert_eq!(health(&deployment(2, 1)), Health::Healthy);
    }

    #[test]
    fn jobs_and_stateful_sets_are_not_healthy_on_arrival() {
        assert!(matches!(
            health(&json!({"kind": "Job"})),
            Health::Progressing(_)
        ));
        let failed = json!({"kind": "Job", "status": {"conditions":
            [{"type": "Failed", "status": "True", "message": "deadline"}]}});
        assert_eq!(health(&failed), Health::Failed("deadline".into()));
        for kind in ["StatefulSet", "DaemonSet"] {
            assert!(matches!(
                health(&json!({"kind": kind, "metadata": {"generation": 1}})),
                Health::Progressing(_)
            ));
        }
    }

    #[test]
    fn a_vm_stopped_on_purpose_is_healthy() {
        let mut vm = json!({"kind": "VirtualMachine", "metadata": {"generation": 1},
            "spec": {"runStrategy": "Halted"},
            "status": {"observedGeneration": 1, "printableStatus": "Stopped",
                "conditions": [{"type": "Ready", "status": "False"}]}});
        assert_eq!(health(&vm), Health::Healthy);
        vm["spec"]["runStrategy"] = json!("Always");
        assert!(matches!(health(&vm), Health::Progressing(_)));
    }

    #[test]
    fn the_resource_error_is_reported() {
        let mut d = deployment(2, 0);
        d["status"]["conditions"] =
            json!([{"type": "Progressing", "status": "False", "message": "image not found"}]);
        assert_eq!(health(&d), Health::Failed("image not found".into()));
    }
}
