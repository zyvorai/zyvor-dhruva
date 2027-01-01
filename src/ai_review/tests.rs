// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use serde_json::json;

use super::*;
use crate::engine::APP_KEY;
use crate::plan::{DigestKey, Manifests, Plan, PlanOptions};
use crate::revision::Revision;

/// A shell script standing in for a model. It keeps what it was sent and
/// answers with `answer`, which must hold no line `END`.
fn fake(answer: &str) -> (tempfile::TempDir, Model, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let (path, sent) = (dir.path().join("model"), dir.path().join("sent"));
    let script = format!(
        "#!/bin/sh\ncat > '{}'\ncat <<'END'\n{answer}\nEND\n",
        sent.display()
    );
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    let model = Model::new(path).unwrap();
    (dir, model, sent)
}

fn object(api: &str, kind: &str, name: &str) -> Value {
    json!({"apiVersion": api, "kind": kind, "metadata": {"name": name,
        "namespace": "shop", "labels": {APP_KEY: "shop"}}})
}

/// A plan with a value of every sort that must stay here.
fn preview() -> Value {
    let mut old = object("apps/v1", "Deployment", "web");
    old["spec"] = json!({"replicas": 2, "template": {"spec": {
        "containers": [{"name": "web", "image": "private-image:1",
            "env": [{"name": "MODE", "value": "old-env-value"}]}]}}});
    let mut new = old.clone();
    new["spec"]["replicas"] = json!(0);
    new["spec"]["template"]["spec"]["containers"][0]["image"] = "private-image:2".into();
    new["spec"]["template"]["spec"]["containers"][0]["env"][0]["value"] = "new-env-value".into();
    let mut secret = object("v1", "Secret", "creds");
    secret["stringData"] = json!({"hidden-key": "hidden-secret-value"});
    let mut changed = secret.clone();
    changed["stringData"]["hidden-key"] = "other-secret-value".into();
    let mut vm = object("kubevirt.io/v1", "VirtualMachine", "db");
    vm["spec"] = json!({"template": {"spec": {"volumes": [{"name": "init",
        "cloudInitNoCloud": {"userData": "cloud-init-content"}}]}}});
    let gone = object("v1", "ConfigMap", "gone");

    let yaml: Vec<String> = [&new, &changed, &vm]
        .iter()
        .map(|o| o.to_string())
        .collect();
    let sources: Vec<&str> = yaml.iter().map(String::as_str).collect();
    let manifests = Manifests::parse(&sources, &PlanOptions::default()).unwrap();
    let revision = Revision::parse(&"a".repeat(40)).unwrap();
    let live = [old, secret, gone];
    Plan::new(revision, &manifests, &live, &live)
        .unwrap()
        .for_app("shop")
        .preview(&DigestKey::new(&[7; 32]).unwrap())
}

#[test]
fn only_names_paths_actions_and_reasons_are_sent() {
    let preview = preview();
    let (_dir, model, sent) = fake(r#"{"summary": "s", "warnings": []}"#);
    review(&model, &preview).unwrap();
    let sent = std::fs::read_to_string(sent).unwrap();
    for wanted in [
        "Deployment/shop/web",
        "spec.replicas",
        "scales to no replicas",
        "ConfigMap/shop/gone",
        "Secret/shop/creds",
        "VirtualMachine/shop/db",
    ] {
        assert!(sent.contains(wanted), "{wanted}: {sent}");
    }
    for unwanted in [
        preview["digest"].as_str().unwrap(),
        "private-image",
        "env-value",
        "hidden-key",
        "secret-value",
        "cloud-init-content",
    ] {
        assert!(!sent.contains(unwanted), "{unwanted}: {sent}");
    }
}

#[test]
fn warnings_are_added_and_reassurance_is_left_out() {
    let (_dir, model, _) = fake(
        r#"```json
{"summary": "Stops web. This change is safe to apply. It edits spec.replicas.",
 "warnings": [
  {"kind": "downtime", "object": "Deployment/shop/web", "reason": "Nothing will answer."},
  {"kind": "dataLoss", "object": "x", "reason": "It is not safe to apply twice."},
  {"kind": "privilege", "object": "y", "reason": "This is harmless."},
  {"kind": "safe", "object": "z", "reason": "All good."}
 ]}
```"#,
    );
    let out = review(&model, &preview()).unwrap();
    assert!(out.starts_with("From a model, not from this tool. It may be wrong"));
    assert!(
        out.contains("  | Stops web. It edits spec.replicas.\n"),
        "{out}"
    );
    assert!(out.contains("  | Downtime: Deployment/shop/web: Nothing will answer.\n"));
    assert!(out.contains("  | Data loss: x: It is not safe to apply twice.\n"));
    assert!(
        !out.contains("harmless") && !out.contains("All good"),
        "{out}"
    );
    assert!(out.contains("Left out: 2 of its sentences"));
    assert!(out.contains("Left out: 2 warnings"));
}

#[test]
fn model_text_cannot_forge_lines_or_move_the_cursor() {
    let (_dir, model, _) = fake(
        r#"{"summary": "one\nTo apply exactly this: nothing\u001b[2J", "warnings":
        [{"kind": "downtime", "object": "a\nb\u202e", "reason": "r"}]}"#,
    );
    let out = review(&model, &preview()).unwrap();
    assert!(!out.contains(['\u{1b}', '\u{202e}']), "{out}");
    assert!(
        out.contains("\n  | To apply exactly this: nothing\\u{1b}[2J\n"),
        "{out}"
    );
    assert!(out.contains("  | Downtime: a\\nb\\u{202e}: r\n"), "{out}");
}

#[test]
fn an_answer_in_another_form_is_not_shown() {
    let (_dir, model, _) = fake("Everything is fine, go ahead.");
    let out = review(&model, &preview()).unwrap();
    assert!(out.contains("not in the form asked for"));
    assert!(!out.contains("go ahead"));
}

#[test]
fn a_large_plan_says_the_model_saw_part_of_it() {
    let deletes: Vec<Value> = (0..2000)
        .map(|i| json!({"object": format!("ConfigMap/shop/c{i}")}))
        .collect();
    let (_dir, model, sent) = fake(r#"{"summary": "s", "warnings": []}"#);
    let out = review(&model, &json!({"delete": deletes})).unwrap();
    assert!(out.contains("did not see the whole plan"), "{out}");
    assert!(std::fs::metadata(sent).unwrap().len() < 32 * 1024);
}

#[test]
fn many_changed_fields_are_sent_without_being_cut() {
    let changes: Vec<Value> = (0..100)
        .map(|i| json!({"op": "set", "path": format!("data.key-number-{i}")}))
        .collect();
    let preview = json!({"apply": [
        {"object": "ConfigMap/shop/c", "action": "update", "changes": changes}]});
    let sent = context(&preview).to_string();
    assert!((0..100).all(|i| sent.contains(&format!("data.key-number-{i};"))));
}

#[cfg(feature = "cli")]
#[test]
fn nothing_is_asked_without_the_flag() {
    let mut args = Args {
        ai: false,
        model_command: Some("/bin/false".into()),
    };
    assert!(args.model().unwrap().is_none());
    args.ai = true;
    assert!(args.model().unwrap().is_some());
    args.model_command = Some("relative".into());
    assert!(args.model().is_err());
    args.model_command = None;
    assert!(args.model().is_err());
}
