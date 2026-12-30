// Copyright 2026 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

use serde_json::json;

use super::*;

fn run(yaml: &str) -> Report {
    audit(yaml, &PlanOptions::default()).unwrap()
}

fn rules(report: &Report) -> Vec<Rule> {
    let mut out: Vec<Rule> = report.findings.iter().map(|f| f.rule).collect();
    out.dedup();
    out
}

const GOOD: &str = r#"
apiVersion: apps/v1
kind: Deployment
metadata: {name: good, namespace: shop}
spec:
  template:
    spec:
      securityContext: {runAsNonRoot: true}
      containers:
        - name: web
          image: registry.example:5000/web:1.2.3
          securityContext: {allowPrivilegeEscalation: false, capabilities: {add: [NET_BIND_SERVICE]}}
          resources: {requests: {cpu: 10m}, limits: {memory: 64Mi}}
          readinessProbe: {tcpSocket: {port: 80}}
"#;

const BAD: &str = r#"
apiVersion: batch/v1
kind: CronJob
metadata: {name: bad}
spec:
  jobTemplate:
    spec:
      template:
        spec:
          hostNetwork: true
          volumes: [{name: host, hostPath: {path: /}}]
          containers:
            - name: run
              image: registry.example:5000/run
              securityContext: {privileged: true, runAsUser: 0, capabilities: {add: [SYS_ADMIN]}}
"#;

#[test]
fn a_careful_workload_has_no_findings() {
    let report = run(GOOD);
    assert_eq!(report.findings, []);
    assert_eq!(report.workloads, 1);
    assert_eq!(report.namespaces, ["shop"]);
}

#[test]
fn a_careless_workload_is_flagged() {
    use Rule::*;
    // No readiness probe is expected of a CronJob.
    assert_eq!(
        rules(&run(BAD)),
        [
            ImageTag,
            Privileged,
            HostNamespaces,
            HostPath,
            RunAsRoot,
            PrivilegeEscalation,
            AddedCapabilities,
            ResourceRequests,
            MemoryLimit
        ]
    );
}

#[test]
fn image_tags() {
    for image in ["a:1", "r:5000/a:v2", "a@sha256:00", "a:latest@sha256:00"] {
        assert!(pinned(image), "{image}");
    }
    for image in ["", "a", "a:latest", "r:5000/a", "a:"] {
        assert!(!pinned(image), "{image}");
    }
}

#[test]
fn init_containers_and_pod_wide_settings() {
    let report = run(r#"
apiVersion: v1
kind: Pod
metadata: {name: p}
spec:
  securityContext: {runAsUser: 1000}
  initContainers: [{name: setup, image: "a:latest"}]
  containers: [{name: main, image: "a:1", securityContext: {runAsUser: 0}}]
"#);
    let found = |rule| {
        report
            .findings
            .iter()
            .filter(|f| f.rule == rule)
            .map(|f| f.detail.as_str())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        found(Rule::ImageTag),
        ["container setup uses an image with no fixed tag or digest"]
    );
    assert_eq!(found(Rule::RunAsRoot), ["container main runs as user 0"]);
}

#[test]
fn no_value_is_ever_reported() {
    let report = run(r#"
apiVersion: v1
kind: Secret
metadata: {name: db}
stringData: {password: hunter2-secret}
data: {other: aHVudGVyMg==}
---
apiVersion: v1
kind: ConfigMap
metadata: {name: settings}
data: {API_TOKEN: hunter2-config, TOKEN_FILE: /var/run/t}
---
apiVersion: apps/v1
kind: Deployment
metadata: {name: web}
spec:
  template:
    spec:
      containers:
        - name: web
          image: "a:1"
          env:
            - {name: DB_PASSWORD, value: hunter2-env}
            - {name: SECRET_NAME, value: db}
            - {name: API_KEY, value: $(OTHER)}
---
apiVersion: kubevirt.io/v1
kind: VirtualMachine
metadata: {name: vm}
spec:
  template:
    spec:
      volumes:
        - name: init
          cloudInitNoCloud: {userData: "password: hunter2-cloud"}
"#);
    let all = format!("{:?}", report.findings);
    assert!(!all.contains("hunter2"), "{all}");
    assert!(!all.contains("aHVudGVy"), "{all}");
    let drafts: String = draft(&report, "t")
        .iter()
        .map(|d| d.yaml().unwrap())
        .collect();
    assert!(!drafts.contains("hunter2"));
    let count = |rule| report.findings.iter().filter(|f| f.rule == rule).count();
    assert_eq!(count(Rule::SecretInGit), 1);
    assert_eq!(count(Rule::LiteralCredential), 2);
    assert_eq!(count(Rule::InlineCloudInit), 1);
}

#[test]
fn rbac_and_data_that_may_be_pruned() {
    let report = run(r#"
apiVersion: rbac.authorization.k8s.io/v1
kind: ClusterRole
metadata: {name: all}
rules: [{apiGroups: [""], resources: ["*"], verbs: [get]}]
---
apiVersion: rbac.authorization.k8s.io/v1
kind: ClusterRoleBinding
metadata: {name: admin}
roleRef: {apiGroup: rbac.authorization.k8s.io, kind: ClusterRole, name: cluster-admin}
---
apiVersion: v1
kind: PersistentVolumeClaim
metadata:
  name: disk
  annotations: {dhruva.zyvor.dev/prune: allow}
"#);
    assert_eq!(
        rules(&report),
        [Rule::WildcardRbac, Rule::ClusterAdmin, Rule::DataPrune]
    );
    // No workloads: a binding could not be limited, so none is drafted.
    assert!(draft(&report, "t").is_empty());
}

#[test]
fn drafts_only_audit_and_stay_in_the_repository_namespaces() {
    let report = run(&format!("{GOOD}---{BAD}"));
    let drafts = draft(&report, "shop-audit");
    assert_eq!(drafts.len(), 10);
    for d in &drafts {
        assert_eq!(d.binding["spec"]["validationActions"], json!(["Audit"]));
        assert_eq!(
            d.binding["spec"]["policyName"],
            d.policy["metadata"]["name"]
        );
        assert_eq!(d.policy["spec"]["failurePolicy"], "Ignore");
        assert_eq!(
            d.binding["spec"]["matchResources"]["namespaceSelector"]["matchExpressions"][0]
                ["values"],
            json!(["default", "shop"])
        );
        // The text reads back as the same two objects.
        let text = d.yaml().unwrap();
        let back = Manifests::parse(&[&text], &PlanOptions::default()).unwrap();
        assert_eq!(back.objects().len(), 2);
    }
    let image = &drafts[0];
    assert_eq!(image.name, "shop-audit-image-tag");
    assert_eq!(image.flagged, ["CronJob/default/bad"]);
}

#[test]
fn names_cannot_break_out_of_a_comment() {
    // YAML 1.1 readers treat U+2028 as the end of a line.
    let report = run(
        "apiVersion: v1\nkind: Pod\nmetadata: {name: \"a\\u2028kind: x\"}\n\
         spec: {containers: [{name: \"c\\e[31m\", image: a}]}\n",
    );
    for finding in &report.findings {
        let text = format!("{}{}", finding.object, finding.detail);
        assert!(text.chars().all(|c| matches!(c, ' '..='~')), "{text:?}");
    }
    let text = draft(&report, "t")[0].yaml().unwrap();
    assert!(text.contains("#   Pod/default/a?kind: x\n"), "{text}");
}

#[test]
fn a_bad_manifest_is_an_error() {
    assert!(audit("kind: Pod\n", &PlanOptions::default()).is_err());
}
