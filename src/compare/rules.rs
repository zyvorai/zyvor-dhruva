// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! The fixed rules that judge a difference, and say which values may be shown.

use serde_json::Value;

use super::{EnvNames, Verdict};
use crate::diff::Segment;

use Verdict::{Accidental, Intended, Unclear};

type Judgement = (Verdict, &'static str);

fn keys(at: &[Segment]) -> Vec<&str> {
    at.iter()
        .filter_map(|s| match s {
            Segment::Key(k) => Some(k.as_str()),
            _ => None,
        })
        .collect()
}

fn probe(key: &str) -> bool {
    matches!(key, "livenessProbe" | "readinessProbe" | "startupProbe")
}

fn security(key: &str) -> bool {
    matches!(
        key,
        "securityContext"
            | "hostNetwork"
            | "hostPID"
            | "hostIPC"
            | "hostPath"
            | "privileged"
            | "serviceAccountName"
            | "automountServiceAccountToken"
    )
}

fn replicas(key: &str) -> bool {
    matches!(key, "replicas" | "minReplicas" | "maxReplicas")
}

fn sizing(keys: &[&str]) -> bool {
    keys.iter()
        .any(|k| matches!(*k, "resources" | "instancetype" | "averageUtilization"))
        || keys.last().is_some_and(|k| {
            matches!(
                *k,
                "cores" | "sockets" | "threads" | "memory" | "guest" | "storage"
            )
        })
}

fn placement(key: &str) -> bool {
    matches!(
        key,
        "nodeSelector"
            | "tolerations"
            | "affinity"
            | "topologySpreadConstraints"
            | "priorityClassName"
            | "storageClassName"
    )
}

fn port(key: &str) -> bool {
    matches!(key, "port" | "targetPort" | "containerPort" | "protocol")
}

/// Lists whose absence is as telling as that of one of their items.
fn wiring(key: &str) -> bool {
    matches!(
        key,
        "env" | "envFrom" | "volumes" | "volumeMounts" | "ports" | "containers" | "initContainers"
    )
}

/// A ConfigMap entry or the value of an environment variable.
fn setting(kind: &str, keys: &[&str]) -> bool {
    (kind == "ConfigMap" && matches!(keys.first(), Some(&("data" | "binaryData"))))
        || (keys.contains(&"env") && keys.last() == Some(&"value"))
}

/// Labels and annotations, at the top or in a template.
fn metadata(keys: &[&str]) -> bool {
    keys.contains(&"metadata")
}

fn switch(value: &Value) -> bool {
    value.is_boolean()
        || value.as_str().is_some_and(|s| {
            ["true", "false", "on", "off", "yes", "no"]
                .iter()
                .any(|w| s.eq_ignore_ascii_case(w))
        })
}

/// Repository and tag or digest.
fn image(text: &str) -> (&str, Option<&str>) {
    if let Some((repository, digest)) = text.split_once('@') {
        return (image(repository).0, Some(digest));
    }
    match text.rsplit_once(':') {
        // Not the port of a registry.
        Some((repository, tag)) if !tag.contains('/') => (repository, Some(tag)),
        _ => (text, None),
    }
}

/// The repository without its registry.
fn path_of(repository: &str) -> &str {
    match repository.split_once('/') {
        Some((host, path)) if host.contains(['.', ':']) || host == "localhost" => path,
        _ => repository,
    }
}

fn images(a: &str, b: &str) -> Judgement {
    let ((a, a_tag), (b, b_tag)) = (image(a), image(b));
    if a != b {
        return if path_of(a) == path_of(b) {
            (Unclear, "the same image from another registry")
        } else {
            (Accidental, "different images")
        };
    }
    let floating = |tag: Option<&str>| tag.is_none_or(|t| t == "latest");
    if floating(a_tag) || floating(b_tag) {
        (Accidental, "one side runs an image that is not pinned")
    } else {
        (Intended, "a different version of the same image")
    }
}

/// An object that only one environment has.
pub(super) fn lone_object(kind: &str, second: bool) -> Judgement {
    let optional = matches!(
        kind,
        "HorizontalPodAutoscaler"
            | "Ingress"
            | "Namespace"
            | "ResourceQuota"
            | "LimitRange"
            | "ServiceMonitor"
            | "PrometheusRule"
            | "Certificate"
    );
    match (optional, second) {
        (true, false) => (Unclear, "only in the first; often differs by environment"),
        (true, true) => (Unclear, "only in the second; often differs by environment"),
        (false, false) => (Accidental, "missing from the second environment"),
        (false, true) => (Accidental, "missing from the first environment"),
    }
}

/// A field that only one environment has.
fn lone_field(kind: &str, at: &[Segment], keys: &[&str]) -> Judgement {
    let last = keys.last().copied().unwrap_or("");
    let any = |f: fn(&str) -> bool| keys.iter().any(|k| f(k));
    if any(probe) {
        (Accidental, "a health check that only one environment has")
    } else if any(security) {
        (
            Accidental,
            "a security setting that only one environment has",
        )
    } else if keys.contains(&"resources") {
        (
            Accidental,
            "a request or limit that only one environment has",
        )
    } else if replicas(last) {
        (Intended, "scale differs")
    } else if any(placement) {
        (Unclear, "placement or storage class differs")
    } else if setting(kind, keys) || matches!(at.last(), Some(Segment::Item(_))) || wiring(last) {
        (Accidental, "present in only one environment")
    } else {
        (Unclear, "set in only one environment")
    }
}

/// One field that differs. `a` and `b` are not both `None`.
pub(super) fn field(
    kind: &str,
    at: &[Segment],
    a: Option<&Value>,
    b: Option<&Value>,
    names: (&EnvNames, &EnvNames),
) -> Judgement {
    let keys = keys(at);
    let last = keys.last().copied().unwrap_or("");

    if let (Some(Value::String(x)), Some(Value::String(y))) = (a, b) {
        if names.0.mask(x) == names.1.mask(y) {
            return (Intended, "differs only by the environment's name");
        }
    }
    if kind == "Secret" && matches!(keys.first(), Some(&("data" | "stringData"))) {
        return match (a, b) {
            (Some(_), Some(_)) => (Intended, "secret values normally differ"),
            _ => (Accidental, "a Secret key that only one environment has"),
        };
    }
    if metadata(&keys) {
        return (Unclear, "labels or annotations differ");
    }
    let (Some(a), Some(b)) = (a, b) else {
        return lone_field(kind, at, &keys);
    };

    let any = |f: fn(&str) -> bool| keys.iter().any(|k| f(k));
    if any(security) {
        (Accidental, "a security setting differs")
    } else if last == "apiVersion" {
        (Accidental, "different API versions")
    } else if keys.contains(&"selector") {
        (Accidental, "a selector differs")
    } else if last == "image" {
        match (a.as_str(), b.as_str()) {
            (Some(a), Some(b)) => images(a, b),
            _ => (Unclear, "different images"),
        }
    } else if replicas(last) {
        if a.as_u64() == Some(0) || b.as_u64() == Some(0) {
            (Unclear, "scaled to nothing on one side")
        } else {
            (Intended, "scale differs")
        }
    } else if any(probe) {
        (Unclear, "a health check is tuned differently")
    } else if setting(kind, &keys) {
        if switch(a) || switch(b) {
            (Unclear, "a switch is set differently")
        } else {
            (Intended, "configuration values normally differ")
        }
    } else if sizing(&keys) {
        (Intended, "sizing differs")
    } else if matches!(last, "host" | "hostname") || keys.contains(&"hosts") {
        (Intended, "host names normally differ")
    } else if port(last) {
        (Accidental, "a port or protocol differs")
    } else {
        (Unclear, "no rule covers this field")
    }
}

/// A short plain word: a quantity, a host name or an image reference.
fn plain(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 256
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || ".-_/:@*+".contains(c))
}

fn security_flag(key: &str) -> bool {
    matches!(
        key,
        "privileged"
            | "hostNetwork"
            | "hostPID"
            | "hostIPC"
            | "runAsNonRoot"
            | "runAsUser"
            | "runAsGroup"
            | "readOnlyRootFilesystem"
            | "allowPrivilegeEscalation"
            | "automountServiceAccountToken"
    )
}

/// The value, only for fields that do not hold secrets. Anything else is left
/// out, so that a field the rules do not know is never printed.
pub(super) fn shown(kind: &str, at: &[Segment], value: &Value) -> Option<String> {
    let keys = keys(at);
    let last = keys.last().copied().unwrap_or("");
    if kind == "Secret" || keys.iter().any(|k| matches!(*k, "data" | "stringData")) {
        return None;
    }
    // Free text under keys a repository's author chose.
    if setting(kind, &keys) || metadata(&keys) {
        return None;
    }
    let harmless = replicas(last) || sizing(&keys) || port(last) || security_flag(last);
    match value {
        Value::Number(n) if harmless => Some(n.to_string()),
        Value::Bool(b) if harmless => Some(b.to_string()),
        Value::String(s) if plain(s) => {
            // `user:password@registry` is not an image reference to repeat.
            let reference = last == "image"
                && s.split_once('@')
                    .is_none_or(|(_, digest)| digest.starts_with("sha256:"));
            let named = matches!(last, "host" | "apiVersion") && !s.contains('@');
            (harmless || reference || named).then(|| s.clone())
        }
        _ => None,
    }
}
