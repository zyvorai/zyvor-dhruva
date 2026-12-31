// Copyright 2026 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! Drafts `ValidatingAdmissionPolicy` objects that only audit.
//!
//! A draft is text for a pull request. It is never sent to a cluster from here.

use serde_json::{json, Value};

use super::{Report, Rule};

/// How many flagged objects a draft names.
const LISTED: usize = 10;

/// The pod spec, wherever the kind keeps it.
const POD: &str = "object.kind == 'Pod' ? object.spec : object.kind == 'CronJob' \
    ? object.spec.jobTemplate.spec.template.spec : object.spec.template.spec";

const CONTAINERS: &str = "variables.pod.containers + \
    (has(variables.pod.initContainers) ? variables.pod.initContainers : [])";

/// The CEL that is true for a compliant object, and the message when it is not.
/// `None` for rules that admission is not a good place for.
pub(super) fn expression(rule: Rule) -> Option<(&'static str, &'static str)> {
    Some(match rule {
        Rule::ImageTag => (
            "variables.containers.all(c, has(c.image) && (c.image.contains('@') || \
             (c.image.matches(':[^/:]+$') && !c.image.endsWith(':latest'))))",
            "every image needs a fixed tag or a digest",
        ),
        Rule::Privileged => (
            "variables.containers.all(c, !(has(c.securityContext) && \
             has(c.securityContext.privileged) && c.securityContext.privileged))",
            "containers must not be privileged",
        ),
        Rule::HostNamespaces => (
            "!(has(variables.pod.hostNetwork) && variables.pod.hostNetwork) && \
             !(has(variables.pod.hostPID) && variables.pod.hostPID) && \
             !(has(variables.pod.hostIPC) && variables.pod.hostIPC)",
            "pods must not share the namespaces of the node",
        ),
        Rule::HostPath => (
            "!has(variables.pod.volumes) || variables.pod.volumes.all(v, !has(v.hostPath))",
            "pods must not mount paths of the node",
        ),
        Rule::RunAsRoot => (
            "variables.containers.all(c, \
             has(c.securityContext) && has(c.securityContext.runAsUser) \
             ? c.securityContext.runAsUser != 0 \
             : has(variables.pod.securityContext) && has(variables.pod.securityContext.runAsUser) \
             ? variables.pod.securityContext.runAsUser != 0 \
             : has(c.securityContext) && has(c.securityContext.runAsNonRoot) \
             ? c.securityContext.runAsNonRoot \
             : has(variables.pod.securityContext) && \
             has(variables.pod.securityContext.runAsNonRoot) && \
             variables.pod.securityContext.runAsNonRoot)",
            "containers must not run as root",
        ),
        Rule::PrivilegeEscalation => (
            "variables.containers.all(c, has(c.securityContext) && \
             has(c.securityContext.allowPrivilegeEscalation) && \
             !c.securityContext.allowPrivilegeEscalation)",
            "containers must set allowPrivilegeEscalation to false",
        ),
        Rule::AddedCapabilities => (
            "variables.containers.all(c, !has(c.securityContext) || \
             !has(c.securityContext.capabilities) || \
             !has(c.securityContext.capabilities.add) || \
             c.securityContext.capabilities.add.all(a, a == 'NET_BIND_SERVICE'))",
            "containers must not add capabilities other than NET_BIND_SERVICE",
        ),
        Rule::ResourceRequests => (
            "variables.containers.all(c, has(c.resources) && \
             ((has(c.resources.requests) && has(c.resources.requests.cpu)) || \
             (has(c.resources.limits) && has(c.resources.limits.cpu))) && \
             ((has(c.resources.requests) && has(c.resources.requests.memory)) || \
             (has(c.resources.limits) && has(c.resources.limits.memory))))",
            "containers need CPU and memory requests",
        ),
        Rule::MemoryLimit => (
            "variables.containers.all(c, has(c.resources) && has(c.resources.limits) && \
             has(c.resources.limits.memory))",
            "containers need a memory limit",
        ),
        Rule::ReadinessProbe => (
            "variables.pod.containers.all(c, has(c.readinessProbe))",
            "containers need a readiness probe",
        ),
        Rule::SecretInGit
        | Rule::LiteralCredential
        | Rule::InlineCloudInit
        | Rule::WildcardRbac
        | Rule::ClusterAdmin
        | Rule::DataPrune => return None,
    })
}

const DRAFTED: &[Rule] = &[
    Rule::ImageTag,
    Rule::Privileged,
    Rule::HostNamespaces,
    Rule::HostPath,
    Rule::RunAsRoot,
    Rule::PrivilegeEscalation,
    Rule::AddedCapabilities,
    Rule::ResourceRequests,
    Rule::MemoryLimit,
    Rule::ReadinessProbe,
];

#[derive(Debug, Clone)]
pub struct Draft {
    pub rule: Rule,
    /// The name of the policy and of its binding.
    pub name: String,
    /// The objects of the repository this policy would flag, each once.
    pub flagged: Vec<String>,
    pub policy: Value,
    pub binding: Value,
}

fn resources(rule: Rule) -> Value {
    let apps = json!({"apiGroups": ["apps"], "apiVersions": ["v1"],
        "operations": ["CREATE", "UPDATE"],
        "resources": ["deployments", "statefulsets", "daemonsets"]});
    // Jobs and bare pods are not expected to serve traffic.
    if rule == Rule::ReadinessProbe {
        return json!([apps]);
    }
    json!([
        {"apiGroups": [""], "apiVersions": ["v1"], "operations": ["CREATE", "UPDATE"],
            "resources": ["pods"]},
        apps,
        {"apiGroups": ["batch"], "apiVersions": ["v1"], "operations": ["CREATE", "UPDATE"],
            "resources": ["jobs", "cronjobs"]},
    ])
}

/// One audit-only policy for each rule that admission can check, limited to the
/// namespaces where the repository runs workloads. Empty without workloads.
/// Policies are cluster-scoped, so `prefix` keeps two repositories apart.
pub fn draft(report: &Report, prefix: &str) -> Vec<Draft> {
    // Never a binding with no limit on namespaces.
    if report.namespaces.is_empty() {
        return Vec::new();
    }
    DRAFTED
        .iter()
        .filter_map(|&rule| {
            let (cel, message) = expression(rule)?;
            let name = format!("{prefix}-{}", rule.id());
            let mut flagged: Vec<String> = report
                .findings
                .iter()
                .filter(|f| f.rule == rule)
                .map(|f| f.object.clone())
                .collect();
            flagged.dedup();
            let mut variables = vec![json!({"name": "pod", "expression": POD})];
            if cel.contains("variables.containers") {
                variables.push(json!({"name": "containers", "expression": CONTAINERS}));
            }
            let policy = json!({
                "apiVersion": "admissionregistration.k8s.io/v1",
                "kind": "ValidatingAdmissionPolicy",
                "metadata": {"name": name},
                "spec": {
                    // With `Fail`, an expression that errors refuses the request.
                    "failurePolicy": "Ignore",
                    "matchConstraints": {"resourceRules": resources(rule)},
                    "variables": variables,
                    "validations": [{"expression": cel, "message": message}],
                },
            });
            let binding = json!({
                "apiVersion": "admissionregistration.k8s.io/v1",
                "kind": "ValidatingAdmissionPolicyBinding",
                "metadata": {"name": name},
                "spec": {
                    "policyName": name,
                    "validationActions": ["Audit"],
                    "matchResources": {"namespaceSelector": {"matchExpressions": [{
                        "key": "kubernetes.io/metadata.name",
                        "operator": "In",
                        "values": report.namespaces,
                    }]}},
                },
            });
            Some(Draft {
                rule,
                name,
                flagged,
                policy,
                binding,
            })
        })
        .collect()
}

impl Draft {
    /// The policy and its binding, with the flagged objects as comments.
    pub fn yaml(&self) -> Result<String, serde_norway::Error> {
        let mut out = format!(
            "# {}: would flag {} object(s) of the repository.\n",
            self.rule.id(),
            self.flagged.len()
        );
        for object in self.flagged.iter().take(LISTED) {
            out.push_str(&format!("#   {object}\n"));
        }
        if self.flagged.len() > LISTED {
            out.push_str(&format!("#   and {} more\n", self.flagged.len() - LISTED));
        }
        out.push_str(&serde_norway::to_string(&self.policy)?);
        out.push_str("---\n");
        out.push_str(&serde_norway::to_string(&self.binding)?);
        Ok(out)
    }
}
