// Copyright 2026 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! The Kubernetes Job that applies one deployment.
//!
//! The Job is never retried: a run that stopped half way is reported, and a
//! person decides what happens next. Its name comes from the deployment ID, so
//! **create** it (do not apply it): a second create of the same deployment then
//! fails. Kubernetes can in rare cases still start a Job's program twice, so
//! the program must also take the application's lock.

use serde_json::{json, Value};

use crate::revision::Revision;

/// Prefix of every Job name.
const PREFIX: &str = "gitops-";

/// Pod names and labels limit a Job name to this.
const MAX_NAME: usize = 63;

#[derive(Debug, Clone)]
pub struct DeployJob<'a> {
    /// Unique per deployment: lowercase letters, digits and inner hyphens,
    /// at most 56 characters.
    pub deployment_id: &'a str,
    pub namespace: &'a str,
    pub image: &'a str,
    /// Bound to what this deployment may change. See `docs/rbac.yaml`.
    pub service_account: &'a str,
    pub revision: &'a Revision,
    /// Arguments of the image. Never put credentials here: anyone who can read
    /// the Job can read them.
    pub args: &'a [String],
    /// The whole run is stopped after this long. Must not be zero.
    pub deadline_seconds: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobError(pub &'static str);

impl std::fmt::Display for JobError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for JobError {}

pub fn job_manifest(job: &DeployJob) -> Result<Value, JobError> {
    let id = job.deployment_id;
    let label = id
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !id.is_empty()
        && !id.starts_with('-')
        && !id.ends_with('-');
    if !label || PREFIX.len() + id.len() > MAX_NAME {
        return Err(JobError("deployment_id is not a short DNS label"));
    }
    if job.namespace.is_empty() || job.image.is_empty() || job.service_account.is_empty() {
        return Err(JobError(
            "namespace, image and service_account are required",
        ));
    }
    if job.deadline_seconds == 0 {
        return Err(JobError("deadline_seconds must not be zero"));
    }

    let labels = json!({
        "app.kubernetes.io/managed-by": "zyvor-gitops",
        "gitops.zyvor.dev/deployment": id,
    });
    let revision = job.revision.as_str();
    Ok(json!({
        "apiVersion": "batch/v1",
        "kind": "Job",
        "metadata": {
            "name": format!("{PREFIX}{id}"),
            "namespace": job.namespace,
            "labels": labels,
            "annotations": {"gitops.zyvor.dev/revision": revision},
        },
        "spec": {
            "backoffLimit": 0,
            "completions": 1,
            "parallelism": 1,
            "activeDeadlineSeconds": job.deadline_seconds,
            "template": {
                "metadata": {"labels": labels},
                "spec": {
                    "restartPolicy": "Never",
                    "serviceAccountName": job.service_account,
                    "automountServiceAccountToken": true,
                    "enableServiceLinks": false,
                    "securityContext": {
                        "runAsNonRoot": true,
                        "runAsUser": 65532,
                        "runAsGroup": 65532,
                        "seccompProfile": {"type": "RuntimeDefault"},
                    },
                    "containers": [{
                        "name": "deploy",
                        "image": job.image,
                        "args": job.args,
                        "env": [
                            {"name": "GITOPS_DEPLOYMENT", "value": id},
                            {"name": "GITOPS_REVISION", "value": revision},
                            {"name": "HOME", "value": "/tmp"},
                        ],
                        "securityContext": {
                            "allowPrivilegeEscalation": false,
                            "privileged": false,
                            "readOnlyRootFilesystem": true,
                            "capabilities": {"drop": ["ALL"]},
                        },
                        "resources": {
                            "requests": {"cpu": "50m", "memory": "64Mi"},
                            "limits": {"cpu": "1", "memory": "512Mi"},
                        },
                        "volumeMounts": [{"name": "tmp", "mountPath": "/tmp"}],
                    }],
                    "volumes": [{"name": "tmp", "emptyDir": {"sizeLimit": "1Gi"}}],
                },
            },
        },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use k8s_openapi::api::batch::v1::Job;

    fn build(id: &str, deadline: u32) -> Result<Value, JobError> {
        job_manifest(&DeployJob {
            deployment_id: id,
            namespace: "gitops",
            image: "registry.example/deployer:1",
            service_account: "deployer",
            revision: &Revision::parse(&"a1".repeat(20)).unwrap(),
            args: &["apply".to_string()],
            deadline_seconds: deadline,
        })
    }

    #[test]
    fn one_hardened_attempt() {
        let job: Job = serde_json::from_value(build("app-42", 600).unwrap()).unwrap();
        assert_eq!(job.metadata.name.as_deref(), Some("gitops-app-42"));
        let spec = job.spec.unwrap();
        assert_eq!(spec.backoff_limit, Some(0));
        assert_eq!(spec.active_deadline_seconds, Some(600));
        let pod = spec.template.spec.unwrap();
        assert_eq!(pod.restart_policy.as_deref(), Some("Never"));
        assert_eq!(pod.security_context.unwrap().run_as_non_root, Some(true));
        let security = pod.containers[0].security_context.clone().unwrap();
        assert_eq!(security.read_only_root_filesystem, Some(true));
        assert_eq!(security.allow_privilege_escalation, Some(false));
    }

    #[test]
    fn bad_input_is_refused() {
        for id in ["", "A", "-a", "a-", "a/b", "a.b", &"a".repeat(57)] {
            assert!(build(id, 600).is_err(), "{id}");
        }
        assert!(build(&"a".repeat(56), 600).is_ok());
        assert!(build("a", 0).is_err());
    }
}
