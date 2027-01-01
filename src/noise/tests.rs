// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::Duration;

use super::*;
use crate::cluster::{ClusterError, Exclusive};
use crate::engine::{CancelToken, Clock, Options, Record};
use crate::flow::{self, Approval, History};
use crate::plan::{DigestKey, PlanOptions};
use crate::render::Policy;
use crate::revision::Revision;

/// Objects as the server holds them, and nothing that writes.
struct Fake(BTreeMap<String, Value>);

impl Fake {
    fn of(objects: &[Value]) -> Self {
        Self(
            objects
                .iter()
                .map(|o| (ObjectRef::of(o).unwrap().to_string(), o.clone()))
                .collect(),
        )
    }
}

impl Cluster for Fake {
    async fn get(&self, object: &ObjectRef) -> Result<Option<Value>, ClusterError> {
        assert_ne!(object.kind, "Secret", "a Secret was read");
        Ok(self.0.get(&object.to_string()).cloned())
    }

    async fn apply(&self, _: &Value, _: bool) -> Result<Value, ClusterError> {
        panic!("applied")
    }

    async fn delete(&self, _: &ObjectRef) -> Result<(), ClusterError> {
        panic!("deleted")
    }
}

const YAML: &str = "
apiVersion: apps/v1
kind: Deployment
metadata: {name: web, annotations: {}}
spec:
  replicas: 2
  template:
    spec:
      hostNetwork: false
      containers:
        - name: web
          image: web:1
          env: []
          resources:
            requests: {cpu: 1000m, memory: 1024Mi}
            limits: {cpu: 2}
---
apiVersion: v1
kind: Secret
metadata: {name: password}
stringData: {password: hunter2}
";

fn revision() -> Revision {
    Revision::parse(&"a".repeat(40)).unwrap()
}

fn deployment(yaml: &str) -> Deployment<'_> {
    Deployment {
        app: "shop",
        revision: revision(),
        yaml,
        plan_options: PlanOptions::default(),
        policy: Policy::new(["default".to_string()]),
    }
}

/// The web Deployment as the server would hand it back.
fn stored() -> Value {
    json!({"apiVersion": "apps/v1", "kind": "Deployment",
        "metadata": {"name": "web", "namespace": "default"},
        "spec": {"replicas": 2, "template": {"spec": {"containers": [{
            "name": "web", "image": "web:1", "imagePullPolicy": "IfNotPresent",
            "resources": {"requests": {"cpu": "1", "memory": "1Gi"},
                          "limits": {"cpu": "2"}}}]}}}})
}

/// A state as left by a deployment of `yaml`.
fn applied(yaml: &str, status: Status) -> State {
    let manifests = Manifests::parse(&[yaml], &PlanOptions::default()).unwrap();
    State {
        record: Some(Record {
            app: "shop".into(),
            commit: revision(),
            status,
            error: None,
            results: Vec::new(),
            applied: Vec::new(),
        }),
        last: manifests.objects().to_vec(),
        ..State::default()
    }
}

async fn report(yaml: &str, live: Value) -> Report {
    let state = applied(YAML, Status::Succeeded);
    analyse(&Fake::of(&[live]), &deployment(yaml), &state)
        .await
        .unwrap()
}

#[tokio::test]
async fn rewritten_and_dropped_values_get_rules_that_pass_their_tests() {
    let report = report(YAML, stored()).await;
    let mut found: Vec<(String, &str)> = report
        .suggestions
        .iter()
        .map(|s| (shown(&s.rule.path), s.rule.equivalence.as_str()))
        .collect();
    let containers = "spec.template.spec.containers[web]";
    let mut expected = vec![
        ("metadata.annotations".to_string(), "emptyIsAbsent"),
        ("spec.template.spec.hostNetwork".into(), "falseIsAbsent"),
        (format!("{containers}.env"), "emptyIsAbsent"),
        (format!("{containers}.resources.requests.cpu"), "quantity"),
        (
            format!("{containers}.resources.requests.memory"),
            "quantity",
        ),
        (format!("{containers}.resources.limits.cpu"), "quantity"),
    ];
    found.sort();
    expected.sort();
    assert_eq!(found, expected);
    assert!(report.unexplained.is_empty());
    assert_eq!(report.skipped_secrets, 1);
    for rule in report.rules() {
        rule.check().unwrap();
        assert_eq!(&Rule::from_json(&rule.to_json()).unwrap(), rule);
    }
    let text = report.text();
    assert!(!(text.clone() + &report.to_json().to_string()).contains("hunter2"));
    assert!(text.contains(r#"as "1Gi" instead of "1024Mi""#), "{text}");
}

#[tokio::test]
async fn a_real_edit_gets_no_rule_and_its_value_is_not_shown() {
    let mut live = stored();
    live["spec"]["replicas"] = json!(7);
    live["spec"]["template"]["spec"]["containers"][0]["image"] = json!("intruder:9");
    let report = report(YAML, live).await;
    let mut paths: Vec<&str> = report.unexplained.iter().map(|u| u.1.as_str()).collect();
    paths.sort_unstable();
    assert_eq!(
        paths,
        ["spec.replicas", "spec.template.spec.containers[web].image"]
    );
    assert!(!report.text().contains("intruder"));
}

#[tokio::test]
async fn a_change_still_waiting_in_git_is_not_noise() {
    // Git now says 1500m; what was applied said 1000m.
    let yaml = YAML.replace("cpu: 1000m", "cpu: 1500m");
    let report = report(&yaml, stored()).await;
    let cpu = "resources.requests.cpu";
    assert!(!report
        .suggestions
        .iter()
        .any(|s| shown(&s.rule.path).ends_with(cpu)));
    assert!(!report.unexplained.iter().any(|u| u.1.ends_with(cpu)));
}

#[tokio::test]
async fn nothing_is_repeated_without_a_successful_deployment() {
    for state in [State::default(), applied(YAML, Status::Failed)] {
        let report = analyse(&Fake::of(&[stored()]), &deployment(YAML), &state)
            .await
            .unwrap();
        assert!(report.no_successful_deployment && report.suggestions.is_empty());
    }
}

#[tokio::test]
async fn kinds_outside_the_policy_are_not_read() {
    let yaml = "apiVersion: v1\nkind: Node\nmetadata: {name: n}\n";
    let state = applied(yaml, Status::Succeeded);
    let result = analyse(&Fake::of(&[]), &deployment(yaml), &state).await;
    assert!(matches!(result, Err(FlowError::Policy(_))));
}

#[test]
fn quantities_compare_exactly() {
    let same = |a: Value, b: &str| Equivalence::Quantity.same(&a, &json!(b));
    assert!(same(json!("1000m"), "1"));
    assert!(same(json!("1024Mi"), "1Gi"));
    assert!(same(json!("1.5Gi"), "1536Mi"));
    assert!(same(json!(0.5), "500m"));
    assert!(same(json!("1e3"), "1k"));
    assert!(same(json!("12E"), "12000P"));
    assert!(!same(json!("1G"), "1Gi"));
    assert!(!same(json!("1"), "1m"));
    assert!(!same(json!("-1"), "1"));
    assert!(!same(json!("abc"), "abc"));
    for odd in [
        "",
        "m",
        "1x",
        "1.2.3",
        "0.0000000001",
        "1e99",
        "999999999999E",
    ] {
        assert_eq!(quantity(&json!(odd)), None, "{odd}");
    }
}

#[test]
fn a_rule_widened_by_hand_fails_its_test() {
    let key = |k: &str| Segment::Key(k.into());
    let mut rule = Rule {
        group: "apps".into(),
        kind: "Deployment".into(),
        path: vec![key("spec"), key("replicas")],
        equivalence: Equivalence::FalseIsAbsent,
        same: vec![(json!(false), Value::Null)],
        different: vec![(json!(true), Value::Null)],
    };
    assert!(rule.check().is_err(), "absent replicas is not false");
    rule.path = vec![key("spec"), key("paused")];
    rule.check().unwrap();
    rule.same.push((json!(true), Value::Null));
    assert!(rule.check().is_err());
    rule.same.clear();
    assert!(rule.check().is_err());
    // Absent is not empty where empty selects everything.
    rule.path = vec![key("spec"), key("podSelector")];
    rule.equivalence = Equivalence::EmptyIsAbsent;
    rule.same = vec![(json!({}), Value::Null)];
    assert!(rule.check().is_err());
}

#[test]
fn private_and_hostile_paths_are_not_shown() {
    let path = [
        Segment::Key("cloudInitNoCloud".into()),
        Segment::Key("inside".into()),
    ];
    assert_eq!(shown(public(&path)), "cloudInitNoCloud");
    let hostile = [Segment::Key("a\u{1b}[2K".into())];
    assert!(!shown(&hostile).contains('\u{1b}'));
}

#[test]
fn rule_files_are_never_overwritten() {
    let suggestion = |name: &str| Suggestion {
        object: ObjectRef {
            api_version: "apps/v1".into(),
            kind: "Deployment".into(),
            namespace: "default".into(),
            name: name.into(),
        },
        rule: Rule {
            group: "apps".into(),
            kind: "Deployment".into(),
            path: vec![Segment::Key("spec".into()), Segment::Key("paused".into())],
            equivalence: Equivalence::FalseIsAbsent,
            same: vec![(json!(false), Value::Null)],
            different: vec![(json!(true), Value::Null)],
        },
    };
    // Two objects with the same noise make one rule.
    let report = Report {
        suggestions: vec![suggestion("a"), suggestion("b")],
        ..Report::default()
    };
    let directory = tempfile::tempdir().unwrap();
    let first = report.write_rules(directory.path()).unwrap();
    let second = report.write_rules(directory.path()).unwrap();
    assert_eq!((first.len(), second.len()), (1, 1));
    assert_ne!(first, second);
}

struct Still;

impl Clock for Still {
    fn now(&self) -> Duration {
        Duration::ZERO
    }

    async fn sleep(&self, _: Duration) {}
}

/// A cluster that rewrites a quantity as it stores it, to go through a real
/// apply and its recorded history.
#[derive(Default)]
struct Rewriting(Mutex<BTreeMap<String, Value>>);

impl Cluster for Rewriting {
    async fn get(&self, object: &ObjectRef) -> Result<Option<Value>, ClusterError> {
        Ok(self.0.lock().unwrap().get(&object.to_string()).cloned())
    }

    async fn apply(&self, object: &Value, dry_run: bool) -> Result<Value, ClusterError> {
        let name = ObjectRef::of(object).unwrap().to_string();
        let mut stored = object.clone();
        if let Some(memory) = stored.pointer_mut("/spec/hard/memory") {
            *memory = json!("1Gi");
        }
        stored["metadata"]["uid"] = json!(name);
        if !dry_run {
            self.0.lock().unwrap().insert(name, stored.clone());
        }
        Ok(stored)
    }

    async fn delete(&self, _: &ObjectRef) -> Result<(), ClusterError> {
        panic!("deleted")
    }
}

impl Exclusive for Rewriting {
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
        self.0.lock().unwrap().insert(name, object.clone());
        Ok(true)
    }
}

#[tokio::test]
async fn found_after_a_real_apply() {
    let yaml = "apiVersion: v1\nkind: ResourceQuota\nmetadata: {name: q}\n\
                spec: {hard: {memory: 1024Mi}}\n";
    let mut deployment = deployment(yaml);
    deployment.policy = deployment.policy.allow_kind("", "ResourceQuota");
    let cluster = Rewriting::default();
    let history = History::new(&cluster, "default");
    let key = DigestKey::new(&[7; 32]).unwrap();
    let state = history.load("shop").await.unwrap();
    let digest = flow::plan(&cluster, &deployment, &state)
        .await
        .unwrap()
        .digest(&key);
    let approval = Approval {
        digest: &digest,
        key: &key,
        resume: false,
        accept_data_loss: &[],
    };
    let record = flow::apply(
        &cluster,
        &Still,
        &history,
        &deployment,
        approval,
        Options::default(),
        &CancelToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(record.status, Status::Succeeded, "{:?}", record.error);
    let state = history.load("shop").await.unwrap();
    let report = analyse(&cluster, &deployment, &state).await.unwrap();
    assert_eq!(report.rules().len(), 1);
    report.rules()[0].check().unwrap();
}
