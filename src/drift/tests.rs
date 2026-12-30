// Copyright 2026 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

use std::collections::BTreeMap;

use serde_json::json;

use super::*;
use crate::engine::Record;
use crate::plan::PlanOptions;
use crate::render::Policy;
use crate::revision::Revision;

#[derive(Default)]
struct Fake(BTreeMap<String, Value>);

impl Cluster for Fake {
    async fn get(&self, object: &ObjectRef) -> Result<Option<Value>, ClusterError> {
        Ok(self.0.get(&object.to_string()).cloned())
    }

    async fn apply(&self, _: &Value, _: bool) -> Result<Value, ClusterError> {
        panic!("triage wrote")
    }

    async fn delete(&self, _: &ObjectRef) -> Result<(), ClusterError> {
        panic!("triage deleted")
    }
}

fn entry(manager: &str, fields: Value) -> Value {
    json!({"manager": manager, "operation": "Update", "time": "2026-01-02T03:04:05Z",
        "fieldsType": "FieldsV1", "fieldsV1": fields})
}

fn deploy(replicas: u32, image: &str) -> Value {
    json!({"apiVersion": "apps/v1", "kind": "Deployment",
        "metadata": {"name": "web", "namespace": "default"},
        "spec": {"replicas": replicas, "template": {"spec": {
            "containers": [{"name": "web", "image": image}]}}}})
}

fn with_managers(mut object: Value, entries: Vec<Value>) -> Value {
    object["metadata"]["managedFields"] = entries.into();
    object
}

async fn run(desired: &Value, last: Vec<Value>, live: Vec<Value>) -> Report {
    let mut cluster = Fake::default();
    for object in live {
        let name = ObjectRef::of(&object).unwrap().to_string();
        cluster.0.insert(name, object);
    }
    let yaml = desired.to_string();
    let revision = Revision::parse(&"ab".repeat(20)).unwrap();
    let state = State {
        record: Some(Record {
            app: "shop".into(),
            commit: revision.clone(),
            status: Status::Succeeded,
            error: None,
            results: Vec::new(),
            applied: Vec::new(),
        }),
        last,
        history: Vec::new(),
    };
    let deployment = Deployment {
        app: "shop",
        revision,
        yaml: &yaml,
        plan_options: PlanOptions::default(),
        policy: Policy::new(["default"]).allow_kind("", "Secret"),
    };
    triage(&cluster, &deployment, &state).await.unwrap()
}

fn image_fields() -> Value {
    json!({"f:spec": {"f:template": {"f:spec": {"f:containers": {
        "k:{\"name\":\"web\"}": {".": {}, "f:image": {}}}}}}})
}

#[tokio::test]
async fn a_kubectl_edit_is_named_and_suggested_for_revert() {
    let git = deploy(2, "a:1");
    let live = with_managers(
        deploy(2, "a:2"),
        vec![
            entry(owners::OURS, json!({"f:spec": {"f:replicas": {}}})),
            entry("kubectl-edit", image_fields()),
        ],
    );
    let report = run(&git, vec![git.clone()], vec![live]).await;
    let field = &report.objects[0].fields[0];
    assert_eq!(field.path, "spec.template.spec.containers[web].image");
    assert_eq!(field.git, Git::Unchanged);
    assert_eq!(field.writers.len(), 1);
    assert_eq!(field.writers[0].manager, "kubectl-edit");
    assert_eq!(field.suggestion, Suggestion::Revert);
    assert!(report.objects[0].additions.is_empty());
    let text = report.text();
    assert!(text.contains("kubectl-edit") && !text.contains("a:2"));
}

#[tokio::test]
async fn an_autoscaler_is_suggested_for_adoption() {
    let git = deploy(2, "a:1");
    let fields = json!({"f:spec": {"f:replicas": {}}});
    let mut scaler = entry("kube-controller-manager", fields);
    scaler["subresource"] = "scale".into();
    let live = with_managers(deploy(7, "a:1"), vec![scaler]);
    let report = run(&git, vec![git.clone()], vec![live]).await;
    assert_eq!(report.objects[0].fields[0].suggestion, Suggestion::Adopt);
}

#[tokio::test]
async fn a_change_on_both_sides_is_left_to_the_person() {
    let edit = entry("kubectl-edit", image_fields());
    let live = with_managers(deploy(2, "a:2"), vec![edit]);
    let report = run(&deploy(2, "a:3"), vec![deploy(2, "a:1")], vec![live]).await;
    let field = &report.objects[0].fields[0];
    assert_eq!(field.git, Git::Changed);
    assert_eq!(field.suggestion, Suggestion::Review);
}

#[tokio::test]
async fn a_change_only_in_git_is_not_drift() {
    let ours = entry(owners::OURS, image_fields());
    let live = with_managers(deploy(2, "a:1"), vec![ours]);
    let report = run(&deploy(2, "a:3"), vec![deploy(2, "a:1")], vec![live]).await;
    assert!(report.objects.is_empty());
    assert!(report.text().contains("No drift found."));
}

#[tokio::test]
async fn a_hand_removed_field_has_no_writer() {
    let git = deploy(2, "a:1");
    let mut live = deploy(2, "a:1");
    live["spec"].as_object_mut().unwrap().remove("replicas");
    let patch = entry("kubectl-patch", json!({"f:spec": {"f:paused": {}}}));
    let live = with_managers(live, vec![patch]);
    let report = run(&git, vec![git.clone()], vec![live]).await;
    let object = &report.objects[0];
    assert_eq!(object.fields[0].suggestion, Suggestion::Review);
    assert!(object.fields[0].writers.is_empty());
    assert_eq!(object.writers[0].manager, "kubectl-patch");
}

#[tokio::test]
async fn what_others_added_is_listed_and_status_is_not() {
    let git = deploy(2, "a:1");
    let mut live = deploy(2, "a:1");
    live["metadata"]["annotations"] = json!({"team": "x"});
    live["spec"]["template"]["spec"]["containers"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name": "debug", "image": "busybox"}));
    let added = json!({
        "f:metadata": {"f:annotations": {".": {}, "f:team": {}}},
        "f:spec": {"f:template": {"f:spec": {"f:containers": {
            "k:{\"name\":\"debug\"}": {".": {}, "f:image": {}, "f:name": {}}}}}}});
    let mut status = entry("kube-controller-manager", json!({"f:status": {"f:x": {}}}));
    status["subresource"] = "status".into();
    let live = with_managers(live, vec![entry("kubectl-edit", added), status]);
    let report = run(&git, vec![git.clone()], vec![live]).await;
    let paths: Vec<&str> = report.objects[0]
        .additions
        .iter()
        .map(|a| a.path.as_str())
        .collect();
    assert_eq!(
        paths,
        [
            "metadata.annotations.team",
            "spec.template.spec.containers[debug]"
        ]
    );
}

#[tokio::test]
async fn a_deleted_disk_is_not_suggested_for_plain_recreation() {
    let claim = json!({"apiVersion": "v1", "kind": "PersistentVolumeClaim",
        "metadata": {"name": "d", "namespace": "default"}, "spec": {}});
    let report = run(&claim, vec![claim.clone()], Vec::new()).await;
    assert!(report.objects[0].deleted && report.objects[0].recreate_loses_data);
    assert!(report.text().contains("not the data it held"));
}

#[tokio::test]
async fn secret_values_never_appear() {
    let git = json!({"apiVersion": "v1", "kind": "Secret",
        "metadata": {"name": "s", "namespace": "default"},
        "stringData": {"token": "from-git-value"}});
    let live = with_managers(
        json!({"apiVersion": "v1", "kind": "Secret",
            "metadata": {"name": "s", "namespace": "default"},
            "data": {"token": "aGFuZC12YWx1ZQ=="}}),
        vec![entry("kubectl-edit", json!({"f:data": {"f:token": {}}}))],
    );
    let report = run(&git, vec![git.clone()], vec![live]).await;
    let field = &report.objects[0].fields[0];
    assert_eq!(field.git, Git::Unchanged);
    assert_eq!(field.writers[0].manager, "kubectl-edit");
    let all = format!("{}{}", report.text(), report.to_json());
    for secret in ["from-git-value", "aGFuZC12YWx1ZQ==", "hand-value"] {
        assert!(!all.contains(secret), "{secret}");
    }
}

#[tokio::test]
async fn a_manager_name_cannot_write_to_the_terminal() {
    let git = deploy(2, "a:1");
    let evil = entry("evil\u{1b}[2J\n\u{202e}", image_fields());
    let live = with_managers(deploy(2, "a:2"), vec![evil]);
    let report = run(&git, vec![git.clone()], vec![live]).await;
    let text = report.text();
    assert!(!text.contains('\u{1b}') && !text.contains('\u{202e}'));
    assert_eq!(report.objects[0].fields[0].suggestion, Suggestion::Review);
}
