// Copyright 2026 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

use serde_json::{json, Value};

use super::*;
use crate::cluster::{Cluster, Listing};
use crate::engine::APP_KEY;
use crate::plan::{Manifests, PlanOptions};
use crate::prune::PRUNE_ANNOTATION;
use crate::revision::Revision;

/// Reads only: writing to it fails the test.
#[derive(Default)]
struct Fake {
    objects: Vec<Value>,
    /// Kinds whose list is refused.
    refused: Vec<&'static str>,
}

impl Cluster for Fake {
    async fn get(&self, object: &ObjectRef) -> Result<Option<Value>, ClusterError> {
        let found = self.objects.iter().find(|o| {
            ObjectRef::of(o).is_some_and(|r| {
                (r.kind, r.namespace, r.name)
                    == (
                        object.kind.clone(),
                        object.namespace.clone(),
                        object.name.clone(),
                    )
            })
        });
        Ok(found.cloned())
    }

    async fn apply(&self, _: &Value, _: bool) -> Result<Value, ClusterError> {
        panic!("a review must not write")
    }

    async fn delete(&self, _: &ObjectRef) -> Result<(), ClusterError> {
        panic!("a review must not delete")
    }
}

impl Inventory for Fake {
    async fn list(
        &self,
        _: &str,
        kind: &str,
        namespace: &str,
    ) -> Result<Option<Listing>, ClusterError> {
        if self.refused.contains(&kind) {
            return Err(ClusterError("forbidden".into()));
        }
        let items = self
            .objects
            .iter()
            .filter(|o| o["kind"] == kind && o["metadata"]["namespace"] == namespace)
            .cloned()
            .collect();
        Ok(Some(Listing {
            items,
            complete: true,
        }))
    }
}

fn object(api: &str, kind: &str, name: &str, spec: Value) -> Value {
    json!({"apiVersion": api, "kind": kind, "spec": spec,
        "metadata": {"name": name, "namespace": "ns", "uid": format!("{kind}-{name}")}})
}

fn owned(mut object: Value, by: &str) -> Value {
    object["metadata"]["ownerReferences"] = json!([{ "uid": by }]);
    object
}

fn prunable(mut object: Value) -> Value {
    object["metadata"]["labels"] = json!({ APP_KEY: "shop" });
    object["metadata"]["annotations"] = json!({ PRUNE_ANNOTATION: "allow" });
    object
}

fn claim(name: &str, volume: &str) -> Value {
    object(
        "v1",
        CLAIM,
        name,
        json!({"volumeName": volume, "accessModes": []}),
    )
}

fn pv(name: &str, policy: &str) -> Value {
    json!({"apiVersion": "v1", "kind": "PersistentVolume", "metadata": {"name": name},
        "spec": {"persistentVolumeReclaimPolicy": policy}})
}

fn data_volume(name: &str) -> Value {
    object("cdi.kubevirt.io/v1beta1", VOLUME, name, json!({}))
}

fn vm(volumes: &[&str]) -> Value {
    let volumes: Vec<Value> = volumes
        .iter()
        .map(|v| json!({"name": v, "dataVolume": {"name": v}}))
        .collect();
    object(
        "kubevirt.io/v1",
        VM,
        "db",
        json!({"dataVolumeTemplates": [{"metadata": {"name": "root"}}],
            "template": {"spec": {"volumes": volumes}}}),
    )
}

async fn reviewed(cluster: &Fake, yaml: &[Value], last: &[Value]) -> Report {
    let text: Vec<String> = yaml.iter().map(Value::to_string).collect();
    let text: Vec<&str> = text.iter().map(String::as_str).collect();
    let manifests = Manifests::parse(&text, &PlanOptions::default()).unwrap();
    let mut live = Vec::new();
    for wanted in Plan::wanted(&manifests, last) {
        live.extend(cluster.get(&wanted).await.unwrap());
    }
    let revision = Revision::parse(&"a".repeat(40)).unwrap();
    let plan = Plan::new(revision, &manifests, last, &live)
        .unwrap()
        .for_app("shop");
    review(cluster, &plan).await.unwrap()
}

fn fate(report: &Report, object: &str) -> Option<Fate> {
    report
        .items
        .iter()
        .find(|i| i.object == object)
        .map(|i| i.fate)
}

fn a_vm_with_disks() -> Fake {
    let snapshot = object(
        "snapshot.storage.k8s.io/v1",
        SNAPSHOT,
        "nightly",
        json!({"source": {"persistentVolumeClaimName": "root"}}),
    );
    Fake {
        objects: vec![
            prunable(vm(&["root", "data", "logs"])),
            owned(data_volume("root"), "VirtualMachine-db"),
            owned(claim("root", "pv-root"), "DataVolume-root"),
            data_volume("data"),
            owned(claim("data", "pv-data"), "DataVolume-data"),
            owned(claim("logs", "pv-logs"), "VirtualMachine-db"),
            pv("pv-root", "Delete"),
            pv("pv-logs", "Retain"),
            snapshot,
        ],
        refused: Vec::new(),
    }
}

#[tokio::test]
async fn a_deleted_vm_takes_what_it_owns_and_leaves_the_rest() {
    let cluster = a_vm_with_disks();
    let report = reviewed(&cluster, &[], &[vm(&["root", "data", "logs"])]).await;
    let f = |o| fate(&report, o);
    assert_eq!(f("DataVolume/ns/root"), Some(Fate::Lost));
    assert_eq!(f("PersistentVolumeClaim/ns/root"), Some(Fate::Lost));
    assert_eq!(f("PersistentVolumeClaim/ns/logs"), Some(Fate::Orphaned));
    assert_eq!(f("DataVolume/ns/data"), Some(Fate::Orphaned));
    assert_eq!(f("PersistentVolumeClaim/ns/data"), Some(Fate::Orphaned));
    assert_eq!(f("VolumeSnapshot/ns/nightly"), Some(Fate::Orphaned));
    assert_eq!(report.items[0].fate, Fate::Lost);
    assert!(!report.safe());
    assert!(report
        .flagged
        .iter()
        .any(|(o, _)| o == "VirtualMachine/ns/db"));
}

#[tokio::test]
async fn what_cannot_be_read_is_not_called_safe() {
    let mut cluster = a_vm_with_disks();
    cluster.refused = vec![CLAIM];
    let report = reviewed(&cluster, &[], &[vm(&["root"])]).await;
    assert_eq!(report.unread, ["PersistentVolumeClaim in ns: forbidden"]);
    assert_eq!(fate(&report, "DataVolume/ns/root"), Some(Fate::Unknown));
    assert!(!report.safe());
}

#[tokio::test]
async fn a_detached_disk_is_orphaned_and_nothing_is_lost() {
    let cluster = a_vm_with_disks();
    let report = reviewed(&cluster, &[vm(&["root"])], &[vm(&["root", "data", "logs"])]).await;
    assert_eq!(fate(&report, "DataVolume/ns/data"), Some(Fate::Orphaned));
    assert_eq!(
        fate(&report, "PersistentVolumeClaim/ns/logs"),
        Some(Fate::Orphaned)
    );
    assert!(report.safe(), "{report:?}");
}

#[tokio::test]
async fn a_second_owner_keeps_an_object() {
    let mut shared = claim("shared", "pv-root");
    shared["metadata"]["ownerReferences"] =
        json!([{"uid": "VirtualMachine-db"}, {"uid": "someone-else"}]);
    let mut cluster = a_vm_with_disks();
    cluster.objects.push(shared);
    let report = reviewed(&cluster, &[], &[vm(&[])]).await;
    assert_eq!(fate(&report, "PersistentVolumeClaim/ns/shared"), None);
}

#[tokio::test]
async fn a_statefulset_loses_claims_only_when_its_policy_says_so() {
    let set = |replicas: u64, policy: &str| {
        object(
            "apps/v1",
            SET,
            "web",
            json!({"replicas": replicas,
                "persistentVolumeClaimRetentionPolicy":
                    {"whenDeleted": policy, "whenScaled": policy},
                "volumeClaimTemplates": [{"metadata": {"name": "disk"}}]}),
        )
    };
    let claims = [
        claim("disk-web-0", "pv"),
        claim("disk-web-1", "pv"),
        claim("disk-webby-1", "pv"),
        pv("pv", "Delete"),
    ];
    let with = |set: Value| {
        let mut objects = claims.to_vec();
        objects.push(set);
        Fake {
            objects,
            refused: Vec::new(),
        }
    };

    let cluster = with(set(2, "Delete"));
    let report = reviewed(&cluster, &[set(1, "Delete")], &[set(2, "Delete")]).await;
    assert_eq!(fate(&report, "PersistentVolumeClaim/ns/disk-web-0"), None);
    assert_eq!(
        fate(&report, "PersistentVolumeClaim/ns/disk-web-1"),
        Some(Fate::Lost)
    );

    let cluster = with(prunable(set(2, "Retain")));
    let report = reviewed(&cluster, &[], &[set(2, "Retain")]).await;
    assert_eq!(
        fate(&report, "PersistentVolumeClaim/ns/disk-web-0"),
        Some(Fate::Orphaned)
    );
    assert_eq!(fate(&report, "PersistentVolumeClaim/ns/disk-webby-1"), None);
}

#[tokio::test]
async fn deleting_a_custom_resource_takes_the_claims_it_owns() {
    let database = object("example.com/v1", "Database", "main", json!({}));
    let cluster = Fake {
        objects: vec![
            prunable(database.clone()),
            owned(claim("main", "pv"), "Database-main"),
        ],
        refused: Vec::new(),
    };
    // The plan alone sees no data in it.
    let report = reviewed(&cluster, &[], &[database]).await;
    assert!(report.flagged.is_empty());
    assert_eq!(
        fate(&report, "PersistentVolumeClaim/ns/main"),
        Some(Fate::Unknown)
    );
}

#[tokio::test]
async fn snapshot_content_decides_what_a_deleted_snapshot_keeps() {
    let mut snapshot = object("snapshot.storage.k8s.io/v1", SNAPSHOT, "s", json!({}));
    snapshot["status"] = json!({"boundVolumeSnapshotContentName": "c"});
    for (policy, want) in [("Delete", Fate::Lost), ("Retain", Fate::Orphaned)] {
        let cluster = Fake {
            objects: vec![
                prunable(snapshot.clone()),
                json!({"apiVersion": "snapshot.storage.k8s.io/v1",
                    "kind": "VolumeSnapshotContent", "metadata": {"name": "c"},
                    "spec": {"deletionPolicy": policy}}),
            ],
            refused: Vec::new(),
        };
        let report = reviewed(&cluster, &[], std::slice::from_ref(&snapshot)).await;
        assert_eq!(fate(&report, "VolumeSnapshot/ns/s"), Some(want));
    }
}

#[tokio::test]
async fn names_from_the_cluster_cannot_add_lines() {
    let report = Report {
        items: vec![Item {
            fate: Fate::Lost,
            object: "a\nb".into(),
            reason: "c\u{1b}".into(),
        }],
        ..Report::default()
    };
    assert_eq!(report.text().lines().count(), 2);
    assert!(!report.text().contains('\u{1b}'));
}
