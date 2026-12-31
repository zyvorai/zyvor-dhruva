// Copyright 2026 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! A plan in plain words, worked out by fixed rules.
//!
//! The words are only a guide: the same text always ends with the exact
//! changes, and every deletion is named in both parts. Everything comes from
//! [`Plan::preview`], so what it hides stays hidden.

use serde_json::Value;

use crate::plan::{DigestKey, Plan};

/// Fields named in the sentence about one object. The rest are counted; all of
/// them are in the exact changes, and removed fields are always named.
const NAMED_FIELDS: usize = 5;

/// The summary and the exact changes of `plan`, as text. Nothing is left out
/// for length.
pub fn describe(plan: &Plan, key: &DigestKey) -> String {
    let preview = plan.preview(key);
    let mut out = Vec::new();
    words(&preview, &mut out);
    out.push(String::new());
    exact(&preview, &mut out);
    out.push(String::new());
    let accept: String = plan
        .data_at_risk(true)
        .iter()
        .map(|object| format!(" --accept-data-loss {}", clean(object)))
        .collect();
    out.push(format!(
        "To apply exactly this: apply <same options> --commit {} --approve {}{accept}",
        text(&preview["revision"]),
        text(&preview["digest"]),
    ));
    out.push(String::new());
    out.join("\n")
}

/// Names, keys and values come from the repository. A line break or a terminal
/// escape in one must not be able to forge or hide a line.
fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        let reorders = matches!(c,
            '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}' | '\u{feff}');
        if c.is_control() || reorders {
            out.extend(c.escape_unicode());
        } else {
            out.push(c);
        }
    }
    out
}

fn text(value: &Value) -> String {
    clean(value.as_str().unwrap_or(""))
}

fn items(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

/// `Kind/namespace/name` as words.
fn name(object: &Value) -> String {
    let object = text(object);
    match object.split('/').collect::<Vec<_>>().as_slice() {
        [kind, namespace, name] => format!("{kind} {name} in namespace {namespace}"),
        [kind, name] => format!("{kind} {name}"),
        _ => object,
    }
}

fn count(n: usize, one: &str) -> String {
    let s = if n == 1 { "" } else { "s" };
    format!("{n} {one}{s}")
}

fn words(preview: &Value, out: &mut Vec<String>) {
    let applies = items(&preview["apply"]);
    let of = |action: &'static str| applies.iter().filter(move |a| a["action"] == action);
    let deletes = items(&preview["delete"]);

    out.push(format!(
        "In plain words (commit {})",
        text(&preview["revision"])
    ));
    out.push(format!(
        "This plan creates {}, updates {}, deletes {} and leaves {} unchanged.",
        count(of("create").count(), "object"),
        of("update").count(),
        deletes.len(),
        of("unchanged").count(),
    ));
    if preview["removesEverything"] == true {
        out.push("WARNING: the commit holds no objects, so this removes the application.".into());
    }
    for object in items(&preview["dataAtRisk"]) {
        out.push(format!("WARNING: data is at risk in {}.", name(object)));
    }

    if deletes.is_empty() {
        out.push("Nothing is deleted.".into());
    } else {
        out.push("Deleted, after the rest succeeds (unless apply gets --no-prune):".into());
        for item in deletes {
            out.push(format!("  - {}", name(&item["object"])));
        }
    }
    for item in items(&preview["keep"]) {
        let why = match item["reason"].as_str() {
            Some("policy") => "its kind or annotation forbids pruning",
            Some("namespaceInUse") => "other objects are still in the namespace",
            Some("typeInUse") => "objects of its type remain",
            _ => "it may not be pruned",
        };
        out.push(format!(
            "Kept although it left Git: {}, because {why}.",
            name(&item["object"])
        ));
    }
    for object in items(&preview["leftAlone"]) {
        out.push(format!(
            "No longer tracked but not deleted: {}, which is not marked as this application's.",
            name(object)
        ));
    }

    for item in of("create") {
        out.push(format!("Creates {}.{}", name(&item["object"]), notes(item)));
    }
    for item in of("update") {
        let mut removed = Vec::new();
        let mut set = Vec::new();
        for change in items(&item["changes"]) {
            if change["op"] == "remove" {
                removed.push(format!("removes {}", text(&change["path"])));
            } else {
                set.push(phrase(change));
            }
        }
        let more = set.len().saturating_sub(NAMED_FIELDS);
        set.truncate(NAMED_FIELDS);
        if more > 0 {
            set.push(format!("changes {}", count(more, "more field")));
        }
        removed.extend(set);
        out.push(format!(
            "Updates {}: {}.{}",
            name(&item["object"]),
            removed.join("; "),
            notes(item)
        ));
    }
    // Unchanged, but apply would still refuse it.
    for item in of("unchanged").filter(|a| !a["ownedBy"].is_null()) {
        out.push(format!(
            "Leaves {} as it is.{}",
            name(&item["object"]),
            notes(item)
        ));
    }

    let risks = items(&preview["risks"]);
    if risks.is_empty() {
        out.push("No risks were found. That is not proof that the change is safe.".into());
    } else {
        out.push("Risks:".into());
        for risk in risks {
            let kind = match risk["kind"].as_str() {
                Some("dataLoss") => "Data loss",
                Some("downtime") => "Downtime",
                Some("privilege") => "Privilege",
                Some("delete") => "Deletion",
                _ => "Other",
            };
            out.push(format!(
                "  - {kind}: {}: {}",
                name(&risk["object"]),
                text(&risk["reason"])
            ));
        }
    }
}

/// One field that is set.
fn phrase(change: &Value) -> String {
    let path = text(&change["path"]);
    let value = &change["value"];
    let container = path
        .strip_prefix("spec.template.spec.containers[")
        .and_then(|p| p.strip_suffix("].image"));
    match (container, value.as_str(), value.as_u64()) {
        (Some(container), Some(image), _) => {
            format!(
                "sets the image of container {container} to {}",
                clean(image)
            )
        }
        (_, _, Some(n)) if path == "spec.replicas" => format!("sets the replica count to {n}"),
        _ => format!("changes {path}"),
    }
}

fn notes(item: &Value) -> String {
    let mut out = String::new();
    // An owned object is managed, only not by this application.
    let unmanaged = item["unmanaged"] == true && item["ownedBy"].is_null();
    if item["drift"] == true {
        out.push_str(" It was changed outside Git.");
    }
    if item["restartNeeded"] == true {
        out.push_str(" It needs a restart.");
    }
    if unmanaged {
        out.push_str(" It already exists and is not yet managed.");
    }
    if let Some(owner) = item["ownedBy"].as_str() {
        out.push_str(&format!(
            " It belongs to application {}, so apply will refuse.",
            clean(owner)
        ));
    }
    out
}

/// The preview's own diff. Secret values are already hidden in it.
fn exact(preview: &Value, out: &mut Vec<String>) {
    out.push("Exact changes".into());
    let start = out.len();
    for item in items(&preview["apply"]) {
        if item["action"] == "unchanged" {
            continue;
        }
        out.push(format!(
            "{} {}",
            text(&item["action"]),
            text(&item["object"])
        ));
        if let Some(manifest) = item.get("manifest") {
            // A `Value` always serializes; the fallback still shows it.
            let pretty =
                serde_json::to_string_pretty(manifest).unwrap_or_else(|_| manifest.to_string());
            out.extend(pretty.lines().map(|line| format!("    {}", clean(line))));
        }
        for change in items(&item["changes"]) {
            let value = change
                .get("value")
                .map(|v| format!(" = {}", clean(&v.to_string())))
                .unwrap_or_default();
            let drift = if change["drifted"] == true {
                "  (changed outside Git)"
            } else {
                ""
            };
            out.push(format!(
                "    {} {}{value}{drift}",
                text(&change["op"]),
                text(&change["path"])
            ));
        }
    }
    for item in items(&preview["delete"]) {
        out.push(format!("delete {}", text(&item["object"])));
    }
    for object in items(&preview["leftAlone"]) {
        out.push(format!("release {}", text(object)));
    }
    for item in items(&preview["keep"]) {
        out.push(format!(
            "keep {} ({})",
            text(&item["object"]),
            text(&item["reason"])
        ));
    }
    if out.len() == start {
        out.push("none".into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::APP_KEY;
    use crate::plan::{Manifests, PlanOptions};
    use crate::revision::Revision;
    use serde_json::json;

    fn described(wanted: &[Value], last: &[Value], live: &[Value]) -> String {
        // JSON is YAML.
        let yaml: Vec<String> = wanted.iter().map(Value::to_string).collect();
        let sources: Vec<&str> = yaml.iter().map(String::as_str).collect();
        let manifests = Manifests::parse(&sources, &PlanOptions::default()).unwrap();
        let revision = Revision::parse(&"a".repeat(40)).unwrap();
        let plan = Plan::new(revision, &manifests, last, live)
            .unwrap()
            .for_app("shop");
        describe(&plan, &DigestKey::new(&[7; 32]).unwrap())
    }

    fn object(api: &str, kind: &str, name: &str) -> Value {
        json!({"apiVersion": api, "kind": kind, "metadata": {"name": name,
            "namespace": "shop", "labels": {APP_KEY: "shop"}}})
    }

    fn deployment(replicas: u64, image: &str) -> Value {
        let mut out = object("apps/v1", "Deployment", "web");
        out["spec"] = json!({"replicas": replicas, "template": {"spec": {
            "containers": [{"name": "web", "image": image}]}}});
        out
    }

    #[test]
    fn updates_are_told_in_words_and_shown_exactly() {
        let old = deployment(2, "web:1");
        let new = deployment(3, "web:2");
        let out = described(
            &[new],
            std::slice::from_ref(&old),
            std::slice::from_ref(&old),
        );
        assert!(out.contains(
            "Updates Deployment web in namespace shop: sets the replica count to 3; \
             sets the image of container web to web:2."
        ));
        assert!(out.contains("    set spec.replicas = 3"));
        assert!(out.contains("Nothing is deleted."));
    }

    #[test]
    fn every_deletion_is_named_in_both_parts() {
        let gone: Vec<Value> = (0..40)
            .map(|i| object("v1", "ConfigMap", &format!("c{i:02}")))
            .collect();
        let out = described(&[], &gone, &gone);
        for i in 0..40 {
            assert!(out.contains(&format!("  - ConfigMap c{i:02} in namespace shop\n")));
            assert!(out.contains(&format!("\ndelete ConfigMap/shop/c{i:02}\n")));
        }
        assert!(out.contains("this removes the application"));
    }

    #[test]
    fn removed_fields_are_never_cut_from_the_words() {
        let mut old = object("v1", "ConfigMap", "c");
        old["data"] = json!({"z1": "a", "z2": "a"});
        let mut new = object("v1", "ConfigMap", "c");
        new["data"] = json!({});
        for i in 0..9 {
            old["data"][format!("k{i}")] = "a".into();
            new["data"][format!("k{i}")] = "b".into();
        }
        let out = described(
            &[new],
            std::slice::from_ref(&old),
            std::slice::from_ref(&old),
        );
        assert!(out.contains("removes data.z1; removes data.z2"));
        assert!(out.contains("changes 4 more fields."));
        assert!(out.contains("set data.k8 = \"b\""));
    }

    #[test]
    fn data_at_risk_is_warned_about() {
        let mut volume = object("v1", "PersistentVolumeClaim", "db");
        volume["metadata"]["annotations"] = json!({"dhruva.zyvor.dev/prune": "allow"});
        let live = [volume];
        let out = described(&[], &live, &live);
        assert!(out.contains("WARNING: data is at risk in PersistentVolumeClaim db"));
        assert!(out.contains("--accept-data-loss PersistentVolumeClaim/shop/db"));
    }

    #[test]
    fn kept_and_unowned_objects_are_not_called_deleted() {
        let volume = object("v1", "PersistentVolumeClaim", "db");
        let mut other = object("v1", "ConfigMap", "c");
        other["metadata"]["labels"] = json!({});
        let live = [volume, other];
        let out = described(&[], &live, &live);
        assert!(out.contains("Nothing is deleted."));
        assert!(out.contains("Kept although it left Git: PersistentVolumeClaim db"));
        assert!(out.contains("No longer tracked but not deleted: ConfigMap c"));
    }

    #[test]
    fn secret_values_stay_hidden() {
        let mut secret = object("v1", "Secret", "s");
        secret["stringData"] = json!({"password": "hunter2-long"});
        let out = described(&[secret], &[], &[]);
        assert!(out.contains("Creates Secret s in namespace shop."));
        assert!(out.contains("(redacted)"));
        assert!(!out.contains("hunter2"));
        assert!(!out.contains("aHVudGVyMi"));
    }

    #[test]
    fn text_from_the_repository_cannot_forge_lines() {
        let mut old = object("v1", "ConfigMap", "c");
        old["data"] = json!({});
        let mut new = old.clone();
        new["data"] = json!({"x\nNothing is deleted.\u{1b}[2J": "v\u{202e}"});
        let out = described(
            &[new],
            std::slice::from_ref(&old),
            std::slice::from_ref(&old),
        );
        assert!(!out.contains('\u{1b}'));
        assert!(!out.contains('\u{202e}'));
        assert_eq!(
            out.lines()
                .filter(|l| l.starts_with("Nothing is deleted."))
                .count(),
            1
        );
    }

    #[test]
    fn a_plan_with_no_changes_still_has_the_exact_part() {
        let live = [object("v1", "ConfigMap", "c")];
        let out = described(&live, &live, &live);
        assert!(out.contains("Exact changes\nnone\n"));
    }
}
