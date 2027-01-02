// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

use serde_json::{json, Value};

use super::*;
use crate::cluster::ClusterError;
use crate::engine::APP_KEY;
use crate::flow::Summary;
use crate::plan::PlanOptions;
use crate::render::Policy;
use crate::revision::Revision;

/// Reads only: writing to it fails the test.
struct Fake(Vec<Value>);

impl Cluster for Fake {
    async fn get(&self, object: &ObjectRef) -> Result<Option<Value>, ClusterError> {
        let found = self
            .0
            .iter()
            .find(|o| ObjectRef::of(o).is_some_and(|r| identity(&r) == identity(object)));
        Ok(found.cloned())
    }

    async fn apply(&self, _: &Value, _: bool) -> Result<Value, ClusterError> {
        panic!("advice must not write")
    }

    async fn delete(&self, _: &ObjectRef) -> Result<(), ClusterError> {
        panic!("advice must not delete")
    }
}

fn object(api: &str, kind: &str, name: &str, body: Value) -> Value {
    let mut out = json!({"apiVersion": api, "kind": kind,
        "metadata": {"name": name, "namespace": "default", "labels": {APP_KEY: "shop"}}});
    for (key, value) in body.as_object().unwrap() {
        out[key] = value.clone();
    }
    out
}

fn claim(name: &str) -> Value {
    object(
        "v1",
        CLAIM,
        name,
        json!({"spec": {"storageClassName": "a"}}),
    )
}

fn web(app: &str, image: &str) -> Value {
    object(
        "apps/v1",
        "Deployment",
        "web",
        json!({"spec": {"selector": {"matchLabels": {"app": app}},
            "template": {"spec": {"containers": [{"name": "web", "image": image}],
                "volumes": [{"name": "d", "persistentVolumeClaim": {"claimName": "media"}}]}}}}),
    )
}

fn config(value: &str) -> Value {
    object("v1", "ConfigMap", "settings", json!({"data": {"v": value}}))
}

fn run(commit: char, status: &str) -> Summary {
    Summary {
        commit: commit.to_string().repeat(40),
        status: status.into(),
        error: Some("password=hunter2".into()),
        rendered: None,
        started: None,
        finished: None,
        approved_by: None,
    }
}

fn state(last: Vec<Value>, history: Vec<Summary>) -> State {
    State {
        record: None,
        last,
        history,
    }
}

async fn advice(cluster: &Fake, target: &[Value], state: &State) -> Advice {
    let yaml: String = target.iter().map(|o| format!("---\n{o}\n")).collect();
    let revision = flow::rollback_target(state, None).unwrap();
    let deployment = Deployment {
        app: "shop",
        revision,
        yaml: &yaml,
        plan_options: PlanOptions::default(),
        policy: Policy::new(["default"]),
    };
    advise(cluster, &deployment, state).await.unwrap()
}

fn has(advice: &Advice, level: Level, object: &str, part: &str) -> bool {
    advice
        .findings
        .iter()
        .any(|f| f.level == level && f.object == object && f.what.contains(part))
}

#[tokio::test]
async fn says_what_does_not_come_back() {
    let job = object("batch/v1", "Job", "migrate", json!({}));
    let applied = vec![
        web("new", "web:2"),
        config("hunter3"),
        claim("media"),
        job.clone(),
    ];
    let mut live = applied.clone();
    live[0]["spec"]["template"]["spec"]["containers"][0]["image"] = "web:hand".into();
    let history = vec![run('a', "succeeded"), run('b', "succeeded")];
    let state = state(applied, history);
    // The target has a claim that has since been deleted, and no `media`.
    let target = [web("old", "web:1"), config("hunter2"), claim("cache")];
    let found = advice(&Fake(live), &target, &state).await;

    assert_eq!(found.target, "a".repeat(40));
    assert_eq!(found.applied, Some("b".repeat(40)));
    let web = "Deployment/default/web";
    assert!(has(&found, Level::Refused, web, "spec.selector"));
    assert!(has(&found, Level::Uncertain, web, "changed outside Git"));
    let media = "PersistentVolumeClaim/default/media";
    assert!(has(&found, Level::NotReverted, media, "prune rule"));
    assert!(has(&found, Level::NotReverted, media, "data written"));
    let cache = "PersistentVolumeClaim/default/cache";
    assert!(has(&found, Level::NotReverted, cache, "does not come back"));
    assert!(has(
        &found,
        Level::NotReverted,
        "Job/default/migrate",
        "migration"
    ));
    let settings = "ConfigMap/default/settings";
    assert!(has(&found, Level::Uncertain, settings, "restarted"));
    assert!(has(&found, Level::Uncertain, "", "database"));
    // A claim that does not exist has no data to keep.
    assert!(!has(&found, Level::NotReverted, cache, "data written"));

    let text = found.text();
    assert!(text.contains("Will NOT be reverted:"));
    assert!(text.contains(&format!("--commit {}", "a".repeat(40))));
    assert!(!text.contains("--approve"));
    let sent = found.bundle().to_string();
    for value in ["hunter", "web:1", "web:2", "web:hand"] {
        assert!(!sent.contains(value) && !text.contains(value), "{value}");
    }
    assert!(sent.contains(media));
}

#[tokio::test]
async fn schemas_and_immutable_objects() {
    let definition = |version: &str| {
        let mut out = object(
            "apiextensions.k8s.io/v1",
            CRD,
            "carts.shop.example",
            json!({"spec": {"group": "shop.example", "names": {"kind": "Cart"},
                "versions": [{"name": version}]}}),
        );
        out["metadata"].as_object_mut().unwrap().remove("namespace");
        out
    };
    let fixed = |value: &str| {
        let mut out = config(value);
        out["immutable"] = true.into();
        out
    };
    let applied = vec![definition("v2"), fixed("2")];
    let history = vec![run('a', "succeeded"), run('b', "failed")];
    let state = state(applied.clone(), history);
    let yaml: String = [definition("v1"), fixed("1")]
        .iter()
        .map(|o| format!("---\n{o}\n"))
        .collect();
    let deployment = Deployment {
        app: "shop",
        revision: Revision::parse(&"a".repeat(40)).unwrap(),
        yaml: &yaml,
        plan_options: PlanOptions::default(),
        policy: Policy::new(["default"]).allow_cluster_kind("apiextensions.k8s.io", CRD),
    };
    let found = advise(&Fake(applied), &deployment, &state).await.unwrap();
    assert!(has(
        &found,
        Level::Uncertain,
        "CustomResourceDefinition/carts.shop.example",
        "schema"
    ));
    assert!(has(
        &found,
        Level::Refused,
        "ConfigMap/default/settings",
        "data.v"
    ));
    assert!(found.notes.iter().any(|n| n.contains("failed")));
    assert!(found.notes.iter().any(|n| n.contains("last applied")));
}

#[test]
fn says_when_the_target_was_rolled_back_from() {
    let history = vec![
        run('c', "succeeded"),
        run('a', "succeeded"),
        run('b', "succeeded"),
        run('a', "succeeded"),
    ];
    let state = state(Vec::new(), history);
    let (notes, others) = choice(&state, &"b".repeat(40));
    assert!(notes.iter().any(|n| n.contains("rolled back from")));
    assert_eq!(others, ["c".repeat(40)]);
    let (notes, _) = choice(&state, &"c".repeat(40));
    assert!(!notes.iter().any(|n| n.contains("rolled back from")));
}

#[test]
fn names_cannot_add_lines() {
    let advice = Advice {
        applied: None,
        target: "a".repeat(40),
        notes: Vec::new(),
        others: Vec::new(),
        findings: vec![Finding {
            level: Level::Uncertain,
            object: "ConfigMap/a\n  dhruva apply".into(),
            what: "x\u{1b}[2J".into(),
        }],
    };
    let text = advice.text();
    assert!(!text.contains('\u{1b}'));
    assert!(!text.contains("\n  dhruva apply"));
}

#[cfg(unix)]
#[test]
fn a_model_is_asked_only_when_wanted_and_its_note_is_marked() {
    use std::os::unix::fs::PermissionsExt;
    assert!(model(false, Some("/bin/cat".into())).unwrap().is_none());
    assert!(model(true, None).is_err());
    assert!(model(true, Some("cat".into())).is_err());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("model");
    let script = "#!/bin/sh\nprintf 'fine\\n\\033[2JTo roll back\\n'\n";
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    let model = model(true, Some(path)).unwrap().unwrap();
    let note = note(&model, &json!({})).unwrap();
    assert!(note.contains("may be wrong"));
    assert!(note.contains("\n  | fine\n  | \\u{1b}[2JTo roll back\n"));
}
