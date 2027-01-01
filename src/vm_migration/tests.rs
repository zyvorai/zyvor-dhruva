// Copyright 2026 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

use std::future::Future;
use std::pin::pin;
use std::task::{Context, Poll, Waker};

use serde_json::{json, Value};

use super::*;
use crate::cluster::Cluster;

fn vmi(migratable: Option<bool>) -> Value {
    let mut out = json!({"spec": {"domain": {"devices": {}}, "volumes": []},
        "status": {"phase": "Running", "nodeName": "a", "conditions": []}});
    if let Some(yes) = migratable {
        out["status"]["conditions"] = json!([{"type": "LiveMigratable",
            "status": if yes { "True" } else { "False" },
            "reason": "DisksNotLiveMigratable", "message": "why"}]);
    }
    out
}

fn node(name: &str) -> Value {
    json!({"metadata": {"name": name, "labels": {"kubevirt.io/schedulable": "true"}},
        "status": {"conditions": [{"type": "Ready", "status": "True"}]}})
}

fn two() -> Vec<Value> {
    vec![node("a"), node("b")]
}

fn claim(modes: Option<&[&str]>) -> Vec<Claim> {
    vec![Claim {
        name: "disk".into(),
        modes: modes.map(|m| m.iter().map(|m| m.to_string()).collect()),
    }]
}

fn judged(vmi: &Value, claims: &[Claim], nodes: &[Value]) -> Readiness {
    assess(None, Some(vmi), claims, Ok((nodes, false)))
}

#[test]
fn yes_needs_kubevirt_a_shared_disk_and_another_node() {
    let found = judged(&vmi(Some(true)), &claim(Some(&["ReadWriteMany"])), &two());
    assert_eq!(found.answer, Answer::Yes, "{found:?}");
    assert!(found.lines().iter().any(|l| l.starts_with("not checked")));
}

#[test]
fn a_single_node_is_a_blocker() {
    let found = judged(&vmi(Some(true)), &[], &[node("a")]);
    assert_eq!(found.answer, Answer::No);
    assert_eq!(found.blockers, ["there is no other node to migrate to"]);
    // Unless not every node was read.
    let found = assess(None, Some(&vmi(Some(true))), &[], Ok((&[node("a")], true)));
    assert_eq!(found.answer, Answer::Uncertain);
}

#[test]
fn nodes_that_cannot_take_it_do_not_count() {
    let mut cordoned = node("b");
    cordoned["spec"] = json!({"unschedulable": true});
    let mut tainted = node("c");
    tainted["spec"] = json!({"taints": [{"key": "k", "effect": "NoSchedule"}]});
    let mut down = node("d");
    down["status"]["conditions"][0]["status"] = json!("Unknown");
    let mut plain = node("e");
    plain["metadata"]["labels"] = json!({});
    let nodes = [node("a"), cordoned, tainted.clone(), down, plain];
    let found = judged(&vmi(Some(true)), &[], &nodes);
    assert_eq!(found.answer, Answer::No);
    for why in ["b is cordoned", "c has the taint k", "d is not ready"] {
        assert!(found.blockers[0].contains(why), "{found:?}");
    }

    let mut tolerant = vmi(Some(true));
    tolerant["spec"]["tolerations"] = json!([{"key": "k", "operator": "Exists"}]);
    let found = judged(&tolerant, &[], &[node("a"), tainted]);
    assert_eq!(found.answer, Answer::Yes, "{found:?}");

    let mut picky = vmi(Some(true));
    picky["spec"]["nodeSelector"] = json!({"zone": "x"});
    assert_eq!(judged(&picky, &[], &two()).answer, Answer::No);
}

#[test]
fn unreadable_nodes_and_unevaluated_rules_are_uncertain() {
    let found = assess(None, Some(&vmi(Some(true))), &[], Err("forbidden"));
    assert_eq!(found.answer, Answer::Uncertain);
    let mut bound = vmi(Some(true));
    bound["spec"]["affinity"] = json!({});
    assert_eq!(judged(&bound, &[], &two()).answer, Answer::Uncertain);
}

#[test]
fn kubevirt_saying_no_is_final_and_silence_is_not_a_yes() {
    let found = judged(&vmi(Some(false)), &[], &two());
    assert_eq!(found.answer, Answer::No);
    assert!(found.blockers[0].contains("DisksNotLiveMigratable: why"));
    assert_eq!(judged(&vmi(None), &[], &two()).answer, Answer::Uncertain);
}

#[test]
fn volumes_and_devices_block_and_disagreement_is_uncertain() {
    let once = claim(Some(&["ReadWriteOnce"]));
    assert_eq!(judged(&vmi(None), &once, &two()).answer, Answer::No);
    let found = judged(&vmi(Some(true)), &once, &two());
    assert_eq!(found.answer, Answer::Uncertain, "{found:?}");
    assert_eq!(
        judged(&vmi(None), &claim(None), &two()).answer,
        Answer::Uncertain
    );

    let mut device = vmi(None);
    device["spec"]["domain"]["devices"]["hostDevices"] = json!([{"name": "nic"}]);
    assert_eq!(judged(&device, &[], &two()).answer, Answer::No);
    let mut local = vmi(None);
    local["spec"]["volumes"] = json!([{"name": "h", "hostDisk": {"path": "/x"}}]);
    assert_eq!(judged(&local, &[], &two()).answer, Answer::No);
}

#[test]
fn a_stopped_vm_cannot_and_a_running_migration_blocks_another() {
    let vm = json!({"spec": {"runStrategy": "Halted", "template": {"spec": {}}},
        "status": {"printableStatus": "Stopped"}});
    let found = assess(Some(&vm), None, &[], Ok((&[], false)));
    assert_eq!(found.answer, Answer::No);
    assert!(found.notes[0].contains("stopped on purpose"), "{found:?}");

    let mut busy = vmi(Some(true));
    busy["status"]["migrationState"] = json!({"migrationUid": "u"});
    assert_eq!(judged(&busy, &[], &two()).answer, Answer::No);
}

struct Fake(Vec<Value>);

impl Cluster for Fake {
    async fn get(&self, object: &ObjectRef) -> Result<Option<Value>, ClusterError> {
        Ok(self
            .0
            .iter()
            .find(|o| o["kind"] == object.kind && o["metadata"]["name"] == object.name)
            .cloned())
    }
    async fn apply(&self, _: &Value, _: bool) -> Result<Value, ClusterError> {
        panic!("migration checks must not write")
    }
    async fn delete(&self, _: &ObjectRef) -> Result<(), ClusterError> {
        panic!("migration checks must not delete")
    }
}

impl Nodes for Fake {
    async fn nodes(&self) -> Result<(Vec<Value>, bool), ClusterError> {
        Ok((two(), false))
    }
}

impl Evidence for Fake {
    async fn events(&self, _: &ObjectRef, _: Option<&str>) -> Result<Vec<Value>, ClusterError> {
        Err(ClusterError("forbidden".into()))
    }
    async fn pods(&self, _: &str, labels: &[(String, String)]) -> Result<Vec<Value>, ClusterError> {
        assert_eq!(labels, [(JOB_LABEL.to_string(), "u1".to_string())]);
        Ok(Vec::new())
    }
}

/// The fake never waits, so one poll is enough.
fn now<F: Future>(future: F) -> F::Output {
    let mut cx = Context::from_waker(Waker::noop());
    match pin!(future).poll(&mut cx) {
        Poll::Ready(out) => out,
        Poll::Pending => panic!("the fake does not wait"),
    }
}

#[test]
fn inspect_reads_the_claims_of_the_instance() {
    let mut instance = vmi(Some(false));
    instance["kind"] = json!("VirtualMachineInstance");
    instance["metadata"] = json!({"name": "db"});
    instance["spec"]["volumes"] = json!([{"name": "root", "dataVolume": {"name": "disk"}}]);
    let claim = json!({"kind": "PersistentVolumeClaim", "metadata": {"name": "disk"},
        "spec": {"accessModes": ["ReadWriteOnce"]}});
    let cluster = Fake(vec![instance, claim]);
    let found = now(inspect(&cluster, "shop", "db")).unwrap().unwrap();
    assert!(
        found
            .blockers
            .iter()
            .any(|l| l.contains("claim disk is ReadWriteOnce")),
        "{found:?}"
    );
    assert_eq!(now(inspect(&cluster, "shop", "gone")).unwrap(), None);
}

fn migration(phase: &str) -> Value {
    json!({"kind": "VirtualMachineInstanceMigration",
        "metadata": {"name": "m", "uid": "u1"}, "spec": {"vmiName": "db"},
        "status": {"phase": phase}})
}

#[test]
fn a_failure_is_explained_only_from_its_own_evidence() {
    let found = diagnose(&migration("Failed"), None, &[], &[]);
    assert!(found.failed() && !found.certain);

    // The instance's record of another migration says nothing about this one.
    let mut instance = vmi(Some(true));
    instance["status"]["migrationState"] =
        json!({"migrationUid": "other", "failed": true, "failureReason": "boom"});
    let found = diagnose(&migration("Failed"), Some(&instance), &[], &[]);
    assert!(
        !found.certain && !found.summary.contains("boom"),
        "{found:?}"
    );

    instance["status"]["migrationState"]["migrationUid"] = json!("u1");
    let found = diagnose(&migration("Failed"), Some(&instance), &[], &[]);
    assert!(found.certain);
    assert_eq!(found.summary, "failed: boom");
}

#[test]
fn cancellation_scheduling_and_events_explain_a_failure() {
    let mut cancelled = migration("Failed");
    cancelled["status"]["conditions"] =
        json!([{"type": "migrationAbortRequested", "status": "True"}]);
    assert_eq!(
        diagnose(&cancelled, None, &[], &[]).summary,
        "failed: it was cancelled"
    );

    let pod = json!({"metadata": {"name": "virt-launcher-db"}, "status": {"conditions": [
        {"type": "PodScheduled", "status": "False", "message": "0/2 nodes\u{1b}[2J"}]}});
    let found = diagnose(&migration("Failed"), None, &[], std::slice::from_ref(&pod));
    assert!(found.summary.contains("not scheduled: 0/2 nodes [2J"));
    let waiting = diagnose(&migration("Scheduling"), None, &[], &[pod]);
    assert_eq!(
        waiting.summary,
        "not finished: the target pod cannot be scheduled"
    );

    let event = json!({"type": "Warning", "reason": "FailedMigration", "message": "gone"});
    let found = diagnose(&migration("Failed"), None, &[event], &[]);
    assert!(!found.certain && found.summary.contains("gone"));
}

#[test]
fn explain_says_what_it_could_not_read() {
    let cluster = Fake(vec![migration("Failed")]);
    let found = now(explain(&cluster, "shop", "m")).unwrap().unwrap();
    assert_eq!(found.unread, ["events: forbidden"]);
    assert_eq!(now(explain(&cluster, "shop", "gone")).unwrap(), None);
}
