// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

//! Which fields name another object.

use std::collections::BTreeMap;

use serde_json::Value;

use super::{Edge, Node};

/// Every object with its own edges.
pub(super) fn edges(objects: &[Value]) -> Vec<(Node, Vec<Edge>)> {
    let index = Index::new(objects);
    index
        .objects
        .iter()
        .map(|(node, object)| {
            let mut out = Out {
                index: &index,
                from: node,
                edges: Vec::new(),
            };
            out.owners(object);
            out.holders();
            out.fields(object);
            (node.clone(), out.edges)
        })
        .collect()
}

struct Index<'a> {
    objects: BTreeMap<Node, &'a Value>,
    uids: BTreeMap<&'a str, Node>,
}

impl<'a> Index<'a> {
    fn new(values: &'a [Value]) -> Self {
        let mut objects = BTreeMap::new();
        let mut uids = BTreeMap::new();
        for object in values {
            let Some(node) = node_of(object) else {
                continue;
            };
            if let Some(uid) = object["metadata"]["uid"].as_str() {
                uids.insert(uid, node.clone());
            }
            objects.insert(node, object);
        }
        Self { objects, uids }
    }
}

fn node_of(object: &Value) -> Option<Node> {
    let api_version = object["apiVersion"].as_str()?;
    Some(Node::new(
        group_of(api_version),
        usable(&object["kind"])?,
        object["metadata"]["namespace"].as_str().unwrap_or(""),
        usable(&object["metadata"]["name"])?,
    ))
}

fn group_of(api_version: &str) -> &str {
    api_version.rsplit_once('/').map_or("", |(group, _)| group)
}

/// Names are printed, so anything that could not be a name is ignored.
fn usable(value: &Value) -> Option<&str> {
    value
        .as_str()
        .filter(|s| !s.is_empty() && !s.contains(|c: char| c == '/' || c.is_control()))
}

fn list(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

/// The pod spec inside an object, or a virtual machine's instance spec.
fn pod_spec<'a>(node: &Node, object: &'a Value) -> Option<&'a Value> {
    let path = match (node.group.as_str(), node.kind.as_str()) {
        ("", "Pod") => "/spec",
        ("", "ReplicationController")
        | ("apps", "Deployment" | "StatefulSet" | "DaemonSet" | "ReplicaSet")
        | ("batch", "Job")
        | ("kubevirt.io", "VirtualMachine" | "VirtualMachineInstanceReplicaSet") => {
            "/spec/template/spec"
        }
        ("batch", "CronJob") => "/spec/jobTemplate/spec/template/spec",
        ("kubevirt.io", "VirtualMachineInstance") => "/spec",
        _ => return None,
    };
    object.pointer(path)
}

/// The labels of the pods an object is or makes.
fn pod_labels<'a>(node: &Node, object: &'a Value) -> Option<&'a Value> {
    let path = match (node.group.as_str(), node.kind.as_str()) {
        ("", "Pod") => "/metadata/labels",
        ("batch", "CronJob") => "/spec/jobTemplate/spec/template/metadata/labels",
        _ => {
            pod_spec(node, object)?;
            "/spec/template/metadata/labels"
        }
    };
    object.pointer(path)
}

struct Out<'a> {
    index: &'a Index<'a>,
    from: &'a Node,
    edges: Vec<Edge>,
}

impl Out<'_> {
    fn push(&mut self, to: Node, via: &'static str, optional: bool) {
        if to != *self.from {
            self.edges.push(Edge {
                from: self.from.clone(),
                to,
                via,
                optional,
            });
        }
    }

    /// A reference by name to an object in this namespace.
    fn local(&mut self, group: &str, kind: &str, name: &Value, via: &'static str) {
        self.local_if(group, kind, name, via, false);
    }

    fn local_if(&mut self, group: &str, kind: &str, name: &Value, via: &'static str, opt: bool) {
        if let Some(name) = usable(name) {
            let to = Node::new(group, kind, &self.from.namespace, name);
            self.push(to, via, opt);
        }
    }

    fn cluster(&mut self, group: &str, kind: &str, name: &Value, via: &'static str) {
        if let Some(name) = usable(name) {
            self.push(Node::new(group, kind, "", name), via, false);
        }
    }

    /// `{name, namespace?}`.
    fn spaced(&mut self, group: &str, kind: &str, reference: &Value, via: &'static str) {
        if let Some(name) = usable(&reference["name"]) {
            let namespace = usable(&reference["namespace"]).unwrap_or(&self.from.namespace);
            let to = Node::new(group, kind, namespace, name);
            self.push(to, via, false);
        }
    }

    /// An owner is in the same namespace or has none. One whose UID differs from
    /// the reference was replaced, so it is not the owner.
    fn owners(&mut self, object: &Value) {
        for owner in list(&object["metadata"]["ownerReferences"]) {
            let uid = owner["uid"].as_str();
            if let Some(found) = uid.and_then(|u| self.index.uids.get(u)) {
                self.push(found.clone(), "ownerReference", false);
                continue;
            }
            let (Some(api_version), Some(kind), Some(name)) = (
                owner["apiVersion"].as_str(),
                usable(&owner["kind"]),
                usable(&owner["name"]),
            ) else {
                continue;
            };
            let group = group_of(api_version);
            let here = Node::new(group, kind, &self.from.namespace, name);
            let global = Node::new(group, kind, "", name);
            let found = [&here, &global].into_iter().find(|n| {
                self.index.objects.get(n).is_some_and(|o| {
                    let other = o["metadata"]["uid"].as_str();
                    uid.is_none() || other.is_none() || uid == other
                })
            });
            match found {
                Some(node) => self.push(node.clone(), "ownerReference", false),
                // Left out if the name is taken by a replacement.
                None if !self.index.objects.contains_key(&here) => {
                    self.push(here, "ownerReference", false)
                }
                None => {}
            }
        }
    }

    /// The namespace and definition that hold the object, when they are here.
    fn holders(&mut self) {
        let namespace = Node::new("", "Namespace", "", &self.from.namespace);
        if self.index.objects.contains_key(&namespace) {
            self.push(namespace, "metadata.namespace", false);
        }
        let definitions: Vec<Node> = self
            .index
            .objects
            .iter()
            .filter(|(node, definition)| {
                node.kind == "CustomResourceDefinition"
                    && definition["spec"]["group"] == self.from.group.as_str()
                    && definition["spec"]["names"]["kind"] == self.from.kind.as_str()
            })
            .map(|(node, _)| node.clone())
            .collect();
        for definition in definitions {
            self.push(definition, "apiVersion", false);
        }
    }

    fn fields(&mut self, object: &Value) {
        let spec = &object["spec"];
        if let Some(pod) = pod_spec(self.from, object) {
            self.pod(pod, spec);
        }
        match (self.from.group.as_str(), self.from.kind.as_str()) {
            ("apps", "StatefulSet") => self.stateful_set(spec),
            ("", "Service") => self.selector(&spec["selector"]),
            ("", "PersistentVolumeClaim") => self.claim(spec),
            ("", "PersistentVolume") => self.cluster(
                "storage.k8s.io",
                "StorageClass",
                &spec["storageClassName"],
                "spec.storageClassName",
            ),
            ("", "ServiceAccount") => {
                for secret in list(&object["secrets"]) {
                    self.local("", "Secret", &secret["name"], "secrets");
                }
                for secret in list(&object["imagePullSecrets"]) {
                    self.local("", "Secret", &secret["name"], "imagePullSecrets");
                }
            }
            ("networking.k8s.io", "Ingress") => self.ingress(spec),
            ("gateway.networking.k8s.io", "HTTPRoute" | "GRPCRoute") => self.route(spec),
            ("autoscaling", "HorizontalPodAutoscaler") => {
                let target = &spec["scaleTargetRef"];
                if let Some(kind) = usable(&target["kind"]) {
                    let group = group_of(target["apiVersion"].as_str().unwrap_or(""));
                    self.local(group, kind, &target["name"], "spec.scaleTargetRef");
                }
            }
            ("rbac.authorization.k8s.io", "RoleBinding" | "ClusterRoleBinding") => {
                self.binding(object)
            }
            ("kubevirt.io", "VirtualMachine") => self.virtual_machine(spec),
            ("cdi.kubevirt.io", "DataVolume") => self.data_volume(spec),
            _ => {}
        }
    }

    fn pod(&mut self, pod: &Value, outer: &Value) {
        // Volumes made from templates exist only once the owner runs, so they
        // are followed only if they are in the input.
        let templated: Vec<&Value> = list(&outer["dataVolumeTemplates"])
            .map(|t| &t["metadata"]["name"])
            .collect();
        for volume in list(&pod["volumes"]) {
            self.volume(volume, &templated);
        }
        for field in ["containers", "initContainers", "ephemeralContainers"] {
            for container in list(&pod[field]) {
                self.environment(container);
            }
        }
        for secret in list(&pod["imagePullSecrets"]) {
            self.local("", "Secret", &secret["name"], "imagePullSecrets");
        }
        // Every namespace has a `default` account of its own.
        if pod["serviceAccountName"] != "default" {
            let name = &pod["serviceAccountName"];
            self.local("", "ServiceAccount", name, "serviceAccountName");
        }
        self.cluster(
            "scheduling.k8s.io",
            "PriorityClass",
            &pod["priorityClassName"],
            "priorityClassName",
        );
        self.cluster(
            "node.k8s.io",
            "RuntimeClass",
            &pod["runtimeClassName"],
            "runtimeClassName",
        );
        for network in list(&pod["networks"]) {
            let Some(text) = network["multus"]["networkName"].as_str() else {
                continue;
            };
            let (namespace, name) = match text.split_once('/') {
                Some((namespace, name)) => (namespace, name),
                None => (self.from.namespace.as_str(), text),
            };
            let reference = serde_json::json!({"namespace": namespace, "name": name});
            self.spaced(
                "k8s.cni.cncf.io",
                "NetworkAttachmentDefinition",
                &reference,
                "networks.multus",
            );
        }
    }

    fn volume(&mut self, volume: &Value, templated: &[&Value]) {
        let config = &volume["configMap"];
        let optional = config["optional"] == true;
        self.local_if(
            "",
            "ConfigMap",
            &config["name"],
            "volumes.configMap",
            optional,
        );
        let secret = &volume["secret"];
        let optional = secret["optional"] == true;
        for name in [&secret["secretName"], &secret["name"]] {
            self.local_if("", "Secret", name, "volumes.secret", optional);
        }
        self.local(
            "",
            "PersistentVolumeClaim",
            &volume["persistentVolumeClaim"]["claimName"],
            "volumes.persistentVolumeClaim",
        );
        for source in list(&volume["projected"]["sources"]) {
            for (field, kind) in [("configMap", "ConfigMap"), ("secret", "Secret")] {
                let found = &source[field];
                let optional = found["optional"] == true;
                self.local_if("", kind, &found["name"], "volumes.projected", optional);
            }
        }
        self.local(
            "",
            "Secret",
            &volume["csi"]["nodePublishSecretRef"]["name"],
            "volumes.csi",
        );
        self.cluster(
            "storage.k8s.io",
            "StorageClass",
            &volume["ephemeral"]["volumeClaimTemplate"]["spec"]["storageClassName"],
            "volumes.ephemeral",
        );
        // KubeVirt volume sources.
        let data_volume = &volume["dataVolume"]["name"];
        if let Some(name) = usable(data_volume) {
            let node = Node::new("cdi.kubevirt.io", "DataVolume", &self.from.namespace, name);
            if !templated.contains(&data_volume) || self.index.objects.contains_key(&node) {
                self.push(node, "volumes.dataVolume", false);
            }
        }
        for source in ["cloudInitNoCloud", "cloudInitConfigDrive", "sysprep"] {
            for field in [
                "secretRef",
                "userDataSecretRef",
                "networkDataSecretRef",
                "secret",
            ] {
                let name = &volume[source][field]["name"];
                self.local("", "Secret", name, "volumes.cloudInit");
            }
            let name = &volume[source]["configMap"]["name"];
            self.local("", "ConfigMap", name, "volumes.sysprep");
        }
        let account = &volume["serviceAccount"]["serviceAccountName"];
        if account != "default" {
            self.local("", "ServiceAccount", account, "volumes.serviceAccount");
        }
    }

    fn environment(&mut self, container: &Value) {
        for variable in list(&container["env"]) {
            for (field, kind) in [("configMapKeyRef", "ConfigMap"), ("secretKeyRef", "Secret")] {
                let found = &variable["valueFrom"][field];
                let optional = found["optional"] == true;
                self.local_if("", kind, &found["name"], "env.valueFrom", optional);
            }
        }
        for from in list(&container["envFrom"]) {
            for (field, kind) in [("configMapRef", "ConfigMap"), ("secretRef", "Secret")] {
                let found = &from[field];
                let optional = found["optional"] == true;
                self.local_if("", kind, &found["name"], "envFrom", optional);
            }
        }
    }

    fn stateful_set(&mut self, spec: &Value) {
        self.local("", "Service", &spec["serviceName"], "spec.serviceName");
        for template in list(&spec["volumeClaimTemplates"]) {
            self.cluster(
                "storage.k8s.io",
                "StorageClass",
                &template["spec"]["storageClassName"],
                "spec.volumeClaimTemplates",
            );
            let Some(template) = usable(&template["metadata"]["name"]) else {
                continue;
            };
            // Its claims are called `<template>-<set>-<ordinal>`.
            let prefix = format!("{template}-{}-", self.from.name);
            let claims: Vec<Node> = self
                .index
                .objects
                .keys()
                .filter(|n| {
                    n.group.is_empty()
                        && n.kind == "PersistentVolumeClaim"
                        && n.namespace == self.from.namespace
                        && n.name.strip_prefix(&prefix).is_some_and(|ordinal| {
                            !ordinal.is_empty() && ordinal.bytes().all(|b| b.is_ascii_digit())
                        })
                })
                .cloned()
                .collect();
            for claim in claims {
                self.push(claim, "spec.volumeClaimTemplates", false);
            }
        }
    }

    /// A Service depends on whatever makes the pods it selects.
    fn selector(&mut self, selector: &Value) {
        let Some(wanted) = selector.as_object().filter(|s| !s.is_empty()) else {
            return;
        };
        let selected: Vec<Node> = self
            .index
            .objects
            .iter()
            .filter(|(node, _)| node.namespace == self.from.namespace)
            .filter(|(node, object)| {
                pod_labels(node, object)
                    .is_some_and(|labels| wanted.iter().all(|(k, v)| labels.get(k) == Some(v)))
            })
            .map(|(node, _)| node.clone())
            .collect();
        for node in selected {
            self.push(node, "spec.selector", false);
        }
    }

    fn claim(&mut self, spec: &Value) {
        self.cluster(
            "storage.k8s.io",
            "StorageClass",
            &spec["storageClassName"],
            "spec.storageClassName",
        );
        let volume = &spec["volumeName"];
        self.cluster("", "PersistentVolume", volume, "spec.volumeName");
        for field in ["dataSource", "dataSourceRef"] {
            let source = &spec[field];
            if let Some(kind) = usable(&source["kind"]) {
                let group = source["apiGroup"].as_str().unwrap_or("");
                self.spaced(group, kind, source, "spec.dataSource");
            }
        }
    }

    fn ingress(&mut self, spec: &Value) {
        let paths = list(&spec["rules"]).flat_map(|rule| list(&rule["http"]["paths"]));
        for backend in paths
            .map(|path| &path["backend"])
            .chain([&spec["defaultBackend"]])
        {
            let name = &backend["service"]["name"];
            self.local("", "Service", name, "backend.service");
        }
        for tls in list(&spec["tls"]) {
            self.local("", "Secret", &tls["secretName"], "spec.tls");
        }
        self.cluster(
            "networking.k8s.io",
            "IngressClass",
            &spec["ingressClassName"],
            "spec.ingressClassName",
        );
    }

    fn route(&mut self, spec: &Value) {
        let parents = list(&spec["parentRefs"]).map(|p| (p, "Gateway", "spec.parentRefs"));
        let backends = list(&spec["rules"])
            .flat_map(|rule| list(&rule["backendRefs"]))
            .map(|b| (b, "Service", "rules.backendRefs"));
        for (reference, default, via) in parents.chain(backends) {
            let kind = usable(&reference["kind"]).unwrap_or(default);
            let group = match reference["group"].as_str() {
                Some(group) => group,
                None if default == "Gateway" => "gateway.networking.k8s.io",
                None => "",
            };
            self.spaced(group, kind, reference, via);
        }
    }

    fn binding(&mut self, object: &Value) {
        let role = &object["roleRef"];
        match role["kind"].as_str() {
            Some("Role") => self.local(
                "rbac.authorization.k8s.io",
                "Role",
                &role["name"],
                "roleRef",
            ),
            Some("ClusterRole") => self.cluster(
                "rbac.authorization.k8s.io",
                "ClusterRole",
                &role["name"],
                "roleRef",
            ),
            _ => {}
        }
        for subject in list(&object["subjects"]) {
            if subject["kind"] == "ServiceAccount" {
                self.spaced("", "ServiceAccount", subject, "subjects");
            }
        }
    }

    fn virtual_machine(&mut self, spec: &Value) {
        for (field, namespaced, cluster) in [
            (
                "instancetype",
                "VirtualMachineInstancetype",
                "VirtualMachineClusterInstancetype",
            ),
            (
                "preference",
                "VirtualMachinePreference",
                "VirtualMachineClusterPreference",
            ),
        ] {
            let reference = &spec[field];
            let kind = reference["kind"].as_str().unwrap_or("");
            // Without a kind, KubeVirt takes the cluster-wide one.
            if kind.is_empty() || kind.to_ascii_lowercase().contains("cluster") {
                let name = &reference["name"];
                self.cluster(
                    "instancetype.kubevirt.io",
                    cluster,
                    name,
                    "spec.instancetype",
                );
            } else {
                let name = &reference["name"];
                self.local(
                    "instancetype.kubevirt.io",
                    namespaced,
                    name,
                    "spec.instancetype",
                );
            }
        }
        for template in list(&spec["dataVolumeTemplates"]) {
            self.data_volume(&template["spec"]);
        }
    }

    /// Where a disk is copied from, and its storage class.
    fn data_volume(&mut self, spec: &Value) {
        let source = &spec["source"];
        self.spaced("", "PersistentVolumeClaim", &source["pvc"], "source.pvc");
        self.spaced(
            "snapshot.storage.k8s.io",
            "VolumeSnapshot",
            &source["snapshot"],
            "source.snapshot",
        );
        let reference = &spec["sourceRef"];
        if let Some(kind) = usable(&reference["kind"]) {
            self.spaced("cdi.kubevirt.io", kind, reference, "sourceRef");
        }
        for claim in ["storage", "pvc"] {
            self.cluster(
                "storage.k8s.io",
                "StorageClass",
                &spec[claim]["storageClassName"],
                "storageClassName",
            );
        }
    }
}
