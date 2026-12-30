// Copyright 2026 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! Kubernetes APIs that are removed or deprecated. Checked on 2026-12-30.
//!
//! Removal releases and replacements are those of the official guide,
//! <https://kubernetes.io/docs/reference/using-api/deprecation-guide/>.
//! Deprecation releases are the `APILifecycleDeprecated` values in the
//! Kubernetes API source (`k8s.io/api`, `apiextensions-apiserver`,
//! `kube-aggregator`). `v1` Endpoints is from
//! <https://kubernetes.io/blog/2025/04/24/endpoints-deprecation/>.
//!
//! An entry without a removal release is one the guide does not list as
//! removed, even where the API source plans a removal.

/// A release of Kubernetes 1, by its minor number.
pub(super) type Minor = u32;

pub(super) struct Api {
    pub api_version: &'static str,
    pub kinds: &'static [&'static str],
    pub deprecated: Minor,
    pub removed: Option<Minor>,
    /// `apiVersion`, `Kind` if it differs, and the release it is available from.
    pub replacement: Option<(&'static str, Option<&'static str>, Minor)>,
    /// What to change besides `apiVersion`, from the guide.
    pub note: &'static str,
}

#[allow(clippy::too_many_arguments)]
const fn gone(
    api_version: &'static str,
    kinds: &'static [&'static str],
    deprecated: Minor,
    removed: Minor,
    to: &'static str,
    since: Minor,
    note: &'static str,
) -> Api {
    Api {
        api_version,
        kinds,
        deprecated,
        removed: Some(removed),
        replacement: Some((to, None, since)),
        note,
    }
}

const fn old(
    api_version: &'static str,
    kinds: &'static [&'static str],
    deprecated: Minor,
    to: Option<(&'static str, Option<&'static str>, Minor)>,
) -> Api {
    Api {
        api_version,
        kinds,
        deprecated,
        removed: None,
        replacement: to,
        note: "",
    }
}

const FLOW: &[&str] = &["FlowSchema", "PriorityLevelConfiguration"];
const WEBHOOKS: &[&str] = &[
    "MutatingWebhookConfiguration",
    "ValidatingWebhookConfiguration",
];
const RBAC: &[&str] = &["ClusterRole", "ClusterRoleBinding", "Role", "RoleBinding"];
const SELECTOR: &str = "spec.selector is required and cannot be changed later";
const HPA: &str = "targetAverageUtilization is now target.averageUtilization with \
                   target.type Utilization";
const INGRESS: &str = "backend fields are renamed (service.name, service.port), \
                       spec.backend is spec.defaultBackend and pathType is required";

#[rustfmt::skip]
pub(super) const APIS: &[Api] = &[
    // 1.16
    gone("extensions/v1beta1", &["NetworkPolicy"], 9, 16, "networking.k8s.io/v1", 8, ""),
    gone("extensions/v1beta1", &["DaemonSet"], 8, 16, "apps/v1", 9, SELECTOR),
    gone("apps/v1beta2", &["DaemonSet"], 9, 16, "apps/v1", 9, SELECTOR),
    gone("extensions/v1beta1", &["Deployment"], 8, 16, "apps/v1", 9, SELECTOR),
    gone("apps/v1beta1", &["Deployment"], 8, 16, "apps/v1", 9, SELECTOR),
    gone("apps/v1beta2", &["Deployment"], 9, 16, "apps/v1", 9, SELECTOR),
    gone("apps/v1beta1", &["StatefulSet"], 8, 16, "apps/v1", 9, SELECTOR),
    gone("apps/v1beta2", &["StatefulSet"], 9, 16, "apps/v1", 9, SELECTOR),
    gone("extensions/v1beta1", &["ReplicaSet"], 8, 16, "apps/v1", 9, SELECTOR),
    gone("apps/v1beta1", &["ReplicaSet"], 8, 16, "apps/v1", 9, SELECTOR),
    gone("apps/v1beta2", &["ReplicaSet"], 9, 16, "apps/v1", 9, SELECTOR),
    gone("extensions/v1beta1", &["PodSecurityPolicy"], 11, 16, "policy/v1beta1", 10, ""),
    // 1.22
    gone("admissionregistration.k8s.io/v1beta1", WEBHOOKS, 16, 22,
        "admissionregistration.k8s.io/v1", 16,
        "sideEffects and admissionReviewVersions are required and several defaults changed"),
    gone("apiextensions.k8s.io/v1beta1", &["CustomResourceDefinition"], 16, 22,
        "apiextensions.k8s.io/v1", 16,
        "every version needs a structural schema; scope must be given"),
    gone("apiregistration.k8s.io/v1beta1", &["APIService"], 19, 22,
        "apiregistration.k8s.io/v1", 10, ""),
    gone("authentication.k8s.io/v1beta1", &["TokenReview"], 19, 22,
        "authentication.k8s.io/v1", 6, ""),
    gone("authorization.k8s.io/v1beta1",
        &["LocalSubjectAccessReview", "SelfSubjectAccessReview", "SubjectAccessReview",
          "SelfSubjectRulesReview"],
        19, 22, "authorization.k8s.io/v1", 6, "spec.group is now spec.groups"),
    gone("certificates.k8s.io/v1beta1", &["CertificateSigningRequest"], 19, 22,
        "certificates.k8s.io/v1", 19, "spec.signerName and spec.usages are required"),
    gone("coordination.k8s.io/v1beta1", &["Lease"], 19, 22, "coordination.k8s.io/v1", 14, ""),
    gone("extensions/v1beta1", &["Ingress"], 14, 22, "networking.k8s.io/v1", 19, INGRESS),
    gone("networking.k8s.io/v1beta1", &["Ingress"], 19, 22, "networking.k8s.io/v1", 19, INGRESS),
    gone("networking.k8s.io/v1beta1", &["IngressClass"], 19, 22, "networking.k8s.io/v1", 19, ""),
    gone("rbac.authorization.k8s.io/v1beta1", RBAC, 17, 22,
        "rbac.authorization.k8s.io/v1", 8, ""),
    gone("scheduling.k8s.io/v1beta1", &["PriorityClass"], 14, 22, "scheduling.k8s.io/v1", 14, ""),
    gone("storage.k8s.io/v1beta1", &["CSIDriver"], 19, 22, "storage.k8s.io/v1", 19, ""),
    gone("storage.k8s.io/v1beta1", &["CSINode"], 17, 22, "storage.k8s.io/v1", 17, ""),
    gone("storage.k8s.io/v1beta1", &["StorageClass"], 19, 22, "storage.k8s.io/v1", 6, ""),
    gone("storage.k8s.io/v1beta1", &["VolumeAttachment"], 19, 22, "storage.k8s.io/v1", 13, ""),
    // 1.25
    gone("batch/v1beta1", &["CronJob"], 21, 25, "batch/v1", 21, ""),
    gone("discovery.k8s.io/v1beta1", &["EndpointSlice"], 21, 25, "discovery.k8s.io/v1", 21,
        "endpoint topology is replaced by nodeName and zone"),
    gone("events.k8s.io/v1beta1", &["Event"], 22, 25, "events.k8s.io/v1", 19,
        "several fields are renamed or newly required"),
    gone("autoscaling/v2beta1", &["HorizontalPodAutoscaler"], 22, 25, "autoscaling/v2", 23, HPA),
    gone("policy/v1beta1", &["PodDisruptionBudget"], 21, 25, "policy/v1", 21,
        "an empty spec.selector ({}) now selects every pod in the namespace, not none"),
    Api {
        api_version: "policy/v1beta1",
        kinds: &["PodSecurityPolicy"],
        deprecated: 21,
        removed: Some(25),
        replacement: None,
        note: "use Pod Security Admission or an admission webhook",
    },
    gone("node.k8s.io/v1beta1", &["RuntimeClass"], 22, 25, "node.k8s.io/v1", 20, ""),
    // 1.26
    gone("flowcontrol.apiserver.k8s.io/v1beta1", FLOW, 23, 26,
        "flowcontrol.apiserver.k8s.io/v1beta2", 23, ""),
    gone("autoscaling/v2beta2", &["HorizontalPodAutoscaler"], 23, 26, "autoscaling/v2", 23, HPA),
    // 1.27
    gone("storage.k8s.io/v1beta1", &["CSIStorageCapacity"], 24, 27, "storage.k8s.io/v1", 24, ""),
    // 1.29
    gone("flowcontrol.apiserver.k8s.io/v1beta2", FLOW, 26, 29,
        "flowcontrol.apiserver.k8s.io/v1", 29,
        "spec.limited.assuredConcurrencyShares is now nominalConcurrencyShares"),
    // 1.32
    gone("flowcontrol.apiserver.k8s.io/v1beta3", FLOW, 29, 32,
        "flowcontrol.apiserver.k8s.io/v1", 29,
        "an explicit nominalConcurrencyShares of 0 is no longer changed to 30"),
    // Deprecated, and not listed as removed by the guide.
    old("v1", &["Endpoints"], 33, Some(("discovery.k8s.io/v1", Some("EndpointSlice"), 21))),
    old("admissionregistration.k8s.io/v1beta1",
        &["ValidatingAdmissionPolicy", "ValidatingAdmissionPolicyBinding"],
        31, Some(("admissionregistration.k8s.io/v1", None, 30))),
    old("admissionregistration.k8s.io/v1beta1",
        &["MutatingAdmissionPolicy", "MutatingAdmissionPolicyBinding"],
        37, Some(("admissionregistration.k8s.io/v1", None, 36))),
    old("networking.k8s.io/v1beta1", &["IPAddress", "ServiceCIDR"],
        34, Some(("networking.k8s.io/v1", None, 33))),
    old("storage.k8s.io/v1beta1", &["VolumeAttributesClass"],
        34, Some(("storage.k8s.io/v1", None, 34))),
    old("resource.k8s.io/v1beta1",
        &["DeviceClass", "ResourceClaim", "ResourceClaimTemplate", "ResourceSlice"],
        35, Some(("resource.k8s.io/v1", None, 34))),
    old("resource.k8s.io/v1beta2",
        &["DeviceClass", "ResourceClaim", "ResourceClaimTemplate", "ResourceSlice"],
        36, Some(("resource.k8s.io/v1", None, 34))),
    old("coordination.k8s.io/v1beta1", &["LeaseCandidate"], 36, None),
    old("certificates.k8s.io/v1beta1", &["ClusterTrustBundle"],
        37, Some(("certificates.k8s.io/v1", None, 37))),
    old("storagemigration.k8s.io/v1beta1", &["StorageVersionMigration"],
        37, Some(("storagemigration.k8s.io/v1", None, 37))),
];

pub(super) fn find(api_version: &str, kind: &str) -> Option<&'static Api> {
    APIS.iter()
        .find(|a| a.api_version == api_version && a.kinds.contains(&kind))
}
