// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! The adapter against a fake API server.
#![cfg(feature = "kube")]

use std::sync::{Arc, Mutex};

use http::{Request, Response};
use http_body_util::BodyExt;
use kube::client::Body;
use serde_json::{json, Value};
use zyvor_dhruva::kube::KubeCluster;
use zyvor_dhruva::{Cluster, Evidence, Exclusive, ObjectRef};

#[derive(Debug)]
struct Seen {
    method: String,
    uri: String,
    content_type: String,
    body: Value,
}

type Log = Arc<Mutex<Vec<Seen>>>;

/// Answers discovery itself and hands every other request to `answer`.
fn fake(answer: impl Fn(&Seen) -> (u16, Value) + Clone + Send + 'static) -> (KubeCluster, Log) {
    let log = Log::default();
    let seen = log.clone();
    let service = tower::service_fn(move |request: Request<Body>| {
        let (answer, seen) = (answer.clone(), seen.clone());
        async move {
            let (parts, body) = request.into_parts();
            let bytes = body.collect().await.unwrap().to_bytes();
            let this = Seen {
                method: parts.method.to_string(),
                uri: parts.uri.to_string(),
                content_type: parts
                    .headers
                    .get("content-type")
                    .map(|v| v.to_str().unwrap().to_string())
                    .unwrap_or_default(),
                body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
            };
            let resource = |kind: &str, name: &str, namespaced: bool| {
                json!({"kind": kind, "name": name, "singularName": "",
                    "namespaced": namespaced, "verbs": ["get", "patch", "delete"]})
            };
            let (status, value) = match this.uri.as_str() {
                "/api/v1" => (
                    200,
                    json!({"kind": "APIResourceList", "groupVersion": "v1", "resources": [
                        resource("ConfigMap", "configmaps", true),
                        resource("Secret", "secrets", true),
                        resource("Namespace", "namespaces", false),
                    ]}),
                ),
                "/apis/example.dev/v1" => not_found(),
                _ => answer(&this),
            };
            seen.lock().unwrap().push(this);
            Ok::<_, std::convert::Infallible>(
                Response::builder()
                    .status(status)
                    .body(Body::from(value.to_string().into_bytes()))
                    .unwrap(),
            )
        }
    });
    let cluster = KubeCluster::new(kube::Client::new(service, "default"));
    (cluster, log)
}

fn status(code: u16, reason: &str, message: &str) -> (u16, Value) {
    (
        code,
        json!({"kind": "Status", "apiVersion": "v1", "status": "Failure",
            "code": code, "reason": reason, "message": message}),
    )
}

fn not_found() -> (u16, Value) {
    status(404, "NotFound", "not found")
}

fn reference(kind: &str, namespace: &str, name: &str) -> ObjectRef {
    ObjectRef {
        api_version: "v1".into(),
        kind: kind.into(),
        namespace: namespace.into(),
        name: name.into(),
    }
}

fn config_map() -> Value {
    json!({"apiVersion": "v1", "kind": "ConfigMap",
        "metadata": {"name": "a", "namespace": "ns"}, "data": {"k": "v"}})
}

fn last(log: &Log) -> Seen {
    log.lock().unwrap().pop().expect("a request")
}

#[tokio::test]
async fn get_tells_missing_from_failed() {
    let (cluster, _) = fake(|seen| match seen.uri.rsplit('/').next().unwrap() {
        "there" => (200, json!({"kind": "ConfigMap", "extra": {"kept": 1}})),
        "gone" => not_found(),
        "proxy" => (404, json!("no route")),
        _ => status(403, "Forbidden", "configmaps is forbidden"),
    });
    let get = |name| reference("ConfigMap", "ns", name);
    let found = cluster.get(&get("there")).await.unwrap().unwrap();
    assert_eq!(found["extra"]["kept"], 1);
    assert_eq!(cluster.get(&get("gone")).await.unwrap(), None);
    assert!(cluster.get(&get("proxy")).await.is_err());
    let error = cluster.get(&get("other")).await.unwrap_err();
    assert_eq!(error.0, "configmaps is forbidden");
}

#[tokio::test]
async fn apply_is_server_side_without_force() {
    let (cluster, log) = fake(|seen| (200, seen.body.clone()));
    for dry_run in [true, false] {
        let applied = cluster.apply(&config_map(), dry_run).await.unwrap();
        assert_eq!(applied, config_map());
        let seen = last(&log);
        assert_eq!(seen.method, "PATCH");
        assert_eq!(seen.content_type, "application/apply-patch+yaml");
        assert!(seen.uri.starts_with("/api/v1/namespaces/ns/configmaps/a?"));
        assert!(
            seen.uri.contains("fieldManager=zyvor-dhruva"),
            "{}",
            seen.uri
        );
        assert!(seen.uri.contains("fieldValidation=Strict"));
        assert!(!seen.uri.contains("force"));
        assert_eq!(seen.uri.contains("dryRun=All"), dry_run);
    }
    let cluster = cluster.force_conflicts();
    cluster.apply(&config_map(), false).await.unwrap();
    assert!(last(&log).uri.contains("force=true"));
}

#[tokio::test]
async fn delete_names_the_uid_and_propagation() {
    let (cluster, log) = fake(|seen| match seen.method.as_str() {
        "GET" => (200, json!({"metadata": {"uid": "u-1"}})),
        _ => (200, json!({"kind": "Status", "status": "Success"})),
    });
    cluster
        .delete(&reference("Namespace", "", "old"))
        .await
        .unwrap();
    let seen = last(&log);
    assert_eq!(seen.method, "DELETE");
    assert!(seen.uri.starts_with("/api/v1/namespaces/old"));
    assert_eq!(seen.body["preconditions"]["uid"], "u-1");
    assert_eq!(seen.body["propagationPolicy"], "Background");
}

#[tokio::test]
async fn delete_of_a_missing_object_succeeds_and_a_replaced_one_fails() {
    let (cluster, log) = fake(|_| not_found());
    let object = reference("ConfigMap", "ns", "a");
    cluster.delete(&object).await.unwrap();
    assert_eq!(last(&log).method, "GET");

    let (cluster, _) = fake(|seen| match seen.method.as_str() {
        "GET" => (200, json!({"metadata": {"uid": "u-1"}})),
        _ => status(
            409,
            "Conflict",
            "the UID in the precondition does not match",
        ),
    });
    let error = cluster.delete(&object).await.unwrap_err();
    assert!(error.0.contains("precondition"));
}

#[tokio::test]
async fn names_cannot_reach_another_path_and_scope_is_checked() {
    let (cluster, log) = fake(|_| (200, json!({})));
    for object in [
        reference("ConfigMap", "ns", ".."),
        reference("ConfigMap", "ns", "a/b"),
        reference("ConfigMap", "..", "a"),
        reference("ConfigMap", "", "a"),
        reference("Namespace", "ns", "a"),
        ObjectRef {
            api_version: "a/../v1".into(),
            ..reference("ConfigMap", "ns", "a")
        },
    ] {
        assert!(cluster.get(&object).await.is_err(), "{object}");
    }
    assert!(log.lock().unwrap().iter().all(|s| s.uri == "/api/v1"));
}

#[tokio::test]
async fn an_unknown_kind_is_an_error_not_a_deleted_object() {
    let (cluster, _) = fake(|_| not_found());
    let object = ObjectRef {
        api_version: "example.dev/v1".into(),
        ..reference("Widget", "ns", "a")
    };
    let error = cluster.delete(&object).await.unwrap_err();
    assert!(error.0.contains("Widget"), "{error}");
}

#[tokio::test]
async fn secret_values_are_not_echoed() {
    // "hunter2-password" and, decoded, "topsecret-token".
    let secret = json!({"apiVersion": "v1", "kind": "Secret",
        "metadata": {"name": "s", "namespace": "ns"},
        "stringData": {"a": "hunter2-password", "n": 918273645},
        "data": {"b": "dG9wc2VjcmV0LXRva2Vu"}});
    for (message, kept) in [
        (
            "denied: hunter2-password dG9wc2VjcmV0LXRva2Vu topsecret-token 918273645 \
             aHVudGVyMi1wYXNzd29yZA== by policy",
            "by policy",
        ),
        (
            "Secret \"s\" is invalid: data[b]: Invalid value: []byte{0x74, 0x6f}: too long",
            "data[b]",
        ),
        (
            ".stringData.n: expected string, got &value.valueUnstructured{Value:918273645}",
            ".stringData.n: expected string",
        ),
    ] {
        let (cluster, _) = fake(move |_| status(422, "Invalid", message));
        let error = cluster.apply(&secret, true).await.unwrap_err().0;
        assert!(error.contains(kept), "{error}");
        for value in [
            "hunter2",
            "dG9wc2",
            "topsecret",
            "918273645",
            "aHVudGVy",
            "0x74",
        ] {
            assert!(!error.contains(value), "{error}");
        }
    }

    let message = "ConfigMap \"a\" is invalid: data[k]: Invalid value: \"v\"";
    let (cluster, _) = fake(move |_| status(422, "Invalid", message));
    let error = cluster.apply(&config_map(), true).await.unwrap_err();
    assert_eq!(error.0, message);
}

#[tokio::test]
async fn exclusive_writes_report_who_lost() {
    let (cluster, log) = fake(|seen| match seen.method.as_str() {
        "POST" => status(409, "AlreadyExists", "exists"),
        _ => status(409, "Conflict", "changed"),
    });
    let mut object = json!({"apiVersion": "v1", "kind": "ConfigMap",
        "metadata": {"name": "a", "namespace": "n"}});
    assert!(!cluster.create(&object).await.unwrap());
    // Never an unconditional overwrite.
    assert!(cluster.replace(&object).await.is_err());
    object["metadata"]["resourceVersion"] = json!("7");
    assert!(!cluster.replace(&object).await.unwrap());
    let methods: Vec<String> = log
        .lock()
        .unwrap()
        .iter()
        .filter(|s| s.uri.starts_with("/api/v1/namespaces/n/"))
        .map(|s| s.method.clone())
        .collect();
    assert_eq!(methods, ["POST", "PUT"]);
}

#[tokio::test]
async fn explain_reads_events_and_pods_of_one_namespace() {
    let (cluster, log) = fake(|_| (200, json!({"items": [{"reason": "x"}]})));
    let object = reference("ConfigMap", "ns", "a");
    assert_eq!(cluster.events(&object, Some("u-1")).await.unwrap().len(), 1);
    let seen = last(&log);
    assert_eq!(seen.method, "GET");
    assert!(seen.uri.starts_with("/api/v1/namespaces/ns/events?"));
    assert!(
        seen.uri.contains("involvedObject.uid%3Du-1"),
        "{}",
        seen.uri
    );

    let labels = [("app".to_string(), "web".to_string())];
    cluster.pods("ns", &labels).await.unwrap();
    let seen = last(&log);
    assert!(seen.uri.starts_with("/api/v1/namespaces/ns/pods?"));
    assert!(seen.uri.contains("labelSelector=app%3Dweb"), "{}", seen.uri);

    // Neither a path nor a further selector term can be slipped in.
    assert!(cluster.pods("ns/x", &labels).await.is_err());
    let odd = [("app".to_string(), "web,x=y".to_string())];
    assert!(cluster.pods("ns", &odd).await.is_err());
    let odd = reference("ConfigMap", "ns", "a,b=c");
    assert!(cluster.events(&odd, None).await.is_err());
    assert!(log.lock().unwrap().is_empty());
}
