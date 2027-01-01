// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::*;
use crate::cluster::{Cluster, ClusterError, Exclusive};
use crate::engine::{CancelToken, Clock, Options};
use crate::flow::Approval;
use crate::mcp::Rendered;
use crate::object::ObjectRef;
use crate::plan::PlanOptions;
use crate::render::Policy;
use crate::revision::Revision;

#[derive(Default, Clone)]
struct Fake {
    objects: Arc<Mutex<BTreeMap<String, Value>>>,
    writes: Arc<Mutex<usize>>,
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
        let objects = self.objects.lock().unwrap();
        Ok(objects.get(&object.to_string()).cloned())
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
        Ok(vec![json!({"type": "Warning", "reason": "FailedMount",
            "message": "the passphrase is correcthorse"})])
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

struct Stub(Result<String, String>);

impl Source for Stub {
    fn apps(&self) -> Vec<App> {
        vec![App {
            name: "shop".into(),
            state_namespace: "default".into(),
        }]
    }

    fn render(&self, _: &str, _: Option<&Revision>) -> Result<Rendered, String> {
        Ok(Rendered {
            revision: Revision::parse(&"cd".repeat(20)).unwrap(),
            yaml: self.0.clone()?,
            plan_options: PlanOptions::default(),
            policy: Policy::new(["default"]),
        })
    }
}

const APPLIED: &str = "apiVersion: v1\nkind: ConfigMap\nmetadata: {name: a}\n\
    data: {password: old-plain-value}\n---\n\
    apiVersion: batch/v1\nkind: Job\nmetadata: {name: j}\n\
    status: {conditions: [{type: Failed, status: 'True', reason: BackoffLimitExceeded, \
    message: it-broke-badly}]}\n";

const WANTED: &str = "apiVersion: v1\nkind: ConfigMap\nmetadata: {name: a}\n\
    data: {password: new-plain-value}\n";

/// A console over a cluster where [`APPLIED`] has been applied.
async fn console(wanted: Result<&str, &str>) -> (Console<Fake, Stub>, Fake) {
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
    let source = Stub(wanted.map(str::to_string).map_err(str::to_string));
    (Console::new(cluster.clone(), source), cluster)
}

const PATHS: [&str; 5] = [
    "/api/apps",
    "/api/apps/shop",
    "/api/apps/shop/plan",
    "/api/apps/shop/drift",
    "/api/apps/shop/explain",
];

#[tokio::test]
async fn every_call_answers_without_writing_or_sending_a_value() {
    let (console, cluster) = console(Ok(WANTED)).await;
    let before = *cluster.writes.lock().unwrap();
    for path in PATHS {
        let reply = console.api(path).await;
        assert_eq!(reply.status, 200, "{path}: {}", reply.body);
        for never in ["plain-value", "digest", "it-broke-badly", "correcthorse"] {
            assert!(!reply.body.contains(never), "{path}: {}", reply.body);
        }
    }
    assert_eq!(*cluster.writes.lock().unwrap(), before);
    let plan: Value = serde_json::from_str(&console.api(PATHS[2]).await.body).unwrap();
    assert!(
        plan["apply"].to_string().contains("data.password"),
        "{plan}"
    );
}

#[tokio::test]
async fn an_error_is_not_passed_on() {
    let (console, _) = console(Err("line 3: token is hunter2")).await;
    let reply = console.api("/api/apps/shop/plan").await;
    assert_eq!(reply.status, 502);
    assert!(!reply.body.contains("hunter2"), "{}", reply.body);
}

#[tokio::test]
async fn only_configured_applications_and_known_paths() {
    let (console, _) = console(Ok(WANTED)).await;
    for path in [
        "/api/apps/other",
        "/api/apps/shop/apply",
        "/api/apps/shop/plan/x",
        "/api",
        "/api/apps/",
    ] {
        assert_eq!(console.api(path).await.status, 404, "{path}");
    }
    assert!(asset("/").is_some() && asset("/../Cargo.toml").is_none());
}
