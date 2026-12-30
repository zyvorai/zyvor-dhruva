// Copyright 2026 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::Duration;

use serde_json::{json, Value};

use super::*;
use crate::engine::Action;

/// Stores objects as a server would: a UID, and a generation that rises when
/// something changes.
#[derive(Default)]
struct Fake(Mutex<BTreeMap<String, Value>>);

impl Fake {
    fn names(&self) -> Vec<String> {
        self.0.lock().unwrap().keys().cloned().collect()
    }

    fn edit(&self, name: &str, pointer: &str, value: Value) {
        let mut all = self.0.lock().unwrap();
        let object = all.get_mut(name).unwrap();
        *object.pointer_mut(pointer).unwrap() = value;
    }
}

impl Cluster for Fake {
    async fn get(&self, object: &ObjectRef) -> Result<Option<Value>, ClusterError> {
        Ok(self.0.lock().unwrap().get(&object.to_string()).cloned())
    }

    async fn apply(&self, object: &Value, dry_run: bool) -> Result<Value, ClusterError> {
        let name = ObjectRef::of(object).unwrap().to_string();
        let mut all = self.0.lock().unwrap();
        let mut stored = object.clone();
        stored["metadata"]["uid"] = all
            .get(&name)
            .map_or_else(|| json!(name), |o| o["metadata"]["uid"].clone());
        if !dry_run {
            all.insert(name, stored.clone());
        }
        Ok(stored)
    }

    async fn delete(&self, object: &ObjectRef) -> Result<(), ClusterError> {
        self.0.lock().unwrap().remove(&object.to_string());
        Ok(())
    }
}

impl Exclusive for Fake {
    async fn create(&self, object: &Value) -> Result<bool, ClusterError> {
        let name = ObjectRef::of(object).unwrap().to_string();
        let mut all = self.0.lock().unwrap();
        if all.contains_key(&name) {
            return Ok(false);
        }
        let mut stored = object.clone();
        stored["metadata"]["resourceVersion"] = json!(1);
        all.insert(name, stored);
        Ok(true)
    }

    async fn replace(&self, object: &Value) -> Result<bool, ClusterError> {
        let name = ObjectRef::of(object).unwrap().to_string();
        let mut all = self.0.lock().unwrap();
        let version = |o: &Value| o["metadata"]["resourceVersion"].as_u64().unwrap();
        match all.get(&name) {
            Some(old) if version(old) == version(object) => {
                let mut stored = object.clone();
                stored["metadata"]["resourceVersion"] = json!(version(object) + 1);
                all.insert(name, stored);
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}

struct Instant;

impl Clock for Instant {
    fn now(&self) -> Duration {
        Duration::ZERO
    }

    async fn sleep(&self, _: Duration) {
        std::future::pending().await
    }
}

fn config(name: &str, value: &str) -> String {
    format!("apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: {name}\ndata:\n  v: '{value}'\n")
}

fn deployment(yaml: &str) -> Deployment<'_> {
    Deployment {
        app: "shop",
        revision: Revision::parse(&"ab".repeat(20)).unwrap(),
        yaml,
        plan_options: PlanOptions::default(),
        policy: Policy::new(["default"]),
    }
}

async fn run(cluster: &Fake, yaml: &str, digest: Option<&str>) -> Result<Record, FlowError> {
    run_with(cluster, yaml, digest, false).await
}

async fn run_with(
    cluster: &Fake,
    yaml: &str,
    digest: Option<&str>,
    resume: bool,
) -> Result<Record, FlowError> {
    run_full(cluster, yaml, digest, resume, &[]).await
}

async fn run_accepting(cluster: &Fake, yaml: &str, accept: &[String]) -> Result<Record, FlowError> {
    run_full(cluster, yaml, None, false, accept).await
}

async fn run_full(
    cluster: &Fake,
    yaml: &str,
    digest: Option<&str>,
    resume: bool,
    accept_data_loss: &[String],
) -> Result<Record, FlowError> {
    let key = DigestKey::new(&[7; 32]).unwrap();
    let history = History::new(cluster, "default");
    let deployment = deployment(yaml);
    let state = history.load("shop").await.unwrap();
    let approved = plan(cluster, &deployment, &state).await?.digest(&key);
    let approval = Approval {
        digest: digest.unwrap_or(&approved),
        key: &key,
        resume,
        accept_data_loss,
    };
    apply(
        cluster,
        &Instant,
        &history,
        &deployment,
        approval,
        Options::default(),
        &CancelToken::new(),
    )
    .await
}

#[tokio::test]
async fn an_unapproved_plan_changes_nothing() {
    let cluster = Fake::default();
    let result = run(&cluster, &config("a", "1"), Some("nope")).await;
    assert!(matches!(result, Err(FlowError::NotApproved { .. })));
    // Only the freed lock is there.
    assert_eq!(cluster.names(), ["Lease/default/zyvor-dhruva.shop"]);
}

#[tokio::test]
async fn an_edit_after_the_preview_needs_a_new_approval() {
    let cluster = Fake::default();
    let yaml = config("a", "1");
    run(&cluster, &yaml, None).await.unwrap();

    let key = DigestKey::new(&[7; 32]).unwrap();
    let history = History::new(&cluster, "default");
    let state = history.load("shop").await.unwrap();
    let approved = plan(&cluster, &deployment(&yaml), &state)
        .await
        .unwrap()
        .digest(&key);
    cluster.edit("ConfigMap/default/a", "/data/v", json!("by hand"));
    let result = run(&cluster, &yaml, Some(&approved)).await;
    assert!(matches!(result, Err(FlowError::NotApproved { .. })));
}

#[tokio::test]
async fn what_leaves_git_is_pruned_and_history_is_kept() {
    let cluster = Fake::default();
    let both = format!("{}---\n{}", config("a", "1"), config("b", "1"));
    run(&cluster, &both, None).await.unwrap();
    let record = run(&cluster, &config("a", "2"), None).await.unwrap();
    assert_eq!(record.status, Status::Succeeded);
    assert!(record.results.iter().any(|r| r.action == Action::Pruned));
    assert!(!cluster.names().contains(&"ConfigMap/default/b".to_string()));

    let state = History::new(&cluster, "default")
        .load("shop")
        .await
        .unwrap();
    assert_eq!(tracked(&state).len(), 1);
    assert_eq!(state.history.len(), 2);
    assert_eq!(state.record, Some(record));
}

#[tokio::test]
async fn kinds_outside_the_policy_are_refused() {
    let cluster = Fake::default();
    let yaml =
        "apiVersion: rbac.authorization.k8s.io/v1\nkind: ClusterRole\nmetadata:\n  name: x\n";
    let result = run(&cluster, yaml, None).await;
    assert!(matches!(result, Err(FlowError::Policy(_))));
}

#[tokio::test]
async fn names_that_could_share_a_history_are_refused() {
    let cluster = Fake::default();
    let history = History::new(&cluster, "default");
    for bad in ["my_app", "My-App", "a/b", "-a", ""] {
        assert!(history.load(bad).await.is_err(), "{bad}");
    }
    assert!(history.load("my-app").await.is_ok());
}

#[tokio::test]
async fn a_held_application_is_left_alone_until_resumed() {
    let cluster = Fake::default();
    let lease = History::new(&cluster, "default").lease("shop").unwrap();
    let other = Lock::acquire(&cluster, lease.clone(), false).await.unwrap();
    let yaml = config("a", "1");

    let result = run(&cluster, &yaml, None).await;
    assert!(matches!(result, Err(FlowError::Locked { .. })));
    assert!(!cluster.names().contains(&"ConfigMap/default/a".to_string()));

    run_with(&cluster, &yaml, None, true).await.unwrap();
    // The run that lost the lock must not free its successor's.
    let next = Lock::acquire(&cluster, lease.clone(), false).await.unwrap();
    other.release().await.unwrap();
    assert!(Lock::acquire(&cluster, lease.clone(), false).await.is_err());
    next.release().await.unwrap();
    assert!(Lock::acquire(&cluster, lease, false).await.is_ok());
}

#[tokio::test]
async fn a_refused_apply_frees_the_lock() {
    let cluster = Fake::default();
    let yaml = config("a", "1");
    assert!(run(&cluster, &yaml, Some("nope")).await.is_err());
    run(&cluster, &yaml, None).await.unwrap();
}

#[tokio::test]
async fn data_is_not_destroyed_without_being_named() {
    let cluster = Fake::default();
    let claim = "apiVersion: v1\nkind: PersistentVolumeClaim\nmetadata:\n  name: db\n  \
                 annotations: {dhruva.zyvor.dev/prune: allow}\n";
    let both = format!("{claim}---\n{}", config("a", "1"));
    run(&cluster, &both, None).await.unwrap();
    let rest = config("a", "1");

    let refused = run(&cluster, &rest, None).await;
    let Err(FlowError::DataLoss { objects }) = refused else {
        panic!("{refused:?}")
    };
    assert_eq!(objects, ["PersistentVolumeClaim/default/db"]);
    assert!(cluster
        .names()
        .contains(&"PersistentVolumeClaim/default/db".to_string()));

    let done = run_accepting(&cluster, &rest, &objects).await.unwrap();
    assert_eq!(done.status, Status::Succeeded);
    assert!(!cluster
        .names()
        .contains(&"PersistentVolumeClaim/default/db".to_string()));
}

#[tokio::test]
async fn history_keeps_times_and_reads_entries_without_them() {
    use base64::Engine as _;

    let cluster = Fake::default();
    run(&cluster, &config("a", "1"), None).await.unwrap();
    let history = History::new(&cluster, "default");
    let entry = history.load("shop").await.unwrap().history.remove(0);
    assert!(entry.started.is_some() && entry.started <= entry.finished);

    let old = json!({"version": 1, "app": "shop", "record": null, "last": [],
        "history": [["c", "succeeded", null]]});
    let data = base64::engine::general_purpose::STANDARD.encode(old.to_string());
    cluster.edit(
        "Secret/default/zyvor-dhruva.shop",
        "/data/state.json",
        json!(data),
    );
    let entry = history.load("shop").await.unwrap().history.remove(0);
    assert_eq!((entry.started, entry.finished), (None, None));
}
