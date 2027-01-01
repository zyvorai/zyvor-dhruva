// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

use std::collections::HashMap;

use base64::Engine as _;
use serde_json::{json, Value};

use super::*;

/// Holds objects by name and refuses every write.
#[derive(Default)]
struct Fake(HashMap<String, Value>, Vec<String>);

impl Fake {
    fn with(mut self, object: Value) -> Self {
        let name = ObjectRef::of(&object).unwrap().to_string();
        self.0.insert(name, object);
        self
    }

    /// The history Secret of application `shop`, naming these objects.
    fn history(self, record: Value, last: Vec<Value>) -> Self {
        let state = json!({"version": 1, "app": "shop", "record": record, "last": last,
            "history": []});
        let data = base64::engine::general_purpose::STANDARD.encode(state.to_string());
        self.with(json!({"apiVersion": "v1", "kind": "Secret",
            "metadata": {"name": "zyvor-dhruva.shop", "namespace": "gitops"},
            "data": {"state.json": data}}))
    }

    async fn examine(&self, extra: &[ObjectRef]) -> Report {
        let history = History::new(self, "gitops");
        examine(self, &history, "shop", extra).await.unwrap()
    }
}

impl Cluster for Fake {
    async fn get(&self, object: &ObjectRef) -> Result<Option<Value>, ClusterError> {
        if self.1.contains(&object.name) {
            return Err(ClusterError("boom\u{1b}[2J".into()));
        }
        Ok(self.0.get(&object.to_string()).cloned())
    }

    async fn apply(&self, _: &Value, _: bool) -> Result<Value, ClusterError> {
        panic!("the doctor must not apply")
    }

    async fn delete(&self, _: &ObjectRef) -> Result<(), ClusterError> {
        panic!("the doctor must not delete")
    }
}

fn record(status: &str, error: Value, pruned: &[[&str; 4]]) -> Value {
    let results: Vec<Value> = pruned
        .iter()
        .map(|o| {
            json!({"object": o, "action": "pruned", "healthy": false, "restart": false,
                "message": null})
        })
        .collect();
    json!({"commit": "a1".repeat(20), "status": status, "error": error,
        "results": results, "applied": []})
}

fn object(kind: &str, name: &str) -> Value {
    let api = if kind == "Job" { "batch/v1" } else { "v1" };
    json!({"apiVersion": api, "kind": kind, "metadata": {"name": name, "namespace": "ns"}})
}

fn named(kind: &str, name: &str) -> ObjectRef {
    ObjectRef::of(&object(kind, name)).unwrap()
}

fn causes(report: &Report) -> Vec<&str> {
    report.findings.iter().map(|f| f.cause).collect()
}

#[tokio::test]
async fn a_pruned_object_held_by_finalizers_is_explained() {
    let mut claim = object("PersistentVolumeClaim", "data");
    claim["metadata"]["deletionTimestamp"] = json!("2026-01-01T00:00:00Z");
    claim["metadata"]["finalizers"] =
        json!(["kubernetes.io/pvc-protection", "example.dev/cleanup"]);
    let pruned = ["v1", "PersistentVolumeClaim", "ns", "data"];
    let fake = Fake::default()
        .with(claim)
        .history(record("succeeded", Value::Null, &[pruned]), Vec::new());
    let report = fake.examine(&[]).await;
    assert_eq!(report.findings.len(), 2, "{report:?}");
    assert!(report.findings[0].cause.contains("Pod uses it"));
    assert!(report.findings[1].cause.contains("unknown"));
    assert_eq!(report.findings[1].quoted[1].text, "example.dev/cleanup");
    assert!(!report.clear());
}

#[test]
fn no_advice_is_to_remove_a_finalizer() {
    for name in [
        "kubernetes.io/pvc-protection",
        "kubernetes.io/pv-protection",
        "foregroundDeletion",
        "orphan",
        "customresourcecleanup.apiextensions.k8s.io",
        "service.kubernetes.io/load-balancer-cleanup",
        "resources-finalizer.argocd.argoproj.io",
        "kubevirt.io/virtualMachineControllerFinalize",
        "other",
    ] {
        let (cause, next) = finalizer(name);
        let text = format!("{cause} {next}").to_lowercase();
        for bad in ["remove the finalizer", "patch", "--force", "edit the"] {
            assert!(!text.contains(bad), "{name}: {text}");
        }
    }
}

#[tokio::test]
async fn a_stuck_namespace_quotes_what_is_left() {
    let namespace = json!({"apiVersion": "v1", "kind": "Namespace",
        "metadata": {"name": "old", "deletionTimestamp": "2026-01-01T00:00:00Z"},
        "spec": {"finalizers": ["kubernetes"]},
        "status": {"conditions": [
            {"type": "NamespaceContentRemaining", "status": "True",
             "message": "pods has 1 resource instances"},
            {"type": "NamespaceDeletionDiscoveryFailure", "status": "False"}]}});
    let extra = ObjectRef::of(&namespace).unwrap();
    let report = Fake::default().with(namespace).examine(&[extra]).await;
    assert!(!report.known);
    assert_eq!(report.findings.len(), 1);
    assert_eq!(report.findings[0].quoted.len(), 2);
    assert_eq!(
        report.findings[0].quoted[1].text,
        "pods has 1 resource instances"
    );
}

#[tokio::test]
async fn jobs_say_why_they_do_not_finish() {
    let mut failed = object("Job", "failed");
    failed["status"] = json!({"conditions": [{"type": "Failed", "status": "True",
        "reason": "BackoffLimitExceeded", "message": "too many"}]});
    let mut suspended = object("Job", "suspended");
    suspended["spec"] = json!({"suspend": true});
    let idle = object("Job", "idle");
    let mut pending = object("Job", "pending");
    pending["status"] = json!({"active": 1, "ready": 0});
    let mut done = object("Job", "done");
    done["status"] = json!({"conditions": [{"type": "Complete", "status": "True"}]});
    done["metadata"]["annotations"] = json!({"helm.sh/hook": "pre-install"});
    let names = ["failed", "suspended", "idle", "pending", "done"];
    let fake = [failed, suspended, idle, pending, done]
        .into_iter()
        .fold(Fake::default(), Fake::with);
    let report = fake.examine(&names.map(|n| named("Job", n))).await;
    let found = causes(&report);
    for (cause, words) in found.iter().zip([
        "more often",
        "suspended",
        "no Pod",
        "not ready",
        "marked as a hook",
    ]) {
        assert!(cause.contains(words), "{found:?}");
    }
    assert_eq!(found.len(), 5);
    assert_eq!(report.findings[4].severity, Severity::Note);
}

#[tokio::test]
async fn the_deployment_is_explained_and_its_lock_shown() {
    let lease = json!({"apiVersion": "coordination.k8s.io/v1", "kind": "Lease",
        "metadata": {"name": "zyvor-dhruva.shop", "namespace": "gitops"},
        "spec": {"holderIdentity": "runner pid 1"}});
    let fake = Fake::default()
        .with(lease)
        .history(record("running", Value::Null, &[]), Vec::new());
    let report = fake.examine(&[]).await;
    assert!(causes(&report)[0].contains("holds the lock"));
    assert_eq!(report.findings[0].quoted[0].text, "runner pid 1");

    for (status, error, words) in [
        ("running", Value::Null, "never recorded an end"),
        (
            "failed",
            json!("Job/ns/a: failed calling webhook \"x\""),
            "did not answer",
        ),
        ("failed", json!("Job/ns/a: something new"), "unknown"),
        ("cancelled", Value::Null, "stopped before"),
    ] {
        let fake = Fake::default().history(record(status, error, &[]), Vec::new());
        let report = fake.examine(&[]).await;
        assert!(causes(&report)[0].contains(words), "{report:?}");
    }
    let fake = Fake::default().history(record("succeeded", Value::Null, &[]), Vec::new());
    assert!(fake.examine(&[]).await.clear());
}

#[tokio::test]
async fn quotes_hold_no_secrets_or_control_characters() {
    let secret = json!({"apiVersion": "v1", "kind": "Secret",
        "metadata": {"name": "s", "namespace": "ns"}, "stringData": {"p": "hunter2-password"}});
    let mut job = object("Job", "j");
    let long = "x".repeat(MAX_QUOTE);
    job["status"] = json!({"conditions": [{"type": "Failed", "status": "True",
        "message": format!("\u{1b}[31m\u{202e} got hunter2-password {long}")}]});
    let mut fake = Fake::default()
        .with(job)
        .history(record("succeeded", Value::Null, &[]), vec![secret]);
    fake.1.push("broken".into());
    let report = fake
        .examine(&[named("Job", "j"), named("Job", "broken")])
        .await;
    let text = &report.findings[0].quoted[0].text;
    assert!(text.contains("[redacted]"), "{text}");
    assert!(!text.contains("hunter2"));
    assert!(!text.contains('\u{1b}') && !text.contains('\u{202e}'));
    assert!(text.ends_with("[cut short]"));
    assert_eq!(report.unchecked.len(), 1);
    assert!(!report.unchecked[0].1.contains('\u{1b}'));
    assert!(!report.to_json().to_string().contains("hunter2"));
}

#[test]
fn objects_are_read_from_words() {
    let found = parse_object("apps/v1 Deployment shop/web").unwrap();
    assert_eq!(found.to_string(), "Deployment/shop/web");
    assert_eq!(parse_object("v1 Namespace old").unwrap().namespace, "");
    for bad in [
        "",
        "v1 Namespace",
        "v1 Pod a/b/c",
        "v1 Pod a b",
        "v1 Pod a/",
    ] {
        assert!(parse_object(bad).is_none(), "{bad}");
    }
}
