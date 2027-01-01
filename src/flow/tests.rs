// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::Duration;

use serde_json::{json, Value};

use super::*;
use crate::cluster::Evidence;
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

const APP_KEY: &str = crate::engine::APP_KEY;

fn key() -> DigestKey {
    DigestKey::new(&[7; 32]).unwrap()
}

fn commit(c: char) -> Revision {
    Revision::parse(&c.to_string().repeat(40)).unwrap()
}

fn at(c: char, yaml: &str) -> Deployment<'_> {
    Deployment {
        revision: commit(c),
        ..deployment(yaml)
    }
}

fn approval<'a>(digest: &'a str, key: &'a DigestKey, accept: &'a [String]) -> Approval<'a> {
    Approval {
        digest,
        key,
        resume: false,
        accept_data_loss: accept,
    }
}

async fn state(cluster: &Fake) -> State {
    History::new(cluster, "default").load("shop").await.unwrap()
}

/// Plans and applies commit `c`.
async fn release(cluster: &Fake, c: char, yaml: &str) -> Record {
    let key = key();
    let digest = plan(cluster, &at(c, yaml), &state(cluster).await)
        .await
        .unwrap()
        .digest(&key);
    apply(
        cluster,
        &Instant,
        &History::new(cluster, "default"),
        &at(c, yaml),
        approval(&digest, &key, &[]),
        Options::default(),
        &CancelToken::new(),
    )
    .await
    .unwrap()
}

async fn roll_back(
    cluster: &Fake,
    c: char,
    yaml: &str,
    digest: Option<&str>,
    accept: &[String],
) -> Result<Record, FlowError> {
    let key = key();
    let approved = plan(cluster, &at(c, yaml), &state(cluster).await)
        .await?
        .digest(&key);
    rollback(
        cluster,
        &Instant,
        &History::new(cluster, "default"),
        &at(c, yaml),
        approval(digest.unwrap_or(&approved), &key, accept),
        Options::default(),
        &CancelToken::new(),
    )
    .await
}

async fn delete_all(
    cluster: &Fake,
    digest: Option<&str>,
    accept: &[String],
) -> Result<Record, FlowError> {
    let key = key();
    let approved = match digest {
        Some(digest) => digest.to_string(),
        None => removal(cluster, "shop", &state(cluster).await)
            .await?
            .digest(&key),
    };
    remove(
        cluster,
        &Instant,
        &History::new(cluster, "default"),
        "shop",
        approval(&approved, &key, accept),
        Options::default(),
        &CancelToken::new(),
    )
    .await
}

fn has(cluster: &Fake, name: &str) -> bool {
    cluster.names().iter().any(|n| n == name)
}

const A: &str = "ConfigMap/default/a";
const B: &str = "ConfigMap/default/b";

#[tokio::test]
async fn a_rollback_is_a_new_approved_plan() {
    let cluster = Fake::default();
    let old = config("a", "1");
    let new = format!("{}---\n{}", config("a", "2"), config("b", "1"));
    release(&cluster, 'a', &old).await;
    release(&cluster, 'b', &new).await;

    let now = state(&cluster).await;
    assert_eq!(rollback_target(&now, None).unwrap(), commit('a'));
    let preview = rollback_plan(&cluster, &at('a', &old), &now).await.unwrap();
    assert_eq!(preview.deletes().len(), 1);

    let refused = roll_back(&cluster, 'a', &old, Some("nope"), &[]).await;
    assert!(matches!(refused, Err(FlowError::NotApproved { .. })));
    assert!(has(&cluster, B));

    let done = roll_back(&cluster, 'a', &old, None, &[]).await.unwrap();
    assert_eq!(done.status, Status::Succeeded);
    assert!(!has(&cluster, B));
    assert_eq!(
        state(&cluster).await.applied_commit(),
        Some(&*"a".repeat(40))
    );
    // Going back again returns to the newer one.
    let now = state(&cluster).await;
    assert_eq!(rollback_target(&now, None).unwrap(), commit('b'));
}

#[tokio::test]
async fn only_what_was_applied_can_be_rolled_back_to() {
    let cluster = Fake::default();
    let nothing = state(&cluster).await;
    assert!(matches!(
        rollback_target(&nothing, None),
        Err(FlowError::NoEarlier)
    ));
    release(&cluster, 'a', &config("a", "1")).await;
    let failed = release(&cluster, 'f', &failing_job()).await;
    assert_eq!(failed.status, Status::Failed);

    let now = state(&cluster).await;
    for never in ['c', 'f'] {
        let asked = commit(never);
        assert!(matches!(
            rollback_target(&now, Some(asked.as_str())),
            Err(FlowError::NotApplied { .. })
        ));
        let refused = roll_back(&cluster, never, &config("a", "3"), None, &[]).await;
        assert!(matches!(refused, Err(FlowError::NotApplied { .. })));
    }
    // After a failure the way back is the last commit that worked.
    assert_eq!(rollback_target(&now, None).unwrap(), commit('a'));
    // The same commit, rendered differently, is not what was applied.
    let other = config("a", "other");
    let refused = roll_back(&cluster, 'a', &other, None, &[]).await;
    assert!(matches!(refused, Err(FlowError::RendersDifferently { .. })));
    assert_eq!(
        cluster.get(&object(A)).await.unwrap().unwrap()["data"]["v"],
        "1"
    );
}

#[tokio::test]
async fn a_rollback_names_data_it_destroys_and_respects_the_lock() {
    let cluster = Fake::default();
    let old = config("a", "1");
    let new = format!("{}---\n{}", old, claim(true));
    release(&cluster, 'a', &old).await;
    release(&cluster, 'b', &new).await;

    let refused = roll_back(&cluster, 'a', &old, None, &[]).await;
    let Err(FlowError::DataLoss { objects }) = refused else {
        panic!("{refused:?}")
    };
    assert!(has(&cluster, CLAIM));

    let lease = History::new(&cluster, "default").lease("shop").unwrap();
    let other = Lock::acquire(&cluster, lease, false).await.unwrap();
    let refused = roll_back(&cluster, 'a', &old, None, &objects).await;
    assert!(matches!(refused, Err(FlowError::Locked { .. })));
    other.release().await.unwrap();

    roll_back(&cluster, 'a', &old, None, &objects)
        .await
        .unwrap();
    assert!(!has(&cluster, CLAIM));
}

const CLAIM: &str = "PersistentVolumeClaim/default/db";

fn claim(allow: bool) -> String {
    let rule = if allow {
        "  annotations: {dhruva.zyvor.dev/prune: allow}\n"
    } else {
        ""
    };
    format!("apiVersion: v1\nkind: PersistentVolumeClaim\nmetadata:\n  name: db\n{rule}")
}

fn failing_job() -> String {
    "apiVersion: batch/v1\nkind: Job\nmetadata:\n  name: migrate\nspec:\n  selector:\n    \
     matchLabels: {job: migrate}\nstatus:\n  conditions:\n  - {type: Failed, status: 'True', \
     message: \"backoff limit \\e[2J reached\"}\n"
        .into()
}

fn object(name: &str) -> ObjectRef {
    let mut parts = name.split('/');
    let kind = parts.next().unwrap().to_string();
    let (namespace, name) = match (parts.next().unwrap(), parts.next()) {
        (name, None) => (String::new(), name.to_string()),
        (namespace, Some(name)) => (namespace.to_string(), name.to_string()),
    };
    ObjectRef {
        api_version: "v1".into(),
        kind,
        namespace,
        name,
    }
}

#[tokio::test]
async fn removal_is_previewed_approved_and_leaves_other_things() {
    let cluster = Fake::default();
    let yaml = [
        config("a", "1"),
        config("b", "1"),
        config("theirs", "1"),
        claim(false),
    ]
    .join("---\n");
    release(&cluster, 'a', &yaml).await;
    // Someone else has taken one over, and made an object of their own.
    for field in ["labels", "annotations"] {
        let pointer = format!("/metadata/{field}/{}", APP_KEY.replace('/', "~1"));
        cluster.edit("ConfigMap/default/theirs", &pointer, json!("other"));
    }
    cluster
        .create(&json!({"apiVersion": "v1", "kind": "ConfigMap",
            "metadata": {"name": "unrelated", "namespace": "default"}}))
        .await
        .unwrap();

    let before = cluster.names();
    let preview = removal(&cluster, "shop", &state(&cluster).await)
        .await
        .unwrap();
    assert_eq!(
        preview
            .plan()
            .deletes()
            .iter()
            .filter(|d| !d.left_alone)
            .count(),
        2
    );
    assert_eq!(cluster.names(), before);

    let refused = delete_all(&cluster, Some("nope"), &[]).await;
    assert!(matches!(refused, Err(FlowError::NotApproved { .. })));
    // The digest of an apply that would prune the same is not an approval.
    let empty = plan(&cluster, &at('a', ""), &state(&cluster).await)
        .await
        .unwrap()
        .digest(&key());
    let refused = delete_all(&cluster, Some(&empty), &[]).await;
    assert!(matches!(refused, Err(FlowError::NotApproved { .. })));
    assert!(has(&cluster, A) && has(&cluster, B));

    let done = delete_all(&cluster, None, &[]).await.unwrap();
    assert_eq!(done.status, Status::Succeeded);
    assert!(!has(&cluster, A) && !has(&cluster, B));
    for stays in [
        "ConfigMap/default/theirs",
        "ConfigMap/default/unrelated",
        CLAIM,
    ] {
        assert!(has(&cluster, stays), "{stays}");
    }
    let now = state(&cluster).await;
    assert_eq!(now.applied_commit(), None);
    assert_eq!(now.history.last().unwrap().status, "removed");
    // The claim stays tracked; what was someone else's does not.
    assert_eq!(tracked(&now), [object(CLAIM)]);
    assert_eq!(rollback_target(&now, None).unwrap(), commit('a'));
}

#[tokio::test]
async fn a_replaced_object_needs_a_new_approval() {
    let cluster = Fake::default();
    release(&cluster, 'a', &config("a", "1")).await;
    let approved = removal(&cluster, "shop", &state(&cluster).await)
        .await
        .unwrap()
        .digest(&key());
    cluster.edit(A, "/metadata/uid", json!("another"));
    let refused = delete_all(&cluster, Some(&approved), &[]).await;
    assert!(matches!(refused, Err(FlowError::NotApproved { .. })));
    assert!(has(&cluster, A));
}

#[tokio::test]
async fn removal_needs_data_loss_named_and_never_takes_a_namespace() {
    let cluster = Fake::default();
    let namespace = "apiVersion: v1\nkind: Namespace\nmetadata:\n  name: shop\n  \
                     annotations: {dhruva.zyvor.dev/prune: allow}\n";
    let yaml = format!("{namespace}---\n{}", claim(true));
    let key = key();
    let mut deploy = at('a', &yaml);
    deploy.policy = Policy::new(["default"]).allow_cluster_kind("", "Namespace");
    let digest = plan(&cluster, &deploy, &State::default())
        .await
        .unwrap()
        .digest(&key);
    apply(
        &cluster,
        &Instant,
        &History::new(&cluster, "default"),
        &deploy,
        approval(&digest, &key, &[]),
        Options::default(),
        &CancelToken::new(),
    )
    .await
    .unwrap();

    let preview = removal(&cluster, "shop", &state(&cluster).await)
        .await
        .unwrap();
    assert_eq!(preview.plan().data_at_risk(true), [CLAIM]);
    let refused = delete_all(&cluster, None, &[]).await;
    assert!(matches!(refused, Err(FlowError::DataLoss { .. })));
    assert!(has(&cluster, CLAIM));

    delete_all(&cluster, None, &[CLAIM.to_string()])
        .await
        .unwrap();
    assert!(!has(&cluster, CLAIM));
    assert!(has(&cluster, "Namespace/shop"));
}

#[tokio::test]
async fn removal_respects_the_lock_and_an_unfinished_run() {
    let cluster = Fake::default();
    let nothing = delete_all(&cluster, None, &[]).await;
    assert!(matches!(nothing, Err(FlowError::NothingToRemove)));
    release(&cluster, 'a', &config("a", "1")).await;

    let lease = History::new(&cluster, "default").lease("shop").unwrap();
    let other = Lock::acquire(&cluster, lease, false).await.unwrap();
    let refused = delete_all(&cluster, None, &[]).await;
    assert!(matches!(refused, Err(FlowError::Locked { .. })));
    other.release().await.unwrap();

    let history = History::new(&cluster, "default");
    let mut record = state(&cluster).await.record.unwrap();
    record.status = Status::Running;
    crate::engine::Store::save(&history.store(), &record)
        .await
        .unwrap();
    let refused = delete_all(&cluster, None, &[]).await;
    assert!(matches!(refused, Err(FlowError::Unfinished)));
    assert!(has(&cluster, A));
}

#[tokio::test]
async fn removal_takes_what_an_apply_without_pruning_left() {
    let cluster = Fake::default();
    let both = format!("{}---\n{}", config("a", "1"), config("b", "1"));
    release(&cluster, 'a', &both).await;
    let key = key();
    let rest = config("a", "1");
    let digest = plan(&cluster, &at('b', &rest), &state(&cluster).await)
        .await
        .unwrap()
        .digest(&key);
    let options = Options {
        prune: false,
        ..Options::default()
    };
    apply(
        &cluster,
        &Instant,
        &History::new(&cluster, "default"),
        &at('b', &rest),
        approval(&digest, &key, &[]),
        options,
        &CancelToken::new(),
    )
    .await
    .unwrap();

    let history = History::new(&cluster, "default");
    let now = status(&cluster, &history, "shop").await.unwrap();
    let left = now.objects.iter().find(|o| o.object == object(B)).unwrap();
    assert_eq!(left.state, ObjectState::NotDeleted);
    delete_all(&cluster, None, &[]).await.unwrap();
    assert!(!has(&cluster, B));
}

#[tokio::test]
async fn status_shows_revision_differences_lock_and_failure() {
    let cluster = Fake::default();
    let history = History::new(&cluster, "default");
    let none = status(&cluster, &history, "shop").await.unwrap();
    assert_eq!((none.applied, none.objects.len()), (None, 0));

    let secret = "apiVersion: v1\nkind: Secret\nmetadata:\n  name: s\nstringData:\n  \
                  password: hunter2-password\n";
    let yaml = [config("a", "1"), config("b", "1"), secret.into()].join("---\n");
    release(&cluster, 'a', &yaml).await;
    cluster.edit(A, "/data/v", json!("by hand"));
    cluster.delete(&object(B)).await.unwrap();
    let now = status(&cluster, &history, "shop").await.unwrap();
    assert_eq!(now.applied, Some("a".repeat(40)));
    assert!(now.differs() && now.locked_by.is_none() && !now.unfinished);
    let of = |name: &str| {
        let found = now.objects.iter().find(|o| o.object == object(name));
        found.unwrap().state.clone()
    };
    assert_eq!(of(A), ObjectState::Differs(vec!["data.v".into()]));
    assert_eq!(of(B), ObjectState::Missing);
    assert!(!format!("{now:?}").contains("hunter2"));

    release(&cluster, 'f', &failing_job()).await;
    let lease = history.lease("shop").unwrap();
    let _held = Lock::acquire(&cluster, lease, false).await.unwrap();
    let now = status(&cluster, &history, "shop").await.unwrap();
    assert_eq!(now.applied, Some("a".repeat(40)));
    assert_eq!(now.latest.unwrap().status, "failed");
    assert!(now.locked_by.is_some());
}

impl Evidence for Fake {
    async fn events(
        &self,
        object: &ObjectRef,
        _: Option<&str>,
    ) -> Result<Vec<Value>, ClusterError> {
        let all = self.0.lock().unwrap();
        let found = all.get(&format!("events:{object}"));
        Ok(found.and_then(Value::as_array).cloned().unwrap_or_default())
    }

    async fn pods(
        &self,
        namespace: &str,
        _: &[(String, String)],
    ) -> Result<Vec<Value>, ClusterError> {
        let all = self.0.lock().unwrap();
        let found = all.get(&format!("pods:{namespace}"));
        Ok(found.and_then(Value::as_array).cloned().unwrap_or_default())
    }
}

#[tokio::test]
async fn a_failed_apply_is_explained_from_evidence() {
    let cluster = Fake::default();
    let secret = "apiVersion: v1\nkind: Secret\nmetadata:\n  name: s\nstringData:\n  \
                  password: hunter2-password\n";
    let yaml = format!("{secret}---\n{}", failing_job());
    release(&cluster, 'f', &yaml).await;
    {
        let mut all = cluster.0.lock().unwrap();
        all.insert(
            "events:Job/default/migrate".into(),
            json!([{"type": "Warning", "reason": "BackoffLimitExceeded",
                "message": "login with hunter2-password failed"}]),
        );
        all.insert(
            "pods:default".into(),
            json!([{"metadata": {"name": "migrate-x"}, "status": {"containerStatuses":
                [{"name": "m", "restartCount": 3, "state": {"waiting":
                    {"reason": "ImagePullBackOff", "message": "no such image"}}}]}}]),
        );
    }
    let explained = explain_apply(&cluster, &state(&cluster).await)
        .await
        .unwrap();
    assert!(explained.summary[0].contains("failed"));
    let text = format!("{explained:?}");
    for expected in ["backoff limit", "BackoffLimitExceeded", "ImagePullBackOff"] {
        assert!(text.contains(expected), "{text}");
    }
    assert!(!text.contains("hunter2"), "{text}");
    let mut facts = explained.findings.iter().flat_map(|f| &f.facts);
    assert!(facts.all(|f| !f.chars().any(char::is_control)));

    // A model is given the reason codes, and neither messages nor values.
    let quiet = explain_latest(&cluster, &state(&cluster).await, false)
        .await
        .unwrap();
    let sent = crate::ai_explain::tests::sent(&quiet, true);
    assert!(sent.contains("ImagePullBackOff"), "{sent}");
    for hidden in ["hunter2", "no such image", "login with", "backoff limit"] {
        assert!(!sent.contains(hidden), "{hidden}: {sent}");
    }
}

#[tokio::test]
async fn a_plan_is_explained() {
    let cluster = Fake::default();
    let yaml = [config("a", "1"), config("b", "1"), config("c", "1")].join("---\n");
    release(&cluster, 'a', &yaml).await;
    cluster.edit(A, "/data/v", json!("by hand"));
    cluster.0.lock().unwrap().get_mut(A).unwrap()["metadata"]["managedFields"] = json!([
        {"manager": "kubectl-edit", "fieldsV1": {"f:data": {"f:v": {}}}},
        {"manager": "zyvor-dhruva", "fieldsV1": {"f:data": {"f:v": {}}}},
        {"manager": "other", "fieldsV1": {"f:metadata": {}}},
    ]);
    cluster.delete(&object(B)).await.unwrap();
    let new = [config("a", "1"), config("b", "1"), config("d", "1")].join("---\n");
    let (_, explained) = explain_plan(&cluster, &at('b', &new), &state(&cluster).await)
        .await
        .unwrap();
    let of = |name: &str| {
        let found = explained.findings.iter().find(|f| f.object == name);
        found.unwrap().facts.join("\n")
    };
    assert_eq!(
        of(A),
        "data.v: changed outside Git; also set by kubectl-edit"
    );
    assert!(of(B).contains("deleted outside Git"));
    assert!(of("ConfigMap/default/c").starts_with("delete:"));
    assert!(of("ConfigMap/default/d").contains("was not applied before"));

    let sent = crate::ai_explain::tests::sent(&explained, false);
    assert!(sent.contains("data.v: changed outside Git"), "{sent}");
    assert!(!sent.contains("by hand"), "{sent}");
}
