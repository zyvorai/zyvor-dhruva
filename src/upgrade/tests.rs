// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

use serde_json::{json, Value};

use super::*;

fn release(text: &str) -> Release {
    Release::parse(text).unwrap()
}

fn object(api_version: &str, kind: &str) -> Value {
    json!({"apiVersion": api_version, "kind": kind, "metadata": {"name": "a"}})
}

fn check(objects: &[Value], target: &str) -> Report {
    advise(objects, &[], release(target))
}

fn messages(report: &Report, severity: Severity) -> Vec<&str> {
    report
        .findings()
        .iter()
        .filter(|f| f.severity == severity)
        .map(|f| f.message.as_str())
        .collect()
}

#[test]
fn releases() {
    for text in ["1.32", "v1.32", "1.32.4", "v1.32.4+k3s1", "1.32+"] {
        assert_eq!(release(text).to_string(), "1.32", "{text}");
    }
    for text in ["", "1", "2.0", "1.x", "1.32x"] {
        assert_eq!(Release::parse(text), None, "{text}");
    }
}

#[test]
fn removal_depends_on_the_target() {
    let cron = [object("batch/v1beta1", "CronJob")];
    assert_eq!(check(&cron, "1.20"), Report::default());
    let before = check(&cron, "1.24");
    assert!(!before.is_breaking());
    assert!(messages(&before, Severity::Warning)[0].contains("removed in 1.25"));
    let at = check(&cron, "1.25");
    assert!(at.is_breaking());
    assert!(at.findings()[0].message.contains("use batch/v1,"));
    assert_eq!(
        check(&[object("batch/v1", "CronJob")], "1.36"),
        Report::default()
    );
}

#[test]
fn a_removed_replacement_is_followed() {
    let flow = [object("flowcontrol.apiserver.k8s.io/v1beta1", "FlowSchema")];
    let message = |t| check(&flow, t).findings()[0].message.clone();
    assert!(message("1.26").contains("use flowcontrol.apiserver.k8s.io/v1beta2,"));
    assert!(message("1.32").contains("use flowcontrol.apiserver.k8s.io/v1,"));
}

#[test]
fn a_replacement_that_ends_without_one() {
    let psp = [object("extensions/v1beta1", "PodSecurityPolicy")];
    let message = |t| check(&psp, t).findings()[0].message.clone();
    assert!(message("1.24").contains("use policy/v1beta1,"));
    assert!(!message("1.25").contains("use policy/v1beta1"));
    assert!(message("1.25").contains("Pod Security Admission"));
}

#[test]
fn a_kind_decides_as_much_as_the_group() {
    // The same group and version is removed for one kind and not another.
    let report = check(
        &[
            object("storage.k8s.io/v1beta1", "VolumeAttributesClass"),
            object("extensions/v1beta1", "Ingress"),
        ],
        "1.36",
    );
    assert_eq!(messages(&report, Severity::Breaking).len(), 1);
    assert!(messages(&report, Severity::Warning)[0].contains("deprecated since 1.34"));
}

#[test]
fn deprecated_without_removal() {
    let endpoints = [object("v1", "Endpoints")];
    assert_eq!(check(&endpoints, "1.32"), Report::default());
    let report = check(&endpoints, "1.33");
    assert!(!report.is_breaking());
    assert!(report.findings()[0].message.contains("EndpointSlice"));
}

#[test]
fn the_table_is_consistent() {
    let mut seen = std::collections::HashSet::new();
    for api in apis::APIS {
        for kind in api.kinds {
            assert!(seen.insert((api.api_version, kind)), "{kind} twice");
        }
        if let Some(removed) = api.removed {
            assert!(api.deprecated < removed, "{}", api.api_version);
        }
    }
}

fn crd(versions: Value) -> Value {
    json!({
        "apiVersion": "apiextensions.k8s.io/v1",
        "kind": "CustomResourceDefinition",
        "metadata": {"name": "disks.example.com"},
        "spec": {
            "group": "example.com",
            "scope": "Namespaced",
            "names": {"kind": "Disk", "plural": "disks"},
            "versions": versions,
        },
    })
}

fn version(name: &str, served: bool, storage: bool, spec: Value) -> Value {
    json!({"name": name, "served": served, "storage": storage, "schema": {"openAPIV3Schema": {
        "type": "object", "properties": {"spec": spec},
    }}})
}

fn schema_change(old: Value, new: Value) -> Report {
    let old = crd(json!([version("v1", true, true, old)]));
    let new = crd(json!([version("v1", true, true, new)]));
    advise(&[new], &[old], release("1.34"))
}

#[test]
fn tighter_schemas_break() {
    let object = |p: Value| json!({"type": "object", "properties": {"a": p}});
    for (old, new, expected) in [
        (
            json!({"type": "string"}),
            json!({"type": "integer"}),
            "changes type",
        ),
        (
            json!({"type": "number"}),
            json!({"type": "integer"}),
            "changes type",
        ),
        (json!({}), json!({"enum": ["x"]}), "list of values"),
        (
            json!({"enum": ["x", "y"]}),
            json!({"enum": ["x"]}),
            "no longer allows \"y\"",
        ),
        (
            json!({"maximum": 9}),
            json!({"maximum": 8}),
            "stricter maximum",
        ),
        (json!({}), json!({"minLength": 1}), "stricter minLength"),
        (json!({}), json!({"pattern": "^a$"}), "new pattern"),
        (
            json!({"nullable": true}),
            json!({}),
            "no longer accepts null",
        ),
        (
            json!({"x-kubernetes-int-or-string": true}),
            json!({"type": "integer"}),
            "integers or strings",
        ),
    ] {
        let report = schema_change(object(old), object(new));
        let found = messages(&report, Severity::Breaking);
        assert!(
            found.iter().any(|m| m.contains(expected)),
            "{expected}: {found:?}"
        );
        assert!(found[0].starts_with("version v1: .spec.a "), "{found:?}");
    }
}

#[test]
fn looser_schemas_do_not() {
    let object = |p: Value| json!({"type": "object", "properties": {"a": p}});
    for (old, new) in [
        (json!({"type": "integer"}), json!({"type": "number"})),
        (json!({"enum": ["x"]}), json!({"enum": ["x", "y"]})),
        (json!({"maximum": 8, "pattern": "a"}), json!({"maximum": 9})),
        (
            json!({"type": "string"}),
            json!({"type": "string", "nullable": true}),
        ),
        (
            json!({"type": "integer"}),
            json!({"x-kubernetes-int-or-string": true}),
        ),
    ] {
        let report = schema_change(object(old.clone()), object(new.clone()));
        assert_eq!(report, Report::default(), "{old} to {new}");
    }
}

#[test]
fn removed_and_newly_required_fields() {
    let report = schema_change(
        json!({"type": "object", "properties": {
            "gone": {"type": "string"},
            "list": {"type": "array", "items": {"type": "object", "properties": {"x": {}}}},
        }}),
        json!({"type": "object", "required": ["must", "filled"], "properties": {
            "must": {"type": "string"},
            "filled": {"type": "string", "default": "d"},
            "list": {"type": "array", "items": {"type": "object"}},
        }}),
    );
    let breaking = messages(&report, Severity::Breaking).join("\n");
    assert!(breaking.contains(".spec.gone is removed"), "{breaking}");
    assert!(breaking.contains(".spec.list[].x is removed"), "{breaking}");
    assert!(
        breaking.contains(".spec.must becomes required"),
        "{breaking}"
    );
    assert!(!breaking.contains("filled"), "{breaking}");
    assert!(messages(&report, Severity::Warning)[0].contains("filled"));
}

#[test]
fn unknown_fields() {
    let preserve = json!({"type": "object", "x-kubernetes-preserve-unknown-fields": true});
    let report = schema_change(preserve, json!({"type": "object"}));
    assert!(report.is_breaking());
    let map = json!({"type": "object", "additionalProperties": {"type": "string"}});
    let report = schema_change(map.clone(), json!({"type": "object"}));
    assert!(report.is_breaking());
    let named = json!({"type": "object", "additionalProperties": {"type": "string"},
        "properties": {"a": {"type": "integer"}}});
    assert!(schema_change(map, named).is_breaking());
}

#[test]
fn versions_of_a_definition() {
    let spec = || json!({"type": "object"});
    let old = crd(json!([
        version("v1alpha1", true, false, spec()),
        version("v1beta1", true, true, spec()),
    ]));
    let new = crd(json!([
        version("v1beta1", false, false, spec()),
        version("v1", true, true, spec()),
    ]));
    let report = advise(&[new], &[old], release("1.34"));
    let breaking = messages(&report, Severity::Breaking).join("\n");
    assert!(breaking.contains("v1alpha1 is removed"), "{breaking}");
    assert!(
        breaking.contains("v1beta1 is no longer served"),
        "{breaking}"
    );
    assert!(messages(&report, Severity::Warning)[0].contains("from v1beta1 to v1"));
}

#[test]
fn a_new_storage_version_without_conversion_prunes() {
    let old = crd(json!([version(
        "v1beta1",
        true,
        true,
        json!({"type": "object", "properties": {"size": {}}})
    )]));
    let mut new = crd(json!([
        version(
            "v1beta1",
            true,
            false,
            json!({"type": "object", "properties": {"size": {}}})
        ),
        version("v1", true, true, json!({"type": "object"})),
    ]));
    assert!(advise(
        std::slice::from_ref(&new),
        std::slice::from_ref(&old),
        release("1.34")
    )
    .is_breaking());
    new["spec"]["conversion"] = json!({"strategy": "Webhook"});
    assert!(!advise(&[new], &[old], release("1.34")).is_breaking());
}

#[test]
fn scope_and_the_old_shape() {
    let old = json!({
        "apiVersion": "apiextensions.k8s.io/v1beta1",
        "kind": "CustomResourceDefinition",
        "metadata": {"name": "disks.example.com"},
        "spec": {
            "group": "example.com",
            "scope": "Cluster",
            "names": {"kind": "Disk", "plural": "disks"},
            "version": "v1",
            "validation": {"openAPIV3Schema": {"properties": {"spec": {}}}},
        },
    });
    let new = crd(json!([version("v1", true, true, json!({}))]));
    let report = advise(&[new], &[old], release("1.34"));
    assert_eq!(messages(&report, Severity::Breaking), ["the scope changes"]);
}

#[test]
fn resources_of_the_set_use_served_versions() {
    let mut definition = crd(json!([
        version("v1alpha1", false, false, json!({})),
        version("v1beta1", true, false, json!({})),
        version("v1", true, true, json!({})),
    ]));
    definition["spec"]["versions"][1]["deprecated"] = json!(true);
    let of = |v: &str| object(&format!("example.com/{v}"), "Disk");
    let report = check(
        &[definition, of("v1alpha1"), of("v1beta1"), of("v1")],
        "1.34",
    );
    assert_eq!(messages(&report, Severity::Breaking).len(), 1);
    assert_eq!(messages(&report, Severity::Warning).len(), 1);
}

#[test]
fn hostile_text_is_escaped_and_bounded() {
    let many: serde_json::Map<_, _> = (0..2000)
        .map(|i| (format!("f{i}\u{1b}[2J\u{202e}"), json!({})))
        .collect();
    let report = schema_change(
        json!({"type": "object", "properties": many}),
        json!({"type": "object"}),
    );
    assert!(report.is_truncated());
    assert_eq!(report.findings().len(), MAX_FINDINGS);
    let text = report.to_string();
    assert!(!text.contains(['\u{1b}', '\u{202e}']));
    assert_eq!(report.to_json()["breaking"], true);
}
