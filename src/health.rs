// Copyright 2026 Zyvor AI Labs · https://zyvor.dev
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
    let rolls_out = matches!(kind, "Deployment" | "VirtualMachine");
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
        "VirtualMachine" => match condition(object, "Ready", "False") {
            Some(why) => Health::Progressing(why),
            None => Health::Healthy,
        },
        _ => Health::Healthy,
    }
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
    fn the_resource_error_is_reported() {
        let mut d = deployment(2, 0);
        d["status"]["conditions"] =
            json!([{"type": "Progressing", "status": "False", "message": "image not found"}]);
        assert_eq!(health(&d), Health::Failed("image not found".into()));
    }
}
