// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! Compares the rendered manifests of two environments and says which
//! differences look intended and which look like mistakes.
//!
//! Read only, and decided by fixed rules on the two sets of objects: no cluster
//! and no model. A verdict is a guess about what someone meant, so every
//! difference is listed with the rule that judged it. Values are left out unless
//! the rules know them to be harmless, and nothing from a Secret is ever shown.

#[cfg(feature = "cli")]
pub mod cli;
mod env;
mod rules;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde_json::{json, Value};

use crate::diff::{render, Segment};
use crate::object::ObjectRef;
use crate::plan::Manifests;

pub use env::EnvNames;

/// Ordered so that what needs attention sorts first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Verdict {
    Accidental,
    Unclear,
    Intended,
}

impl Verdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Accidental => "accidental",
            Self::Unclear => "unclear",
            Self::Intended => "intended",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub verdict: Verdict,
    /// The object in the first environment, or in the only one that has it.
    pub object: String,
    /// Empty when the finding is about the whole object.
    pub field: String,
    pub reason: &'static str,
    /// Only values known to be harmless.
    pub from: Option<String>,
    pub to: Option<String>,
}

/// One environment: its objects and the names it goes by.
pub struct Side<'a> {
    pub manifests: &'a Manifests,
    pub names: &'a EnvNames,
}

/// The findings, those most likely to be mistakes first.
pub fn compare(from: Side<'_>, to: Side<'_>) -> Vec<Finding> {
    // A name both environments go by cannot tell them apart.
    let (a_names, b_names) = from.names.distinct(to.names);
    let a = prepare(from.manifests, &a_names);
    let b = prepare(to.manifests, &b_names);
    let (pairs, only_a, only_b) = pair(&a, &b);

    let mut out = Vec::new();
    for (x, y) in pairs {
        let (x, y) = (&a[x], &b[y]);
        let label = if x.target == y.target {
            x.target.to_string()
        } else {
            format!("{} -> {}", x.target, y.target)
        };
        let context = Context {
            label: &label,
            kind: &x.target.kind,
            names: (&a_names, &b_names),
        };
        walk(
            &context,
            &mut Vec::new(),
            Some(&x.object),
            Some(&y.object),
            &mut out,
        );
    }
    for (only, second, objects) in [(only_a, false, &a), (only_b, true, &b)] {
        for i in only {
            let target = &objects[i].target;
            let (verdict, reason) = rules::lone_object(&target.kind, second);
            out.push(Finding {
                verdict,
                object: target.to_string(),
                field: String::new(),
                reason,
                from: None,
                to: None,
            });
        }
    }
    mentions(&a, &b_names, false, &mut out);
    mentions(&b, &a_names, true, &mut out);

    out.sort_by(|x, y| (x.verdict, &x.object, &x.field).cmp(&(y.verdict, &y.object, &y.field)));
    out
}

/// The findings as JSON.
pub fn report(findings: &[Finding]) -> Value {
    let count = |v: Verdict| findings.iter().filter(|f| f.verdict == v).count();
    let list: Vec<Value> = findings
        .iter()
        .map(|f| {
            let mut item = json!({
                "verdict": f.verdict.as_str(),
                "object": f.object,
                "reason": f.reason,
            });
            if !f.field.is_empty() {
                item["field"] = f.field.clone().into();
            }
            if let Some(value) = &f.from {
                item["from"] = value.clone().into();
            }
            if let Some(value) = &f.to {
                item["to"] = value.clone().into();
            }
            item
        })
        .collect();
    json!({
        "summary": {
            "accidental": count(Verdict::Accidental),
            "unclear": count(Verdict::Unclear),
            "intended": count(Verdict::Intended),
        },
        "findings": list,
    })
}

struct Prepared {
    /// As rendered, for showing.
    target: ObjectRef,
    /// With generated name suffixes removed, and no name or namespace.
    object: Value,
    group: String,
    /// Name and namespace without the environment's names.
    name: String,
    namespace: String,
}

/// Kustomize appends a hash of the content to generated ConfigMaps and Secrets.
fn unhashed(name: &str) -> Option<&str> {
    let (base, hash) = name.rsplit_once('-')?;
    let generated = hash.len() == 10
        && hash.chars().all(|c| "bcdfghkmt2456789".contains(c))
        && hash.chars().any(|c| c.is_ascii_digit());
    (generated && !base.is_empty()).then_some(base)
}

fn rename(value: &mut Value, names: &HashMap<String, String>) {
    match value {
        Value::String(s) => {
            if let Some(new) = names.get(s.as_str()) {
                s.clone_from(new);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|v| rename(v, names)),
        Value::Object(map) => map.values_mut().for_each(|v| rename(v, names)),
        _ => {}
    }
}

fn prepare(manifests: &Manifests, names: &EnvNames) -> Vec<Prepared> {
    let generated: HashMap<String, String> = manifests
        .objects()
        .iter()
        .filter_map(ObjectRef::of)
        .filter(|t| t.api_version == "v1" && matches!(t.kind.as_str(), "ConfigMap" | "Secret"))
        .filter_map(|t| unhashed(&t.name).map(|base| (t.name.clone(), base.to_string())))
        .collect();
    manifests
        .objects()
        .iter()
        .filter_map(|original| {
            let target = ObjectRef::of(original)?;
            let mut object = original.clone();
            rename(&mut object, &generated);
            let name = generated.get(&target.name).unwrap_or(&target.name);
            let name = names.strip(name);
            if let Some(metadata) = object.get_mut("metadata").and_then(Value::as_object_mut) {
                metadata.remove("name");
                metadata.remove("namespace");
            }
            let group = target
                .api_version
                .rsplit_once('/')
                .map_or("", |(group, _)| group)
                .to_string();
            Some(Prepared {
                namespace: names.strip(&target.namespace),
                target,
                object,
                group,
                name,
            })
        })
        .collect()
}

type Pairs = (Vec<(usize, usize)>, Vec<usize>, Vec<usize>);

/// First by kind, namespace and name; then, since environments often differ in
/// namespace, by kind and name where that leaves no choice.
fn pair(a: &[Prepared], b: &[Prepared]) -> Pairs {
    let mut pairs = Vec::new();
    let mut left: BTreeSet<usize> = (0..a.len()).collect();
    let mut right: BTreeSet<usize> = (0..b.len()).collect();
    for with_namespace in [true, false] {
        let key = |p: &Prepared| {
            (
                p.group.clone(),
                p.target.kind.clone(),
                p.name.clone(),
                with_namespace.then(|| p.namespace.clone()),
            )
        };
        let index = |objects: &[Prepared], open: &BTreeSet<usize>| {
            let mut map: BTreeMap<_, Vec<usize>> = BTreeMap::new();
            for &i in open {
                map.entry(key(&objects[i])).or_default().push(i);
            }
            map
        };
        let others = index(b, &right);
        for (key, mine) in index(a, &left) {
            if let ([x], Some([y])) = (mine.as_slice(), others.get(&key).map(Vec::as_slice)) {
                pairs.push((*x, *y));
                left.remove(x);
                right.remove(y);
            }
        }
    }
    (
        pairs,
        left.into_iter().collect(),
        right.into_iter().collect(),
    )
}

struct Context<'a> {
    label: &'a str,
    kind: &'a str,
    names: (&'a EnvNames, &'a EnvNames),
}

fn walk(
    context: &Context<'_>,
    at: &mut Vec<Segment>,
    a: Option<&Value>,
    b: Option<&Value>,
    out: &mut Vec<Finding>,
) {
    match (a, b) {
        (Some(Value::Object(x)), Some(Value::Object(y))) => {
            let keys: BTreeSet<&String> = x.keys().chain(y.keys()).collect();
            for key in keys {
                at.push(Segment::Key(key.clone()));
                walk(context, at, x.get(key), y.get(key), out);
                at.pop();
            }
        }
        (Some(Value::Array(x)), Some(Value::Array(y))) if named(x) && named(y) => {
            let names: BTreeSet<&str> = x.iter().chain(y).filter_map(name_of).collect();
            let (x, y) = (by_name(x), by_name(y));
            for name in names {
                at.push(Segment::Item(name.to_string()));
                walk(context, at, x.get(name).copied(), y.get(name).copied(), out);
                at.pop();
            }
        }
        (Some(Value::Array(x)), Some(Value::Array(y))) if x.len() == y.len() => {
            for (i, (x, y)) in x.iter().zip(y).enumerate() {
                at.push(Segment::Index(i));
                walk(context, at, Some(x), Some(y), out);
                at.pop();
            }
        }
        _ => {
            let (a, b) = (present(a), present(b));
            if a == b {
                return;
            }
            let (verdict, reason) = rules::field(context.kind, at, a, b, context.names);
            let shown = |v: Option<&Value>| v.and_then(|v| rules::shown(context.kind, at, v));
            out.push(Finding {
                verdict,
                object: context.label.to_string(),
                field: render(at),
                reason,
                from: shown(a),
                to: shown(b),
            });
        }
    }
}

/// The server treats a null, an empty map and an absent field alike.
fn present(value: Option<&Value>) -> Option<&Value> {
    value.filter(|v| !v.is_null() && v.as_object().is_none_or(|m| !m.is_empty()))
}

fn name_of(item: &Value) -> Option<&str> {
    item.get("name").and_then(Value::as_str)
}

fn by_name(items: &[Value]) -> HashMap<&str, &Value> {
    items
        .iter()
        .filter_map(|i| Some((name_of(i)?, i)))
        .collect()
}

/// Every item has its own name.
fn named(items: &[Value]) -> bool {
    let mut seen = HashSet::new();
    items
        .iter()
        .all(|i| name_of(i).is_some_and(|name| seen.insert(name)))
}

/// Text in one environment that names the other, whether or not the two differ:
/// a setting copied across and never changed is the usual mistake.
fn mentions(objects: &[Prepared], other: &EnvNames, second: bool, out: &mut Vec<Finding>) {
    fn visit(
        at: &mut Vec<Segment>,
        value: &Value,
        other: &EnvNames,
        hit: &mut impl FnMut(&[Segment], bool),
    ) {
        match value {
            Value::String(s) if other.mentioned(s) => hit(at, other.is(s)),
            Value::Object(map) => {
                for (key, value) in map {
                    at.push(Segment::Key(key.clone()));
                    visit(at, value, other, hit);
                    at.pop();
                }
            }
            Value::Array(items) => {
                for (i, value) in items.iter().enumerate() {
                    at.push(match name_of(value) {
                        Some(name) => Segment::Item(name.to_string()),
                        None => Segment::Index(i),
                    });
                    visit(at, value, other, hit);
                    at.pop();
                }
            }
            _ => {}
        }
    }
    for object in objects {
        let mut value = object.object.clone();
        // Saying that a Secret value names something would tell part of it.
        if object.target.kind == "Secret" {
            if let Some(map) = value.as_object_mut() {
                map.retain(|key, _| !matches!(key.as_str(), "data" | "stringData"));
            }
        }
        visit(&mut Vec::new(), &value, other, &mut |at, whole| {
            let (verdict, reason) = match (whole, second) {
                // `NODE_ENV=production` in staging is often meant.
                (true, false) => (
                    Verdict::Unclear,
                    "the first environment has a value equal to the second's name",
                ),
                (true, true) => (
                    Verdict::Unclear,
                    "the second environment has a value equal to the first's name",
                ),
                (false, false) => (
                    Verdict::Accidental,
                    "the first environment refers to the second",
                ),
                (false, true) => (
                    Verdict::Accidental,
                    "the second environment refers to the first",
                ),
            };
            out.push(Finding {
                verdict,
                object: object.target.to_string(),
                field: render(at),
                reason,
                from: None,
                to: None,
            });
        });
    }
}
