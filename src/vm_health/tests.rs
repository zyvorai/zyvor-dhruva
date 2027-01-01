// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

use std::future::Future;
use std::pin::pin;
use std::task::{Context, Poll, Waker};

use serde_json::{json, Value};

use super::*;

fn vm(strategy: &str, status: &str) -> Value {
    json!({"apiVersion": "kubevirt.io/v1", "kind": "VirtualMachine",
        "metadata": {"name": "db", "namespace": "shop"},
        "spec": {"runStrategy": strategy},
        "status": {"printableStatus": status}})
}

fn vmi(phase: &str) -> Value {
    json!({"status": {"phase": phase}})
}

fn with(mut object: Value, kind: &str, status: &str, reason: &str) -> Value {
    object["status"]["conditions"] =
        json!([{"type": kind, "status": status, "reason": reason, "message": "why"}]);
    object
}

fn verdict(vm: &Value, vmi: Option<&Value>) -> Verdict {
    diagnose(vm, vmi, None).verdict
}

#[test]
fn stopped_is_judged_by_run_strategy_and_last_run() {
    use Verdict::*;
    let ran = |strategy: &str| {
        let mut v = vm(strategy, "Stopped");
        v["status"]["runStrategy"] = json!(strategy);
        v
    };
    for (strategy, phase, expected) in [
        ("Halted", None, StoppedOnPurpose),
        ("Halted", Some("Failed"), StoppedOnPurpose),
        ("Manual", None, StoppedOnPurpose),
        ("Manual", Some("Succeeded"), StoppedOnPurpose),
        ("Manual", Some("Failed"), Broken),
        ("Once", Some("Succeeded"), StoppedOnPurpose),
        ("Once", Some("Failed"), Broken),
        ("Once", None, Transitioning),
        ("RerunOnFailure", Some("Succeeded"), StoppedOnPurpose),
        ("RerunOnFailure", Some("Failed"), Broken),
        ("RerunOnFailure", None, StoppedOnPurpose),
        ("Always", Some("Succeeded"), Transitioning),
        ("Always", None, Broken),
    ] {
        let instance = phase.map(vmi);
        assert_eq!(
            verdict(&ran(strategy), instance.as_ref()),
            expected,
            "{strategy} {phase:?}"
        );
    }
    // Never started, so KubeVirt has yet to start it.
    assert_eq!(
        verdict(&vm("RerunOnFailure", "Stopped"), None),
        Transitioning
    );
    let mut requested = ran("Manual");
    requested["status"]["stateChangeRequests"] = json!([{"action": "Start"}]);
    assert_eq!(verdict(&requested, None), Transitioning);
}

#[test]
fn the_old_running_field_counts_and_both_fields_are_invalid() {
    let mut v = json!({"spec": {"running": false}, "status": {"printableStatus": "Stopped"}});
    assert_eq!(diagnose(&v, None, None).run_strategy, "Halted");
    assert_eq!(verdict(&v, None), Verdict::StoppedOnPurpose);
    v["spec"]["running"] = json!(true);
    assert_eq!(verdict(&v, None), Verdict::Broken);
    v["spec"]["runStrategy"] = json!("Halted");
    assert_eq!(verdict(&v, None), Verdict::Broken);
}

#[test]
fn errors_are_broken_even_when_halted() {
    for status in [
        "CrashLoopBackOff",
        "ErrorUnschedulable",
        "ErrImagePull",
        "ImagePullBackOff",
        "ErrorPvcNotFound",
        "DataVolumeError",
        "ErrorVMStateInUse",
    ] {
        assert_eq!(
            verdict(&vm("Halted", status), None),
            Verdict::Broken,
            "{status}"
        );
    }
    let failed = with(vm("Always", "Stopped"), "Failure", "True", "FailedCreate");
    let found = diagnose(&failed, None, None);
    assert_eq!(found.verdict, Verdict::Broken);
    assert_eq!(found.evidence, ["VM Failure=True FailedCreate: why"]);
}

#[test]
fn a_failing_start_is_broken_while_it_is_retried() {
    let mut v = vm("Always", "Starting");
    assert_eq!(verdict(&v, None), Verdict::Transitioning);
    v["status"]["startFailure"] = json!({"consecutiveFailCount": 3});
    let found = diagnose(&v, None, None);
    assert_eq!(found.verdict, Verdict::Broken);
    assert!(found.summary.contains('3'));
}

#[test]
fn a_pause_is_judged_by_its_reason() {
    for (reason, expected) in [
        ("PausedByUser", Verdict::PausedOnPurpose),
        ("PausedIOError", Verdict::Broken),
        ("PausedByMigrationMonitor", Verdict::Transitioning),
        ("", Verdict::Unknown),
    ] {
        let paused = with(vmi("Running"), "Paused", "True", reason);
        assert_eq!(
            verdict(&vm("Always", "Paused"), Some(&paused)),
            expected,
            "{reason}"
        );
    }
}

#[test]
fn running_is_healthy_only_when_ready() {
    let running = vmi("Running");
    assert_eq!(
        verdict(&vm("Always", "Running"), Some(&running)),
        Verdict::Healthy
    );
    let unready = with(vm("Always", "Running"), "Ready", "False", "GuestNotRunning");
    assert_eq!(verdict(&unready, Some(&running)), Verdict::NotReady);
    assert_eq!(
        verdict(&vm("Halted", "Running"), Some(&running)),
        Verdict::Transitioning
    );
    assert_eq!(verdict(&vm("Always", ""), None), Verdict::Unknown);
    assert_eq!(verdict(&vm("Always", "Novel"), None), Verdict::Unknown);
}

fn changed_vm() -> (Value, Value) {
    let template = json!({"spec": {
        "domain": {"cpu": {"sockets": 1, "cores": 1},
            "devices": {"disks": [{"name": "root", "disk": {"bus": "virtio"}}]}},
        "volumes": [{"name": "init", "cloudInitNoCloud": {"userData": "hunter2"}}]}});
    let revision = json!({"data": {"spec": {"template": template,
        "instancetype": {"name": "small", "revisionName": "small-1"}}}});
    let mut now = template.clone();
    now["spec"]["domain"]["cpu"] = json!({"sockets": 2, "cores": 4});
    now["spec"]["domain"]["devices"]["disks"][0]["disk"]["bus"] = json!("sata");
    now["spec"]["volumes"][0]["cloudInitNoCloud"]["userData"] = json!("swordfish");
    let mut v = with(vm("Always", "Running"), "RestartRequired", "True", "");
    v["spec"]["template"] = now;
    v["spec"]["instancetype"] = json!({"name": "small"});
    (v, revision)
}

#[test]
fn restart_cause_names_the_fields_and_never_their_values() {
    let (v, revision) = changed_vm();
    let found = diagnose(&v, Some(&vmi("Running")), Some(&revision));
    // Needing a restart is not being broken.
    assert_eq!(found.verdict, Verdict::Healthy);
    let changed = found.restart.clone().unwrap().changed.unwrap();
    let field = |path: &str, may_apply_live| ChangedField {
        path: format!("spec.template.spec.{path}"),
        may_apply_live,
    };
    assert_eq!(
        changed,
        [
            field("domain.cpu.cores", false),
            field("domain.cpu.sockets", true),
            field("domain.devices.disks[root].disk.bus", true),
            field("volumes[init].cloudInitNoCloud.userData", true),
        ]
    );
    let shown = format!("{found} {}", found.to_json());
    assert!(!shown.contains("hunter2") && !shown.contains("swordfish"));
}

#[test]
fn cluster_text_cannot_steer_the_terminal() {
    let mut v = with(vm("Always", "Stopped"), "Failure", "True", "X");
    v["status"]["conditions"][0]["message"] =
        json!(format!("a\u{1b}[2J\n\u{202e}b{}", "c".repeat(1000)));
    let line = &diagnose(&v, None, None).evidence[0];
    assert!(!line.chars().any(|c| c.is_control() || c == '\u{202e}'));
    assert!(line.len() <= QUOTE_LIMIT + 3);
}

/// Answers reads only. Anything that writes is a bug in a doctor.
struct ReadOnly {
    objects: Vec<(&'static str, Value)>,
    refuse: &'static str,
}

impl Cluster for ReadOnly {
    async fn get(&self, object: &ObjectRef) -> Result<Option<Value>, ClusterError> {
        if object.kind == self.refuse {
            return Err(ClusterError("forbidden".into()));
        }
        Ok(self
            .objects
            .iter()
            .find(|(kind, _)| *kind == object.kind)
            .map(|(_, o)| o.clone()))
    }
    async fn apply(&self, _: &Value, _: bool) -> Result<Value, ClusterError> {
        panic!("wrote")
    }
    async fn delete(&self, _: &ObjectRef) -> Result<(), ClusterError> {
        panic!("deleted")
    }
}

/// The fake never waits, so one poll finishes.
fn ready<T>(future: impl Future<Output = T>) -> T {
    match pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("the fake waited"),
    }
}

#[test]
fn inspect_reads_the_start_revision_and_survives_without_it() {
    let (v, revision) = changed_vm();
    let instance = json!({"status": {"phase": "Running", "virtualMachineRevisionName": "r1"}});
    let mut cluster = ReadOnly {
        objects: vec![
            ("VirtualMachine", v),
            ("VirtualMachineInstance", instance),
            ("ControllerRevision", revision),
        ],
        refuse: "",
    };
    let found = ready(inspect(&cluster, "shop", "db")).unwrap().unwrap();
    assert_eq!(found.restart.unwrap().changed.unwrap().len(), 4);

    cluster.refuse = "ControllerRevision";
    let found = ready(inspect(&cluster, "shop", "db")).unwrap().unwrap();
    assert_eq!(found.restart.unwrap().changed, None);
    assert!(found.evidence[0].contains("forbidden"));

    cluster.objects.clear();
    assert_eq!(ready(inspect(&cluster, "shop", "db")).unwrap(), None);
}
