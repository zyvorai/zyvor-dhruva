// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! A plan over a whole set of objects: what is applied, in which order, what is
//! deleted, and what an approval of it covers.
//!
//! The recorded set and the manifests hold Secrets in the clear. Only
//! [`Plan::preview`] is safe to show.

mod access;
mod digest;
mod order;
mod parse;
mod redact;
mod risk;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};

use base64::Engine as _;
use serde_json::{json, Map, Value};

pub use digest::DigestKey;
pub use order::{Order, Stage, WAVE_ANNOTATION};
pub use parse::{Manifests, PlanOptions, MAX_SOURCE_BYTES};
pub use redact::REDACTED;
pub use risk::{Risk, RiskKind, VmImpact};

use crate::diff::{diff, Change, FieldOp};
use crate::engine::APP_KEY;
use crate::object::ObjectRef;
use crate::prune::{prune_decision, restart_required, PruneDecision};
use crate::revision::Revision;

/// Errors name objects and positions, never values: a value may be a secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanError {
    TooLarge {
        source: usize,
    },
    /// `line` is zero when the parser gave none.
    Yaml {
        source: usize,
        document: usize,
        line: usize,
    },
    NotAnObject {
        source: usize,
        document: usize,
    },
    /// Without `apiVersion`, `kind` and a usable `metadata.name` and namespace.
    NoIdentity {
        source: usize,
        document: usize,
    },
    Duplicate(ObjectRef),
    BadWave(ObjectRef),
    BadDefaultNamespace,
    /// An entry of the recorded set has no identity or repeats another.
    BadRecord,
}

impl std::fmt::Display for PlanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLarge { source } => write!(f, "source {source} is too large"),
            Self::Yaml {
                source,
                document,
                line,
            } => write!(
                f,
                "source {source}, document {document}, line {line}: invalid YAML"
            ),
            Self::NotAnObject { source, document } => {
                write!(f, "source {source}, document {document}: not an object")
            }
            Self::NoIdentity { source, document } => write!(
                f,
                "source {source}, document {document}: needs apiVersion, kind and metadata.name"
            ),
            Self::Duplicate(object) => write!(f, "{object} is defined twice"),
            Self::BadWave(object) => write!(f, "{object}: {WAVE_ANNOTATION} is not a whole number"),
            Self::BadDefaultNamespace => f.write_str("the default namespace is not valid"),
            Self::BadRecord => f.write_str("the last applied set is damaged"),
        }
    }
}

impl std::error::Error for PlanError {}

/// What makes two manifests the same object. The version is left out: moving a
/// manifest to a newer `apiVersion` must not delete the object.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Identity {
    group: String,
    kind: String,
    namespace: String,
    name: String,
}

fn group_of(api_version: &str) -> &str {
    api_version.rsplit_once('/').map_or("", |(group, _)| group)
}

impl From<&ObjectRef> for Identity {
    fn from(r: &ObjectRef) -> Self {
        Self {
            group: group_of(&r.api_version).to_string(),
            kind: r.kind.clone(),
            namespace: r.namespace.clone(),
            name: r.name.clone(),
        }
    }
}

/// One object of the commit.
#[derive(Clone)]
pub struct Apply {
    pub target: ObjectRef,
    /// As it is to be applied. May hold secrets.
    pub object: Value,
    /// May hold secrets.
    pub change: Change,
    pub order: Order,
    /// Someone changed or deleted it outside Git.
    pub drifted: bool,
    pub restart_needed: bool,
    /// It exists but no earlier deployment recorded it.
    pub unmanaged: bool,
    /// The application named on the live object. After [`Plan::for_app`], only
    /// one that is not this application, so applying would be refused.
    pub owner: Option<String>,
    /// Every application the live object names; its label and annotation can
    /// disagree.
    owners: Vec<String>,
    /// What the change does to a running virtual machine.
    pub vm_impact: Option<VmImpact>,
    /// Field paths at which the change alters the identity, Secrets or
    /// credentials the object is given. Never values.
    pub access: Vec<String>,
    /// UID and generation of the live object. An approval covers them, so an
    /// object replaced or edited since the preview needs a new one.
    pub live_version: (Option<String>, Option<u64>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delete {
    pub target: ObjectRef,
    /// So that an object recreated since the approval is not the one deleted.
    pub uid: Option<String>,
    pub order: Order,
    /// After [`Plan::for_app`]: it is not marked as this application's, so it
    /// is no longer tracked and stays in the cluster.
    pub left_alone: bool,
    owners: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeepReason {
    /// Its kind or its annotation forbids pruning.
    Policy,
    /// Deleting the namespace would delete objects that stay.
    NamespaceInUse,
    /// Deleting the definition would delete objects that stay.
    TypeInUse,
    /// Removing an application never deletes a namespace or definition: what
    /// is inside it may not be the application's, and cannot be seen.
    Container,
}

/// Left Git but stays in the cluster.
#[derive(Clone)]
pub struct Kept {
    pub target: ObjectRef,
    pub reason: KeepReason,
    record: Value,
}

impl Apply {
    /// Every application the live object names, this one included.
    pub(crate) fn owners(&self) -> &[String] {
        &self.owners
    }
}

impl std::fmt::Debug for Apply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Apply({})", self.target)
    }
}

impl std::fmt::Debug for Kept {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Kept({}, {:?})", self.target, self.reason)
    }
}

#[derive(Debug, Clone)]
pub struct Plan {
    revision: Revision,
    applies: Vec<Apply>,
    deletes: Vec<Delete>,
    kept: Vec<Kept>,
    risks: Vec<Risk>,
    removes_everything: bool,
}

/// Indexes objects by identity; `None` for one without identity or repeated.
fn index(objects: &[Value]) -> impl Iterator<Item = Option<(Identity, ObjectRef, &Value)>> {
    let mut seen = HashSet::new();
    objects.iter().map(move |object| {
        let target = ObjectRef::of(object)?;
        let id = Identity::from(&target);
        seen.insert(id.clone()).then_some((id, target, object))
    })
}

impl Plan {
    /// Every object whose live state [`Plan::new`] needs.
    pub fn wanted(manifests: &Manifests, last: &[Value]) -> Vec<ObjectRef> {
        let mut seen = HashSet::new();
        manifests
            .objects()
            .iter()
            .chain(last)
            .filter_map(ObjectRef::of)
            .filter(|r| seen.insert(Identity::from(r)))
            .collect()
    }

    /// `last` is the [`Plan::record`] of the previous deployment. `live` holds
    /// those of [`Plan::wanted`] that exist: one that is missing here is taken
    /// not to exist, so a failed read must fail the deployment instead.
    pub fn new(
        revision: Revision,
        manifests: &Manifests,
        last: &[Value],
        live: &[Value],
    ) -> Result<Self, PlanError> {
        let live: HashMap<_, _> = index(live)
            .flatten()
            .map(|(id, target, object)| (id, (target, object)))
            .collect();
        let previous = index(last)
            .map(|entry| entry.ok_or(PlanError::BadRecord))
            .collect::<Result<Vec<_>, _>>()?;
        let recorded: HashMap<_, _> = previous
            .iter()
            .map(|(id, _, object)| (id, *object))
            .collect();

        let mut wanted = HashSet::new();
        let mut risks = Vec::new();
        let mut applies = Vec::new();
        for object in manifests.objects() {
            let target = ObjectRef::of(object).ok_or(PlanError::BadRecord)?;
            let id = Identity::from(&target);
            let before = recorded.get(&id).map(|o| comparable(o));
            let now = live.get(&id).map(|(_, o)| comparable(o));
            let live_version = now.as_ref().map_or((None, None), |o| {
                let uid = o.pointer("/metadata/uid").and_then(Value::as_str);
                (
                    uid.map(str::to_string),
                    o.pointer("/metadata/generation").and_then(Value::as_u64),
                )
            });
            let change = diff(before.as_ref(), &comparable(object), now.as_ref());
            let (drifted, restart_needed) = match &change {
                Change::Create => (before.is_some(), false),
                Change::Update(fields) => (
                    fields.iter().any(|f| f.drifted),
                    id.group == "kubevirt.io" && restart_required(&target.kind, fields),
                ),
                Change::Unchanged => (false, false),
            };
            risk::of_apply(&target, &change, object, now.as_ref(), &mut risks);
            applies.push(Apply {
                owner: now.as_ref().and_then(|o| owners_of(o).into_iter().next()),
                owners: now.as_ref().map(owners_of).unwrap_or_default(),
                vm_impact: risk::vm_impact(&target, &change, now.as_ref()),
                access: match change {
                    Change::Unchanged => Vec::new(),
                    _ => access::changed(object, now.as_ref(), before.as_ref()),
                },
                order: Order::of(object).map_err(|()| PlanError::BadWave(target.clone()))?,
                unmanaged: before.is_none() && now.is_some(),
                object: object.clone(),
                target,
                change,
                drifted,
                restart_needed,
                live_version,
            });
            wanted.insert(id);
        }
        applies.sort_by(|a, b| (a.order, &a.target).cmp(&(b.order, &b.target)));

        // Objects that are already gone need neither deleting nor keeping.
        let mut leaving: Vec<_> = previous
            .iter()
            .filter(|(id, ..)| !wanted.contains(id))
            .filter_map(|(id, _, record)| {
                let (target, now) = live.get(id)?;
                Some((target, *now, *record))
            })
            .collect();
        // Contents are decided before the definitions and namespaces over them.
        leaving.sort_by_key(|(target, ..)| match Stage::of(target) {
            Stage::Namespace => 2,
            Stage::Definition => 1,
            _ => 0,
        });

        let mut staying: Vec<ObjectRef> = applies.iter().map(|a| a.target.clone()).collect();
        let mut deletes = Vec::new();
        let mut kept = Vec::new();
        for (target, now, record) in leaving {
            let reason = if prune_decision(now) == PruneDecision::Keep {
                Some(KeepReason::Policy)
            } else {
                in_use(target, now, &staying)
            };
            match reason {
                Some(reason) => {
                    staying.push(target.clone());
                    kept.push(Kept {
                        target: target.clone(),
                        reason,
                        record: record.clone(),
                    });
                }
                None => {
                    risk::of_delete(target, now, &mut risks);
                    deletes.push(Delete {
                        target: target.clone(),
                        uid: now
                            .pointer("/metadata/uid")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        order: Order::of(now).unwrap_or_else(|()| Order::unannotated(target)),
                        left_alone: false,
                        owners: owners_of(now),
                    });
                }
            }
        }
        deletes.sort_by(|a, b| (b.order, &b.target).cmp(&(a.order, &a.target)));
        kept.sort_by(|a, b| a.target.cmp(&b.target));
        risks.sort_by(|a, b| (a.kind, &a.target, &a.reason).cmp(&(b.kind, &b.target, &b.reason)));

        Ok(Self {
            revision,
            removes_everything: applies.is_empty() && !previous.is_empty(),
            applies,
            deletes,
            kept,
            risks,
        })
    }

    /// Says which application is being deployed, so that only objects owned by
    /// another one are reported as owned, and objects that pruning would not
    /// touch are not shown as deletions.
    pub fn for_app(mut self, app: &str) -> Self {
        for apply in &mut self.applies {
            apply.owner = apply.owners.iter().find(|o| *o != app).cloned();
        }
        for delete in &mut self.deletes {
            delete.left_alone = delete.owners.is_empty() || delete.owners.iter().any(|o| o != app);
            if delete.left_alone {
                self.risks
                    .retain(|r| !(r.by_prune && r.target == delete.target));
            }
        }
        self
    }

    /// Keeps every namespace and definition that would be deleted, for
    /// removing an application: deleting one takes objects with it that this
    /// application does not own.
    pub(crate) fn keep_containers(mut self) -> Self {
        let (containers, deletes): (Vec<_>, Vec<_>) = self.deletes.into_iter().partition(|d| {
            !d.left_alone && matches!(Stage::of(&d.target), Stage::Namespace | Stage::Definition)
        });
        self.deletes = deletes;
        for delete in containers {
            self.risks
                .retain(|r| !(r.by_prune && r.target == delete.target));
            self.kept.push(Kept {
                record: Value::Null,
                target: delete.target,
                reason: KeepReason::Container,
            });
        }
        self.kept.sort_by(|a, b| a.target.cmp(&b.target));
        self
    }

    /// Identifies the rendered objects, so that a later rollback can tell that
    /// it renders the same ones. **Do not show it:** it is unkeyed.
    pub(crate) fn fingerprint(&self) -> String {
        let mut objects: Vec<_> = self.applies.iter().collect();
        objects.sort_by(|a, b| a.target.cmp(&b.target));
        digest::fingerprint(&objects.iter().map(|a| a.object.clone()).collect())
    }

    /// Signs what an approval of removing `app` covers. It differs from the
    /// digest of any apply.
    pub(crate) fn removal_digest(&self, app: &str, key: &DigestKey) -> String {
        key.sign(&json!(["zyvor-dhruva remove 1", app, self.digest(key)]))
    }

    /// What could go wrong, data loss first.
    pub fn risks(&self) -> &[Risk] {
        &self.risks
    }

    /// The objects whose data the plan puts at risk, each once. With `prune`
    /// off, deletions do not happen and are left out.
    pub fn data_at_risk(&self, prune: bool) -> Vec<String> {
        let mut out: Vec<String> = self
            .risks
            .iter()
            .filter(|r| r.kind == RiskKind::DataLoss && (prune || !r.by_prune))
            .map(|r| r.target.to_string())
            .collect();
        out.dedup();
        out
    }

    pub fn revision(&self) -> &Revision {
        &self.revision
    }

    /// In the order to apply them.
    pub fn applies(&self) -> &[Apply] {
        &self.applies
    }

    /// The applies grouped into waves: finish one before starting the next.
    pub fn waves(&self) -> impl Iterator<Item = &[Apply]> {
        self.applies.chunk_by(|a, b| a.order == b.order)
    }

    /// In the order to delete them, after the applies have succeeded.
    pub fn deletes(&self) -> &[Delete] {
        &self.deletes
    }

    pub fn kept(&self) -> &[Kept] {
        &self.kept
    }

    /// The commit holds no objects although the last deployment did. Often a
    /// wrong path, so ask before going on.
    pub fn removes_everything(&self) -> bool {
        self.removes_everything
    }

    /// The set to store after success. Kept objects stay in it, so that allowing
    /// their deletion later still works. **Holds secrets.**
    pub fn record(&self) -> Vec<Value> {
        let applied = self.applies.iter().map(|a| a.object.clone());
        applied
            .chain(self.kept.iter().map(|k| k.record.clone()))
            .collect()
    }

    /// What an approval covers: the commit, every applied value including
    /// secrets, and every change, deletion and kept object. Plan again before
    /// applying and require the same digest.
    pub fn digest(&self, key: &DigestKey) -> String {
        let applies: Vec<Value> = self
            .applies
            .iter()
            .map(|a| {
                let changes: Vec<Value> = match &a.change {
                    Change::Update(fields) => fields
                        .iter()
                        .map(|f| {
                            let value = match &f.op {
                                FieldOp::Set(v) => json!([v]),
                                FieldOp::Remove => Value::Null,
                            };
                            json!([digest::segments(&f.segments), value, f.drifted])
                        })
                        .collect(),
                    _ => Vec::new(),
                };
                json!([
                    identity(&a.target),
                    action(&a.change),
                    a.object,
                    changes,
                    [a.drifted, a.restart_needed, a.unmanaged],
                    a.live_version,
                    a.owner,
                ])
            })
            .collect();
        let deletes: Vec<Value> = self
            .deletes
            .iter()
            .map(|d| json!([identity(&d.target), d.uid, d.left_alone]))
            .collect();
        let kept: Vec<Value> = self
            .kept
            .iter()
            .map(|k| json!([identity(&k.target), reason(k.reason)]))
            .collect();
        key.sign(&json!([
            "zyvor-dhruva plan 2",
            self.revision.as_str(),
            applies,
            deletes,
            kept
        ]))
    }

    /// The plan for people. Secret values, cloud-init data and last-applied
    /// annotations are left out, and no live value is included at all.
    pub fn preview(&self, key: &DigestKey) -> Value {
        let count = |f: &dyn Fn(&Apply) -> bool| self.applies.iter().filter(|a| f(a)).count();
        let applies: Vec<Value> = self.applies.iter().map(preview_apply).collect();
        let deletes: Vec<Value> = self
            .deletes
            .iter()
            .filter(|d| !d.left_alone)
            .map(|d| json!({"object": d.target.to_string(), "wave": d.order.wave}))
            .collect();
        let left_alone: Vec<Value> = self
            .deletes
            .iter()
            .filter(|d| d.left_alone)
            .map(|d| d.target.to_string().into())
            .collect();
        let kept: Vec<Value> = self
            .kept
            .iter()
            .map(|k| json!({"object": k.target.to_string(), "reason": reason(k.reason)}))
            .collect();
        let risks: Vec<Value> = self
            .risks
            .iter()
            .map(|r| {
                json!({"kind": r.kind.as_str(), "object": r.target.to_string(),
                    "reason": r.reason})
            })
            .collect();
        json!({
            "revision": self.revision.as_str(),
            "digest": self.digest(key),
            "removesEverything": self.removes_everything,
            "summary": {
                "create": count(&|a| a.change == Change::Create),
                "update": count(&|a| matches!(a.change, Change::Update(_))),
                "unchanged": count(&|a| a.change == Change::Unchanged),
                "delete": deletes.len(),
                "keep": kept.len(),
                "drift": count(&|a| a.drifted),
                "restart": count(&|a| a.restart_needed),
                "risks": risks.len(),
            },
            "risks": risks,
            "dataAtRisk": self.data_at_risk(true),
            "apply": applies,
            "delete": deletes,
            "keep": kept,
            "leftAlone": left_alone,
        })
    }
}

fn preview_apply(a: &Apply) -> Value {
    let mut out = Map::new();
    out.insert("object".into(), a.target.to_string().into());
    out.insert("apiVersion".into(), a.target.api_version.clone().into());
    out.insert("action".into(), action(&a.change).into());
    out.insert("wave".into(), a.order.wave.into());
    out.insert("drift".into(), a.drifted.into());
    out.insert("restartNeeded".into(), a.restart_needed.into());
    out.insert("unmanaged".into(), a.unmanaged.into());
    if let Some(owner) = &a.owner {
        out.insert("ownedBy".into(), owner.clone().into());
    }
    if let Some(impact) = a.vm_impact {
        out.insert("vmImpact".into(), impact.as_str().into());
    }
    match &a.change {
        Change::Create => {
            out.insert("manifest".into(), redact::object(&a.object));
        }
        Change::Update(fields) => {
            // The paths are those of the object as it was compared.
            let compared = comparable(&a.object);
            let changes = fields.iter().map(|f| {
                let value = match &f.op {
                    FieldOp::Set(v) => Some(v),
                    FieldOp::Remove => None,
                };
                let (path, value) = redact::change(&compared, &f.segments, value);
                let mut change = json!({"path": path, "drifted": f.drifted,
                    "op": if value.is_some() { "set" } else { "remove" }});
                if let Some(value) = value {
                    change["value"] = value;
                }
                change
            });
            out.insert("changes".into(), changes.collect::<Vec<_>>().into());
        }
        Change::Unchanged => {}
    }
    Value::Object(out)
}

fn owners_of(live: &Value) -> Vec<String> {
    ["annotations", "labels"]
        .iter()
        .filter_map(|f| live["metadata"][*f][APP_KEY].as_str())
        .map(str::to_string)
        .collect()
}

fn identity(r: &ObjectRef) -> Value {
    json!([r.api_version, r.kind, r.namespace, r.name])
}

fn action(change: &Change) -> &'static str {
    match change {
        Change::Create => "create",
        Change::Update(_) => "update",
        Change::Unchanged => "unchanged",
    }
}

fn reason(reason: KeepReason) -> &'static str {
    match reason {
        KeepReason::Policy => "policy",
        KeepReason::NamespaceInUse => "namespaceInUse",
        KeepReason::TypeInUse => "typeInUse",
        KeepReason::Container => "container",
    }
}

fn in_use(target: &ObjectRef, live: &Value, staying: &[ObjectRef]) -> Option<KeepReason> {
    match Stage::of(target) {
        Stage::Namespace => staying
            .iter()
            .any(|s| s.namespace == target.name)
            .then_some(KeepReason::NamespaceInUse),
        Stage::Definition => {
            let text = |p: &str| live.pointer(p).and_then(Value::as_str);
            // A definition that cannot be read might define anything.
            let (Some(group), Some(kind)) = (text("/spec/group"), text("/spec/names/kind")) else {
                return Some(KeepReason::TypeInUse);
            };
            staying
                .iter()
                .any(|s| s.kind == kind && group_of(&s.api_version) == group)
                .then_some(KeepReason::TypeInUse)
        }
        _ => None,
    }
}

/// The server stores a Secret's `stringData` as base64 in `data`. Comparing in
/// that form keeps such a Secret from looking changed for ever.
pub(crate) fn comparable(object: &Value) -> Value {
    let mut out = object.clone();
    if object["kind"] != "Secret" || object["apiVersion"] != "v1" {
        return out;
    }
    let Some(map) = out.as_object_mut() else {
        return out;
    };
    let strings = match map.get("stringData") {
        Some(Value::Object(s)) if s.values().all(Value::is_string) => s.clone(),
        _ => return out,
    };
    let data = map.entry("data").or_insert_with(|| json!({}));
    if data.is_null() {
        *data = json!({});
    }
    let Some(data) = data.as_object_mut() else {
        return out;
    };
    for (key, value) in strings {
        let text = value.as_str().unwrap_or_default();
        let encoded = base64::engine::general_purpose::STANDARD.encode(text);
        data.insert(key, encoded.into());
    }
    map.remove("stringData");
    out
}
