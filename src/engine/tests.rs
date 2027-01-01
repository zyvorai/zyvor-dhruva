// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};

use super::*;
use crate::cluster::ClusterError;
use crate::object::ObjectRef;

#[derive(Default)]
struct State {
    live: HashMap<String, Value>,
    /// Writes only, as "apply Kind/ns/name" or "delete ...".
    log: Vec<String>,
    reject_dry: HashMap<String, String>,
    reject_apply: HashMap<String, String>,
    reject_delete: HashMap<String, String>,
    /// Status given to an object when it is applied.
    status: HashMap<String, Value>,
    hang: HashSet<String>,
}

#[derive(Clone, Default)]
struct Fake(Arc<Mutex<State>>);

impl Fake {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap()
    }

    fn put(&self, object: Value) {
        let name = ObjectRef::of(&object).unwrap().to_string();
        self.state().live.insert(name, object);
    }

    fn log(&self) -> Vec<String> {
        std::mem::take(&mut self.state().log)
    }

    fn has(&self, name: &str) -> bool {
        self.state().live.contains_key(name)
    }
}

impl Cluster for Fake {
    async fn get(&self, object: &ObjectRef) -> Result<Option<Value>, ClusterError> {
        Ok(self.state().live.get(&object.to_string()).cloned())
    }

    async fn apply(&self, object: &Value, dry_run: bool) -> Result<Value, ClusterError> {
        let r = ObjectRef::of(object).unwrap();
        let name = r.to_string();
        if !dry_run && self.state().hang.contains(&name) {
            std::future::pending::<()>().await;
        }
        let mut state = self.state();
        let namespace = format!("Namespace/{}", r.namespace);
        if !r.namespace.is_empty() && r.namespace != "apps" && !state.live.contains_key(&namespace)
        {
            return Err(ClusterError(format!("{namespace} not found")));
        }
        let refused = if dry_run {
            &state.reject_dry
        } else {
            &state.reject_apply
        };
        if let Some(why) = refused.get(&name) {
            return Err(ClusterError(why.clone()));
        }
        let mut stored = object.clone();
        if let Some(status) = state.status.get(&name) {
            stored["status"] = status.clone();
        }
        if !dry_run {
            state.log.push(format!("apply {name}"));
            state.live.insert(name, stored.clone());
        }
        Ok(stored)
    }

    async fn delete(&self, object: &ObjectRef) -> Result<(), ClusterError> {
        let name = object.to_string();
        let mut state = self.state();
        if let Some(why) = state.reject_delete.get(&name) {
            return Err(ClusterError(why.clone()));
        }
        state.log.push(format!("delete {name}"));
        state.live.remove(&name);
        Ok(())
    }
}

struct TokioClock(tokio::time::Instant);

impl Clock for TokioClock {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }

    async fn sleep(&self, duration: Duration) {
        tokio::time::sleep(duration).await;
    }
}

type TestEngine = Engine<Fake, MemoryStore, TokioClock>;

fn engine() -> TestEngine {
    Engine::new(
        Fake::default(),
        MemoryStore::default(),
        TokioClock(tokio::time::Instant::now()),
    )
}

fn commit(n: u8) -> Revision {
    Revision::parse(&format!("{n:040x}")).unwrap()
}

fn request<'a>(n: u8, waves: &'a [Vec<Value>]) -> Request<'a> {
    Request {
        app: "shop",
        commit: commit(n),
        waves,
        options: Options::default(),
    }
}

async fn sync(engine: &TestEngine, n: u8, waves: &[Vec<Value>]) -> Record {
    engine
        .sync(request(n, waves), &CancelToken::new())
        .await
        .unwrap()
}

fn object(kind: &str, name: &str) -> Value {
    json!({"apiVersion": "v1", "kind": kind, "metadata": {"namespace": "apps", "name": name}})
}

fn config(name: &str) -> Value {
    object("ConfigMap", name)
}

fn deployment(name: &str) -> Value {
    json!({"apiVersion": "apps/v1", "kind": "Deployment",
        "metadata": {"namespace": "apps", "name": name}, "spec": {"replicas": 1}})
}

fn namespace(name: &str) -> Value {
    json!({"apiVersion": "v1", "kind": "Namespace", "metadata": {"name": name}})
}

fn rolled_out() -> Value {
    json!({"observedGeneration": 1, "replicas": 1, "updatedReplicas": 1, "availableReplicas": 1})
}

fn actions(record: &Record) -> Vec<(String, Action)> {
    record
        .results
        .iter()
        .map(|r| (r.object.to_string(), r.action))
        .collect()
}

#[tokio::test(start_paused = true)]
async fn applies_in_waves_and_marks_ownership() {
    let engine = engine();
    let waves = [vec![config("a")], vec![config("b")]];
    let record = sync(&engine, 1, &waves).await;
    assert_eq!(record.status, Status::Succeeded);
    assert_eq!(record.commit, commit(1));
    assert!(record.results.iter().all(|r| r.healthy));
    assert_eq!(
        engine.cluster().log(),
        ["apply ConfigMap/apps/a", "apply ConfigMap/apps/b"]
    );
    let live = engine.cluster().state().live["ConfigMap/apps/a"].clone();
    assert_eq!(live["metadata"]["annotations"][APP_KEY], "shop");
    assert_eq!(live["metadata"]["labels"][APP_KEY], "shop");

    let again = sync(&engine, 1, &waves).await;
    assert!(again.results.iter().all(|r| r.action == Action::Unchanged));
    assert_eq!(engine.store().history("shop").len(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_dry_run_failure_changes_nothing() {
    let engine = engine();
    engine
        .cluster()
        .state()
        .reject_dry
        .insert("ConfigMap/apps/b".into(), "spec is wrong".into());
    let record = sync(&engine, 1, &[vec![config("a")], vec![config("b")]]).await;
    assert_eq!(record.status, Status::Failed);
    assert_eq!(
        record.error.as_deref(),
        Some("ConfigMap/apps/b: spec is wrong")
    );
    assert!(engine.cluster().log().is_empty());
    assert!(record.applied.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_new_namespace_and_its_contents_go_together() {
    let engine = engine();
    let mut inside = config("a");
    inside["metadata"]["namespace"] = "new".into();
    let record = sync(&engine, 1, &[vec![namespace("new")], vec![inside.clone()]]).await;
    assert_eq!(record.status, Status::Succeeded, "{:?}", record.error);

    // Not in an earlier wave, so it cannot work and is refused up front.
    let other = self::engine();
    let record = sync(&other, 1, &[vec![namespace("new"), inside]]).await;
    assert_eq!(record.status, Status::Failed);
    assert!(other.cluster().log().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_new_kind_waits_until_established() {
    let engine = engine();
    let crd = json!({"apiVersion": "apiextensions.k8s.io/v1", "kind": "CustomResourceDefinition",
        "metadata": {"name": "widgets.x.dev"},
        "spec": {"group": "x.dev", "names": {"kind": "Widget"}}});
    let widget = json!({"apiVersion": "x.dev/v1", "kind": "Widget",
        "metadata": {"namespace": "apps", "name": "w"}});
    engine
        .cluster()
        .state()
        .reject_dry
        .insert("Widget/apps/w".into(), "no matches for kind".into());
    let waves = [vec![crd], vec![widget]];
    let record = sync(&engine, 1, &waves).await;
    assert_eq!(record.status, Status::Failed);
    assert!(record.error.unwrap().contains("not established"));
    assert!(!engine.cluster().has("Widget/apps/w"));
}

#[tokio::test(start_paused = true)]
async fn other_applications_objects_are_never_taken() {
    let engine = engine();
    let mut theirs = config("a");
    theirs["metadata"]["labels"] = json!({APP_KEY: "billing"});
    engine.cluster().put(theirs);
    let mut request = request(1, &[]);
    let waves = [vec![config("a")]];
    request.waves = &waves;
    request.options.adopt_unowned = true;
    let record = engine.sync(request, &CancelToken::new()).await.unwrap();
    assert_eq!(
        record.error.as_deref(),
        Some("ConfigMap/apps/a: belongs to application billing")
    );
    assert!(engine.cluster().log().is_empty());
}

#[tokio::test(start_paused = true)]
async fn unowned_objects_need_adoption() {
    let engine = engine();
    engine.cluster().put(config("a"));
    let waves = [vec![config("a")]];
    assert_eq!(sync(&engine, 1, &waves).await.status, Status::Failed);
    let mut adopt = request(1, &waves);
    adopt.options.adopt_unowned = true;
    let record = engine.sync(adopt, &CancelToken::new()).await.unwrap();
    assert_eq!(record.status, Status::Succeeded);
}

#[tokio::test(start_paused = true)]
async fn waits_for_health_then_times_out_without_pruning() {
    let engine = engine();
    sync(&engine, 1, &[vec![config("old")]]).await;
    engine.cluster().log();

    let waves = [vec![deployment("web")], vec![config("later")]];
    let record = sync(&engine, 2, &waves).await;
    assert_eq!(record.status, Status::Failed);
    assert_eq!(
        record.error.as_deref(),
        Some("Deployment/apps/web: not healthy in time: waiting for the change to be observed")
    );
    assert_eq!(engine.cluster().log(), ["apply Deployment/apps/web"]);
    assert!(engine.cluster().has("ConfigMap/apps/old"));
    assert_eq!(record.results[1].action, Action::NotAttempted);
    // Both the old object and the half deployed one stay tracked.
    let tracked: Vec<_> = record
        .applied
        .iter()
        .map(|a| a.object.name.clone())
        .collect();
    assert_eq!(tracked, ["old", "web"]);
}

#[tokio::test(start_paused = true)]
async fn the_resources_own_error_is_reported() {
    let engine = engine();
    let mut status = rolled_out();
    status["updatedReplicas"] = 0.into();
    status["conditions"] =
        json!([{"type": "Progressing", "status": "False", "message": "image not found"}]);
    engine
        .cluster()
        .state()
        .status
        .insert("Deployment/apps/web".into(), status);
    let record = sync(&engine, 1, &[vec![deployment("web")]]).await;
    assert_eq!(
        record.error.as_deref(),
        Some("Deployment/apps/web: image not found")
    );
}

#[tokio::test(start_paused = true)]
async fn becomes_healthy_while_waiting() {
    let engine = engine();
    let cluster = engine.cluster().clone();
    let later = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(10)).await;
        cluster.state().live.get_mut("Deployment/apps/web").unwrap()["status"] = rolled_out();
    });
    let record = sync(&engine, 1, &[vec![deployment("web")]]).await;
    later.await.unwrap();
    assert_eq!(record.status, Status::Succeeded, "{:?}", record.error);
}

#[tokio::test(start_paused = true)]
async fn prunes_in_reverse_and_keeps_data() {
    let engine = engine();
    let volume = object("PersistentVolumeClaim", "disk");
    sync(
        &engine,
        1,
        &[
            vec![volume],
            vec![config("a")],
            vec![config("b"), config("stays")],
        ],
    )
    .await;
    engine.cluster().log();

    let record = sync(&engine, 2, &[vec![config("stays")]]).await;
    assert_eq!(record.status, Status::Succeeded);
    assert_eq!(
        engine.cluster().log(),
        [
            "apply ConfigMap/apps/stays",
            "delete ConfigMap/apps/b",
            "delete ConfigMap/apps/a"
        ]
    );
    assert!(engine.cluster().has("PersistentVolumeClaim/apps/disk"));
    let disk = record.applied.iter().find(|a| a.object.name == "disk");
    assert!(disk.unwrap().orphan);
}

#[tokio::test(start_paused = true)]
async fn a_namespace_holding_kept_objects_is_not_deleted() {
    let engine = engine();
    let mut ns = namespace("new");
    ns["metadata"]["annotations"] = json!({crate::prune::PRUNE_ANNOTATION: "allow"});
    let mut disk = object("PersistentVolumeClaim", "disk");
    disk["metadata"]["namespace"] = "new".into();
    sync(&engine, 1, &[vec![ns], vec![disk]]).await;
    let record = sync(&engine, 2, &[vec![config("a")]]).await;
    assert_eq!(record.status, Status::Succeeded);
    assert!(engine.cluster().has("Namespace/new"));
}

#[tokio::test(start_paused = true)]
async fn prune_leaves_objects_no_longer_ours() {
    let engine = engine();
    sync(&engine, 1, &[vec![config("a"), config("b")]]).await;
    let mut theirs = config("a");
    theirs["metadata"]["annotations"] = json!({APP_KEY: "billing"});
    engine.cluster().put(theirs);
    let record = sync(&engine, 2, &[vec![config("b")]]).await;
    assert!(engine.cluster().has("ConfigMap/apps/a"));
    assert_eq!(actions(&record)[1].1, Action::Released);
    assert_eq!(record.applied.len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_failed_delete_is_reported_and_retried_later() {
    let engine = engine();
    sync(&engine, 1, &[vec![config("a"), config("b")]]).await;
    engine
        .cluster()
        .state()
        .reject_delete
        .insert("ConfigMap/apps/a".into(), "forbidden".into());
    let record = sync(&engine, 2, &[vec![config("b")]]).await;
    assert_eq!(record.status, Status::Failed);
    assert_eq!(record.error.as_deref(), Some("ConfigMap/apps/a: forbidden"));
    assert_eq!(record.applied.len(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_new_api_version_is_not_a_removal() {
    let engine = engine();
    let mut old = deployment("web");
    old["apiVersion"] = "apps/v1beta1".into();
    engine
        .cluster()
        .state()
        .status
        .insert("Deployment/apps/web".into(), rolled_out());
    sync(&engine, 1, &[vec![old]]).await;
    engine.cluster().log();
    sync(&engine, 2, &[vec![deployment("web")]]).await;
    assert_eq!(engine.cluster().log(), ["apply Deployment/apps/web"]);
}

#[tokio::test(start_paused = true)]
async fn secret_values_never_reach_a_record() {
    let engine = engine();
    let mut secret = object("Secret", "s");
    secret["stringData"] = json!({"password": "hunter2-hunter2"});
    secret["data"] = json!({"token": "c2VjcmV0LXRva2Vu"});
    let echo = "bad value hunter2-hunter2 aHVudGVyMi1odW50ZXIy c2VjcmV0LXRva2Vu secret-token";
    for name in ["Secret/apps/s", "ConfigMap/apps/a"] {
        engine
            .cluster()
            .state()
            .reject_dry
            .insert(name.into(), echo.into());
    }
    let record = sync(&engine, 1, &[vec![config("a"), secret]]).await;
    let text = format!("{record:?}");
    for value in ["hunter2", "aHVudGVy", "c2VjcmV0", "secret-token"] {
        assert!(!text.contains(value), "{value} in {text}");
    }
    assert!(record.error.unwrap().contains("[redacted]"));
    assert!(record.results[1]
        .message
        .as_ref()
        .unwrap()
        .contains("withheld"));
}

#[tokio::test(start_paused = true)]
async fn the_engines_own_reasons_are_shown_for_secrets() {
    let engine = engine();
    let mut theirs = object("Secret", "s");
    theirs["metadata"]["labels"] = json!({APP_KEY: "billing"});
    engine.cluster().put(theirs);
    let record = sync(&engine, 1, &[vec![object("Secret", "s")]]).await;
    assert_eq!(
        record.error.as_deref(),
        Some("Secret/apps/s: belongs to application billing")
    );
}

#[tokio::test(start_paused = true)]
async fn one_sync_per_application_and_cancellation() {
    let engine = engine();
    engine
        .cluster()
        .state()
        .hang
        .insert("ConfigMap/apps/b".into());
    let waves = [vec![config("a")], vec![config("b")], vec![config("c")]];
    let cancel = CancelToken::new();
    let second = async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let busy = engine.sync(request(1, &waves), &CancelToken::new()).await;
        cancel.cancel();
        busy
    };
    let (record, busy) = tokio::join!(engine.sync(request(1, &waves), &cancel), second);
    let record = record.unwrap();
    assert_eq!(busy, Err(SyncError::Busy));
    assert_eq!(record.status, Status::Cancelled);
    assert!(record.results[1]
        .message
        .as_ref()
        .unwrap()
        .contains("may still"));
    assert_eq!(record.results[2].action, Action::NotAttempted);
    // "b" may exist, so it is tracked.
    assert_eq!(record.applied.len(), 2);
    // The lock is released.
    let next = sync(&engine, 2, &[vec![config("a")]]).await;
    assert_eq!(next.status, Status::Succeeded);
}

#[tokio::test(start_paused = true)]
async fn an_apply_that_hangs_times_out() {
    let engine = engine();
    engine
        .cluster()
        .state()
        .hang
        .insert("ConfigMap/apps/a".into());
    let record = sync(&engine, 1, &[vec![config("a")]]).await;
    assert_eq!(record.status, Status::Failed);
    assert!(record.error.unwrap().contains("timed out"));
}

#[tokio::test(start_paused = true)]
async fn rollback_restores_an_earlier_set() {
    let engine = engine();
    let first = [vec![config("a")]];
    let good = sync(&engine, 1, &first).await;
    sync(&engine, 2, &[vec![config("b")]]).await;

    let cancel = CancelToken::new();
    let wrong = [vec![config("z")]];
    let refused = engine
        .rollback(&good, &wrong, Options::default(), &cancel)
        .await;
    assert!(matches!(refused, Err(SyncError::Invalid(_))));

    let record = engine
        .rollback(&good, &first, Options::default(), &cancel)
        .await
        .unwrap();
    assert_eq!(record.status, Status::Succeeded);
    assert_eq!(record.commit, commit(1));
    assert!(engine.cluster().has("ConfigMap/apps/a"));
    assert!(!engine.cluster().has("ConfigMap/apps/b"));
}

#[tokio::test(start_paused = true)]
async fn bad_input_is_refused() {
    let engine = engine();
    let cancel = CancelToken::new();
    for waves in [
        vec![],
        vec![vec![json!({"kind": "ConfigMap"})]],
        vec![vec![config("a")], vec![config("a")]],
    ] {
        let result = engine.sync(request(1, &waves), &cancel).await;
        assert!(matches!(result, Err(SyncError::Invalid(_))), "{result:?}");
    }
    let waves = [vec![config("a")]];
    let mut bad = request(1, &waves);
    bad.app = "no spaces allowed";
    assert!(engine.sync(bad, &cancel).await.is_err());
    assert!(engine.cluster().log().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_sync_can_move_between_threads() {
    fn send<T: Send>(value: T) -> T {
        value
    }
    let engine = engine();
    let waves = [vec![config("a")]];
    let cancel = CancelToken::new();
    let record = send(engine.sync(request(1, &waves), &cancel)).await;
    assert!(record.is_ok());
}

#[tokio::test(start_paused = true)]
async fn pruning_deletes_only_what_was_previewed() {
    let engine = engine();
    sync(
        &engine,
        1,
        &[vec![config("a"), config("b"), config("c"), config("d")]],
    )
    .await;
    for (name, uid) in [("b", "1"), ("c", "2"), ("d", "3")] {
        let key = format!("ConfigMap/apps/{name}");
        engine.cluster().state().live.get_mut(&key).unwrap()["metadata"]["uid"] = uid.into();
    }
    engine.cluster().log();

    let named = |name: &str| ObjectRef::of(&config(name)).unwrap();
    let waves = [vec![config("a")]];
    let mut request = request(2, &waves);
    // `c` was another object then, and `d` was not in the preview.
    request.options.previewed = Some(vec![
        (named("b"), Some("1".into())),
        (named("c"), Some("old".into())),
    ]);
    let record = engine.sync(request, &CancelToken::new()).await.unwrap();
    assert_eq!(record.status, Status::Succeeded);
    let deletes: Vec<_> = engine
        .cluster()
        .log()
        .into_iter()
        .filter(|l| l.starts_with("delete"))
        .collect();
    assert_eq!(deletes, ["delete ConfigMap/apps/b"]);
    assert!(engine.cluster().has("ConfigMap/apps/c"));
    assert!(engine.cluster().has("ConfigMap/apps/d"));
}

#[tokio::test]
async fn removing_deletes_only_what_was_previewed() {
    let engine = engine();
    let fake = engine.cluster().clone();
    let tracked: Vec<Applied> = ["same", "replaced", "unseen", "theirs"]
        .iter()
        .map(|name| {
            let mut live = config(name);
            let owner = if *name == "theirs" { "other" } else { "shop" };
            live["metadata"]["labels"] = json!({ APP_KEY: owner });
            live["metadata"]["uid"] = json!(format!("uid-{name}"));
            fake.put(live);
            Applied {
                object: ObjectRef::of(&config(name)).unwrap(),
                wave: 0,
                orphan: true,
            }
        })
        .collect();
    let previewed =
        |name: &str, uid: &str| (ObjectRef::of(&config(name)).unwrap(), Some(uid.to_string()));

    let none = engine
        .remove(
            "shop",
            commit(1),
            tracked.clone(),
            Options::default(),
            &CancelToken::new(),
        )
        .await;
    assert!(matches!(none, Err(SyncError::Invalid(_))));
    assert!(fake.log().is_empty());

    let options = Options {
        previewed: Some(vec![
            previewed("same", "uid-same"),
            previewed("replaced", "uid-before"),
            previewed("theirs", "uid-theirs"),
        ]),
        ..Options::default()
    };
    engine
        .remove("shop", commit(1), tracked, options, &CancelToken::new())
        .await
        .unwrap();
    assert_eq!(fake.log(), ["delete ConfigMap/apps/same"]);
}
