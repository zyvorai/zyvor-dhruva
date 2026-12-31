// Copyright 2026 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

use serde_json::{json, Value};

use super::Graph;
use crate::plan::{Manifests, PlanOptions};

fn graph(yaml: &str) -> Graph {
    Graph::build(
        Manifests::parse(&[yaml], &PlanOptions::default())
            .unwrap()
            .objects(),
    )
}

fn edges(graph: &Graph) -> Vec<String> {
    graph
        .edges()
        .map(|e| format!("{} -> {}", e.from, e.to))
        .collect()
}

fn reached(graph: &Graph, of: &str) -> Vec<String> {
    let node = graph.find(of)[0].clone();
    graph
        .impact(&node)
        .into_iter()
        .map(|s| format!("{} {}", s.depth, s.node))
        .collect()
}

const APP: &str = "
apiVersion: v1
kind: ConfigMap
metadata: {name: settings}
---
apiVersion: apps/v1
kind: Deployment
metadata: {name: web}
spec:
  template:
    metadata: {labels: {app: web, tier: front}}
    spec:
      serviceAccountName: web
      volumes:
        - name: s
          configMap: {name: settings}
      containers:
        - name: c
          env: [{name: P, valueFrom: {secretKeyRef: {name: db, key: p, optional: true}}}]
---
apiVersion: v1
kind: Service
metadata: {name: web}
spec: {selector: {app: web}}
---
apiVersion: networking.k8s.io/v1
kind: Ingress
metadata: {name: web}
spec:
  tls: [{secretName: web-tls}]
  rules: [{http: {paths: [{backend: {service: {name: web}}}]}}]
---
apiVersion: autoscaling/v2
kind: HorizontalPodAutoscaler
metadata: {name: web}
spec: {scaleTargetRef: {apiVersion: apps/v1, kind: Deployment, name: web}}
";

#[test]
fn a_change_reaches_through_other_objects() {
    let graph = graph(APP);
    assert_eq!(
        reached(&graph, "ConfigMap/default/settings"),
        [
            "1 Deployment/default/web",
            "2 HorizontalPodAutoscaler/default/web",
            "2 Service/default/web",
            "3 Ingress/default/web",
        ]
    );
    let absent: Vec<String> = graph.absent().map(|n| n.to_string()).collect();
    assert_eq!(
        absent,
        [
            "Secret/default/db",
            "Secret/default/web-tls",
            "ServiceAccount/default/web"
        ]
    );
    assert!(graph.edges().any(|e| e.to.name == "db" && e.optional));
}

#[test]
fn other_namespaces_and_labels_are_not_selected() {
    let graph = graph(
        "
apiVersion: v1
kind: Pod
metadata: {name: a, namespace: other, labels: {app: web}}
---
apiVersion: v1
kind: Pod
metadata: {name: b, labels: {app: db}}
---
apiVersion: v1
kind: Service
metadata: {name: web}
spec: {selector: {app: web}}
---
apiVersion: v1
kind: Service
metadata: {name: none}
spec: {selector: {}}
",
    );
    assert_eq!(edges(&graph), Vec::<String>::new());
}

fn object(kind: &str, name: &str, uid: &str, owner: Option<Value>) -> Value {
    let mut out = json!({"apiVersion": "apps/v1", "kind": kind,
        "metadata": {"name": name, "namespace": "n", "uid": uid}});
    if let Some(owner) = owner {
        out["metadata"]["ownerReferences"] = json!([owner]);
    }
    out
}

#[test]
fn owner_references_link_children_to_owners() {
    let owner = |uid: &str| json!({"apiVersion": "apps/v1", "kind": "Deployment", "name": "web", "uid": uid});
    let graph = Graph::build(&[
        object("Deployment", "web", "1", None),
        object("ReplicaSet", "web-a", "2", Some(owner("1"))),
        // Its owner was replaced by one of the same name.
        object("ReplicaSet", "web-old", "3", Some(owner("0"))),
    ]);
    assert_eq!(edges(&graph), ["ReplicaSet/n/web-a -> Deployment/n/web"]);
    let alone = Graph::build(&[object("ReplicaSet", "web-a", "2", Some(owner("1")))]);
    assert_eq!(alone.absent().count(), 1);
}

#[test]
fn virtual_machines_and_their_disks() {
    let graph = graph(
        "
apiVersion: kubevirt.io/v1
kind: VirtualMachine
metadata: {name: db}
spec:
  instancetype: {name: small}
  dataVolumeTemplates:
    - metadata: {name: db-root}
      spec:
        source: {pvc: {namespace: images, name: golden}}
        storage: {storageClassName: fast}
  template:
    spec:
      networks: [{name: n, multus: {networkName: infra/vlan}}]
      volumes:
        - {name: root, dataVolume: {name: db-root}}
        - {name: data, dataVolume: {name: db-data}}
        - {name: init, cloudInitNoCloud: {secretRef: {name: db-init}}}
",
    );
    assert_eq!(
        edges(&graph),
        [
            "VirtualMachine/default/db -> DataVolume/default/db-data",
            "VirtualMachine/default/db -> NetworkAttachmentDefinition/infra/vlan",
            "VirtualMachine/default/db -> PersistentVolumeClaim/images/golden",
            "VirtualMachine/default/db -> Secret/default/db-init",
            "VirtualMachine/default/db -> StorageClass/fast",
            "VirtualMachine/default/db -> VirtualMachineClusterInstancetype/small",
        ]
    );
}

#[test]
fn claims_bindings_namespaces_and_definitions() {
    let graph = graph(
        "
apiVersion: v1
kind: Namespace
metadata: {name: default}
---
apiVersion: apps/v1
kind: StatefulSet
metadata: {name: db}
spec:
  serviceName: db
  volumeClaimTemplates: [{metadata: {name: data}, spec: {}}]
---
apiVersion: v1
kind: PersistentVolumeClaim
metadata: {name: data-db-0}
spec: {volumeName: pv1}
---
apiVersion: v1
kind: PersistentVolumeClaim
metadata: {name: data-db-old}
---
apiVersion: rbac.authorization.k8s.io/v1
kind: RoleBinding
metadata: {name: b}
roleRef: {kind: ClusterRole, name: view}
subjects: [{kind: ServiceAccount, name: s, namespace: ci}, {kind: User, name: u}]
---
apiVersion: apiextensions.k8s.io/v1
kind: CustomResourceDefinition
metadata: {name: things.example.com}
spec: {group: example.com, names: {kind: Thing}}
---
apiVersion: example.com/v1
kind: Thing
metadata: {name: t}
",
    );
    let found = edges(&graph);
    for edge in [
        "StatefulSet/default/db -> PersistentVolumeClaim/default/data-db-0",
        "StatefulSet/default/db -> Service/default/db",
        "PersistentVolumeClaim/default/data-db-0 -> PersistentVolume/pv1",
        "RoleBinding/default/b -> ClusterRole/view",
        "RoleBinding/default/b -> ServiceAccount/ci/s",
        "Thing/default/t -> CustomResourceDefinition/things.example.com",
        "Thing/default/t -> Namespace/default",
    ] {
        assert!(found.iter().any(|e| e == edge), "{edge}: {found:?}");
    }
    // Not one of the set's claims: its name has no ordinal.
    assert!(!found.iter().any(|e| e.ends_with("data-db-old")));
}

#[test]
fn cycles_end_and_odd_names_are_dropped() {
    let graph = Graph::build(&[
        json!({"apiVersion": "v1", "kind": "A", "metadata": {"name": "a",
            "ownerReferences": [{"apiVersion": "v1", "kind": "B", "name": "b"}]}}),
        json!({"apiVersion": "v1", "kind": "B", "metadata": {"name": "b",
            "ownerReferences": [{"apiVersion": "v1", "kind": "A", "name": "a"}]}}),
        json!({"apiVersion": "v1", "kind": "Pod", "metadata": {"name": "p"},
            "spec": {"volumes": [{"configMap": {"name": "x\u{1b}[2J"}}]}}),
    ]);
    let node = graph.find("A/a")[0].clone();
    assert_eq!(graph.impact(&node).len(), 1);
    assert_eq!(edges(&graph).len(), 2);
}
