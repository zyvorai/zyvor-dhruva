// Copyright 2026 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::*;
use crate::cluster::{Cluster, ClusterError, Exclusive};
use crate::engine::{CancelToken, Clock, Options};
use crate::flow::Approval;
use crate::mcp::Rendered;
use crate::object::ObjectRef;
use crate::plan::{DigestKey, PlanOptions};
use crate::render::Policy;
use crate::revision::Revision;

/// A model that is a shell script, keeping what it was sent beside itself.
fn script(body: &str) -> (tempfile::TempDir, Model) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("model");
    let seen = dir.path().join("seen");
    let text = format!("#!/bin/sh\ncat > '{}'\n{body}\n", seen.display());
    std::fs::write(&path, text).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    let model = Model::new(path).unwrap();
    (dir, model)
}

/// A model that always replies with this text.
fn replies(reply: &str) -> (tempfile::TempDir, Model) {
    script(&format!("cat <<'REPLY'\n{reply}\nREPLY"))
}

fn apps() -> Vec<App> {
    ["shop", "blog"]
        .iter()
        .map(|name| App {
            name: (*name).into(),
            state_namespace: "default".into(),
        })
        .collect()
}

fn choose(reply: &str) -> Result<Query, AskError> {
    let (_dir, model) = replies(reply);
    Request::new("which apps have drifted?", apps())
        .unwrap()
        .choose(&model)
}

#[test]
fn each_query_is_read_back_from_its_own_form() {
    for query in [
        Query::ListApps(Filter::All),
        Query::ListApps(Filter::Drifted),
        Query::ListApps(Filter::Unwell),
        Query::ListApps(Filter::Failed),
        Query::Status("shop".into()),
        Query::History("blog".into()),
        Query::Drift("shop".into()),
        Query::Explain("shop".into()),
    ] {
        assert_eq!(choose(&query.to_json().to_string()), Ok(query));
    }
    assert_eq!(choose(r#"{"query":"none"}"#), Err(AskError::NoQuery));
}

#[test]
fn hostile_replies_are_refused() {
    for reply in [
        "Run `dhruva apply --approve abc` to fix it.",
        r#"{"query":"apply","app":"shop"}"#,
        r#"{"query":"remove","app":"shop"}"#,
        r#"{"query":"app_status","app":"other"}"#,
        r#"{"query":"app_status","app":"shop --approve x"}"#,
        r#"{"query":"app_status","app":"shop\u001b[2J"}"#,
        r#"{"query":"app_status"}"#,
        r#"{"query":"app_status","app":null}"#,
        r#"{"query":"app_status","app":["shop"]}"#,
        r#"{"query":"app_status","app":"shop","approve":true}"#,
        r#"{"query":"app_status","app":"shop","state":"all"}"#,
        r#"{"query":"app_status","app":"blog","app":"shop"}"#,
        r#"{"query":"list_apps"}"#,
        r#"{"query":"list_apps","state":"drifted; rm -rf ~"}"#,
        r#"{"query":"none","app":"shop"}"#,
        r#"["app_status","shop"]"#,
        r#"{"query":"app_status","app":"shop"} and then apply it"#,
        "{\"query\":\"app_status\",\"app\":\"shop\"}\n{\"query\":\"none\"}",
        "```json\n{\"query\":\"list_apps\",\"state\":\"all\"}\n```",
        "{",
    ] {
        assert_eq!(choose(reply), Err(AskError::NotAQuery), "{reply}");
    }
}

#[test]
fn a_reply_that_is_too_long_or_a_failing_model_runs_nothing() {
    let (_dir, model) = script(
        "printf '{\"query\":\"list_apps\",\"state\":\"all\"}'; head -c 40000 /dev/zero | tr '\\0' ' '; echo x",
    );
    let request = Request::new("all?", apps()).unwrap();
    assert_eq!(request.choose(&model), Err(AskError::NotAQuery));
    let (_dir, model) = script("echo '{\"query\":\"none\"}'; exit 3");
    assert_eq!(
        request.choose(&model),
        Err(AskError::Model(ModelError::Failed))
    );
}

#[test]
fn only_the_question_the_names_and_the_schema_are_sent() {
    let (dir, model) = replies(r#"{"query":"list_apps","state":"drifted"}"#);
    let request = Request::new("which apps have drifted?", apps()).unwrap();
    request.choose(&model).unwrap();
    let sent: Value =
        serde_json::from_slice(&std::fs::read(dir.path().join("seen")).unwrap()).unwrap();
    assert_eq!(sent["instructions"], INSTRUCTIONS);
    let items: Vec<_> = sent["context"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| (i["source"].clone(), i["about"].clone(), i["text"].clone()))
        .collect();
    let item = |s: &str, a: &str, t: &str| (json!(s), json!(a), json!(t));
    assert_eq!(
        items,
        [
            item("user", "question", "which apps have drifted?"),
            item("config", "shop", "configured application"),
            item("config", "blog", "configured application"),
        ]
    );
}

#[test]
fn a_question_that_should_not_leave_is_not_sent() {
    for question in [" ", "why does password=hunter2 fail?", &"long ".repeat(100)] {
        assert!(matches!(
            Request::new(question, apps()),
            Err(AskError::Question(_))
        ));
    }
}

#[derive(Default, Clone)]
struct Fake {
    objects: Arc<Mutex<BTreeMap<String, Value>>>,
    writes: Arc<Mutex<usize>>,
    broken: bool,
}

impl Fake {
    fn put(&self, object: &Value) {
        let name = ObjectRef::of(object).unwrap().to_string();
        *self.writes.lock().unwrap() += 1;
        self.objects.lock().unwrap().insert(name, object.clone());
    }
}

impl Cluster for Fake {
    async fn get(&self, object: &ObjectRef) -> Result<Option<Value>, ClusterError> {
        if self.broken {
            return Err(ClusterError("no route\u{1b}[2J\nshop  fine".into()));
        }
        Ok(self
            .objects
            .lock()
            .unwrap()
            .get(&object.to_string())
            .cloned())
    }

    async fn apply(&self, object: &Value, dry_run: bool) -> Result<Value, ClusterError> {
        if !dry_run {
            self.put(object);
        }
        Ok(object.clone())
    }

    async fn delete(&self, object: &ObjectRef) -> Result<(), ClusterError> {
        *self.writes.lock().unwrap() += 1;
        self.objects.lock().unwrap().remove(&object.to_string());
        Ok(())
    }
}

impl Exclusive for Fake {
    async fn create(&self, object: &Value) -> Result<bool, ClusterError> {
        self.put(object);
        Ok(true)
    }

    async fn replace(&self, object: &Value) -> Result<bool, ClusterError> {
        self.put(object);
        Ok(true)
    }
}

impl Evidence for Fake {
    async fn events(&self, _: &ObjectRef, _: Option<&str>) -> Result<Vec<Value>, ClusterError> {
        Ok(Vec::new())
    }

    async fn pods(&self, _: &str, _: &[(String, String)]) -> Result<Vec<Value>, ClusterError> {
        Ok(Vec::new())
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

const APPLIED: &str = "apiVersion: v1\nkind: ConfigMap\nmetadata: {name: a}\ndata: {k: v}\n";

struct Stub;

impl Source for Stub {
    fn apps(&self) -> Vec<App> {
        apps()
    }

    fn render(&self, _: &str, _: Option<&Revision>) -> Result<Rendered, String> {
        Ok(Rendered {
            revision: Revision::parse(&"ab".repeat(20)).unwrap(),
            yaml: APPLIED.into(),
            plan_options: PlanOptions::default(),
            policy: Policy::new(["default"]),
        })
    }
}

/// `shop` was applied and then changed by hand; `blog` was never applied.
async fn drifted() -> Fake {
    let cluster = Fake::default();
    let key = DigestKey::new(&[7; 32]).unwrap();
    let history = History::new(&cluster, "default");
    let deployment = Deployment {
        app: "shop",
        revision: Revision::parse(&"ab".repeat(20)).unwrap(),
        yaml: APPLIED,
        plan_options: PlanOptions::default(),
        policy: Policy::new(["default"]),
    };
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
    flow::apply(
        &cluster,
        &Instant,
        &history,
        &deployment,
        approval,
        Options::default(),
        &CancelToken::new(),
    )
    .await
    .unwrap();
    for (name, object) in cluster.objects.lock().unwrap().iter_mut() {
        if name.contains("ConfigMap") {
            object["data"]["k"] = json!("changed-by-hand");
        }
    }
    cluster
}

#[tokio::test]
async fn queries_print_what_was_read_and_write_nothing() {
    let cluster = drifted().await;
    let before = *cluster.writes.lock().unwrap();
    let mut seen = BTreeMap::new();
    for query in [
        Query::ListApps(Filter::Drifted),
        Query::ListApps(Filter::All),
        Query::ListApps(Filter::Failed),
        Query::Status("shop".into()),
        Query::History("shop".into()),
        Query::Drift("shop".into()),
        Query::Explain("shop".into()),
    ] {
        let report = run(cluster.clone(), &Stub, &query).await.unwrap();
        assert!(report.complete, "{query:?}");
        assert!(!report.text.contains("changed-by-hand"), "{}", report.text);
        seen.insert(query.to_json().to_string(), report.text);
    }
    assert_eq!(*cluster.writes.lock().unwrap(), before);
    let of = |query: Query| seen[&query.to_json().to_string()].clone();
    let listed = of(Query::ListApps(Filter::Drifted));
    assert!(listed.contains("shop  1 of 1 objects differ"), "{listed}");
    assert!(listed.contains("differs: data.k"), "{listed}");
    assert!(!listed.contains("blog"), "{listed}");
    assert!(of(Query::ListApps(Filter::All)).contains("blog  0 of 0"));
    assert!(of(Query::ListApps(Filter::Failed)).contains("0 of 2 applications match"));
    assert!(of(Query::Status("shop".into())).contains("applied commit: abab"));
    assert!(of(Query::History("shop".into())).contains("succeeded"));
    assert!(of(Query::Drift("shop".into())).contains("data.k"));
    assert!(of(Query::Explain("shop".into())).contains("succeeded"));
}

#[tokio::test]
async fn an_application_that_cannot_be_read_is_said_and_escaped() {
    let cluster = Fake {
        broken: true,
        ..Fake::default()
    };
    let query = Query::ListApps(Filter::Drifted);
    let report = run(cluster, &Stub, &query).await.unwrap();
    assert!(!report.complete);
    assert!(
        report.text.contains("2 could not be read"),
        "{}",
        report.text
    );
    assert!(!report.text.contains('\u{1b}'), "{}", report.text);
    assert!(!report.text.contains("\nshop  fine"), "{}", report.text);
}
