// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

use serde_json::{json, Value};

use super::*;

fn parse(yaml: &str) -> Manifests {
    Manifests::parse(&[yaml], &PlanOptions::default()).unwrap()
}

fn failure(yaml: &str) -> PlanError {
    Manifests::parse(&[yaml], &PlanOptions::default()).unwrap_err()
}

fn key() -> DigestKey {
    DigestKey::new(&[7; 32]).unwrap()
}

fn commit() -> Revision {
    Revision::parse(&"a".repeat(40)).unwrap()
}

fn plan(yaml: &str, last: &[Value], live: &[Value]) -> Plan {
    Plan::new(commit(), &parse(yaml), last, live).unwrap()
}

fn object(kind: &str, name: &str) -> String {
    format!("---\napiVersion: v1\nkind: {kind}\nmetadata: {{name: {name}}}\n")
}

fn names<'a>(refs: impl Iterator<Item = &'a ObjectRef>) -> Vec<String> {
    refs.map(ToString::to_string).collect()
}

#[test]
fn documents_lists_and_namespaces() {
    let set = parse(
        "---\n---\n\
         apiVersion: v1\nkind: List\nitems:\n\
         - {apiVersion: v1, kind: ConfigMap, metadata: {name: a}}\n\
         - {apiVersion: v1, kind: Namespace, metadata: {name: n, namespace: x}}\n\
         ---\napiVersion: v1\nkind: Service\nmetadata: {name: s, namespace: other}\n\
         ---\napiVersion: apiextensions.k8s.io/v1\nkind: CustomResourceDefinition\n\
         metadata: {name: ws.example.io}\n\
         spec: {group: example.io, scope: Cluster, names: {kind: W}}\n\
         ---\napiVersion: example.io/v1\nkind: W\nmetadata: {name: w}\n",
    );
    let found: Vec<_> = set.objects().iter().filter_map(ObjectRef::of).collect();
    assert_eq!(
        names(found.iter()),
        [
            "ConfigMap/default/a",
            "Namespace/n",
            "Service/other/s",
            "CustomResourceDefinition/ws.example.io",
            "W/w"
        ]
    );
}

#[test]
fn bad_input_is_refused() {
    let twice = object("ConfigMap", "a")
        + "---\napiVersion: v1\nkind: ConfigMap\nmetadata: {name: a, namespace: default}\n";
    assert!(matches!(failure(&twice), PlanError::Duplicate(_)));
    for yaml in [
        "apiVersion: v1\nkind: ConfigMap\nmetadata: {generateName: a-}",
        "apiVersion: v1\nkind: ConfigMap\nmetadata: {name: ''}",
        "apiVersion: v1\nkind: ConfigMap\nmetadata: {name: ../x}",
        "apiVersion: v1\nkind: ConfigMap\nmetadata: {name: a, namespace: 1}",
    ] {
        assert!(
            matches!(failure(yaml), PlanError::NoIdentity { .. }),
            "{yaml}"
        );
    }
    assert!(matches!(failure("- a"), PlanError::NotAnObject { .. }));
    assert!(matches!(failure("a: 1\na: 2"), PlanError::Yaml { .. }));
}

#[test]
fn an_alias_bomb_is_refused() {
    let mut yaml = String::from("a0: &a0 [x, x, x, x, x, x, x, x, x]\n");
    for i in 1..10 {
        let prior = vec![format!("*a{}", i - 1); 9].join(", ");
        yaml.push_str(&format!("a{i}: &a{i} [{prior}]\n"));
    }
    assert!(matches!(failure(&yaml), PlanError::Yaml { .. }));
}

#[test]
fn errors_do_not_quote_the_text() {
    for yaml in [
        "data: {password: hunter2, password: hunter2}",
        "a: \"hunter2",
    ] {
        assert!(!failure(yaml).to_string().contains("hunter2"));
    }
}

#[test]
fn octal_modes_become_numbers() {
    let set = parse(
        "apiVersion: v1\nkind: Pod\nmetadata: {name: p}\n\
         spec: {volumes: [{name: v, configMap: {name: c, defaultMode: 0755}}]}\n",
    );
    assert_eq!(
        set.objects()[0]["spec"]["volumes"][0]["configMap"]["defaultMode"],
        493
    );
}

#[test]
fn waves_apply_forwards_and_prune_backwards() {
    let yaml = object("Pod", "p")
        + &object("PersistentVolumeClaim", "d")
        + &object("Secret", "s")
        + &object("Namespace", "n")
        + "---\napiVersion: v1\nkind: Pod\nmetadata:\n  name: early\n  \
           annotations: {dhruva.zyvor.dev/wave: '-1'}\n";
    let first = plan(&yaml, &[], &[]);
    let order = [
        "Namespace/n",
        "Pod/default/early",
        "Secret/default/s",
        "PersistentVolumeClaim/default/d",
        "Pod/default/p",
    ];
    assert_eq!(names(first.applies().iter().map(|a| &a.target)), order);
    assert_eq!(first.waves().count(), 5);

    let allow: Vec<Value> = first
        .record()
        .into_iter()
        .map(|mut o| {
            o["metadata"]["annotations"][crate::prune::PRUNE_ANNOTATION] = "allow".into();
            o
        })
        .collect();
    let gone = plan("", &allow, &allow);
    let mut backwards = names(gone.deletes().iter().map(|d| &d.target));
    backwards.reverse();
    // The wave annotation was not overwritten, so the early Pod keeps its place.
    assert_eq!(backwards, order);
    assert!(gone.removes_everything());

    let bad =
        "apiVersion: v1\nkind: Pod\nmetadata: {name: p, annotations: {dhruva.zyvor.dev/wave: x}}";
    assert!(matches!(
        Plan::new(commit(), &parse(bad), &[], &[]),
        Err(PlanError::BadWave(_))
    ));
}

#[test]
fn data_and_what_holds_it_are_kept() {
    let yaml = "apiVersion: v1\nkind: Namespace\nmetadata:\n  name: n\n  \
                annotations: {dhruva.zyvor.dev/prune: allow}\n\
                ---\napiVersion: v1\nkind: PersistentVolumeClaim\nmetadata: {name: d, namespace: n}\n\
                ---\napiVersion: v1\nkind: ConfigMap\nmetadata: {name: c, namespace: n}\n\
                ---\napiVersion: v1\nkind: ConfigMap\nmetadata: {name: already-gone, namespace: n}\n";
    let record = plan(yaml, &[], &[]).record();
    let live: Vec<Value> = record
        .iter()
        .filter(|o| o["metadata"]["name"] != "already-gone")
        .cloned()
        .collect();
    let next = plan("", &record, &live);
    assert_eq!(
        names(next.deletes().iter().map(|d| &d.target)),
        ["ConfigMap/n/c"]
    );
    let kept: Vec<_> = next.kept().iter().map(|k| k.reason).collect();
    assert_eq!(kept, [KeepReason::NamespaceInUse, KeepReason::Policy]);
    assert_eq!(next.record().len(), 2);
}

#[test]
fn a_newer_api_version_is_the_same_object() {
    let old = json!({"apiVersion": "apps/v1beta1", "kind": "Deployment",
        "metadata": {"name": "web", "namespace": "default"}});
    let next = plan(
        "apiVersion: apps/v1\nkind: Deployment\nmetadata: {name: web}",
        std::slice::from_ref(&old),
        std::slice::from_ref(&old),
    );
    assert!(next.deletes().is_empty());
    assert!(matches!(next.applies()[0].change, Change::Update(_)));
}

const VM: &str = r#"
apiVersion: kubevirt.io/v1
kind: VirtualMachine
metadata:
  name: vm
  annotations:
    kubectl.kubernetes.io/last-applied-configuration: 'LEAK-annotation'
spec:
  template:
    spec:
      volumes:
      - name: a
        cloudInitNoCloud:
          userData: LEAK-user
          userDataBase64: LEAK-user64
          networkData: LEAK-net
          networkDataBase64: LEAK-net64
          secretRef: {name: shown-ref, other: LEAK-ref}
          surprise: LEAK-unknown
      - name: c
        custom: {cloud-init: LEAK-dashed, user_data: LEAK-snake}
      - name: b
        cloudInitConfigDrive: {userData: LEAK-drive}
"#;

const SECRET: &str = r#"
apiVersion: v1
kind: Secret
metadata:
  name: s
  annotations: {copy: LEAK-copy}
data: {tls.key: TEVBSw==}
stringData: {password: LEAK-string}
stringdata: {typo: LEAK-typo}
---
apiVersion: example.io/v1
kind: Wrapper
metadata: {name: w}
spec:
  template: {kind: Secret, stringData: {password: LEAK-embedded}}
"#;

#[track_caller]
fn assert_clean(plan: &Plan) {
    let shown = plan.preview(&key()).to_string();
    let debug = format!("{plan:?}");
    for secret in ["LEAK", "TEVBSw", "TEVBSy"] {
        assert!(!shown.contains(secret), "{shown}");
        assert!(!debug.contains(secret), "{debug}");
    }
}

/// Every string is changed, so that each shows up as a change.
fn scramble(value: &mut Value) {
    match value {
        Value::Object(map) => map.iter_mut().for_each(|(k, v)| {
            if !matches!(k.as_str(), "apiVersion" | "kind" | "name" | "namespace") {
                scramble(v)
            }
        }),
        Value::Array(items) => items.iter_mut().for_each(scramble),
        Value::String(s) => s.push_str("-old"),
        _ => {}
    }
}

#[test]
fn a_preview_never_shows_secrets() {
    let yaml = format!("{VM}---{SECRET}");
    let created = plan(&yaml, &[], &[]);
    assert_clean(&created);
    assert!(created.preview(&key()).to_string().contains("shown-ref"));

    // Field by field.
    let record = created.record();
    let mut live = record.clone();
    live.iter_mut().for_each(scramble);
    let updated = plan(&yaml, &record, &live);
    assert_eq!(updated.preview(&key())["summary"]["update"], 3);
    assert_clean(&updated);
    assert!(updated.preview(&key()).to_string().contains("data.tls.key"));

    // And whole subtrees at once, at every depth.
    for field in ["spec", "data", "stringData", "stringdata", "metadata"] {
        let mut live = record.clone();
        live.iter_mut().for_each(|o| {
            o.as_object_mut().unwrap().remove(field);
            if field == "metadata" {
                o["metadata"] = json!({"name": "vm"});
                o["metadata"] = created
                    .record()
                    .iter()
                    .find(|c| c["kind"] == o["kind"])
                    .map(|c| json!({"name": c["metadata"]["name"], "namespace": "default"}))
                    .unwrap();
            }
        });
        assert_clean(&plan(&yaml, &record, &live));
    }
    for pointer in ["/spec/template", "/spec/template/spec/volumes"] {
        let mut live = record.clone();
        for o in &mut live {
            if let Some(v) = o.pointer_mut(pointer) {
                *v = json!(null);
            }
        }
        assert_clean(&plan(&yaml, &record, &live));
    }
}

#[test]
fn string_data_matches_what_the_server_stores() {
    let yaml = "apiVersion: v1\nkind: Secret\nmetadata: {name: s}\nstringData: {p: hello}";
    let record = plan(yaml, &[], &[]).record();
    let live = json!({"apiVersion": "v1", "kind": "Secret",
        "metadata": {"name": "s", "namespace": "default"}, "type": "Opaque",
        "data": {"p": "aGVsbG8="}});
    let next = plan(yaml, &record, &[live]);
    assert_eq!(next.applies()[0].change, Change::Unchanged);
}

#[test]
fn drift_restart_and_adoption_are_reported() {
    let yaml = "apiVersion: kubevirt.io/v1\nkind: VirtualMachine\nmetadata: {name: vm}\n\
                spec: {template: {spec: {cores: 2}}}";
    let record = plan(yaml, &[], &[]).record();
    let mut live = record[0].clone();
    live["spec"]["template"]["spec"]["cores"] = 8.into();
    let next = plan(yaml, &record, std::slice::from_ref(&live));
    assert!(next.applies()[0].drifted && next.applies()[0].restart_needed);
    assert!(plan(yaml, &[], &[live]).applies()[0].unmanaged);
    // Deleted by hand.
    assert!(plan(yaml, &record, &[]).applies()[0].drifted);
}

#[test]
fn the_digest_covers_the_commit_and_the_plan() {
    let secret = |p: &str| {
        format!("apiVersion: v1\nkind: Secret\nmetadata: {{name: s}}\nstringData: {{p: {p}}}")
    };
    let one = plan(&secret("one"), &[], &[]);
    assert_eq!(
        one.digest(&key()),
        plan(&secret("one"), &[], &[]).digest(&key())
    );
    let other = |p: Plan| assert_ne!(one.digest(&key()), p.digest(&key()));
    other(plan(&secret("two"), &[], &[]));
    other(plan(&secret("one"), &[], &one.record()));
    other(
        Plan::new(
            Revision::parse(&"b".repeat(40)).unwrap(),
            &parse(&secret("one")),
            &[],
            &[],
        )
        .unwrap(),
    );
    assert_ne!(
        one.digest(&key()),
        one.digest(&DigestKey::new(&[8; 32]).unwrap())
    );
    assert!(DigestKey::new(b"short").is_none());

    // A replaced object is another deletion, and file order is not a change.
    let gone = |uid: &str| {
        let live = json!({"apiVersion": "v1", "kind": "ConfigMap",
            "metadata": {"name": "c", "namespace": "default", "uid": uid}});
        plan("", std::slice::from_ref(&live), std::slice::from_ref(&live)).digest(&key())
    };
    assert_ne!(gone("1"), gone("2"));
    let (a, b) = (object("ConfigMap", "a"), object("ConfigMap", "b"));
    assert_eq!(
        plan(&(a.clone() + &b), &[], &[]).digest(&key()),
        plan(&(b + &a), &[], &[]).digest(&key())
    );
}

fn live_of(yaml: &str) -> Value {
    parse(yaml).objects()[0].clone()
}

fn vm(spec: &str) -> String {
    format!(
        "apiVersion: kubevirt.io/v1\nkind: VirtualMachine\nmetadata: {{name: vm}}\nspec: {spec}\n"
    )
}

/// The impact of going from one VM spec to another.
fn impact(before: &str, after: &str) -> Option<VmImpact> {
    let before = live_of(&vm(before));
    let made = plan(
        &vm(after),
        std::slice::from_ref(&before),
        std::slice::from_ref(&before),
    );
    made.applies()[0].vm_impact
}

#[test]
fn a_vm_change_says_what_happens_to_the_running_machine() {
    let spec = |domain: &str, extra: &str| {
        format!("{{runStrategy: Always, template: {{spec: {{domain: {domain}{extra}}}}}}}")
    };
    let base = spec("{cpu: {sockets: 2}, memory: {guest: 2Gi}}", "");
    let with = |domain: &str| impact(&base, &spec(domain, ""));
    assert_eq!(
        with("{cpu: {sockets: 4}, memory: {guest: 2Gi}}"),
        Some(VmImpact::LiveMigration)
    );
    assert_eq!(
        with("{cpu: {sockets: 2}, memory: {guest: 4096Mi}}"),
        Some(VmImpact::LiveMigration)
    );
    for smaller in [
        "{cpu: {sockets: 1}, memory: {guest: 2Gi}}",
        "{cpu: {sockets: 2}, memory: {guest: 1Gi}}",
        "{cpu: {sockets: 4, cores: 2}, memory: {guest: 2Gi}}",
    ] {
        assert_eq!(with(smaller), Some(VmImpact::Restart), "{smaller}");
    }
    let same = "{cpu: {sockets: 2}, memory: {guest: 2Gi}}";
    assert_eq!(
        impact(&base, &spec(same, ", nodeSelector: {zone: a}")),
        Some(VmImpact::NextMigration)
    );
    assert_eq!(
        impact(&base, &spec(same, ", tolerations: [{key: k}]")),
        Some(VmImpact::Restart)
    );
    assert_eq!(
        impact(&base, &base.replace("Always", "Halted")),
        Some(VmImpact::Stop)
    );
    // Nothing runs, so nothing is interrupted.
    let off = base.replace("Always", "Halted");
    assert_eq!(impact(&off, &off.replace("sockets: 2", "sockets: 1")), None);
}

#[test]
fn a_disk_is_hot_only_if_it_may_be() {
    let spec = |disks: &str, volumes: &str| {
        format!(
            "{{template: {{spec: {{domain: {{devices: {{disks: {disks}}}}}, volumes: {volumes}}}}}}}"
        )
    };
    let root = "{name: root, persistentVolumeClaim: {claimName: r}}";
    let before = spec("[{name: root}]", &format!("[{root}]"));
    let added = |source: &str| {
        spec(
            "[{name: root}, {name: extra}]",
            &format!("[{root}, {{name: extra, persistentVolumeClaim: {source}}}]"),
        )
    };
    let hot = added("{claimName: e, hotpluggable: true}");
    assert_eq!(impact(&before, &hot), Some(VmImpact::Hotplug));
    assert_eq!(
        impact(&before, &added("{claimName: e}")),
        Some(VmImpact::Restart)
    );
    assert_eq!(impact(&hot, &before), Some(VmImpact::Hotplug));

    let live = live_of(&vm(&hot));
    let removal = plan(
        &vm(&before),
        std::slice::from_ref(&live),
        std::slice::from_ref(&live),
    );
    assert!(removal
        .risks()
        .iter()
        .any(|r| r.reason == "detaches the disk extra"));
    assert!(removal.data_at_risk(true).is_empty());
}

#[test]
fn deleting_data_is_named_and_needs_pruning() {
    let claim = "apiVersion: v1\nkind: PersistentVolumeClaim\nmetadata:\n  name: db\n  \
                 annotations: {dhruva.zyvor.dev/prune: allow}\n";
    let gone = [live_of(claim), live_of(&object("ConfigMap", "c"))];
    let made = plan(&object("ConfigMap", "c"), &gone, &gone);
    assert_eq!(
        made.data_at_risk(true),
        ["PersistentVolumeClaim/default/db"]
    );
    assert!(made.data_at_risk(false).is_empty());
    assert_eq!(made.risks()[0].kind, RiskKind::DataLoss);

    // Without the annotation it is kept, so nothing is at risk.
    let kept = [live_of(&claim.replace("allow", "never"))];
    let made = plan(&object("ConfigMap", "c"), &kept, &kept);
    assert!(made.risks().is_empty());
}

#[test]
fn only_new_privileges_are_flagged() {
    let pod = |security: &str| {
        format!(
            "apiVersion: apps/v1\nkind: Deployment\nmetadata: {{name: d}}\nspec:\n  \
             template:\n    spec:\n      containers:\n      - name: app\n        \
             image: i\n        securityContext: {security}\n"
        )
    };
    let flags = |before: &str, after: &str| {
        let live = live_of(&pod(before));
        let made = plan(
            &pod(after),
            std::slice::from_ref(&live),
            std::slice::from_ref(&live),
        );
        made.risks()
            .iter()
            .filter(|r| r.kind == RiskKind::Privilege)
            .map(|r| r.reason.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        flags("{}", "{privileged: true, capabilities: {add: [NET_ADMIN]}}"),
        [
            "container app adds NET_ADMIN",
            "container app is privileged"
        ]
    );
    assert!(flags(
        "{privileged: true}",
        "{privileged: true, runAsNonRoot: false}"
    )
    .is_empty());
}

#[test]
fn another_applications_object_is_shown_and_changes_the_digest() {
    let yaml = object("ConfigMap", "a");
    let mut theirs = live_of(&yaml);
    theirs["metadata"]["labels"] = json!({"dhruva.zyvor.dev/app": "billing"});
    let made = plan(&yaml, &[], std::slice::from_ref(&theirs)).for_app("shop");
    assert_eq!(made.preview(&key())["apply"][0]["ownedBy"], "billing");
    let ours = plan(&yaml, &[], &[theirs]).for_app("billing");
    assert_eq!(ours.applies()[0].owner, None);
    assert_ne!(made.digest(&key()), ours.digest(&key()));
}

#[test]
fn what_pruning_would_leave_is_not_shown_as_deleted() {
    let claim = "apiVersion: v1\nkind: PersistentVolumeClaim\nmetadata:\n  name: db\n  \
                 annotations: {dhruva.zyvor.dev/prune: allow}\n";
    let gone = [live_of(claim)];
    let keep = object("ConfigMap", "c");
    let made = plan(&keep, &gone, &gone).for_app("shop");
    assert!(made.deletes()[0].left_alone);
    assert!(made.risks().is_empty());
    let shown = made.preview(&key());
    assert_eq!(shown["delete"], json!([]));
    assert_eq!(
        shown["leftAlone"],
        json!(["PersistentVolumeClaim/default/db"])
    );

    let mut ours = gone[0].clone();
    ours["metadata"]["labels"] = json!({"dhruva.zyvor.dev/app": "shop"});
    let made = plan(&keep, &gone, &[ours]).for_app("shop");
    assert!(!made.deletes()[0].left_alone);
    assert_eq!(
        made.data_at_risk(true),
        ["PersistentVolumeClaim/default/db"]
    );
}

mod access_changes {
    use serde_json::{json, Value};

    use super::super::access::changed;

    fn pod(spec: Value) -> Value {
        json!({"apiVersion": "apps/v1", "kind": "Deployment",
            "metadata": {"name": "d"}, "spec": {"template": {"spec": spec}}})
    }

    fn web(extra: Value) -> Value {
        let mut container = json!({"name": "web", "image": "a:1"});
        for (k, v) in extra.as_object().unwrap() {
            container[k] = v.clone();
        }
        json!({"containers": [container]})
    }

    fn with(mut spec: Value, key: &str, value: Value) -> Value {
        spec[key] = value;
        spec
    }

    /// Every way a pod or virtual machine is given an identity or a Secret.
    fn accesses() -> Vec<Value> {
        let volume = |source: Value| {
            let mut volume = source;
            volume["name"] = "v".into();
            with(web(json!({})), "volumes", json!([volume]))
        };
        vec![
            with(web(json!({})), "serviceAccountName", json!("admin")),
            with(web(json!({})), "serviceAccount", json!("admin")),
            with(web(json!({})), "automountServiceAccountToken", json!(true)),
            with(web(json!({})), "imagePullSecrets", json!([{"name": "s"}])),
            web(json!({"env": [{"name": "A", "valueFrom":
                {"secretKeyRef": {"name": "s", "key": "k"}}}]})),
            web(json!({"envFrom": [{"secretRef": {"name": "s"}}]})),
            volume(json!({"secret": {"secretName": "s"}})),
            volume(json!({"projected": {"sources": [{"secret": {"name": "s"}}]}})),
            volume(json!({"projected": {"sources": [{"serviceAccountToken": {"path": "t"}}]}})),
            volume(json!({"csi": {"driver": "x"}})),
            volume(json!({"rbd": {"secretRef": {"name": "s"}}})),
            volume(json!({"cloudInitNoCloud": {"secretRef": {"name": "s"}}})),
            volume(json!({"cloudInitConfigDrive": {"networkDataSecretRef": {"name": "s"}}})),
            volume(json!({"serviceAccount": {"serviceAccountName": "admin"}})),
            volume(json!({"sysprep": {"secret": {"name": "s"}}})),
            with(
                web(json!({})),
                "accessCredentials",
                json!([{"sshPublicKey":
                {"source": {"secret": {"secretName": "s"}}}}]),
            ),
        ]
    }

    #[test]
    fn each_is_seen_when_added_and_when_new_and_not_otherwise() {
        let plain = pod(web(json!({})));
        for spec in accesses() {
            let new = pod(spec);
            assert!(
                !changed(&new, Some(&plain), Some(&plain)).is_empty(),
                "{new}"
            );
            assert!(!changed(&new, None, None).is_empty(), "{new}");
            assert!(changed(&new, Some(&new), Some(&new)).is_empty(), "{new}");
            // Another image is not a change of access.
            let mut image = new.clone();
            image["spec"]["template"]["spec"]["containers"][0]["image"] = "a:2".into();
            assert!(changed(&image, Some(&new), Some(&new)).is_empty(), "{new}");
        }
        assert!(changed(&plain, None, None).is_empty());
    }

    #[test]
    fn templates_of_every_kind_are_searched() {
        let spec = with(web(json!({})), "serviceAccountName", json!("admin"));
        for object in [
            json!({"apiVersion": "v1", "kind": "Pod", "spec": spec}),
            json!({"apiVersion": "batch/v1", "kind": "CronJob", "spec":
                {"jobTemplate": {"spec": {"template": {"spec": spec}}}}}),
            json!({"apiVersion": "kubevirt.io/v1", "kind": "VirtualMachine", "spec":
                {"template": {"spec": spec}}}),
            json!({"apiVersion": "example.com/v1", "kind": "Anything", "spec":
                {"credentialsRef": "c"}}),
        ] {
            assert!(!changed(&object, None, None).is_empty(), "{object}");
        }
    }

    #[test]
    fn a_different_secret_or_a_wider_use_of_one_is_a_change() {
        let env = |name: &str| pod(web(json!({"envFrom": [{"secretRef": {"name": name}}]})));
        assert!(!changed(&env("b"), Some(&env("a")), Some(&env("a"))).is_empty());

        let secret = |items: Value, mounts: Value| {
            let mut spec = web(json!({ "volumeMounts": mounts }));
            spec["volumes"] = json!([{"name": "v",
                "secret": {"secretName": "s", "items": items}}]);
            pod(spec)
        };
        let narrow = secret(json!([{"key": "a", "path": "a"}]), json!([]));
        // Leaving out `items` hands over every key.
        let all = secret(Value::Null, json!([]));
        assert!(!changed(&all, Some(&narrow), Some(&narrow)).is_empty());
        // A container starts to mount a volume that was there already.
        let mounted = secret(Value::Null, json!([{"name": "v", "mountPath": "/s"}]));
        assert!(!changed(&mounted, Some(&all), Some(&all)).is_empty());
    }

    #[test]
    fn a_token_mounted_again_is_seen_and_server_defaults_are_not() {
        let off = pod(with(
            web(json!({})),
            "automountServiceAccountToken",
            json!(false),
        ));
        let plain = pod(web(json!({})));
        assert!(!changed(&plain, Some(&off), Some(&off)).is_empty());

        let mut wanted = with(web(json!({})), "serviceAccountName", json!("a"));
        wanted["volumes"] = json!([{"name": "v", "secret": {"secretName": "s"}}]);
        let mut live = wanted.clone();
        live["serviceAccount"] = "a".into();
        live["volumes"][0]["secret"]["defaultMode"] = 420.into();
        let (wanted, live) = (pod(wanted), pod(live));
        assert!(changed(&wanted, Some(&live), Some(&wanted)).is_empty());
    }

    #[test]
    fn paths_are_said_and_values_are_not() {
        let new = json!({"apiVersion": "example.com/v1", "kind": "Anything",
            "spec": {"secrets": [{"key": "hunter2", "value": "correcthorse"}]}});
        let paths = changed(&new, None, None).join(" ");
        assert!(paths.contains("spec.secrets"), "{paths}");
        assert!(!paths.contains("hunter2") && !paths.contains("correcthorse"));
        let account = json!({"apiVersion": "v1", "kind": "ServiceAccount",
            "metadata": {"name": "a"}});
        assert!(!changed(&account, None, None).is_empty());
        let data = json!({"apiVersion": "v1", "kind": "ConfigMap",
            "data": {"secret-path": "x"}});
        assert!(changed(&data, None, None).is_empty());
    }
}
