// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0

use super::*;
use crate::plan::PlanOptions;

fn manifests(yaml: &str) -> Manifests {
    Manifests::parse(&[yaml], &PlanOptions::default()).unwrap()
}

fn run(a: &str, b: &str) -> Vec<Finding> {
    compare(
        Side {
            manifests: &manifests(a),
            names: &EnvNames::new(["staging"]),
        },
        Side {
            manifests: &manifests(b),
            names: &EnvNames::new(["prod"]),
        },
    )
}

fn find<'a>(findings: &'a [Finding], field: &str) -> &'a Finding {
    findings
        .iter()
        .find(|f| f.field == field)
        .unwrap_or_else(|| panic!("no {field} in {findings:#?}"))
}

const STAGING: &str = r#"
apiVersion: apps/v1
kind: Deployment
metadata: {name: web, namespace: shop-staging, labels: {env: staging}}
spec:
  replicas: 1
  template:
    spec:
      containers:
        - name: web
          image: registry.example.com/web:1.3
          resources: {requests: {cpu: 100m}}
          readinessProbe: {httpGet: {path: /ready, port: 80}}
          env:
            - {name: DB_HOST, value: db.staging.internal}
            - {name: API, value: "https://api.staging.example.com"}
            - {name: FEATURE_X, value: "true"}
            - {name: TRACE, value: "1"}
          envFrom:
            - configMapRef: {name: settings-7b2k4h9m5t}
---
apiVersion: v1
kind: ConfigMap
metadata: {name: settings-7b2k4h9m5t, namespace: shop-staging}
data: {LOG_LEVEL: debug}
---
apiVersion: v1
kind: Service
metadata: {name: web, namespace: shop-staging}
spec: {ports: [{port: 80}]}
"#;

const PROD: &str = r#"
apiVersion: apps/v1
kind: Deployment
metadata: {name: web, namespace: shop-prod, labels: {env: prod}}
spec:
  replicas: 4
  template:
    spec:
      containers:
        - name: web
          image: registry.example.com/web:1.2
          resources: {requests: {cpu: "1"}}
          env:
            - {name: DB_HOST, value: db.staging.internal}
            - {name: API, value: "https://api.prod.example.com"}
            - {name: FEATURE_X, value: "false"}
          envFrom:
            - configMapRef: {name: settings-2d8f6g4c9b}
---
apiVersion: v1
kind: ConfigMap
metadata: {name: settings-2d8f6g4c9b, namespace: shop-prod}
data: {LOG_LEVEL: warn}
---
apiVersion: autoscaling/v2
kind: HorizontalPodAutoscaler
metadata: {name: web, namespace: shop-prod}
spec: {maxReplicas: 8}
"#;

#[test]
fn intended_and_accidental_differences_are_told_apart() {
    let out = run(STAGING, PROD);
    let verdict = |field: &str| find(&out, field).verdict;
    let web = "spec.template.spec.containers[web]";

    let replicas = find(&out, "spec.replicas");
    assert_eq!(replicas.verdict, Verdict::Intended);
    assert_eq!(replicas.from.as_deref(), Some("1"));
    assert_eq!(replicas.to.as_deref(), Some("4"));
    assert_eq!(verdict("metadata.labels.env"), Verdict::Intended);
    assert_eq!(verdict(&format!("{web}.image")), Verdict::Intended);
    assert_eq!(
        verdict(&format!("{web}.resources.requests.cpu")),
        Verdict::Intended
    );
    assert_eq!(verdict(&format!("{web}.env[API].value")), Verdict::Intended);
    assert_eq!(verdict("data.LOG_LEVEL"), Verdict::Intended);
    assert_eq!(
        verdict(&format!("{web}.env[FEATURE_X].value")),
        Verdict::Unclear
    );
    assert_eq!(
        verdict(&format!("{web}.readinessProbe")),
        Verdict::Accidental
    );
    assert_eq!(verdict(&format!("{web}.env[TRACE]")), Verdict::Accidental);
    // Equal on both sides, and wrong in prod.
    let db = find(&out, &format!("{web}.env[DB_HOST].value"));
    assert_eq!(db.verdict, Verdict::Accidental);
    assert_eq!(db.reason, "the second environment refers to the first");

    let whole = |kind: &str| {
        out.iter()
            .find(|f| f.field.is_empty() && f.object.starts_with(kind))
            .unwrap()
            .verdict
    };
    assert_eq!(whole("Service/"), Verdict::Accidental);
    assert_eq!(whole("HorizontalPodAutoscaler/"), Verdict::Unclear);
    // The generated ConfigMaps were paired, and their references too.
    assert!(!out.iter().any(|f| f.field.contains("envFrom")), "{out:#?}");
    assert!(!out
        .iter()
        .any(|f| f.field.is_empty() && f.object.starts_with("ConfigMap")));
    assert!(out.windows(2).all(|w| w[0].verdict <= w[1].verdict));
}

#[test]
fn equal_environments_have_no_differences() {
    let plain = "apiVersion: v1\nkind: ConfigMap\nmetadata: {name: a}\ndata: {k: v}\n";
    assert!(run(plain, plain).is_empty());
    // Only the mentions of the other environment remain.
    assert!(run(STAGING, STAGING)
        .iter()
        .all(|f| f.reason.contains("refers to") || f.reason.contains("equal to")));
}

#[test]
fn secrets_and_unknown_values_are_never_shown() {
    let side = |password: &str, extra: &str| {
        format!(
            r#"
apiVersion: v1
kind: Secret
metadata: {{name: db, annotations: {{note: {password}-annotation}}}}
type: Opaque
stringData: {{password: {password}{extra}}}
---
apiVersion: v1
kind: ConfigMap
metadata: {{name: c}}
data: {{token: {password}-token}}
---
apiVersion: apps/v1
kind: Deployment
metadata: {{name: web}}
spec:
  replicas: 1
  template:
    spec:
      containers:
        - name: web
          image: user:{password}@registry.example.com/web
          command: [{password}-command]
          env: [{{name: PASSWORD, value: {password}-env}}]
      volumes:
        - name: init
          cloudInitNoCloud: {{userData: {password}-cloud}}
"#
        )
    };
    let out = run(&side("hunter-one", ""), &side("hunter-two", ", more: x"));
    let text = report(&out).to_string() + &format!("{out:?}");
    assert!(!text.contains("hunter"), "{text}");
    assert_eq!(find(&out, "stringData.password").verdict, Verdict::Intended);
    assert_eq!(find(&out, "stringData.more").verdict, Verdict::Accidental);
}

#[test]
fn nothing_is_said_about_what_a_secret_value_contains() {
    let one = "apiVersion: v1\nkind: Secret\nmetadata: {name: s}\n\
               stringData: {url: db.staging.internal}\n";
    assert!(run(one, one).is_empty());
}

#[test]
fn names_that_carry_the_environment_are_paired() {
    let one = |name: &str| {
        format!(
            "apiVersion: v1\nkind: Service\nmetadata: {{name: {name}}}\n\
             spec: {{type: ClusterIP}}\n"
        )
    };
    assert!(run(&one("staging-web"), &one("web-production")).is_empty());
    assert_eq!(run(&one("web"), &one("api")).len(), 2);
}

#[test]
fn images_are_judged_by_repository_and_pin() {
    let one = |image: &str| {
        format!(
            "apiVersion: v1\nkind: Pod\nmetadata: {{name: p}}\n\
             spec: {{containers: [{{name: c, image: '{image}'}}]}}\n"
        )
    };
    for (a, b, want) in [
        ("web:1.0", "web:1.1", Verdict::Intended),
        ("web:1.0", "web:latest", Verdict::Accidental),
        ("web:1.0", "web", Verdict::Accidental),
        ("web:1.0", "api:1.0", Verdict::Accidental),
        ("a.example:5000/web:1", "b.example/web:1", Verdict::Unclear),
    ] {
        assert_eq!(run(&one(a), &one(b))[0].verdict, want, "{a} {b}");
    }
}

#[test]
fn a_name_is_only_found_as_a_word() {
    let names = EnvNames::new(["test"]);
    assert!(!names.mentioned("web:latest"));
    assert!(!names.mentioned("contest"));
    assert!(names.mentioned("db.TEST.svc"));
    assert_eq!(EnvNames::new(["prod"]).strip("prod-web"), "web");
}
