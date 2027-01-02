// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::Duration;

use serde_json::{json, Value};

use super::*;
use crate::approval::{self, LIFETIME};
use crate::cluster::{Cluster, ClusterError, Exclusive};
use crate::engine::{CancelToken, Clock, Options};
use crate::flow::{self, Approval, Deployment, History};
use crate::mcp::Rendered;
use crate::object::ObjectRef;
use crate::plan::PlanOptions;
use crate::render::Policy;
use crate::revision::Revision;

const NS: &str = "dhruva";
const STATE_NS: &str = "default";

#[derive(Default)]
struct Fake(Mutex<BTreeMap<String, Value>>);

impl Fake {
    fn jobs(&self) -> Vec<Value> {
        let all = self.0.lock().unwrap();
        all.values()
            .filter(|o| o["kind"] == "Job")
            .cloned()
            .collect()
    }

    fn put(&self, object: Value) {
        let name = ObjectRef::of(&object).unwrap().to_string();
        self.0.lock().unwrap().insert(name, object);
    }

    fn take(&self, object: &ObjectRef) {
        self.0.lock().unwrap().remove(&object.to_string());
    }

    /// Ends every Job as a server would report it.
    fn end_jobs(&self, field: &str) {
        for mut job in self.jobs() {
            job["status"] = json!({ field: 1 });
            if field == "failed" {
                job["status"] = json!({"conditions": [{"type": "Failed", "status": "True"}]});
            }
            self.put(job);
        }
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
        if stored["kind"] == "Deployment" {
            // Healthy at once, so that a deploy in a test ends.
            stored["metadata"]["generation"] = json!(1);
            stored["status"] = json!({"observedGeneration": 1, "replicas": 1,
                "updatedReplicas": 1, "readyReplicas": 1, "availableReplicas": 1,
                "conditions": [{"type": "Available", "status": "True"}]});
        }
        if !dry_run {
            all.insert(name, stored.clone());
        }
        Ok(stored)
    }

    async fn delete(&self, object: &ObjectRef) -> Result<(), ClusterError> {
        self.take(object);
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
        let version = |o: &Value| o["metadata"]["resourceVersion"].as_u64();
        match all.get(&name) {
            Some(old) if version(old) == version(object) => {
                let mut stored = object.clone();
                stored["metadata"]["resourceVersion"] = json!(version(object).unwrap() + 1);
                all.insert(name, stored);
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}

struct Repo {
    commit: Mutex<String>,
    yaml: Mutex<String>,
    broken: Mutex<bool>,
}

impl Repo {
    fn push(&self, commit: char, yaml: &str) {
        *self.commit.lock().unwrap() = commit.to_string().repeat(40);
        *self.yaml.lock().unwrap() = yaml.to_string();
    }
}

impl Repository for Repo {
    fn head(&self) -> Result<Revision, String> {
        Ok(Revision::parse(&self.commit.lock().unwrap()).unwrap())
    }

    fn render(&self, commit: &Revision) -> Result<Rendered, String> {
        if *self.broken.lock().unwrap() {
            return Err("secret text".into());
        }
        Ok(Rendered {
            revision: commit.clone(),
            yaml: self.yaml.lock().unwrap().clone(),
            plan_options: PlanOptions::default(),
            policy: Policy::new(["default"]),
        })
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

fn two(a: &str, b: &str) -> String {
    format!("{a}---\n{b}")
}

struct World {
    cluster: Fake,
    repo: Repo,
    managed: Managed,
    keys: Keys,
    now: u64,
}

impl World {
    fn new(auto_sync: bool) -> Self {
        let repo = Repo {
            commit: Mutex::default(),
            yaml: Mutex::default(),
            broken: Mutex::new(false),
        };
        repo.push('a', &config("a", "1"));
        Self {
            cluster: Fake::default(),
            repo,
            managed: Managed {
                app: "shop".into(),
                state_namespace: STATE_NS.into(),
                auto_sync,
                job: JobSpec {
                    image: "image".into(),
                    service_account: "deploy".into(),
                    args: vec!["apply".into(), "--app".into(), "shop".into()],
                    digest_key_secret: "digest".into(),
                    git_https_secret: None,
                    git_ssh_secret: None,
                    deadline_seconds: 60,
                },
            },
            keys: Keys {
                digest: DigestKey::new(&[7; 32]).unwrap(),
                approval: Seal::new(&[8; 32]).unwrap(),
            },
            now: 1_000_000,
        }
    }

    async fn step(&self) -> State {
        step(
            &self.cluster,
            &self.repo,
            NS,
            &self.managed,
            &self.keys,
            self.now,
        )
        .await
        .unwrap()
    }

    /// What the console would send for the plan in `state`.
    fn consent(&self, state: &State, by: &str, nonce: &str) -> Consent {
        Consent {
            app: "shop".into(),
            commit: state.commit.clone(),
            digest: state.digest.clone(),
            by: by.into(),
            at: self.now,
            nonce: nonce.into(),
            accept_data_loss: state.data_at_risk.clone(),
        }
    }

    fn send(&self, sealed: &str) {
        let inbox = approval::inbox_ref(NS, "shop");
        self.cluster.put(approval::manifest(&inbox, Some(sealed)));
    }

    fn approve(&self, state: &State, nonce: &str) {
        self.send(
            &self
                .consent(state, "alice", nonce)
                .seal(&self.keys.approval),
        );
    }

    /// Applies what is in the repository, as a person at the command line.
    async fn deploy(&self) {
        let history = History::new(&self.cluster, STATE_NS);
        let yaml = self.repo.yaml.lock().unwrap().clone();
        let deployment = Deployment {
            app: "shop",
            revision: self.repo.head().unwrap(),
            yaml: &yaml,
            plan_options: PlanOptions::default(),
            policy: Policy::new(["default"]),
        };
        let state = history.load("shop").await.unwrap();
        let plan = flow::plan(&self.cluster, &deployment, &state)
            .await
            .unwrap();
        let digest = plan.digest(&self.keys.digest);
        let accept = plan.data_at_risk(true);
        let approval = Approval {
            digest: &digest,
            key: &self.keys.digest,
            resume: false,
            accept_data_loss: &accept,
        };
        flow::apply(
            &self.cluster,
            &Instant,
            &history,
            &deployment,
            approval,
            Options::default(),
            &CancelToken::new(),
        )
        .await
        .unwrap();
    }

    fn args(&self) -> Vec<Vec<String>> {
        self.cluster
            .jobs()
            .iter()
            .map(|j| {
                serde_json::from_value(
                    j["spec"]["template"]["spec"]["containers"][0]["args"].clone(),
                )
                .unwrap()
            })
            .collect()
    }
}

fn after<'a>(args: &'a [String], option: &str) -> &'a str {
    let at = args.iter().position(|a| a == option).unwrap();
    &args[at + 1]
}

#[tokio::test]
async fn a_new_commit_waits_and_one_approval_starts_one_job() {
    let world = World::new(false);
    let pending = world.step().await;
    assert_eq!(pending.phase, Phase::Pending);
    assert!(pending.holds.is_empty() && !pending.digest.is_empty());
    for _ in 0..3 {
        world.step().await;
    }
    assert!(world.cluster.jobs().is_empty());

    world.approve(&pending, "n1");
    let running = world.step().await;
    assert_eq!(running.phase, Phase::Running);
    let args = world.args();
    assert_eq!(args.len(), 1);
    assert_eq!(after(&args[0], "--approve"), pending.digest);
    assert_eq!(after(&args[0], "--commit"), pending.commit);
    assert_eq!(after(&args[0], "--approved-by"), "alice");
    assert!(!args[0].contains(&"--no-prune".to_string()));

    // The same approval is still in the inbox.
    assert_eq!(world.step().await.phase, Phase::Running);
    assert_eq!(world.cluster.jobs().len(), 1);
    world.cluster.end_jobs("failed");
    assert_eq!(world.step().await.phase, Phase::Failed);
    let again = world.step().await;
    assert_eq!(again.phase, Phase::Pending);
    assert_eq!(
        again.attempt.as_ref().unwrap().outcome.as_deref(),
        Some("failed")
    );
    assert_eq!(world.cluster.jobs().len(), 1);
    // A person may try the same plan again, with a new approval.
    world.approve(&again, "n2");
    world.step().await;
    assert_eq!(world.cluster.jobs().len(), 2);
}

#[tokio::test]
async fn the_job_arguments_name_a_plan_the_job_would_accept() {
    let world = World::new(false);
    let pending = world.step().await;
    world.approve(&pending, "n");
    world.step().await;
    let digest = after(&world.args()[0], "--approve").to_string();
    let history = History::new(&world.cluster, STATE_NS).approved_by(Some("alice".into()));
    let yaml = config("a", "1");
    let deployment = Deployment {
        app: "shop",
        revision: world.repo.head().unwrap(),
        yaml: &yaml,
        plan_options: PlanOptions::default(),
        policy: Policy::new(["default"]),
    };
    let approval = Approval {
        digest: &digest,
        key: &world.keys.digest,
        resume: false,
        accept_data_loss: &[],
    };
    flow::apply(
        &world.cluster,
        &Instant,
        &history,
        &deployment,
        approval,
        Options::default(),
        &CancelToken::new(),
    )
    .await
    .unwrap();
    let state = history.load("shop").await.unwrap();
    assert_eq!(state.history[0].approved_by.as_deref(), Some("alice"));
    world.cluster.end_jobs("succeeded");
    assert_eq!(world.step().await.phase, Phase::Succeeded);
}

#[tokio::test]
async fn a_stale_old_forged_or_foreign_approval_starts_nothing() {
    let mut world = World::new(false);
    let shown = world.step().await;

    // Forged: sealed with another key.
    let forged = world.consent(&shown, "alice", "f");
    world.send(&forged.seal(&Seal::new(&[9; 32]).unwrap()));
    world.step().await;

    // The cluster changed since the plan was shown.
    world
        .cluster
        .put(json!({"apiVersion": "v1", "kind": "ConfigMap",
        "metadata": {"name": "a", "namespace": "default", "uid": "u",
            "annotations": {"dhruva.zyvor.dev/app": "shop"}},
        "data": {"v": "by hand"}}));
    world.approve(&shown, "changed");
    let state = world.step().await;
    assert!(state.note.unwrap().contains("changed since"));

    // The ref moved.
    world.repo.push('b', &config("a", "2"));
    world.approve(&shown, "moved");
    let state = world.step().await;
    assert!(state.note.clone().unwrap().contains("another commit"));

    let old = world.consent(&state, "alice", "old");
    world.now += LIFETIME + 1;
    world.send(&old.seal(&world.keys.approval));
    assert!(world.step().await.note.unwrap().contains("too old"));

    let mut other = world.consent(&state, "alice", "other");
    other.app = "blog".into();
    world.send(&other.seal(&world.keys.approval));
    world.step().await;
    assert!(world.cluster.jobs().is_empty());
}

#[tokio::test]
async fn data_at_risk_is_named_and_such_a_commit_never_syncs_itself() {
    let claim = "apiVersion: v1\nkind: PersistentVolumeClaim\nmetadata:\n  name: data\n  \
                 annotations:\n    dhruva.zyvor.dev/prune: allow\n";
    let world = World::new(true);
    world.repo.push('a', &two(&config("a", "1"), claim));
    world.deploy().await;
    world.repo.push('b', &config("a", "1"));
    let held = world.step().await;
    assert_eq!(held.phase, Phase::Pending);
    assert_eq!(held.data_at_risk.len(), 1);
    assert!(
        held.holds.iter().any(|h| h.contains("dataLoss")),
        "{held:?}"
    );
    assert!(world.cluster.jobs().is_empty());

    let mut unnamed = world.consent(&held, "alice", "n1");
    unnamed.accept_data_loss.clear();
    world.send(&unnamed.seal(&world.keys.approval));
    assert!(world.step().await.note.unwrap().contains("named"));
    assert!(world.cluster.jobs().is_empty());

    world.approve(&held, "n2");
    world.step().await;
    let args = world.args();
    assert_eq!(after(&args[0], "--accept-data-loss"), held.data_at_risk[0]);
}

#[tokio::test]
async fn auto_sync_applies_only_a_plan_with_nothing_to_confirm() {
    let world = World::new(true);
    let state = world.step().await;
    assert_eq!(state.phase, Phase::Running);
    assert_eq!(state.attempt.unwrap().by, approval::AUTO_SYNC);
    let args = world.args();
    assert_eq!(after(&args[0], "--approved-by"), "auto-sync");
    assert!(args[0].contains(&"--no-prune".to_string()));
    assert!(!args[0].iter().any(|a| a == "--accept-data-loss"));

    let privileged = "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: d\nspec:\n  \
                      template:\n    spec:\n      containers:\n      - name: c\n        \
                      securityContext:\n          privileged: true\n";
    let cases = [
        // A deletion, though nothing holds data.
        (two(&config("a", "1"), &config("b", "1")), config("a", "1")),
        (config("a", "1"), two(&config("a", "1"), privileged)),
    ];
    for (before, next) in cases {
        let world = World::new(true);
        world.repo.push('a', &before);
        world.deploy().await;
        world.repo.push('b', &next);
        let state = world.step().await;
        assert_eq!(state.phase, Phase::Pending, "{next}");
        assert!(!state.holds.is_empty());
        assert!(world.cluster.jobs().is_empty());
    }
}

#[tokio::test]
async fn drift_and_objects_of_others_hold_a_commit() {
    let world = World::new(true);
    world
        .cluster
        .put(json!({"apiVersion": "v1", "kind": "ConfigMap",
        "metadata": {"name": "a", "namespace": "default", "uid": "u"},
        "data": {"v": "theirs"}}));
    let state = world.step().await;
    assert_eq!(state.phase, Phase::Pending);
    assert!(state.blockers[0].contains("--adopt"), "{state:?}");
    world.approve(&state, "n");
    assert!(world.step().await.note.unwrap().contains("command line"));

    let world = World::new(true);
    world.deploy().await;
    let mut live = world.cluster.jobs();
    assert!(live.is_empty());
    let name = ObjectRef {
        api_version: "v1".into(),
        kind: "ConfigMap".into(),
        namespace: "default".into(),
        name: "a".into(),
    };
    live.extend(world.cluster.get(&name).await.unwrap());
    live[0]["data"]["v"] = json!("by hand");
    world.cluster.put(live.remove(0));
    world.repo.push('b', &config("a", "2"));
    let state = world.step().await;
    assert_eq!(state.phase, Phase::Pending);
    assert!(state.holds.iter().any(|h| h.contains("outside Git")));
}

#[tokio::test]
async fn a_held_commit_is_not_taken_up_by_auto_sync_later() {
    let world = World::new(true);
    world
        .repo
        .push('a', &two(&config("a", "1"), &config("b", "1")));
    world.deploy().await;
    world.repo.push('b', &config("a", "1"));
    assert_eq!(world.step().await.phase, Phase::Pending);
    // The object goes away by hand, and with it the reason to hold.
    world.cluster.take(&ObjectRef {
        api_version: "v1".into(),
        kind: "ConfigMap".into(),
        namespace: "default".into(),
        name: "b".into(),
    });
    world.repo.push('b', &config("a", "3"));
    let state = world.step().await;
    assert_eq!(state.phase, Phase::Pending);
    assert!(state.holds.is_empty(), "{state:?}");
    assert!(world.cluster.jobs().is_empty());
}

#[tokio::test]
async fn auto_sync_does_not_undo_a_rollback_or_repeat_a_run() {
    let world = World::new(true);
    world.deploy().await;
    world.repo.push('b', &config("a", "2"));
    world.deploy().await;
    // A person goes back, while the ref stays.
    world.repo.push('a', &config("a", "1"));
    world.deploy().await;
    world.repo.push('b', &config("a", "2"));
    let state = world.step().await;
    assert_eq!(state.phase, Phase::Pending);
    assert!(state.note.unwrap().contains("ran before"));
    assert!(world.cluster.jobs().is_empty());
}

#[tokio::test]
async fn after_a_restart_no_job_is_created_a_second_time() {
    let world = World::new(true);
    world.step().await;
    let job = world.cluster.jobs().remove(0);
    // The Job is gone and left no history: how it ended cannot be told.
    world.cluster.take(&ObjectRef::of(&job).unwrap());
    let state = world.step().await;
    assert_eq!(state.phase, Phase::Lost);
    for _ in 0..3 {
        world.step().await;
    }
    assert!(world.cluster.jobs().is_empty());
    assert_eq!(world.step().await.phase, Phase::Pending);
}

#[tokio::test]
async fn a_job_that_is_gone_succeeded_if_the_history_says_so() {
    let world = World::new(true);
    let mut state = world.step().await;
    let job = world.cluster.jobs().remove(0);
    world.cluster.take(&ObjectRef::of(&job).unwrap());
    state.attempt.as_mut().unwrap().at = 0;
    let run = Summary {
        commit: state.commit.clone(),
        status: "succeeded".into(),
        error: None,
        rendered: None,
        started: Some(5),
        finished: Some(6),
        approved_by: None,
    };
    assert_eq!(settle(&state, None, &[run]).phase, Phase::Succeeded);
    assert_eq!(settle(&state, None, &[]).phase, Phase::Lost);
    assert_eq!(settle(&state, Some(&job), &[]).phase, Phase::Running);
}

#[tokio::test]
async fn an_unfinished_run_is_left_to_a_person() {
    let world = World::new(true);
    world.deploy().await;
    let history = History::new(&world.cluster, STATE_NS);
    let mut record = history.load("shop").await.unwrap().record.unwrap();
    record.status = crate::engine::Status::Running;
    crate::engine::Store::save(&history.store(), &record)
        .await
        .unwrap();
    world.repo.push('b', &config("a", "2"));
    let state = world.step().await;
    assert_eq!(state.phase, Phase::Blocked);
    world.approve(&state, "n");
    world.step().await;
    assert!(world.cluster.jobs().is_empty());
}

#[tokio::test]
async fn a_tampered_state_is_not_believed_and_does_not_sync() {
    let world = World::new(true);
    let target = approval::state_ref(NS, "shop");
    let mut forged = approval::manifest(&target, Some("{\"body\":\"{}\",\"mac\":\"00\"}"));
    forged["metadata"]["resourceVersion"] = json!(1);
    world.cluster.put(forged);
    assert_eq!(world.step().await.phase, Phase::Pending);
    assert!(world.cluster.jobs().is_empty());
}

#[tokio::test]
async fn a_commit_that_cannot_be_planned_cannot_be_approved() {
    let world = World::new(false);
    let shown = world.step().await;
    world.repo.push('b', &config("a", "2"));
    *world.repo.broken.lock().unwrap() = true;
    world.approve(&shown, "n");
    let result = step(
        &world.cluster,
        &world.repo,
        NS,
        &world.managed,
        &world.keys,
        world.now,
    )
    .await;
    assert!(result.is_err());
    let stored = world
        .cluster
        .get(&approval::state_ref(NS, "shop"))
        .await
        .unwrap()
        .unwrap();
    let state = State::open(
        &world.keys.approval,
        "shop",
        approval::content(&stored).unwrap(),
    )
    .unwrap();
    assert_eq!(state.phase, Phase::Error);
    assert!(state.digest.is_empty() && !state.seal(&world.keys.approval).contains("secret text"));
    assert!(world.cluster.jobs().is_empty());
}

#[tokio::test]
async fn a_commit_that_changes_nothing_needs_no_approval() {
    let world = World::new(false);
    world.deploy().await;
    let state = world.step().await;
    assert_eq!(state.phase, Phase::UpToDate);
    // Drift alone starts nothing: only a new commit does.
    assert_eq!(world.step().await.phase, Phase::UpToDate);
}

/// The manifests in `docs/` are not tried on a cluster; this holds them to
/// what is said about them.
#[test]
fn the_install_manifests_grant_what_is_described() {
    use serde::Deserialize;

    let documents = |text: &str| -> Vec<Value> {
        serde_norway::Deserializer::from_str(text)
            .map(|d| Value::deserialize(d).unwrap())
            .collect()
    };
    let install = documents(include_str!("../../docs/controller-install.yaml"));
    let console = documents(include_str!("../../docs/console-rbac-approve.yaml"));
    let rules = |all: &[Value], name: &str| -> Vec<Value> {
        all.iter()
            .find(|d| d["kind"] == "Role" && d["metadata"]["name"] == name)
            .unwrap()["rules"]
            .as_array()
            .unwrap()
            .clone()
    };
    for rule in install
        .iter()
        .chain(&console)
        .flat_map(|d| d["rules"].as_array().cloned().unwrap_or_default())
    {
        assert!(!rule.to_string().contains('*'), "{rule}");
    }
    let writes = |rules: &[Value]| -> Vec<String> {
        rules
            .iter()
            .flat_map(|r| {
                let on = format!("{}{}", r["resources"], r["resourceNames"]);
                r["verbs"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|v| *v != "get")
                    .map(move |v| format!("{} {on}", v.as_str().unwrap()))
            })
            .collect()
    };
    assert_eq!(
        writes(&rules(&console, "dhruva-console-approve")),
        [r#"update ["configmaps"]["dhruva-approval.shop"]"#]
    );
    // The controller applies nothing: in the application's namespace it reads.
    assert!(writes(&rules(&install, "dhruva-plan")).is_empty());
    assert_eq!(
        writes(&rules(&install, "dhruva-controller")),
        [
            r#"create ["configmaps"]null"#,
            r#"update ["configmaps"]["dhruva-state.shop"]"#,
            r#"create ["jobs"]null"#,
        ]
    );
}

#[tokio::test]
async fn auto_sync_holds_a_change_of_what_a_workload_can_access() {
    let deployment = |extra: &str, image: &str| {
        format!(
            "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: d\nspec:\n  \
             template:\n    spec:\n{extra}      containers:\n      - name: c\n        \
             image: {image}\n"
        )
    };
    // Only the image: nothing to hold.
    let world = World::new(true);
    world.repo.push('a', &deployment("", "a:1"));
    world.deploy().await;
    world.repo.push('b', &deployment("", "a:2"));
    assert_eq!(world.step().await.phase, Phase::Running);

    let world = World::new(true);
    world.repo.push('a', &deployment("", "a:1"));
    world.deploy().await;
    world
        .repo
        .push('b', &deployment("      serviceAccountName: admin\n", "a:1"));
    let state = world.step().await;
    assert_eq!(state.phase, Phase::Pending);
    assert!(state.holds[0].contains("serviceAccountName"), "{state:?}");
    assert!(world.cluster.jobs().is_empty());

    // A new object that is given a Secret.
    let cron = "apiVersion: batch/v1\nkind: CronJob\nmetadata:\n  name: j\nspec:\n  \
                schedule: '* * * * *'\n  jobTemplate:\n    spec:\n      template:\n        \
                spec:\n          containers:\n          - name: c\n            envFrom:\n            \
                - secretRef:\n                name: credentials\n";
    let world = World::new(true);
    world.repo.push('a', cron);
    let state = world.step().await;
    assert_eq!(state.phase, Phase::Pending);
    assert!(state.holds[0].contains("secretRef"), "{state:?}");
    assert!(world.cluster.jobs().is_empty());
}
