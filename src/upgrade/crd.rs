// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! What a newer `CustomResourceDefinition` takes away from the older one.

use std::collections::{BTreeMap, HashMap};

use serde_json::{Map, Value};

use super::{Report, Severity};
use crate::object::ObjectRef;

use Severity::{Breaking, Warning};

const MAX_DEPTH: usize = 64;

pub(super) fn is_definition(object: &Value) -> bool {
    object["kind"] == "CustomResourceDefinition"
        && object["apiVersion"]
            .as_str()
            .is_some_and(|v| v.starts_with("apiextensions.k8s.io/"))
}

struct Version<'a> {
    served: bool,
    storage: bool,
    deprecated: bool,
    schema: Option<&'a Value>,
}

/// Reads both the `v1` and the `v1beta1` shape.
fn versions(crd: &Value) -> BTreeMap<&str, Version<'_>> {
    let spec = &crd["spec"];
    let shared = spec.pointer("/validation/openAPIV3Schema");
    let listed = spec["versions"].as_array().filter(|v| !v.is_empty());
    let Some(listed) = listed else {
        let single = spec["version"].as_str().map(|name| {
            let version = Version {
                served: true,
                storage: true,
                deprecated: false,
                schema: shared,
            };
            (name, version)
        });
        return single.into_iter().collect();
    };
    listed
        .iter()
        .filter_map(|v| {
            let version = Version {
                served: v["served"].as_bool().unwrap_or(false),
                storage: v["storage"].as_bool().unwrap_or(false),
                deprecated: v["deprecated"].as_bool().unwrap_or(false),
                schema: v.pointer("/schema/openAPIV3Schema").or(shared),
            };
            Some((v["name"].as_str()?, version))
        })
        .collect()
}

fn storage<'a, 'b>(
    versions: &'b BTreeMap<&'a str, Version<'a>>,
) -> Option<(&'a str, &'b Version<'a>)> {
    versions
        .iter()
        .find(|(_, v)| v.storage)
        .map(|(n, v)| (*n, v))
}

fn name(crd: &Value) -> Option<&str> {
    crd.pointer("/metadata/name").and_then(Value::as_str)
}

pub(super) fn check(objects: &[Value], previous: &[Value], report: &mut Report) {
    let old: BTreeMap<&str, &Value> = previous
        .iter()
        .filter(|o| is_definition(o))
        .filter_map(|o| Some((name(o)?, o)))
        .collect();
    let mut defined = HashMap::new();
    for new in objects.iter().filter(|o| is_definition(o)) {
        let Some(name) = name(new) else { continue };
        let label = format!("CustomResourceDefinition/{name}");
        let after = versions(new);
        let spec = &new["spec"];
        if let (Some(group), Some(kind)) = (spec["group"].as_str(), spec["names"]["kind"].as_str())
        {
            defined.insert((group, kind), versions(new));
        }
        if let Some(old) = old.get(name) {
            compare(&label, old, new, &versions(old), &after, report);
        }
    }
    for name in old.keys() {
        if !objects
            .iter()
            .any(|o| is_definition(o) && self::name(o) == Some(*name))
        {
            report.add(
                Warning,
                &format!("CustomResourceDefinition/{name}"),
                "no longer in the manifests".into(),
            );
        }
    }
    // Custom resources of the set, against the definitions of the same set.
    for object in objects {
        let Some(target) = ObjectRef::of(object) else {
            continue;
        };
        let Some((group, version)) = target.api_version.rsplit_once('/') else {
            continue;
        };
        let Some(versions) = defined.get(&(group, target.kind.as_str())) else {
            continue;
        };
        match versions.get(version) {
            Some(v) if v.served && v.deprecated => report.add(
                Warning,
                &target.to_string(),
                format!("its definition marks version {version} deprecated"),
            ),
            Some(v) if v.served => {}
            _ => report.add(
                Breaking,
                &target.to_string(),
                format!("its definition does not serve version {version}"),
            ),
        }
    }
}

fn compare(
    label: &str,
    old: &Value,
    new: &Value,
    before: &BTreeMap<&str, Version<'_>>,
    after: &BTreeMap<&str, Version<'_>>,
    report: &mut Report,
) {
    for (path, what) in [
        ("/spec/scope", "scope"),
        ("/spec/group", "group"),
        ("/spec/names/kind", "kind"),
        ("/spec/names/plural", "plural name"),
    ] {
        if old.pointer(path) != new.pointer(path) {
            report.add(Breaking, label, format!("the {what} changes"));
        }
    }
    for (name, was) in before {
        let Some(is) = after.get(name) else {
            let stored = if was.storage {
                "; it is the storage version, so the server refuses this while objects \
                 are stored in it"
            } else {
                ""
            };
            report.add(
                Breaking,
                label,
                format!("version {name} is removed{stored}"),
            );
            continue;
        };
        if was.served && !is.served {
            report.add(
                Breaking,
                label,
                format!("version {name} is no longer served"),
            );
        }
        if is.deprecated && !was.deprecated {
            report.add(Warning, label, format!("version {name} becomes deprecated"));
        }
        match (was.schema, is.schema) {
            (Some(a), Some(b)) => Diff {
                label,
                version: name,
                report,
            }
            .schema(a, b, "", 0),
            (Some(_), None) => {
                report.add(Warning, label, format!("version {name} loses its schema"))
            }
            (None, Some(_)) => report.add(
                Warning,
                label,
                format!("version {name} gains a schema; stored fields it omits are pruned"),
            ),
            (None, None) => {}
        }
    }
    let (Some((from, was)), Some((to, is))) = (storage(before), storage(after)) else {
        return;
    };
    if from == to {
        return;
    }
    report.add(
        Warning,
        label,
        format!("the storage version moves from {from} to {to}; stored objects stay in {from} until written again"),
    );
    // Without a conversion webhook only `apiVersion` is rewritten.
    let webhook = new
        .pointer("/spec/conversion/strategy")
        .and_then(Value::as_str)
        == Some("Webhook");
    // A version present on both sides was compared above.
    if !webhook && !before.contains_key(to) {
        if let (Some(a), Some(b)) = (was.schema, is.schema) {
            Diff {
                label,
                version: to,
                report,
            }
            .schema(a, b, "", 0);
        }
    }
}

struct Diff<'a> {
    label: &'a str,
    version: &'a str,
    report: &'a mut Report,
}

fn flag(schema: &Value, key: &str) -> bool {
    schema[key].as_bool().unwrap_or(false)
}

fn properties(schema: &Value) -> Option<&Map<String, Value>> {
    schema["properties"].as_object()
}

/// Whether the server keeps a field the schema does not name.
fn keeps_unknown(schema: &Value) -> bool {
    flag(schema, "x-kubernetes-preserve-unknown-fields")
        || matches!(
            schema.get("additionalProperties"),
            Some(Value::Bool(true) | Value::Object(_))
        )
}

/// Short enough for one line.
fn shown(value: &Value) -> String {
    let text = value.to_string();
    match text.char_indices().nth(60) {
        Some((end, _)) => format!("{}...", &text[..end]),
        None => text,
    }
}

impl Diff<'_> {
    fn add(&mut self, severity: Severity, path: &str, what: impl std::fmt::Display) {
        let path = if path.is_empty() { "." } else { path };
        let message = format!("version {}: {path} {what}", self.version);
        self.report.add(severity, self.label, message);
    }

    fn schema(&mut self, old: &Value, new: &Value, path: &str, depth: usize) {
        if old == new {
            return;
        }
        if depth > MAX_DEPTH {
            self.add(Warning, path, "is nested too deep to compare");
            return;
        }
        self.kind(old, new, path);
        self.bounds(old, new, path);
        self.values(old, new, path);

        if flag(old, "x-kubernetes-preserve-unknown-fields")
            && !flag(new, "x-kubernetes-preserve-unknown-fields")
        {
            self.add(Breaking, path, "no longer preserves unknown fields");
        }

        let required = |s: &Value| -> Vec<String> {
            s["required"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        };
        let before = required(old);
        for name in required(new) {
            if before.contains(&name) {
                continue;
            }
            let field = format!("{path}.{name}");
            let default = properties(new)
                .and_then(|p| p.get(&name))
                .is_some_and(|p| p.get("default").is_some());
            if default {
                self.add(Warning, &field, "becomes required and has a default");
            } else {
                self.add(Breaking, &field, "becomes required and has no default");
            }
        }

        let empty = Map::new();
        let was = properties(old).unwrap_or(&empty);
        let is = properties(new).unwrap_or(&empty);
        for (name, a) in was {
            let field = format!("{path}.{name}");
            match is.get(name) {
                Some(b) => self.schema(a, b, &field, depth + 1),
                None if keeps_unknown(new) => self.add(Warning, &field, "is no longer described"),
                None => self.add(Breaking, &field, "is removed; its stored values are pruned"),
            }
        }
        // A newly named field of a map was until now held to the map's schema.
        if let Some(a) = old.get("additionalProperties").filter(|a| a.is_object()) {
            for (name, b) in is.iter().filter(|(n, _)| !was.contains_key(*n)) {
                self.schema(a, b, &format!("{path}.{name}"), depth + 1);
            }
        }

        match (
            old.get("additionalProperties"),
            new.get("additionalProperties"),
        ) {
            (Some(a @ Value::Object(_)), Some(b @ Value::Object(_))) => {
                self.schema(a, b, &format!("{path}.*"), depth + 1)
            }
            (Some(Value::Bool(true) | Value::Object(_)), None | Some(Value::Bool(false)))
                if !flag(new, "x-kubernetes-preserve-unknown-fields") =>
            {
                self.add(Breaking, path, "no longer accepts other fields")
            }
            (Some(Value::Bool(true)), Some(Value::Object(_))) => {
                self.add(Breaking, path, "now restricts the values of other fields")
            }
            _ => {}
        }
        if let (Some(a), Some(b)) = (old.get("items"), new.get("items")) {
            self.schema(a, b, &format!("{path}[]"), depth + 1);
        }
    }

    fn kind(&mut self, old: &Value, new: &Value, path: &str) {
        // The root is always an object.
        if path.is_empty() {
            return;
        }
        let int_or_string = "x-kubernetes-int-or-string";
        if flag(old, int_or_string) || flag(new, int_or_string) {
            let was = old["type"].as_str();
            let is = new["type"].as_str();
            let fits = flag(new, int_or_string)
                && (flag(old, int_or_string) || matches!(was, Some("integer" | "string")));
            if !fits && (flag(old, int_or_string) || is.is_some()) {
                self.add(
                    Breaking,
                    path,
                    "no longer accepts the same integers or strings",
                );
            }
            return;
        }
        match (old["type"].as_str(), new["type"].as_str()) {
            (Some(a), Some(b)) if a != b && !(a == "integer" && b == "number") => {
                self.add(Breaking, path, format!("changes type from {a} to {b}"))
            }
            (None, Some(b)) => self.add(Breaking, path, format!("is now limited to type {b}")),
            _ => {}
        }
        if flag(old, "nullable") && !flag(new, "nullable") {
            self.add(Breaking, path, "no longer accepts null");
        }
    }

    fn bounds(&mut self, old: &Value, new: &Value, path: &str) {
        // `true` when a larger limit is the stricter one.
        for (key, lower) in [
            ("minimum", true),
            ("maximum", false),
            ("minLength", true),
            ("maxLength", false),
            ("minItems", true),
            ("maxItems", false),
            ("minProperties", true),
            ("maxProperties", false),
        ] {
            let Some(b) = new[key].as_f64() else { continue };
            let tighter = match old[key].as_f64() {
                Some(a) if lower => b > a,
                Some(a) => b < a,
                None => true,
            };
            if tighter {
                self.add(
                    Breaking,
                    path,
                    format!("has a stricter {key} ({})", new[key]),
                );
            }
        }
        // A boolean in this schema dialect.
        for key in ["exclusiveMinimum", "exclusiveMaximum", "uniqueItems"] {
            if !flag(old, key) && flag(new, key) {
                self.add(Breaking, path, format!("now has {key}"));
            }
        }
    }

    fn values(&mut self, old: &Value, new: &Value, path: &str) {
        match (old["enum"].as_array(), new["enum"].as_array()) {
            (Some(a), Some(b)) => {
                for value in a.iter().filter(|v| !b.contains(v)) {
                    self.add(Breaking, path, format!("no longer allows {}", shown(value)));
                }
            }
            (None, Some(_)) => self.add(Breaking, path, "is now limited to a list of values"),
            _ => {}
        }
        for key in ["pattern", "format", "multipleOf"] {
            if new.get(key).is_some() && old.get(key) != new.get(key) {
                self.add(
                    Breaking,
                    path,
                    format!("has a new {key} ({})", shown(&new[key])),
                );
            }
        }
        let rules = |s: &Value| -> Vec<Value> {
            s["x-kubernetes-validations"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|r| r["rule"].clone())
                .collect()
        };
        let before = rules(old);
        if rules(new).iter().any(|r| !before.contains(r)) {
            self.add(
                Warning,
                path,
                "has new CEL rules, which are not evaluated here",
            );
        }
        for key in ["allOf", "anyOf", "oneOf", "not"] {
            if new.get(key).is_some() && old.get(key) != new.get(key) {
                self.add(
                    Warning,
                    path,
                    format!("changes {key}, which is not judged here"),
                );
            }
        }
        for key in [
            "x-kubernetes-list-type",
            "x-kubernetes-list-map-keys",
            "x-kubernetes-map-type",
        ] {
            if old.get(key) != new.get(key) {
                self.add(Warning, path, format!("changes {key}"));
            }
        }
        if old.get("default") != new.get("default") {
            self.add(Warning, path, "changes its default");
        }
    }
}
