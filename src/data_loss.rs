// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! Data-loss review: which disks, claims and snapshots a plan would destroy,
//! and which it would leave with nothing in charge of them.
//!
//! [`crate::plan`] flags the objects whose data is at risk from the manifests
//! and the objects they name. This follows those through the cluster: owner
//! references, `dataVolumeTemplates`, StatefulSet claim templates, reclaim and
//! snapshot deletion policies. Fixed rules, no model.
//!
//! It only reads, and it never suggests deleting data. What it could not read
//! is reported, as it may hide a loss.

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use serde_json::{json, Value};

use crate::cluster::{ClusterError, Inventory};
use crate::diff::{Change, FieldChange, FieldOp, Segment};
use crate::object::ObjectRef;
use crate::plan::{Plan, RiskKind};
use crate::prune::holds_data;
use crate::term;

const VM: &str = "VirtualMachine";
const VOLUME: &str = "DataVolume";
const CLAIM: &str = "PersistentVolumeClaim";
const SNAPSHOT: &str = "VolumeSnapshot";
const VM_SNAPSHOT: &str = "VirtualMachineSnapshot";
const SET: &str = "StatefulSet";

/// What is listed in each namespace the plan touches. Owner references are
/// followed only through these and the objects the plan deletes.
const LISTED: &[(&str, &str)] = &[
    ("kubevirt.io/v1", VM),
    ("cdi.kubevirt.io/v1beta1", VOLUME),
    ("v1", CLAIM),
    ("snapshot.storage.k8s.io/v1", SNAPSHOT),
    ("snapshot.kubevirt.io/v1beta1", VM_SNAPSHOT),
    ("apps/v1", SET),
];

/// What happens to data, mildest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Fate {
    /// It stays, but what used or described it does not.
    Orphaned,
    /// It could not be told.
    Unknown,
    /// It is destroyed.
    Lost,
}

impl Fate {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Orphaned => "orphaned",
            Self::Unknown => "unknown",
            Self::Lost => "lost",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub fate: Fate,
    pub object: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    /// Lost first.
    pub items: Vec<Item>,
    /// The data-loss flags of the plan itself: the object and why.
    pub flagged: Vec<(String, String)>,
    /// What could not be read, and why.
    pub unread: Vec<String>,
}

impl Report {
    /// Nothing is destroyed or unknown, and everything could be read.
    pub fn safe(&self) -> bool {
        self.unread.is_empty() && self.items.iter().all(|i| i.fate == Fate::Orphaned)
    }

    pub fn to_json(&self) -> Value {
        json!({
            "safe": self.safe(),
            "items": self.items.iter().map(|i| json!({"fate": i.fate.as_str(),
                "object": i.object, "reason": i.reason})).collect::<Vec<_>>(),
            "planFlags": self.flagged.iter().map(|(object, reason)|
                json!({"object": object, "reason": reason})).collect::<Vec<_>>(),
            "unread": self.unread,
        })
    }

    /// For people, one fact on each line.
    pub fn text(&self) -> String {
        let mut out = String::new();
        // Writing to a String cannot fail.
        for (object, reason) in &self.flagged {
            let line = format!("plan      {object}: {reason}");
            let _ = writeln!(out, "{}", term::line(&line));
        }
        for item in &self.items {
            let line = format!("{:<10}{}: {}", item.fate.as_str(), item.object, item.reason);
            let _ = writeln!(out, "{}", term::line(&line));
        }
        for what in &self.unread {
            let _ = writeln!(out, "{}", term::line(&format!("unread    {what}")));
        }
        let count = |fate| self.items.iter().filter(|i| i.fate == fate).count();
        let _ = writeln!(
            out,
            "{} lost, {} unknown, {} orphaned",
            count(Fate::Lost),
            count(Fate::Unknown),
            count(Fate::Orphaned)
        );
        if !self.unread.is_empty() {
            out.push_str("Not everything could be read, so there may be more.\n");
        }
        out
    }
}

/// Kind, namespace and name.
type Key = (String, String, String);

fn key(kind: &str, namespace: &str, name: &str) -> Key {
    (kind.into(), namespace.into(), name.into())
}

fn show((kind, namespace, name): &Key) -> String {
    if namespace.is_empty() {
        format!("{kind}/{name}")
    } else {
        format!("{kind}/{namespace}/{name}")
    }
}

fn text<'a>(object: &'a Value, pointer: &str) -> Option<&'a str> {
    object.pointer(pointer).and_then(Value::as_str)
}

fn items(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

/// The claim, or the DataVolume of the same name, behind a VM volume.
fn disk_of(volume: &Value) -> Option<&str> {
    text(volume, "/dataVolume/name").or_else(|| text(volume, "/persistentVolumeClaim/claimName"))
}

/// Every disk a VM uses or makes from a template.
fn disks(vm: &Value) -> BTreeSet<&str> {
    let volumes = items(&vm["spec"]["template"]["spec"]["volumes"]).filter_map(disk_of);
    let templates =
        items(&vm["spec"]["dataVolumeTemplates"]).filter_map(|t| text(t, "/metadata/name"));
    volumes.chain(templates).collect()
}

/// The disks of the live VM that applying `new` takes off it.
fn detached<'a>(live: &'a Value, new: &Value, changes: &[FieldChange]) -> Vec<&'a str> {
    let removed: BTreeSet<&str> = changes
        .iter()
        .filter(|c| c.op == FieldOp::Remove)
        .filter_map(|c| match c.segments.as_slice() {
            [.., Segment::Key(list), Segment::Item(name)] if list == "volumes" => {
                Some(name.as_str())
            }
            _ => None,
        })
        .collect();
    let wanted = &new["spec"]["template"]["spec"]["volumes"];
    items(&live["spec"]["template"]["spec"]["volumes"])
        .filter_map(|volume| {
            let disk = disk_of(volume)?;
            let name = volume["name"].as_str()?;
            let replaced = items(wanted)
                .find(|v| v["name"] == name)
                .is_some_and(|v| disk_of(v) != Some(disk));
            (removed.contains(name) || replaced).then_some(disk)
        })
        .collect()
}

/// The ordinal of a claim a StatefulSet made from one of its templates.
fn ordinal(set: &Value, claim: &str) -> Option<u64> {
    let name = text(set, "/metadata/name")?;
    items(&set["spec"]["volumeClaimTemplates"]).find_map(|template| {
        let prefix = format!("{}-{name}-", text(template, "/metadata/name")?);
        claim.strip_prefix(&prefix)?.parse().ok()
    })
}

fn deletes(set: &Value, when: &str) -> bool {
    set["spec"]["persistentVolumeClaimRetentionPolicy"][when] == "Delete"
}

struct Review<'a, C> {
    cluster: &'a C,
    /// Every object read, by identity.
    found: BTreeMap<Key, Value>,
    /// What the plan destroys, and why.
    gone: BTreeMap<Key, String>,
    items: BTreeMap<String, Item>,
    unread: BTreeSet<String>,
}

impl<C: Inventory> Review<'_, C> {
    /// Keeps the worst that was said about an object.
    fn say(&mut self, fate: Fate, object: &Key, reason: String) {
        let object = show(object);
        match self.items.get(&object) {
            Some(had) if had.fate >= fate => {}
            _ => {
                let item = Item {
                    fate,
                    object: object.clone(),
                    reason,
                };
                self.items.insert(object, item);
            }
        }
    }

    async fn inventory(&mut self, namespace: &str) {
        for (api_version, kind) in LISTED {
            match self.cluster.list(api_version, kind, namespace).await {
                Ok(None) => {}
                Ok(Some(listing)) => {
                    if !listing.complete {
                        self.unread
                            .insert(format!("{kind} in {namespace}: too many to read them all"));
                    }
                    for object in listing.items {
                        if let Some(r) = ObjectRef::of(&object) {
                            self.found.insert(key(kind, namespace, &r.name), object);
                        }
                    }
                }
                Err(e) => {
                    self.unread.insert(format!("{kind} in {namespace}: {e}"));
                }
            }
        }
    }

    /// A cluster-scoped object behind a claim or snapshot.
    async fn behind(&mut self, api_version: &str, kind: &str, name: &str) -> Option<Value> {
        let target = ObjectRef {
            api_version: api_version.into(),
            kind: kind.into(),
            namespace: String::new(),
            name: name.into(),
        };
        match self.cluster.get(&target).await {
            Ok(Some(object)) => Some(object),
            Ok(None) => None,
            Err(e) => {
                self.unread.insert(format!("{target}: {e}"));
                None
            }
        }
    }

    /// What deleting a claim does to its storage.
    async fn claim(&mut self, at: &Key, claim: &Value, why: &str) -> Fate {
        let Some(volume) = text(claim, "/spec/volumeName") else {
            self.say(
                Fate::Lost,
                at,
                format!("{why}; no volume is bound to it yet"),
            );
            return Fate::Lost;
        };
        let found = self.behind("v1", "PersistentVolume", volume).await;
        let policy = found
            .as_ref()
            .and_then(|v| text(v, "/spec/persistentVolumeReclaimPolicy"));
        let (fate, then) = match policy {
            Some("Retain") => (
                Fate::Orphaned,
                "has reclaim policy Retain, so its data stays with no claim",
            ),
            Some("Delete" | "Recycle") => {
                (Fate::Lost, "has a reclaim policy that destroys its data")
            }
            _ => (Fate::Unknown, "has a reclaim policy that could not be read"),
        };
        self.say(fate, at, format!("{why}; volume {volume} {then}"));
        fate
    }

    /// What deleting a VolumeSnapshot does to what it holds.
    async fn snapshot(&mut self, at: &Key, snapshot: &Value, why: &str) {
        let Some(content) = text(snapshot, "/status/boundVolumeSnapshotContentName") else {
            let reason = format!("{why}; no snapshot content is bound to it");
            return self.say(Fate::Unknown, at, reason);
        };
        let api = "snapshot.storage.k8s.io/v1";
        let found = self.behind(api, "VolumeSnapshotContent", content).await;
        let (fate, then) = match found.as_ref().and_then(|c| text(c, "/spec/deletionPolicy")) {
            Some("Retain") => (
                Fate::Orphaned,
                "is retained, so the snapshot stays with nothing naming it",
            ),
            Some("Delete") => (Fate::Lost, "is deleted with it"),
            _ => (
                Fate::Unknown,
                "has a deletion policy that could not be read",
            ),
        };
        self.say(fate, at, format!("{why}; content {content} {then}"));
    }

    /// Adds what Kubernetes deletes because every owner of it is deleted.
    fn cascade(&mut self) {
        loop {
            let uids: BTreeMap<&str, &Key> = self
                .gone
                .keys()
                .filter_map(|k| Some((text(self.found.get(k)?, "/metadata/uid")?, k)))
                .collect();
            let more: Vec<(Key, String)> = self
                .found
                .iter()
                .filter(|(k, _)| !self.gone.contains_key(*k))
                .filter_map(|(k, object)| {
                    let mut owners = items(&object["metadata"]["ownerReferences"])
                        .map(|o| o["uid"].as_str().and_then(|uid| uids.get(uid)));
                    let first = owners.next()??;
                    owners
                        .all(|o| o.is_some())
                        .then(|| (k.clone(), format!("it is owned by {}", show(first))))
                })
                .collect();
            if more.is_empty() {
                return;
            }
            self.gone.extend(more);
        }
    }

    /// Claims of a StatefulSet in `namespace` that `pick` selects by ordinal.
    fn claims_of(&self, set: &Value, namespace: &str, pick: impl Fn(u64) -> bool) -> Vec<Key> {
        self.found
            .keys()
            .filter(|(kind, ns, name)| {
                kind == CLAIM && ns == namespace && ordinal(set, name).is_some_and(&pick)
            })
            .cloned()
            .collect()
    }
}

/// Reviews what `plan` would do to data, with pruning on. It reads the cluster
/// and changes nothing.
pub async fn review<C: Inventory>(cluster: &C, plan: &Plan) -> Result<Report, ClusterError> {
    let mut review = Review {
        cluster,
        found: BTreeMap::new(),
        gone: BTreeMap::new(),
        items: BTreeMap::new(),
        unread: BTreeSet::new(),
    };
    let deleted: Vec<_> = plan.deletes().iter().filter(|d| !d.left_alone).collect();

    let mut namespaces = BTreeSet::new();
    for delete in &deleted {
        let target = &delete.target;
        if target.kind == "Namespace" {
            namespaces.insert(target.name.clone());
        } else if !target.namespace.is_empty() {
            namespaces.insert(target.namespace.clone());
        }
    }
    for apply in plan.applies() {
        let kind = apply.target.kind.as_str();
        if matches!(apply.change, Change::Update(_)) && matches!(kind, VM | SET) {
            namespaces.insert(apply.target.namespace.clone());
        }
    }
    for namespace in &namespaces {
        review.inventory(namespace).await;
    }

    // What the plan deletes by name.
    let mut sets = Vec::new();
    for delete in &deleted {
        let target = &delete.target;
        let Some(live) = cluster.get(target).await? else {
            continue;
        };
        let at = key(&target.kind, &target.namespace, &target.name);
        let why = "the plan deletes it".to_string();
        match target.kind.as_str() {
            "Namespace" => {
                for (k, _) in review.found.iter().filter(|(k, _)| k.1 == target.name) {
                    let why = format!("namespace {} is deleted", target.name);
                    review.gone.insert(k.clone(), why);
                }
            }
            "CustomResourceDefinition" => review.say(
                Fate::Unknown,
                &at,
                "deleting it deletes every object of its kind; they are not looked for".into(),
            ),
            "PersistentVolume" | "VolumeSnapshotContent" => review.say(
                Fate::Unknown,
                &at,
                "its record is deleted; whether the storage stays depends on the driver".into(),
            ),
            SET => sets.push((target.namespace.clone(), live.clone())),
            _ => {}
        }
        review.found.insert(at.clone(), live);
        review.gone.insert(at, why);
    }
    review.cascade();

    // StatefulSets that go, by name or with their owner.
    for (k, why) in &review.gone {
        if k.0 == SET && why != "the plan deletes it" {
            if let Some(set) = review.found.get(k) {
                sets.push((k.1.clone(), set.clone()));
            }
        }
    }
    for (namespace, set) in &sets {
        let name = text(set, "/metadata/name").unwrap_or("");
        for claim in review.claims_of(set, namespace, |_| true) {
            if deletes(set, "whenDeleted") {
                let why = format!("StatefulSet {name} deletes its claims with it");
                review.gone.entry(claim).or_insert(why);
            } else if !review.gone.contains_key(&claim) {
                let reason = format!("StatefulSet {name} goes and the claim stays");
                review.say(Fate::Orphaned, &claim, reason);
            }
        }
    }

    // Changes to objects that stay.
    for apply in plan.applies() {
        let Change::Update(fields) = &apply.change else {
            continue;
        };
        let target = &apply.target;
        if !matches!(target.kind.as_str(), VM | SET) {
            continue;
        }
        let Some(live) = cluster.get(target).await? else {
            continue;
        };
        let namespace = target.namespace.as_str();
        if target.kind == VM {
            for disk in detached(&live, &apply.object, fields) {
                for kind in [VOLUME, CLAIM] {
                    let at = key(kind, namespace, disk);
                    if review.found.contains_key(&at) {
                        let reason = format!("{target} stops using it; it stays");
                        review.say(Fate::Orphaned, &at, reason);
                    }
                }
            }
        } else {
            // Fields Git leaves out keep their live value.
            let mut after = live.clone();
            for pointer in [
                "/spec/replicas",
                "/spec/persistentVolumeClaimRetentionPolicy",
            ] {
                if let (Some(new), Some(spec)) =
                    (apply.object.pointer(pointer), after.get_mut("spec"))
                {
                    let field = pointer.trim_start_matches("/spec/");
                    spec[field] = new.clone();
                }
            }
            let replicas = |v: &Value| v["spec"]["replicas"].as_u64().unwrap_or(1);
            let keep = replicas(&after);
            if keep < replicas(&live) && deletes(&after, "whenScaled") {
                for claim in review.claims_of(&live, namespace, |n| n >= keep) {
                    let why = format!("{target} scales down and deletes it");
                    review.gone.entry(claim).or_insert(why);
                }
            }
        }
    }
    review.cascade();

    // What becomes of each thing that goes.
    let gone: Vec<(Key, String)> = review
        .gone
        .iter()
        .map(|(k, why)| (k.clone(), why.clone()))
        .collect();
    let mut claims = BTreeMap::new();
    for (at, why) in &gone {
        let Some(object) = review.found.get(at).cloned() else {
            continue;
        };
        match at.0.as_str() {
            CLAIM => {
                let fate = review.claim(at, &object, why).await;
                claims.insert((at.1.clone(), at.2.clone()), fate);
            }
            SNAPSHOT => review.snapshot(at, &object, why).await,
            VM_SNAPSHOT => review.say(Fate::Lost, at, format!("{why}; the VM snapshot goes")),
            _ => {}
        }
    }
    for (at, why) in &gone {
        let Some(object) = review.found.get(at).cloned() else {
            continue;
        };
        let namespace = at.1.as_str();
        if at.0 == VOLUME {
            let claim = key(CLAIM, namespace, &at.2);
            let (fate, then) = match claims.get(&(at.1.clone(), at.2.clone())) {
                Some(fate) => (*fate, "its claim goes with it"),
                None if review.found.contains_key(&claim) => {
                    let reason = format!("its DataVolume is deleted ({why}); the claim stays");
                    review.say(Fate::Orphaned, &claim, reason);
                    (Fate::Orphaned, "its claim stays")
                }
                None => (Fate::Unknown, "no claim of its name was found"),
            };
            review.say(fate, at, format!("{why}; {then}"));
        }
        if at.0 == VM {
            for disk in disks(&object) {
                let volume = key(VOLUME, namespace, disk);
                let claim = key(CLAIM, namespace, disk);
                if review.gone.contains_key(&volume) || review.gone.contains_key(&claim) {
                    continue;
                }
                for at_disk in [volume, claim] {
                    if review.found.contains_key(&at_disk) {
                        let reason =
                            format!("{} is deleted but does not own it; it stays", show(at));
                        review.say(Fate::Orphaned, &at_disk, reason);
                    }
                }
            }
        }
    }

    // Snapshots that outlive what they were taken from.
    let mut left = Vec::new();
    for (at, object) in &review.found {
        if review.gone.contains_key(at) {
            continue;
        }
        let source = match at.0.as_str() {
            SNAPSHOT => text(object, "/spec/source/persistentVolumeClaimName")
                .map(|name| key(CLAIM, &at.1, name)),
            VM_SNAPSHOT => text(object, "/spec/source/name").map(|name| key(VM, &at.1, name)),
            _ => None,
        };
        if let Some(source) = source.filter(|s| review.gone.contains_key(s)) {
            left.push((at.clone(), show(&source)));
        }
    }
    for (at, source) in left {
        let reason = format!("its source {source} is deleted; the snapshot stays, keep it");
        review.say(Fate::Orphaned, &at, reason);
    }

    // Data that leaves Git and stays.
    for kept in plan.kept() {
        let Some(live) = cluster.get(&kept.target).await? else {
            continue;
        };
        if holds_data(&live) {
            let target = &kept.target;
            let at = key(&target.kind, &target.namespace, &target.name);
            let reason = "it left Git and is kept; nothing in Git describes it now".into();
            review.say(Fate::Orphaned, &at, reason);
        }
    }

    let mut items: Vec<Item> = review.items.into_values().collect();
    items.sort_by(|a, b| (b.fate, &a.object).cmp(&(a.fate, &b.object)));
    Ok(Report {
        items,
        flagged: plan
            .risks()
            .iter()
            .filter(|r| r.kind == RiskKind::DataLoss)
            .map(|r| (r.target.to_string(), r.reason.clone()))
            .collect(),
        unread: review.unread.into_iter().collect(),
    })
}
